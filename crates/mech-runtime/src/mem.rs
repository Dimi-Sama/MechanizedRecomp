//! Guest memory shared by every thread of the running program.
//!
//! There is one reservation per process. Guest threads race on it as they would on the console, so everything here goes
//! through raw pointers, and values that threads hand to each other go through atomics.

use anyhow::Result;
use mech_memory::GuestMemory;
use std::sync::atomic::{AtomicPtr, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

static BASE: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static MEMORY: OnceLock<Mutex<GuestMemory>> = OnceLock::new();

pub fn init() -> Result<()> {
    let m = GuestMemory::new()?;
    BASE.store(m.base(), Ordering::Release);
    assert!(MEMORY.set(Mutex::new(m)).is_ok(), "memory is set up once");
    Ok(())
}

pub fn base() -> *mut u8 {
    BASE.load(Ordering::Relaxed)
}

/// Makes a range usable. It never becomes unusable again.
pub fn commit(addr: u32, len: u32) -> Result<()> {
    MEMORY.get().unwrap().lock().unwrap().commit(addr, len)
}

pub fn is_mapped(addr: u32, len: u32) -> bool {
    MEMORY.get().unwrap().lock().unwrap().is_committed(addr, len as usize)
}

fn at(addr: u32) -> *mut u8 {
    // SAFETY: any 32-bit offset is inside the reservation. An access to a page that is not committed faults on the host,
    // and the fault handler reports it as the guest's.
    unsafe { base().add(addr as usize) }
}

macro_rules! access {
    ($read:ident, $write:ident, $t:ty) => {
        pub fn $read(addr: u32) -> $t {
            // SAFETY: see `at`. Unaligned addresses are allowed.
            <$t>::from_be(unsafe { at(addr).cast::<$t>().read_unaligned() })
        }
        pub fn $write(addr: u32, v: $t) {
            // SAFETY: see `at`.
            unsafe { at(addr).cast::<$t>().write_unaligned(v.to_be()) }
        }
    };
}
access!(r8, w8, u8);
access!(r16, w16, u16);
access!(r32, w32, u32);
access!(r64, w64, u64);

/// A guest range as a host slice, for bulk copies.
///
/// The slice aliases memory that other guest threads can reach. It is only handed to code that copies bytes in or out,
/// for which a torn value is what the console would give too.
#[allow(clippy::mut_from_ref)]
pub fn bytes<'a>(addr: u32, len: u32) -> &'a mut [u8] {
    assert!(addr as u64 + len as u64 <= 1 << 32, "range {addr:#x}+{len:#x} leaves the address space");
    // SAFETY: inside the reservation, which is never released while the program runs.
    unsafe { std::slice::from_raw_parts_mut(at(addr), len as usize) }
}

/// Copies like an SPU does into memory that another processor reads from front to back while it is written.
///
/// The console changes a line of 128 bytes at once. Here everything is written from back to front, so that a reader who
/// waits for a word also finds what follows it. `addr` and the length are multiples of 8.
pub fn write_lines(addr: u32, data: &[u8]) {
    assert!((addr as usize | data.len()) & 7 == 0 && addr as u64 + data.len() as u64 <= 1 << 32);
    for k in (0..data.len()).step_by(8).rev() {
        // SAFETY: `k` is a multiple of 8 below the length of both, which was checked above; the guest's side is aligned
        // and inside the reservation.
        unsafe {
            let v = data.as_ptr().add(k).cast::<u64>().read_unaligned();
            AtomicU64::from_ptr(base().add(addr as usize + k).cast()).store(v, Ordering::Release);
        }
    }
}

/// The same for numbers. Their count is even.
pub fn write_words(addr: u32, words: &[u32]) {
    assert!(addr.is_multiple_of(8) && words.len().is_multiple_of(2) && addr as u64 + words.len() as u64 * 4 <= 1 << 32);
    for (k, two) in words.as_chunks::<2>().0.iter().enumerate().rev() {
        let v = (two[0] as u64) << 32 | two[1] as u64;
        // SAFETY: aligned, and inside the reservation, as was checked above.
        unsafe { AtomicU64::from_ptr(base().add(addr as usize + k * 8).cast()).store(v.to_be(), Ordering::Release) };
    }
}

/// Copies quadwords, and says whether that changed anything there.
pub fn update(to: &mut [u8], from: &[u8]) -> bool {
    use std::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_setzero_si128};
    use std::arch::x86_64::{_mm_cmpeq_epi8, _mm_storeu_si128, _mm_xor_si128};
    assert!(to.len() == from.len() && to.len().is_multiple_of(16));
    // SAFETY: all addresses are multiples of 16 below the length of both; SSE2 is part of the architecture.
    unsafe {
        let mut differs = _mm_setzero_si128();
        for n in (0..to.len()).step_by(16) {
            let at = to.as_mut_ptr().add(n).cast::<__m128i>();
            let v = _mm_loadu_si128(from.as_ptr().add(n).cast());
            differs = _mm_or_si128(differs, _mm_xor_si128(v, _mm_loadu_si128(at)));
            _mm_storeu_si128(at, v);
        }
        _mm_movemask_epi8(_mm_cmpeq_epi8(differs, _mm_setzero_si128())) != 0xffff
    }
}

