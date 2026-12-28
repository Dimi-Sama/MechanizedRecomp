//! Guest threads, each on a host thread of its own, and the ways in and out of generated code.

use crate::{hle, lv2, mem, stop};
use mech_codegen::Image;
use mech_codegen::run::{Callbacks, Loaded, Thread};
use mech_ppu::interp::{Cpu, Memory, Next};
use mech_ppu::{Insn, Op, decode};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::Instant;

pub struct Program {
    /// Without its code, which is in `loaded`.
    pub image: Image,
    pub loaded: Loaded,
    /// (offset in the generated code, guest address), sorted.
    pub offsets: Vec<(u32, u32)>,
    pub tls: (u32, u32, u32),
}
static PROGRAM: OnceLock<Program> = OnceLock::new();

/// Returns the image with its code, for whoever wants to keep it.
pub fn set_program(mut image: Image, tls: (u32, u32, u32)) -> anyhow::Result<Vec<u8>> {
    let loaded = Loaded::new(&image)?;
    let code = std::mem::take(&mut image.code);
    let base = image.dispatch_base;
    let mut offsets: Vec<_> =
        image.dispatch.iter().enumerate().filter(|d| *d.1 != 0).map(|(n, o)| (*o, base + n as u32 * 4)).collect();
    offsets.sort();
    assert!(PROGRAM.set(Program { image, loaded, offsets, tls }).is_ok());
    Ok(code)
}
pub fn program() -> &'static Program {
    PROGRAM.get().expect("the program is loaded before threads start")
}

/// What the rest of the system knows about a guest thread.
pub struct Ppu {
    pub id: u32,
    pub name: String,
    pub priority: AtomicI32,
    pub stack: (u32, u32),
    pub joinable: AtomicU32,
    /// Exit value, once it has one.
    pub exited: Mutex<Option<u64>>,
    pub exit_signal: Condvar,
    pub waiter: Arc<lv2::Waiter>,
    pub log: Log,
}

/// The last calls of one guest thread. Only that thread writes; readers may see a line that is being replaced.
#[derive(Default)]
pub struct Log {
    count: AtomicU32,
    lines: [[AtomicU64; 6]; Log::LINES],
    /// Stack pointer and return address at the last call.
    at: [AtomicU32; 2],
    /// Whether that call is still going on.
    inside: AtomicBool,
}
impl Log {
    const LINES: usize = 16;
    fn add(&self, what: u32, args: [u64; 5], c: Option<&Cpu>) {
        let n = self.count.load(Ordering::Relaxed);
        let line = &self.lines[n as usize % Log::LINES];
        line[0].store(what as u64, Ordering::Relaxed);
        for (to, a) in line[1..].iter().zip(args) {
            to.store(a, Ordering::Relaxed);
        }
        if let Some(c) = c {
            self.at[0].store(c.gpr[1] as u32, Ordering::Relaxed);
            self.at[1].store(c.lr as u32, Ordering::Relaxed);
        }
        self.count.store(n.wrapping_add(1), Ordering::Release);
        self.inside.store(true, Ordering::Release);
    }
    /// The latest call number, without copying arguments or allocating the history.
    pub fn latest(&self) -> Option<u32> {
        let n = self.count.load(Ordering::Acquire).checked_sub(1)?;
        Some(self.lines[n as usize % Log::LINES][0].load(Ordering::Relaxed) as u32)
    }
    /// Oldest first.
    pub fn lines(&self) -> Vec<(u32, [u64; 5])> {
        let n = self.count.load(Ordering::Acquire);
        (n.saturating_sub(Log::LINES as u32)..n)
            .map(|k| {
                let l = &self.lines[k as usize % Log::LINES];
                (l[0].load(Ordering::Relaxed) as u32, std::array::from_fn(|i| l[i + 1].load(Ordering::Relaxed)))
            })
            .collect()
    }
    pub fn place(&self) -> (u32, u32) {
        (self.at[0].load(Ordering::Relaxed), self.at[1].load(Ordering::Relaxed))
    }
    pub fn inside(&self) -> bool {
        self.inside.load(Ordering::Acquire)
    }
}
/// Notes a call of the current guest thread.
pub fn log(what: u32, args: [u64; 5]) {
    CURRENT.with_borrow(|t| {
        if let Some(t) = t {
            t.log.add(what, args, registers());
        }
    });
}
fn returned() {
    CURRENT.with_borrow(|t| {
        if let Some(t) = t {
            t.log.inside.store(false, Ordering::Release);
        }
    });
}

