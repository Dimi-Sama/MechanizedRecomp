//! SPU thread groups: system calls, and the host threads that run them.

mod unit;

pub use unit::sound::file as mp3_decoder;

use crate::lv2::{self, EBUSY, EINVAL, ESRCH, ESTAT, EventQueue, R};
use crate::{mem, stop};
use mech_spu::interp::{LS_SIZE, LocalStore};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// Local memory of the threads of a group, as their own copy commands address it.
/// Whether [`unit`] takes over parts of known programs. Off only to compare.
pub static NATIVE: AtomicBool = AtomicBool::new(true);
const GROUP_WINDOW: u32 = 0xf000_0000;
const WINDOW_STEP: u32 = 0x10_0000;

const EVENT_USER: u64 = 0xffff_ffff_5350_5501;
const EVENT_RUN: u64 = 0xffff_ffff_5350_5500;
const EVENT_EXCEPTION: u64 = 0xffff_ffff_5350_5503;

/// A value that threads pass each other, with room for `N` of them.
pub struct Mailbox {
    list: Mutex<VecDeque<u32>>,
    room: usize,
}
impl Mailbox {
    fn new(room: usize) -> Mailbox {
        Mailbox { list: Mutex::new(VecDeque::new()), room }
    }
    fn len(&self) -> usize {
        self.list.lock().unwrap().len()
    }
}

/// Entry point, segments (kind, local address, size, source), arguments.
type Program = (u32, Vec<[u32; 4]>, [u64; 4]);
/// What other threads can reach of one SPU thread.
pub struct Spu {
    pub id: u32,
    pub name: String,
    memory: *mut u8,
    /// What to load at the start.
    program: Mutex<Option<Program>>,
    pub inbox: Mailbox,
    pub outbox: Mailbox,
    /// Signal notification registers, with whether each holds a value, and whether writes add up.
    pub signals: Mutex<[(u32, bool); 2]>,
    pub signals_add: AtomicU32,
    /// Woken when anything above changes.
    pub changed: Condvar,
    pub gate: Mutex<()>,
    ports: Mutex<[Option<Arc<EventQueue>>; 64]>,
    queues: Mutex<Vec<(u32, Arc<EventQueue>)>>,
    pub group: OnceLock<std::sync::Weak<Group>>,
    status: AtomicU32,
    /// About where its program is.
    pub pc: AtomicU32,
}
// SAFETY: `memory` is a leaked local store with its marks; the races on it are the guest's.
unsafe impl Send for Spu {}
unsafe impl Sync for Spu {}

impl Spu {
    fn store(&self) -> LocalStore {
        // SAFETY: made by `mech_codegen::spu::store` and never freed.
        unsafe { LocalStore::new(self.memory) }
    }
    /// Wakes the thread if it waits for something that this caller just changed.
    pub fn notify(&self) {
        let _g = self.gate.lock().unwrap();
        self.changed.notify_all();
    }
    pub fn signal(&self, n: usize, value: u32) {
        let mut s = self.signals.lock().unwrap();
        let add = self.signals_add.load(Ordering::Relaxed) >> n & 1 != 0;
        s[n] = (if add { s[n].0 | value } else { value }, true);
        drop(s);
        self.notify();
    }
    fn port(&self, n: u32) -> Option<Arc<EventQueue>> {
        self.ports.lock().unwrap().get(n as usize).cloned().flatten()
    }
}

#[derive(Default)]
struct Run {
    /// Threads that have not ended.
    alive: u32,
    started: bool,
    /// How the group ended, for `join`: cause and status.
    result: Option<(u32, u32)>,
}
pub struct Group {
    id: u32,
    name: String,
    size: u32,
    threads: Mutex<Vec<Option<Arc<Spu>>>>,
    run: Mutex<Run>,
    ended: Condvar,
    /// Set when the whole group has to end.
    pub ending: AtomicBool,
    events: Mutex<[Option<Arc<EventQueue>>; 2]>,
}
impl Group {
    pub fn member(&self, index: u32) -> Option<Arc<Spu>> {
        self.threads.lock().unwrap().get(index as usize).cloned().flatten()
    }
    /// Ends all threads of the group.
    fn end(&self, cause: u32, status: u32) {
        {
            let mut r = self.run.lock().unwrap();
            if r.alive > 0 {
                r.result.get_or_insert((cause, status));
            }
        }
        self.ending.store(true, Ordering::SeqCst);
        for t in self.threads.lock().unwrap().iter().flatten() {
            t.notify();
        }
    }
}