pub fn cstr(addr: u32) -> String {
    if addr == 0 {
        return String::new();
    }
    let mut v = Vec::new();
    while v.len() < 4096 {
        match r8(addr + v.len() as u32) {
            0 => break,
            c => v.push(c),
        }
    }
    String::from_utf8_lossy(&v).into_owned()
}

/// Writes a zero-terminated string into a field of `size` bytes, cutting it if needed.
pub fn put_cstr(addr: u32, size: u32, s: &str) {
    let n = s.len().min(size as usize - 1);
    let b = bytes(addr, size);
    b.fill(0);
    b[..n].copy_from_slice(&s.as_bytes()[..n]);
}

/// The word at an aligned address as an atomic. Its value is big-endian.
pub fn atomic32(addr: u32) -> &'static AtomicU32 {
    assert!(addr & 3 == 0, "unaligned atomic at {addr:#x}");
    // SAFETY: aligned, inside the reservation, and the reservation lives as long as the process.
    unsafe { AtomicU32::from_ptr(at(addr).cast()) }
}
pub fn atomic64(addr: u32) -> &'static AtomicU64 {
    assert!(addr & 7 == 0, "unaligned atomic at {addr:#x}");
    // SAFETY: as above.
    unsafe { AtomicU64::from_ptr(at(addr).cast()) }
}
/// Compares and exchanges a guest word; true if it was exchanged.
pub fn cas32(addr: u32, old: u32, new: u32) -> bool {
    atomic32(addr).compare_exchange(old.to_be(), new.to_be(), Ordering::SeqCst, Ordering::SeqCst).is_ok()
}
pub fn load32(addr: u32) -> u32 {
    u32::from_be(atomic32(addr).load(Ordering::SeqCst))
}
pub fn store32(addr: u32, v: u32) {
    atomic32(addr).store(v.to_be(), Ordering::SeqCst);
}

/// Lock lines. The SPU's 128-byte store-conditional and the PPU's `stwcx.` both take the lock of their line, so neither
/// sees the other half done.
///
/// Programs look at a line far more often than they change it, so a lock is a number: odd while somebody writes, and
/// different after that. Readers only compare it. Each lies in a cache line of its own.
const LINES: usize = 1024;
#[repr(align(128))]
struct Version(AtomicU32);
static LINE_VERSIONS: [Version; LINES] = [const { Version(AtomicU32::new(0)) }; LINES];
fn version(addr: u32) -> &'static AtomicU32 {
    &LINE_VERSIONS[(addr >> 7) as usize % LINES].0
}
fn pause(n: &mut u32) {
    *n += 1;
    // Writers are done after some nanoseconds, unless their thread was stopped in between.
    if *n < 100 { std::hint::spin_loop() } else { std::thread::yield_now() }
}