static THREADS: RwLock<Option<HashMap<u32, Arc<Ppu>>>> = RwLock::new(None);
static NEXT_ID: AtomicU32 = AtomicU32::new(0x0100_0000);

pub fn find(id: u32) -> Option<Arc<Ppu>> {
    THREADS.read().unwrap().as_ref()?.get(&id).cloned()
}
pub fn all() -> Vec<Arc<Ppu>> {
    THREADS.read().unwrap().iter().flat_map(|t| t.values().cloned()).collect()
}
pub fn forget(id: u32) {
    if let Some(t) = THREADS.write().unwrap().as_mut() {
        t.remove(&id);
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Ppu>>> = const { RefCell::new(None) };
    static STATE: Cell<*mut Thread> = const { Cell::new(std::ptr::null_mut()) };
    /// Stack pointer to return to when the guest thread ends in the middle of its call stack.
    static WAY_OUT: Cell<usize> = const { Cell::new(0) };
}
pub fn current() -> Arc<Ppu> {
    CURRENT.with_borrow(|c| c.clone()).expect("not on a guest thread")
}
/// `None` on host threads and SPU threads.
pub fn try_current() -> Option<Arc<Ppu>> {
    CURRENT.try_with(|c| c.try_borrow().ok()?.clone()).ok()?
}
/// The registers of the calling guest thread as last written back.
pub fn registers() -> Option<&'static Cpu> {
    let p = STATE.get();
    // SAFETY: set while the thread's block is alive, and only read on that same thread.
    (!p.is_null()).then(|| unsafe { &(*p).cpu })
}

/// Creates a thread that has not started. `stack` is the size the guest asked for.
pub fn create(name: String, priority: i32, stack: u32, joinable: bool) -> Option<Arc<Ppu>> {
    let size = stack.max(0x4000).next_multiple_of(0x1000);
    // One page stays between stacks so that an overflow faults.
    let low = mem::STACKS.lock().unwrap().take(size + 0x1000, 0x1000)? + 0x1000;
    let t = Arc::new(Ppu {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        name,
        priority: AtomicI32::new(priority),
        stack: (low, size),
        joinable: AtomicU32::new(joinable as u32),
        exited: Mutex::new(None),
        exit_signal: Condvar::new(),
        waiter: Default::default(),
        log: Log::default(),
    });
    THREADS.write().unwrap().get_or_insert_default().insert(t.id, t.clone());
    Some(t)
}

/// Thread-local storage as the console lays it out: a 48-byte system area, then the image. r13 points 0x7030 past its
/// start.
pub fn new_tls() -> u32 {
    let (image, file, size) = program().tls;
    let block = mem::system(0x30 + size.max(file));
    mem::bytes(block + 0x30, file).copy_from_slice(mem::bytes(image, file));
    block + 0x7030
}

/// Runs the guest function behind `descriptor` on a new host thread.
pub fn start(t: Arc<Ppu>, descriptor: u32, tls: u32, setup: impl FnOnce(&mut Cpu) + Send + 'static) {
    spawn(t, tls, move |block| {
        setup(&mut block.cpu);
        enter(block, descriptor);
    });
}
/// A guest thread whose body is ours; it can [`call`] guest functions.
pub fn start_host(t: Arc<Ppu>, tls: u32, body: impl FnOnce(&mut Cpu) + Send + 'static) {
    spawn(t, tls, move |block| body(&mut block.cpu));
}
fn spawn(t: Arc<Ppu>, tls: u32, body: impl FnOnce(&mut Thread) + Send + 'static) {
    let name = if t.name.is_empty() { format!("ppu {:x}", t.id) } else { t.name.clone() };
    let run = move || {
        CURRENT.set(Some(t.clone()));
        crate::fault::guard_thread();
        let _cpu = crate::rsx::cpu::register(crate::rsx::cpu::Guest::Ppu(t.clone()));
        crate::profile::watch(&format!("ppu {:x} {}", t.id, t.name), Some(t.clone()), None);
        let p = program();
        let mut block = p.loaded.thread(&p.image, Callbacks { step: on_step, import: on_import, missing: on_missing });
        STATE.set(&mut *block);
        let c = &mut block.cpu;
        c.gpr[1] = (t.stack.0 + t.stack.1 - 0x100) as u64;
        c.gpr[13] = tls as u64;
        body(&mut block);
        finish(&t, block.cpu.gpr[3]);
        STATE.set(std::ptr::null_mut());
    };
    // Guest frames live on the guest stack; the host stack holds return addresses and spills of the same call depth.
    std::thread::Builder::new().name(name).stack_size(32 << 20).spawn(run).expect("host thread");
}