static THREADS: Mutex<Vec<Arc<Spu>>> = Mutex::new(Vec::new());
fn find(id: u32) -> Result<Arc<Spu>, u32> {
    THREADS.lock().unwrap().iter().find(|t| t.id == id).cloned().ok_or(ESRCH)
}

fn new_store() -> *mut u8 {
    let m = mech_codegen::spu::store().unwrap_or_else(|e| stop(&format!("{e:#}")));
    // Never freed: threads of the guest may keep addresses into it.
    std::mem::ManuallyDrop::new(m).middle()
}

fn initialize(a: [u32; 8]) -> R {
    // (thread id, group, index, image, attributes, arguments)
    let g = lv2::get::<Group>(a[1])?;
    let mut threads = g.threads.lock().unwrap();
    let slot = threads.get_mut(a[2] as usize).ok_or(EINVAL)?;
    if slot.is_some() {
        return Err(EBUSY);
    }
    let (image, attributes) = (a[3], a[4]);
    let (entry, list, count) = (mem::r32(image + 4), mem::r32(image + 8), mem::r32(image + 12));
    let segments = (0..count)
        .map(|n| {
            let s = list + n * 24;
            [mem::r32(s), mem::r32(s + 4), mem::r32(s + 8), mem::r32(s + 16)]
        })
        .filter(|s| s[0] != 4)
        .collect();
    let args = std::array::from_fn(|n| mem::r64(a[5] + n as u32 * 8));
    let t = new_thread(&g, a[2], mem::cstr(mem::r32(attributes)), (entry, segments, args));
    mem::w32(a[0], t.id);
    *slot = Some(t);
    Ok(())
}
fn new_thread(g: &Arc<Group>, index: u32, name: String, program: Program) -> Arc<Spu> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let t = Arc::new(Spu {
        id: 0x0600_0000 | NEXT.fetch_add(1, Ordering::Relaxed) << 8 | index,
        name,
        memory: new_store(),
        program: Mutex::new(Some(program)),
        inbox: Mailbox::new(4),
        outbox: Mailbox::new(1),
        signals: Mutex::new([(0, false); 2]),
        signals_add: AtomicU32::new(0),
        changed: Condvar::new(),
        gate: Mutex::new(()),
        ports: Mutex::new([const { None }; 64]),
        queues: Mutex::new(Vec::new()),
        group: OnceLock::from(Arc::downgrade(g)),
        status: AtomicU32::new(0),
        pc: AtomicU32::new(0),
    });
    THREADS.lock().unwrap().push(t.clone());
    t
}
fn new_group(name: String, size: u32) -> u32 {
    let id = lv2::next_id(0x04);
    let g = Group {
        id,
        name,
        size,
        threads: Mutex::new(vec![None; 8]),
        run: Default::default(),
        ended: Condvar::new(),
        ending: AtomicBool::new(false),
        events: Mutex::new([None, None]),
    };
    lv2::insert_as(id, Arc::new(g));
    id
}

/// The threads that work for an instance of [`kernel`]. Returns the group.
pub fn start_kernel(name: &str, spus: u32, instance: u32) -> Result<u32, u32> {
    static PROGRAM: OnceLock<u32> = OnceLock::new();
    let code = kernel::program();
    let size = code.len() as u32;
    let program = *PROGRAM.get_or_init(|| {
        let at = mem::system_aligned(size, 128);
        mem::bytes(at, size).copy_from_slice(&code);
        at
    });
    let id = new_group(format!("{name}Group"), spus);
    let g = lv2::get::<Group>(id)?;
    for n in 0..spus {
        let segments = vec![[1, kernel::ENTRY, size, program]];
        let args = [instance as u64, n as u64, 0, 0];
        g.threads.lock().unwrap()[n as usize] =
            Some(new_thread(&g, n, format!("{name}{n}"), (kernel::ENTRY, segments, args)));
    }
    start(g)?;
    Ok(id)
}
pub fn end_kernel(group: u32) -> R {
    let g = lv2::get::<Group>(group)?;
    g.end(4, 0);
    join(&g, 0, 0)
}