pub struct LineLock(&'static AtomicU32, u32);
impl Drop for LineLock {
    fn drop(&mut self) {
        self.0.store(self.1.wrapping_add(1), Ordering::Release);
    }
}
pub fn lock_line(addr: u32) -> LineLock {
    let at = version(addr);
    let mut n = 0;
    loop {
        let v = at.load(Ordering::Relaxed);
        if v & 1 == 0 && at.compare_exchange_weak(v, v + 1, Ordering::SeqCst, Ordering::Relaxed).is_ok() {
            return LineLock(at, v + 1);
        }
        pause(&mut n);
    }
}
/// A copy of a line, aligned for moves of quadwords.
#[repr(align(16))]
#[derive(Clone, Copy, PartialEq)]
pub struct Line(pub [u8; 128]);

impl Line {
    pub fn doublewords(&self) -> [u64; 16] {
        std::array::from_fn(|n| u64::from_ne_bytes(self.0[n * 8..n * 8 + 8].try_into().unwrap()))
    }
}
/// The doublewords of a line, in the order of their addresses.
pub fn line(addr: u32) -> &'static [AtomicU64; 16] {
    // SAFETY: aligned to 128 bytes and inside the reservation, which is never released while the program runs.
    unsafe { &*at(addr & !127).cast::<[AtomicU64; 16]>() }
}

/// Changes a line of 128 bytes in one step, as a conditional store does. The function may refuse.
pub fn try_change<T>(at: u32, f: impl FnOnce(&mut [u8; 128]) -> Result<T, u32>) -> Result<T, u32> {
    let lock = lock_line(at);
    let line = line(at);
    let mut new = [0; 128];
    for (to, from) in new.chunks_exact_mut(8).zip(line) {
        to.copy_from_slice(&from.load(Ordering::Acquire).to_ne_bytes());
    }
    let before = new;
    let r = f(&mut new);
    if r.is_ok() && new != before {
        for (n, to) in line.iter().enumerate().filter(|(n, _)| new[n * 8..n * 8 + 8] != before[n * 8..n * 8 + 8]) {
            to.store(u64::from_ne_bytes(new[n * 8..n * 8 + 8].try_into().unwrap()), Ordering::SeqCst);
        }
        drop(lock);
        line_changed(at);
    }
    r
}
pub fn change<T>(at: u32, f: impl FnOnce(&mut [u8; 128]) -> T) -> T {
    match try_change(at, |l| Ok::<T, u32>(f(l))) {
        Ok(v) => v,
        Err(_) => unreachable!("the change does not refuse"),
    }
}

/// Gets a line of 128 bytes as it was at one moment, as far as lines change under their locks.
pub fn read_line(addr: u32, to: &mut Line) {
    use std::arch::x86_64::{__m128i, _mm_set_epi64x, _mm_store_si128};
    let (at, line) = (version(addr), line(addr));
    let mut tries = 0;
    loop {
        let before = at.load(Ordering::Acquire);
        if before & 1 == 0 {
            // Writers store doublewords and programs load quadwords. A processor waits long when a load covers several
            // stores that are still on their way, so the halves meet in a register.
            for n in 0..8 {
                let (low, high) = (line[2 * n].load(Ordering::Acquire), line[2 * n + 1].load(Ordering::Acquire));
                // SAFETY: `n` is below 8 and the line is aligned to 16 bytes; SSE2 is part of the architecture.
                unsafe {
                    let two = _mm_set_epi64x(high as i64, low as i64);
                    _mm_store_si128(to.0.as_mut_ptr().cast::<__m128i>().add(n), two);
                }
            }
            if at.load(Ordering::Relaxed) == before {
                return;
            }
        }
        pause(&mut tries);
    }
}