fn finish(t: &Ppu, value: u64) {
    let mut e = t.exited.lock().unwrap();
    if e.is_none() {
        *e = Some(value);
    }
    t.exit_signal.notify_all();
    mem::STACKS.lock().unwrap().give(t.stack.0 - 0x1000);
    if t.joinable.load(Ordering::SeqCst) == 0 {
        drop(e);
        forget(t.id);
    }
}

/// Offset of the compiled function at a guest address.
fn compiled(addr: u32) -> Option<u32> {
    let p = program();
    let n = addr.checked_sub(p.image.dispatch_base)? / 4;
    p.image.dispatch.get(n as usize).copied().filter(|o| *o != 0)
}

fn enter(block: &mut Thread, descriptor: u32) {
    let (code, toc) = (mem::r32(descriptor), mem::r32(descriptor + 4));
    let Some(offset) = compiled(code) else { stop(&format!("thread entry {code:#x} is not a function")) };
    block.cpu.gpr[2] = toc as u64;
    let f = program().loaded.entry(offset);
    let mut way_out = 0usize;
    WAY_OUT.set(&raw mut way_out as usize);
    // SAFETY: `f` holds the entry stub and a function from the same image; the thread block and the guest memory outlive
    // the call. `trampoline` stores its stack pointer in `way_out`, which `leave` uses while this frame is alive.
    unsafe { trampoline(block, mem::base(), f.1, f.0, &raw mut way_out) };
}

/// Calls a compiled function in a way that [`leave`] can abandon.
#[unsafe(naked)]
unsafe extern "sysv64" fn trampoline(_: *mut Thread, _: *mut u8, _: *const u8, _: *const u8, _: *mut usize) {
    // The entry stub has the host's own convention; this function always has the System V one, so on Windows the
    // compiler already saves the registers that differ around the call to it.
    #[cfg(windows)]
    std::arch::naked_asm!(
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "sub rsp, 40",
        "mov [r8], rsp",
        "mov rax, rcx",
        "mov r8, rdx",
        "mov rcx, rdi",
        "mov rdx, rsi",
        "call rax",
        "add rsp, 40",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret"
    );
    #[cfg(not(windows))]
    std::arch::naked_asm!(
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "sub rsp, 40",
        "mov [r8], rsp",
        "call rcx",
        "add rsp, 40",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret"
    );
}
#[unsafe(naked)]
unsafe extern "sysv64" fn abandon(_: usize) -> ! {
    std::arch::naked_asm!(
        "mov rsp, rdi",
        "add rsp, 40",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret"
    )
}

/// Ends the calling guest thread. Nothing with a destructor may be alive in the frames between here and [`start`];
/// callers are imported functions and system calls that have finished their work.
pub fn exit(value: u64) -> ! {
    let t = current();
    *t.exited.lock().unwrap() = Some(value);
    drop(t);
    let p = WAY_OUT.get() as *const usize;
    // SAFETY: `enter` is still on this thread's stack below us, so its local and the saved stack pointer are valid.
    unsafe { abandon(*p) }
}