fn start(g: Arc<Group>) -> R {
    let threads: Vec<_> = g.threads.lock().unwrap().iter().flatten().cloned().collect();
    if threads.len() as u32 != g.size {
        return Err(ESTAT);
    }
    {
        let mut r = g.run.lock().unwrap();
        if r.started {
            return Err(ESTAT);
        }
        *r = Run { alive: g.size, started: true, result: None };
    }
    g.ending.store(false, Ordering::SeqCst);
    for t in threads {
        let group = g.clone();
        let (entry, segments, args) = t.program.lock().unwrap().clone().unwrap();
        let ls = t.store();
        for [kind, local, size, source] in segments {
            let to = ls.bytes(local, size);
            if kind == 1 {
                to.copy_from_slice(mem::bytes(source, size))
            } else {
                fill(to, source)
            }
            ls.note(local, size);
        }
        let run = move || {
            let _cpu = crate::rsx::cpu::register(crate::rsx::cpu::Guest::Spu(t.clone()));
            crate::profile::watch(&format!("spu {:x}", t.id), None, Some(t.clone()));
            unit::run(&t, &group, entry, args);
            let mut r = group.run.lock().unwrap();
            r.alive -= 1;
            if r.alive == 0 {
                r.started = false;
                // Every thread ended by itself, unless someone ended the group.
                r.result.get_or_insert((2, 0));
                drop(r);
                if let Some(q) = &group.events.lock().unwrap()[0] {
                    let _ = q.send([EVENT_RUN, group.id as u64, 0, 0]);
                }
                group.ended.notify_all();
            }
        };
        on_worker(Box::new(run));
    }
    Ok(())
}
type Job = Box<dyn FnOnce() + Send>;
/// Runs a job on a host thread that has nothing to do, or on a new one. The game starts one small program about 200
/// times per second, which is too often for a new thread each time.
fn on_worker(mut job: Job) {
    static FREE: Mutex<Vec<std::sync::mpsc::Sender<Job>>> = Mutex::new(Vec::new());
    loop {
        let Some(worker) = FREE.lock().unwrap().pop() else { break };
        match worker.send(job) {
            Ok(()) => return,
            Err(e) => job = e.0,
        }
    }
    let run = move || {
        let (to, jobs) = std::sync::mpsc::channel::<Job>();
        job();
        loop {
            FREE.lock().unwrap().push(to.clone());
            let Ok(next) = jobs.recv() else { return };
            next();
        }
    };
    std::thread::Builder::new().name("spu".into()).stack_size(8 << 20).spawn(run).expect("host thread");
}
fn fill(to: &mut [u8], word: u32) {
    for c in to.chunks_mut(4) {
        c.copy_from_slice(&word.to_be_bytes()[..c.len()]);
    }
}

fn join(g: &Group, cause: u32, status: u32) -> R {
    let mut r = g.run.lock().unwrap();
    if !r.started && r.result.is_none() {
        return Err(ESTAT);
    }
    while r.alive > 0 {
        r = g.ended.wait(r).unwrap();
    }
    let (c, s) = r.result.take().unwrap_or((2, 0));
    if cause != 0 {
        mem::w32(cause, c);
    }
    if status != 0 {
        mem::w32(status, s);
    }
    Ok(())
}