/// SPUs that sleep until their reserved line changes. Conditional stores of either processor wake them.
#[repr(align(128))]
pub struct LineWait {
    pub gate: Mutex<()>,
    pub signal: std::sync::Condvar,
}
static LINE_WAITS: [LineWait; LINES] =
    [const { LineWait { gate: Mutex::new(()), signal: std::sync::Condvar::new() } }; LINES];
pub fn line_wait(addr: u32) -> &'static LineWait {
    &LINE_WAITS[(addr >> 7) as usize % LINES]
}
/// How many sleep at each of them. Every copy of a line looks here, so they are close together.
static SLEEPERS: [AtomicU16; LINES] = [const { AtomicU16::new(0) }; LINES];
pub fn sleepers(addr: u32) -> &'static AtomicU16 {
    &SLEEPERS[(addr >> 7) as usize % LINES]
}
/// Tells sleeping SPUs that a line was written.
pub fn line_changed(addr: u32) {
    if sleepers(addr).load(Ordering::SeqCst) != 0 {
        let w = line_wait(addr);
        let _g = w.gate.lock().unwrap();
        w.signal.notify_all();
    }
}

/// Sleeps until a line is not what it was, or for some time.
pub fn wait_for_change(addr: u32, seen: &[u8; 128], limit: std::time::Duration) {
    let (w, sleepers) = (line_wait(addr), sleepers(addr));
    sleepers.fetch_add(1, Ordering::SeqCst);
    let g = w.gate.lock().unwrap();
    if bytes(addr, 128) == seen {
        drop(w.signal.wait_timeout(g, limit).unwrap());
    }
    sleepers.fetch_sub(1, Ordering::SeqCst);
}

/// The user memory the console gives an application, and the ranges handed out so far.
pub struct Heap {
    start: u32,
    end: u32,
    used: std::collections::BTreeMap<u32, u32>,
}
impl Heap {
    pub const fn new(start: u32, end: u32) -> Heap {
        Heap { start, end, used: std::collections::BTreeMap::new() }
    }
    /// First fit, cleared to zero.
    pub fn take(&mut self, size: u32, align: u32) -> Option<u32> {
        let at = self.take_address(size, align)?;
        commit(at, size).ok()?;
        bytes(at, size).fill(0);
        Some(at)
    }
    /// First fit, addresses only.
    pub fn take_address(&mut self, size: u32, align: u32) -> Option<u32> {
        let mut at = self.start;
        for (&a, &n) in &self.used {
            if at as u64 + size as u64 <= a as u64 {
                break;
            }
            at = (a + n).checked_next_multiple_of(align)?;
        }
        (at as u64 + size as u64 <= self.end as u64).then_some(())?;
        self.used.insert(at, size);
        Some(at)
    }
    pub fn give(&mut self, addr: u32) -> Option<u32> {
        self.used.remove(&addr)
    }
    pub fn size_of(&self, addr: u32) -> Option<u32> {
        self.used.get(&addr).copied()
    }
    pub fn total(&self) -> u32 {
        self.used.values().sum()
    }
}

/// `sys_memory_allocate` and mapped shared memory.
pub static USER: Mutex<Heap> = Mutex::new(Heap::new(0x3000_0000, 0x4000_0000));
/// Thread stacks.
pub static STACKS: Mutex<Heap> = Mutex::new(Heap::new(0xd000_0000, 0xe000_0000));
/// Small blocks the runtime itself needs in guest memory: thread-local storage, descriptors, strings.
pub static SYSTEM: Mutex<Heap> = Mutex::new(Heap::new(0x2800_0000, 0x3000_0000));

pub fn system(size: u32) -> u32 {
    SYSTEM.lock().unwrap().take(size.next_multiple_of(16), 16).expect("runtime memory is used up")
}
/// The same at a multiple of `align`.
pub fn system_aligned(size: u32, align: u32) -> u32 {
    SYSTEM.lock().unwrap().take(size.next_multiple_of(16), align).expect("runtime memory is used up")
}