/// Calls a guest function from inside an imported function or a system call, on the same guest thread.
pub fn call(cpu: &mut Cpu, descriptor: u32, args: &[u64]) -> u64 {
    let (code, toc) = (mem::r32(descriptor), mem::r32(descriptor + 4));
    let Some(offset) = compiled(code) else {
        for (n, a) in args.iter().enumerate() {
            cpu.gpr[3 + n] = *a;
        }
        if hle::jump(cpu, code) {
            return cpu.gpr[3];
        }
        stop(&format!("callback {code:#x} is not a function"))
    };
    let saved = (cpu.gpr[1], cpu.gpr[2], cpu.lr);
    let frame = saved.0 as u32 - 0x100;
    mem::w64(frame, saved.0);
    cpu.gpr[1] = frame as u64;
    cpu.gpr[2] = toc as u64;
    for (n, a) in args.iter().enumerate() {
        cpu.gpr[3 + n] = *a;
    }
    let block = STATE.get();
    // SAFETY: `cpu` is part of the thread block of this very thread, which outlives the call.
    unsafe { program().loaded.call(&mut *block, mem::base(), offset) };
    // SAFETY: as above; read through the block because the call changed it.
    let cpu = unsafe { &mut (*block).cpu };
    (cpu.gpr[1], cpu.gpr[2], cpu.lr) = saved;
    cpu.gpr[3]
}

struct Raw;
impl Memory for Raw {
    fn read(&mut self, a: u32, out: &mut [u8]) -> Option<()> {
        out.copy_from_slice(mem::bytes(a, out.len() as u32));
        Some(())
    }
    fn write(&mut self, a: u32, data: &[u8]) -> Option<()> {
        mem::bytes(a, data.len() as u32).copy_from_slice(data);
        Some(())
    }
}

/// The console's time base runs at 79.8 MHz.
pub const TIMEBASE: u64 = 79_800_000;
pub fn since_boot() -> std::time::Duration {
    static BOOT: OnceLock<Instant> = OnceLock::new();
    BOOT.get_or_init(Instant::now).elapsed()
}