pub fn syscall(n: u32, long: [u64; 8]) -> R {
    let a = long.map(|x| x as u32);
    match n {
        165 => mem::w32(a[1], find(a[0])?.status.load(Ordering::SeqCst)),
        169 => {}
        170 => {
            // Attributes: name length, name, type, memory container.
            if !(1..=8).contains(&a[1]) {
                return Err(EINVAL);
            }
            mem::w32(a[0], new_group(mem::cstr(mem::r32(a[3] + 4)), a[1]));
        }
        171 => {
            let g = lv2::get::<Group>(a[0])?;
            if g.run.lock().unwrap().started {
                return Err(EBUSY);
            }
            let members: Vec<u32> = g.threads.lock().unwrap().iter().flatten().map(|t| t.id).collect();
            THREADS.lock().unwrap().retain(|t| !members.contains(&t.id));
            lv2::remove(a[0]);
        }
        172 => return initialize(a),
        173 => return start(lv2::get(a[0])?),
        177 => lv2::get::<Group>(a[0])?.end(4, a[1]),
        178 => return join(&*lv2::get::<Group>(a[0])?, a[1], a[2]),
        179 => {}
        180 => mem::w32(a[1], 100),
        181 => {
            let (t, at, value, size) = (find(a[0])?, a[1], long[2], a[3]);
            if !matches!(size, 1 | 2 | 4 | 8) || at + size > LS_SIZE {
                return Err(EINVAL);
            }
            t.store().bytes(at, size).copy_from_slice(&value.to_be_bytes()[8 - size as usize..]);
            t.store().note(at, size);
        }
        182 => {
            let (t, at, size) = (find(a[0])?, a[1], a[3]);
            if !matches!(size, 1 | 2 | 4 | 8) || at + size > LS_SIZE {
                return Err(EINVAL);
            }
            let v = t.store().bytes(at, size).iter().fold(0, |v, b| v << 8 | *b as u64);
            mem::w64(a[2], v);
        }
        184 => {
            if a[1] > 1 {
                return Err(EINVAL);
            }
            find(a[0])?.signal(a[1] as usize, a[2]);
        }
        185 | 186 => {
            let g = lv2::get::<Group>(a[0])?;
            let (kind, queue) = if n == 185 { (a[2], Some(lv2::get(a[1])?)) } else { (a[1], None) };
            let slot = if kind == 1 { 0 } else { 1 };
            g.events.lock().unwrap()[slot] = queue;
        }
        187 => find(a[0])?.signals_add.store(a[1], Ordering::SeqCst),
        188 => mem::w64(a[1], find(a[0])?.signals_add.load(Ordering::SeqCst) as u64),
        190 => {
            let t = find(a[0])?;
            t.inbox.list.lock().unwrap().push_back(a[1]);
            t.notify();
        }
        // The event type is always "user", so the port alone says where to.
        191 => {
            let (t, q) = (find(a[0])?, lv2::get(a[1])?);
            let mut p = t.ports.lock().unwrap();
            let p = p.get_mut(a[3] as usize).ok_or(EINVAL)?;
            if p.is_some() {
                return Err(lv2::EISCONN);
            }
            *p = Some(q);
        }
        192 => {
            let t = find(a[0])?;
            let mut p = t.ports.lock().unwrap();
            p.get_mut(a[2] as usize).ok_or(EINVAL)?.take().ok_or(lv2::ENOTCONN)?;
        }
        193 => {
            let (t, q) = (find(a[0])?, lv2::get(a[1])?);
            let mut list = t.queues.lock().unwrap();
            if list.iter().any(|x| x.0 == a[2]) {
                return Err(EBUSY);
            }
            list.push((a[2], q));
        }
        194 => {
            let t = find(a[0])?;
            t.queues.lock().unwrap().retain(|q| q.0 != a[1]);
        }
        251 => mem::w8(a[3], connect_group(a[0], a[1], long[2])?),
        252 => disconnect_group(a[0], a[1] as u8)?,
        _ => stop(&format!("SPU system call {n} is not implemented; arguments {a:x?}")),
    }
    Ok(())
}

/// Connects the first port from the allowed set that is free in every thread of a group. The group stays locked until the
/// port is taken: two threads that connect at the same time must not get the same one.
pub fn connect_group(group: u32, queue: u32, allowed: u64) -> Result<u8, u32> {
    let (g, q) = (lv2::get::<Group>(group)?, lv2::get::<EventQueue>(queue)?);
    let members = g.threads.lock().unwrap();
    let members = || members.iter().flatten();
    let free = |p: u32| allowed >> p & 1 != 0 && members().all(|t| t.port(p).is_none());
    let port = (0..64).find(|p| free(*p)).ok_or(lv2::EISCONN)?;
    log(PORTS, || format!("port {port} goes to queue {queue:x}"));
    for t in members() {
        t.ports.lock().unwrap()[port as usize] = Some(q.clone());
    }
    Ok(port as u8)
}
pub fn disconnect_group(group: u32, port: u8) -> lv2::R {
    let g = lv2::get::<Group>(group)?;
    log(PORTS, || format!("port {port} goes nowhere"));
    for t in g.threads.lock().unwrap().iter().flatten() {
        *t.ports.lock().unwrap().get_mut(port as usize).ok_or(EINVAL)? = None;
    }
    Ok(())
}

/// Instead of an SPU in the log, for what happens to the ports of a whole group.
const PORTS: u32 = 15;
pub use unit::{LIBRARY, hurry, last_command, log, remember};
pub use unit::{jobs, kernel};

/// Says where every SPU thread is, for the report when the program stops.
pub fn describe() {
    let Ok(t) = THREADS.try_lock() else { return };
    // `MECH_DUMP=folder` keeps the local stores for a closer look.
    if let Some(folder) = std::env::var_os("MECH_DUMP") {
        for t in t.iter() {
            let path = std::path::Path::new(&folder).join(format!("spu-{:x}.bin", t.id));
            if let Err(e) = std::fs::write(&path, t.store().bytes(0, LS_SIZE)) {
                eprintln!("  {}: {e}", path.display());
            }
        }
        // User memory too, with zeros for the gaps.
        let part = |n: u32| match mem::is_mapped(n << 16, 1 << 16) {
            true => mem::bytes(n << 16, 1 << 16).to_vec(),
            false => vec![0; 1 << 16],
        };
        unit::write_log();
        for (name, range) in [
            ("user.bin", 0x3000..0x3c00),
            ("data.bin", 0x1b0..0x240),
            ("system.bin", 0x2800..0x2801),
            ("sounds.bin", 0xced0..0xcff0),
        ] {
            let all: Vec<u8> = range.flat_map(part).collect();
            let _ = std::fs::write(std::path::Path::new(&folder).join(name), all);
        }
    }
    for t in t.iter() {
        let g = t.group.get().and_then(|g| g.upgrade()).map_or(String::new(), |g| g.name.clone());
        eprintln!("  spu {:#x} {:?} of {g:?}: {}", t.id, t.name, unit::position(t));
    }
}

pub fn image_import(image: u32, elf: u32, _flags: u32) -> R {
    if mem::r32(elf) != 0x7f45_4c46 || mem::r16(elf + 18) != 23 {
        return Err(EINVAL);
    }
    let (headers, count) = (elf + mem::r32(elf + 28), mem::r16(elf + 44) as u32);
    let list = mem::system(count.max(1) * 2 * 24);
    let mut n = 0;
    let mut add = |kind: u32, local: u32, size: u32, value: u32| {
        let s = list + n * 24;
        n += 1;
        mem::w32(s, kind);
        mem::w32(s + 4, local);
        mem::w32(s + 8, size);
        // A union of an address, a fill word and 64 bits that only pad it: the first half counts.
        mem::w32(s + 16, value);
        mem::w32(s + 20, 0);
    };
    for i in 0..count {
        let h = headers + i * 32;
        if mem::r32(h) != 1 {
            continue;
        }
        let (offset, local, file, size) = (mem::r32(h + 4), mem::r32(h + 8), mem::r32(h + 16), mem::r32(h + 20));
        if file > 0 {
            add(1, local, file, elf + offset);
        }
        if size > file {
            add(2, local + file, size - file, 0);
        }
    }
    mem::w32(image, 0);
    mem::w32(image + 4, mem::r32(elf + 24));
    mem::w32(image + 8, list);
    mem::w32(image + 12, n);
    Ok(())
}
pub fn image_close(image: u32) -> R {
    mem::SYSTEM.lock().unwrap().give(mem::r32(image + 8)).map(|_| ()).ok_or(EINVAL)
}