/// The processor's own counter.
fn ticks() -> u64 {
    // SAFETY: every x86-64 processor has this instruction, and it only reads.
    unsafe { std::arch::x86_64::_rdtsc() }
}
/// Nanoseconds for each tick, as a number with 32 bits behind the point. 0 if the counter does not run evenly.
/// `None` in the first moments, as it takes some time to measure.
fn tick() -> Option<u64> {
    static START: OnceLock<Option<(u64, u64)>> = OnceLock::new();
    static TICK: OnceLock<u64> = OnceLock::new();
    if let Some(t) = TICK.get() {
        return Some(*t);
    }
    let start = START.get_or_init(|| {
        let even = std::arch::x86_64::__cpuid(0x8000_0000).eax >= 0x8000_0007
            && std::arch::x86_64::__cpuid(0x8000_0007).edx & 0x100 != 0;
        even.then(|| (ticks(), since_boot().as_nanos() as u64))
    });
    let Some((first, before)) = *start else { return Some(*TICK.get_or_init(|| 0)) };
    let (n, now) = (ticks().wrapping_sub(first), since_boot().as_nanos() as u64);
    (now - before > 100_000_000)
        .then(|| *TICK.get_or_init(|| (((now - before) as u128) << 32).checked_div(n as u128).unwrap_or(0) as u64))
}
/// Nanoseconds since the start. Programs ask so often that the system's clock takes noticeable time, so between two
/// looks at it, at most a millisecond apart, the processor's counter tells how long ago the last one was. A counter that
/// starts anew or jumps, as after a sleep of the whole machine, only makes the next look come at once.
pub fn nanoseconds() -> u64 {
    thread_local! {
        /// The counter and the time at the last look, and the last answer.
        static LOOK: std::cell::Cell<(u64, u64, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
    }
    let (at, then, last) = LOOK.get();
    let tick = tick().unwrap_or(0);
    let gone = (ticks().wrapping_sub(at) as u128 * tick as u128 >> 32) as u64;
    if tick != 0 && at != 0 && gone < 1_000_000 {
        let now = (then + gone).max(last);
        LOOK.set((at, then, now));
        return now;
    }
    let (at, then) = (ticks(), since_boot().as_nanos() as u64);
    LOOK.set((at, then, then.max(last)));
    then.max(last)
}
pub fn timebase() -> u64 {
    // 79.8 MHz are 399 in 5000 nanoseconds.
    let n = nanoseconds();
    n / 5000 * 399 + n % 5000 * 399 / 5000
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    #[test]
    fn the_counter_agrees_with_the_clock() {
        assert_eq!(TIMEBASE * 5000, 399 * 1_000_000_000);
        let (mut last, mut worst) = (0, 0);
        let end = Instant::now() + std::time::Duration::from_millis(400);
        while Instant::now() < end {
            let (before, now, after) = (since_boot(), nanoseconds(), since_boot());
            assert!(now >= last);
            last = now;
            let (before, after) = (before.as_nanos() as u64, after.as_nanos() as u64);
            // Another program may stop this one between the looks, but then `before` and `after` are far apart too.
            worst = worst.max(before.saturating_sub(now).max(now.saturating_sub(after)));
        }
        assert!(worst < 20_000, "{worst} ns wrong");
        let (t, n) = (timebase(), since_boot().as_nanos());
        assert!((t as i128 - (n * TIMEBASE as u128 / 1_000_000_000) as i128).abs() < 10_000);
    }
}

thread_local! {
    /// The line this thread has reserved, as it was.
    static RESERVED: std::cell::Cell<[u64; 16]> = const { std::cell::Cell::new([0; 16]) };
}
fn read_line(ea: u32) -> [u64; 16] {
    let at = ea & !127;
    std::array::from_fn(|n| u64::from_be(mem::atomic64(at + n as u32 * 8).load(Ordering::SeqCst)))
}

extern "C" fn on_step(t: *mut Thread, _: *mut u8, pc: u32, insn: u32) {
    // SAFETY: generated code passes its own thread block and does not touch it during the call.
    let c = unsafe { &mut (*t).cpu };
    let i = Insn(insn);
    let ea = (if i.ra() == 0 { 0 } else { c.gpr[i.ra()] }).wrapping_add(c.gpr[i.rb()]) as u32;
    match decode(i) {
        Some(Op::Sc) => {
            lv2::syscall(c, pc);
            returned();
        }
        Some(Op::Mftb) => c.gpr[i.rt()] = timebase(),
        Some(op @ (Op::Lwarx | Op::Ldarx)) => {
            let line = read_line(ea);
            let double = line[(ea >> 3 & 15) as usize];
            let v = match (op, ea & 4) {
                (Op::Ldarx, _) => double,
                (_, 0) => double >> 32,
                _ => double & 0xffff_ffff,
            };
            RESERVED.set(line);
            (c.has_reservation, c.reservation, c.reservation_value) = (1, ea, v);
            c.gpr[i.rt()] = v;
        }
        // The console reserves the whole line, and libraries read its other words between load and store.
        // Here the line's contents are compared: a line that changed and changed back is not noticed.
        Some(op @ (Op::Stwcx | Op::Stdcx)) => {
            let mut ok = false;
            if c.has_reservation != 0 && c.reservation == ea {
                let _line = mem::lock_line(ea);
                let (old, new) = (c.reservation_value, c.gpr[i.rt()]);
                ok = read_line(ea) == RESERVED.get()
                    && if op == Op::Stwcx {
                        mem::cas32(ea, old as u32, new as u32)
                    } else {
                        let a = mem::atomic64(ea);
                        a.compare_exchange(old.to_be(), new.to_be(), Ordering::SeqCst, Ordering::SeqCst).is_ok()
                    };
                if ok {
                    mem::line_changed(ea);
                }
            }
            c.has_reservation = 0;
            c.cr[..4].copy_from_slice(&[0, 0, ok as u8, c.so]);
        }
        _ => match c.step(pc, i, &mut Raw) {
            Ok(Next::Sequential) => {}
            other => stop(&format!("instruction {insn:#010x} at {pc:#x}: {other:?}")),
        },
    }
}

extern "C" fn on_import(t: *mut Thread, _: *mut u8, n: u32) {
    // SAFETY: as in `on_step`.
    hle::call(unsafe { &mut (*t).cpu }, n as usize);
    returned();
}

extern "C" fn on_missing(t: *mut Thread, _: *mut u8, target: u32) {
    // SAFETY: as in `on_step`.
    if hle::jump(unsafe { &mut (*t).cpu }, target) {
        return;
    }
    stop(&format!("jump to {target:#x}, where there is no compiled function"));
}

#[test]
fn latest_call_survives_history_wrap() {
    let log = Log::default();
    assert_eq!(log.latest(), None);
    for n in 0..(2 * Log::LINES + 1) as u32 {
        log.add(n, [0; 5], None);
        assert_eq!(log.latest(), Some(n));
    }
}
