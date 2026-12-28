//! The console's kernel: synchronisation objects, memory, time, and the system call table.
//!
//! Objects hand themselves over: unlocking a mutex makes the next waiter its owner before that thread runs, as the
//! console does, so a thread that keeps relocking cannot starve the others.

use crate::{mem, stop, thread};
use mech_ppu::interp::Cpu;
use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

pub type R = Result<(), u32>;
pub const EINVAL: u32 = 0x8001_0002;
pub const ENOMEM: u32 = 0x8001_0004;
pub const ESRCH: u32 = 0x8001_0005;
pub const ENOENT: u32 = 0x8001_0006;
pub const EDEADLK: u32 = 0x8001_0008;
pub const EPERM: u32 = 0x8001_0009;
pub const EBUSY: u32 = 0x8001_000a;
pub const ETIMEDOUT: u32 = 0x8001_000b;
pub const ESTAT: u32 = 0x8001_000f;
pub const ECANCELED: u32 = 0x8001_0013;
pub const EEXIST: u32 = 0x8001_0014;
pub const EISCONN: u32 = 0x8001_0015;
pub const ENOTCONN: u32 = 0x8001_0016;

/// A status as the guest sees it: sign-extended to 64 bits.
pub fn status(r: R) -> u64 {
    r.map_or_else(|e| e as i32 as i64 as u64, |()| 0)
}

/// Where one thread sleeps until another gives it a result.
#[derive(Default)]
pub struct Waiter {
    slot: Mutex<Option<[u64; 4]>>,
    signal: Condvar,
}
impl Waiter {
    pub fn wake(&self, v: [u64; 4]) {
        *self.slot.lock().unwrap() = Some(v);
        self.signal.notify_one();
    }
    /// Waits up to `micros`, or without a limit for 0.
    pub fn sleep(&self, micros: u64) -> Option<[u64; 4]> {
        let mut s = self.slot.lock().unwrap();
        if micros == 0 {
            while s.is_none() {
                s = self.signal.wait(s).unwrap();
            }
            return s.take();
        }
        let end = Instant::now() + Duration::from_micros(micros.min(1 << 40));
        while s.is_none() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            s = self.signal.wait_timeout(s, left).unwrap().0;
        }
        s.take()
    }
}

thread_local!(static HOST_WAITER: Arc<Waiter> = Default::default());
/// (thread id, priority, waiter) of the caller; SPU and host threads have id 0.
fn me() -> Sleeper {
    match thread::try_current() {
        Some(t) => Sleeper { id: t.id, priority: t.priority.load(Ordering::Relaxed), waiter: t.waiter.clone() },
        None => Sleeper { id: 0, priority: 0, waiter: HOST_WAITER.with(Arc::clone) },
    }
}

#[derive(Clone)]
struct Sleeper {
    id: u32,
    priority: i32,
    waiter: Arc<Waiter>,
}
/// Sleeping threads in the order they wake: arrival, or priority first for objects made that way.
#[derive(Default)]
struct Queue {
    list: VecDeque<Sleeper>,
    by_priority: bool,
}
impl Queue {
    fn new(protocol: u32) -> Queue {
        Queue { list: VecDeque::new(), by_priority: protocol == 2 }
    }
    fn push(&mut self, s: &Sleeper) {
        self.list.push_back(s.clone());
    }
    fn pop(&mut self) -> Option<Sleeper> {
        let first = if self.by_priority {
            self.list.iter().enumerate().min_by_key(|(n, s)| (s.priority, *n)).map_or(0, |x| x.0)
        } else {
            0
        };
        self.list.remove(first)
    }
    /// Takes a thread out after its time ran out. False if someone woke it first.
    fn cancel(&mut self, s: &Sleeper) -> bool {
        let n = self.list.iter().position(|x| Arc::ptr_eq(&x.waiter, &s.waiter));
        n.map(|n| self.list.remove(n)).is_some()
    }
}

/// Sleeps on a queue the caller was just put in. `Err` after the time ran out, or if the object was destroyed.
fn sleep_on<T>(
    s: &Sleeper,
    micros: u64,
    object: &Mutex<T>,
    queue: impl Fn(&mut T) -> &mut Queue,
) -> Result<[u64; 4], u32> {
    let got = match s.waiter.sleep(micros) {
        Some(v) => v,
        None => {
            if queue(&mut object.lock().unwrap()).cancel(s) {
                return Err(ETIMEDOUT);
            }
            // Someone took us out of the queue at the last moment, so the result is on its way.
            s.waiter.sleep(0).unwrap()
        }
    };
    if got[0] == CANCEL { Err(ECANCELED) } else { Ok(got) }
}
const CANCEL: u64 = u64::MAX;

// Objects ---------------------------------------------------------------------------------------------------------

type Object = Arc<dyn Any + Send + Sync>;
/// One slot for each value of an object number's middle bits. `None` with a number that is not 0 is a slot in the making.
static SLOTS: [RwLock<(u32, Option<Object>)>; 0x1_0000] = [const { RwLock::new((0, None)) }; 0x1_0000];
static NEXT: AtomicU32 = AtomicU32::new(1);

fn slot(id: u32) -> &'static RwLock<(u32, Option<Object>)> {
    &SLOTS[(id >> 8 & 0xffff) as usize]
}

/// Registers an object. `kind` becomes the top byte of its number, so numbers tell what they are in logs.
pub fn insert<T: Any + Send + Sync>(kind: u8, v: Arc<T>) -> u32 {
    let id = next_id(kind);
    insert_as(id, v);
    id
}
/// A number whose slot is free. Games make and remove a hundred objects per picture, so slots are used again.
pub fn next_id(kind: u8) -> u32 {
    for _ in 0..SLOTS.len() {
        let id = (kind as u32) << 24 | NEXT.fetch_add(1, Ordering::Relaxed) << 8 & 0xff_ff00;
        let mut s = slot(id).write().unwrap();
        if s.0 == 0 {
            s.0 = id;
            return id;
        }
    }
    stop("the program has 65536 kernel objects")
}
pub fn insert_as<T: Any + Send + Sync>(id: u32, v: Arc<T>) {
    *slot(id).write().unwrap() = (id, Some(v));
}
pub fn get<T: Any + Send + Sync>(id: u32) -> Result<Arc<T>, u32> {
    let s = slot(id).read().unwrap();
    let o = s.1.as_ref().filter(|_| s.0 == id).cloned().ok_or(ESRCH)?;
    drop(s);
    o.downcast().map_err(|_| ESRCH)
}
pub fn remove(id: u32) {
    let mut s = slot(id).write().unwrap();
    if s.0 == id && id != 0 {
        *s = (0, None);
    }
}

#[derive(Default)]
struct Owned {
    owner: u32,
    count: u32,
    queue: Queue,
    conditions: u32,
}
pub struct LvMutex {
    state: Mutex<Owned>,
    recursive: bool,
}
impl LvMutex {
    pub fn new(protocol: u32, recursive: bool) -> LvMutex {
        LvMutex { state: Mutex::new(Owned { queue: Queue::new(protocol), ..Default::default() }), recursive }
    }
    pub fn lock(&self, micros: u64, wait: bool) -> R {
        let me = me();
        let mut s = self.state.lock().unwrap();
        if s.owner == 0 {
            s.owner = me.id;
            return Ok(());
        }
        if s.owner == me.id {
            if !self.recursive {
                return Err(EDEADLK);
            }
            s.count += 1;
            return Ok(());
        }
        if !wait {
            return Err(EBUSY);
        }
        s.queue.push(&me);
        drop(s);
        sleep_on(&me, micros, &self.state, |s| &mut s.queue).map(|_| ())
    }
    pub fn unlock(&self) -> R {
        let mut s = self.state.lock().unwrap();
        if s.owner != me().id {
            return Err(EPERM);
        }
        if s.count > 0 {
            s.count -= 1;
        } else {
            Self::pass_on(&mut s);
        }
        Ok(())
    }
    fn pass_on(s: &mut Owned) {
        s.owner = 0;
        if let Some(next) = s.queue.pop() {
            s.owner = next.id;
            next.waiter.wake([0; 4]);
        }
    }
}

struct Condition {
    mutex: Arc<LvMutex>,
    queue: Mutex<Queue>,
}
impl Condition {
    fn wait(&self, micros: u64) -> R {
        let me = me();
        let count;
        {
            let mut q = self.queue.lock().unwrap();
            let mut s = self.mutex.state.lock().unwrap();
            if s.owner != me.id {
                return Err(EPERM);
            }
            q.push(&me);
            count = std::mem::take(&mut s.count);
            LvMutex::pass_on(&mut s);
        }
        let r = sleep_on(&me, micros, &self.queue, |q| q);
        self.mutex.lock(0, true)?;
        self.mutex.state.lock().unwrap().count = count;
        r.map(|_| ())
    }
    fn signal(&self) {
        if let Some(s) = self.queue.lock().unwrap().pop() {
            s.waiter.wake([0; 4]);
        }
    }
    fn signal_all(&self) {
        let mut q = self.queue.lock().unwrap();
        while let Some(s) = q.pop() {
            s.waiter.wake([0; 4]);
        }
    }
    fn signal_to(&self, id: u32) -> R {
        let mut q = self.queue.lock().unwrap();
        let n = q.list.iter().position(|s| s.id == id).ok_or(EPERM)?;
        q.list.remove(n).unwrap().waiter.wake([0; 4]);
        Ok(())
    }
}

pub struct Semaphore {
    state: Mutex<(i32, Queue)>,
    max: i32,
}
impl Semaphore {
    fn wait(&self, micros: u64, wait: bool) -> R {
        let me = me();
        let mut s = self.state.lock().unwrap();
        if s.0 > 0 {
            s.0 -= 1;
            return Ok(());
        }
        if !wait {
            return Err(EBUSY);
        }
        s.1.push(&me);
        drop(s);
        sleep_on(&me, micros, &self.state, |s| &mut s.1).map(|_| ())
    }
    fn post(&self, n: i32) -> R {
        let mut s = self.state.lock().unwrap();
        if n <= 0 {
            return Err(EINVAL);
        }
        if s.0 as i64 + n as i64 - s.1.list.len() as i64 > self.max as i64 {
            return Err(EBUSY);
        }
        for _ in 0..n {
            match s.1.pop() {
                Some(w) => w.waiter.wake([0; 4]),
                None => s.0 += 1,
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Shared {
    writer: u32,
    readers: u32,
    waiting_writers: Queue,
    waiting_readers: Queue,
}
#[derive(Default)]
struct RwObject(Mutex<Shared>);
impl RwObject {
    fn lock(&self, write: bool, micros: u64, wait: bool) -> R {
        let me = me();
        let mut s = self.0.lock().unwrap();
        if s.writer == me.id {
            return Err(EDEADLK);
        }
        if write && s.writer == 0 && s.readers == 0 {
            s.writer = me.id;
            return Ok(());
        }
        if !write && s.writer == 0 && s.waiting_writers.list.is_empty() {
            s.readers += 1;
            return Ok(());
        }
        if !wait {
            return Err(EBUSY);
        }
        if write { &mut s.waiting_writers } else { &mut s.waiting_readers }.push(&me);
        drop(s);
        let queue =
            |s: &mut Shared| -> *mut Queue { if write { &mut s.waiting_writers } else { &mut s.waiting_readers } };
        // SAFETY: the pointer is made from, and used within, the borrow that `sleep_on` passes in.
        sleep_on(&me, micros, &self.0, |s| unsafe { &mut *queue(s) }).map(|_| ())
    }
    fn unlock(&self, write: bool) -> R {
        let mut s = self.0.lock().unwrap();
        if write {
            if s.writer != me().id {
                return Err(EPERM);
            }
            s.writer = 0;
        } else {
            s.readers = s.readers.checked_sub(1).ok_or(EPERM)?;
        }
        if s.readers == 0
            && let Some(w) = s.waiting_writers.pop()
        {
            s.writer = w.id;
            w.waiter.wake([0; 4]);
        } else if s.writer == 0 && s.waiting_writers.list.is_empty() {
            while let Some(r) = s.waiting_readers.pop() {
                s.readers += 1;
                r.waiter.wake([0; 4]);
            }
        }
        Ok(())
    }
}

pub struct EventQueue {
    state: Mutex<(VecDeque<[u64; 4]>, Queue)>,
    size: usize,
    /// SPU queues deliver to `sys_spu_thread_receive_event` instead of a PPU thread.
    pub key: u64,
}
static QUEUE_KEYS: Mutex<Option<HashMap<u64, u32>>> = Mutex::new(None);
/// Makes a queue findable by its key.
pub fn name_queue(key: u64, id: u32) {
    QUEUE_KEYS.lock().unwrap().get_or_insert_default().insert(key, id);
}
pub fn queue_by_key(key: u64) -> Option<Arc<EventQueue>> {
    let id = *QUEUE_KEYS.lock().unwrap().as_ref()?.get(&key)?;
    get(id).ok()
}
/// Removes a queue; threads that wait there go on with an error.
pub fn destroy_queue(id: u32) -> R {
    let q = get::<EventQueue>(id)?;
    q.cancel_all();
    if let Some(k) = QUEUE_KEYS.lock().unwrap().as_mut() {
        k.remove(&q.key);
    }
    remove(id);
    Ok(())
}
impl EventQueue {
    pub fn create(size: usize, protocol: u32, key: u64) -> u32 {
        insert(0x8d, Arc::new(EventQueue { state: Mutex::new((VecDeque::new(), Queue::new(protocol))), size, key }))
    }
    /// `EBUSY` when the queue is full.
    pub fn send(&self, e: [u64; 4]) -> R {
        let mut s = self.state.lock().unwrap();
        if let Some(w) = s.1.pop() {
            w.waiter.wake(e);
            return Ok(());
        }
        if s.0.len() >= self.size {
            return Err(EBUSY);
        }
        s.0.push_back(e);
        Ok(())
    }
    pub fn receive(&self, micros: u64, wait: bool) -> Result<[u64; 4], u32> {
        let me = me();
        let mut s = self.state.lock().unwrap();
        if let Some(e) = s.0.pop_front() {
            return Ok(e);
        }
        if !wait {
            return Err(EBUSY);
        }
        s.1.push(&me);
        drop(s);
        sleep_on(&me, micros, &self.state, |s| &mut s.1)
    }
    fn cancel_all(&self) {
        while let Some(w) = self.state.lock().unwrap().1.pop() {
            w.waiter.wake([CANCEL; 4]);
        }
    }
}
struct EventPort {
    name: u64,
    queue: Mutex<Option<Arc<EventQueue>>>,
}

struct Flag(Mutex<(u64, VecDeque<(Sleeper, u64, u32)>)>);
impl Flag {
    fn matches(value: u64, pattern: u64, mode: u32) -> bool {
        if mode & 0xf == 1 { value & pattern == pattern } else { value & pattern != 0 }
    }
    fn consume(value: &mut u64, pattern: u64, mode: u32) {
        match mode & 0xf0 {
            0x10 => *value &= !pattern,
            0x20 => *value = 0,
            _ => {}
        }
    }
    fn wait(&self, pattern: u64, mode: u32, micros: u64, wait: bool) -> Result<u64, u32> {
        let me = me();
        let mut s = self.0.lock().unwrap();
        if Self::matches(s.0, pattern, mode) {
            let v = s.0;
            Self::consume(&mut s.0, pattern, mode);
            return Ok(v);
        }
        if !wait {
            return Err(EBUSY);
        }
        s.1.push_back((me.clone(), pattern, mode));
        drop(s);
        if let Some(v) = me.waiter.sleep(micros) {
            return if v[0] == CANCEL { Err(ECANCELED) } else { Ok(v[1]) };
        }
        let mut s = self.0.lock().unwrap();
        if let Some(n) = s.1.iter().position(|w| Arc::ptr_eq(&w.0.waiter, &me.waiter)) {
            s.1.remove(n);
            return Err(ETIMEDOUT);
        }
        drop(s);
        Ok(me.waiter.sleep(0).unwrap()[1])
    }
    fn set(&self, bits: u64) {
        let mut s = self.0.lock().unwrap();
        s.0 |= bits;
        let mut n = 0;
        while n < s.1.len() {
            let (pattern, mode) = (s.1[n].1, s.1[n].2);
            if Self::matches(s.0, pattern, mode) {
                let w = s.1.remove(n).unwrap();
                w.0.waiter.wake([0, s.0, 0, 0]);
                Self::consume(&mut s.0, pattern, mode);
            } else {
                n += 1;
            }
        }
    }
}

/// For SPU threads, which name a single bit.
pub fn set_flag_bit(id: u32, bit: u32) -> R {
    if bit > 63 {
        return Err(EINVAL);
    }
    get::<Flag>(id)?.set(1 << bit);
    Ok(())
}

/// Shared memory (`sys_mmapper`). It is mapped at one address at a time.
pub struct SharedMemory {
    pub size: u32,
    pub align: u32,
    pub mapped: Mutex<Option<u32>>,
}
pub fn new_shared_memory(size: u32, flags: u64) -> Result<u32, u32> {
    let align = page_size(flags)?;
    if size == 0 || !size.is_multiple_of(align) {
        return Err(0x8001_0010);
    }
    Ok(insert(0x08, Arc::new(SharedMemory { size, align, mapped: Mutex::new(None) })))
}
fn page_size(flags: u64) -> Result<u32, u32> {
    match flags & 0xf00 {
        0 | 0x400 => Ok(0x10_0000),
        0x200 => Ok(0x1_0000),
        _ => Err(EINVAL),
    }
}

struct Container {
    size: u32,
    used: AtomicU32,
}

/// Memory an application may use on a retail console.
const USER_MEMORY: u32 = 0x0d50_0000;
static AREAS: Mutex<mem::Heap> = Mutex::new(mem::Heap::new(0x5000_0000, 0xc000_0000));

pub fn allocate(size: u32, flags: u64) -> Result<u32, u32> {
    let page = page_size(flags)?;
    if size == 0 || !size.is_multiple_of(page) {
        return Err(0x8001_0010);
    }
    let mut u = mem::USER.lock().unwrap();
    if u.total() as u64 + size as u64 > USER_MEMORY as u64 {
        return Err(ENOMEM);
    }
    let at = u.take(size, page).ok_or(ENOMEM)?;
    PAGES.lock().unwrap().insert(at, page);
    Ok(at)
}
/// Page size of each block from [`allocate`].
static PAGES: Mutex<std::collections::BTreeMap<u32, u32>> = Mutex::new(std::collections::BTreeMap::new());

/// Page size of the memory at an address, if there is any.
fn page_at(addr: u32) -> Option<u32> {
    mem::is_mapped(addr, 1).then_some(())?;
    Some(match addr >> 28 {
        // Image, stacks, graphics memory.
        0..=2 => 0x1_0000,
        0xd => 0x1000,
        0xc => 0x10_0000,
        _ => {
            if let Some((at, page)) = PAGES.lock().unwrap().range(..=addr).next_back()
                && mem::USER.lock().unwrap().size_of(*at).is_some_and(|n| addr - at < n)
            {
                return Some(*page);
            }
            // Shared memory is mapped in the largest pages.
            0x10_0000
        }
    })
}

pub fn sleep(micros: u64) {
    if micros == 0 { std::thread::yield_now() } else { std::thread::sleep(Duration::from_micros(micros)) }
}

pub fn join(id: u32) -> Result<u64, u32> {
    let t = thread::find(id).ok_or(ESRCH)?;
    if t.joinable.load(Ordering::SeqCst) == 0 {
        return Err(EINVAL);
    }
    let mut e = t.exited.lock().unwrap();
    while e.is_none() {
        e = t.exit_signal.wait(e).unwrap();
    }
    let v = e.unwrap();
    drop(e);
    thread::forget(id);
    Ok(v)
}

/// What the guest prints goes to our standard output.
pub fn tty(text: &[u8]) {
    use std::io::Write;
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(text).and_then(|()| o.flush());
}

// System calls ----------------------------------------------------------------------------------------------------

/// Number of the only process.
const PROCESS: u64 = 1;
/// Of the system library that the program was built with.
pub static SDK_VERSION: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

pub fn syscall(c: &mut Cpu, pc: u32) {
    if crate::look::locked(c, pc) || crate::aspect::shaped(c, pc) {
        return;
    }
    let n = c.gpr[11] as u32;
    let a: [u64; 8] = std::array::from_fn(|i| c.gpr[3 + i]);
    crate::hle::note_syscall(n, &a);
    // These calls return a value where the others return a status.
    let value = match n {
        1 => Some(PROCESS),
        18 => Some(0),
        147 => Some(thread::TIMEBASE),
        _ => None,
    };
    if let Some(v) = value {
        c.gpr[3] = v;
        return;
    }
    c.gpr[3] = status(run(c, n, a, pc));
}

fn run(c: &mut Cpu, n: u32, a: [u64; 8], pc: u32) -> R {
    let w: [u32; 8] = a.map(|x| x as u32);
    // Creation calls store the new object's number at the address in their first argument.
    let made = |id: u32| {
        mem::w32(w[0], id);
        Ok(())
    };
    match n {
        // May SPUs reserve lines at this address? Not on stacks and not in the SPUs' own windows.
        14 => match (w[1], w[0] >> 28) {
            (0, _) | (4.., _) => return Err(EINVAL),
            (_, 0xd | 0xf) => return Err(EPERM),
            _ => {}
        },
        22 => crate::exit_process(w[0] as i32),
        25 => mem::w32(w[1], *SDK_VERSION.get().unwrap()),
        41 => thread::exit(a[0]),
        43 => std::thread::yield_now(),
        44 => {
            let v = join(w[0])?;
            if w[1] != 0 {
                mem::w64(w[1], v);
            }
        }
        45 => {
            let t = thread::find(w[0]).ok_or(ESRCH)?;
            t.joinable.store(0, Ordering::SeqCst);
            if t.exited.lock().unwrap().is_some() {
                thread::forget(w[0]);
            }
        }
        // The host schedules threads itself; the value only orders waiters and is read back.
        47 => thread::find(w[0]).ok_or(ESRCH)?.priority.store(w[1] as i32, Ordering::Relaxed),
        48 => mem::w32(w[1], thread::find(w[0]).ok_or(ESRCH)?.priority.load(Ordering::Relaxed) as u32),
        49 => {
            let t = thread::current();
            mem::w32(w[0], t.stack.0);
            mem::w32(w[0] + 4, t.stack.1);
        }
        82 => return made(insert(0x98, Arc::new(Flag(Mutex::new((a[2], VecDeque::new())))))),
        83 => {
            let f = get::<Flag>(w[0])?;
            if !f.0.lock().unwrap().1.is_empty() {
                return Err(EBUSY);
            }
            remove(w[0]);
        }
        85 | 86 => {
            let (out, time) = if n == 85 { (w[3], a[4]) } else { (w[3], 0) };
            let r = get::<Flag>(w[0])?.wait(a[1], w[2], time, n == 85);
            if out != 0 {
                mem::w64(out, *r.as_ref().unwrap_or(&0));
            }
            r?;
        }
        87 => get::<Flag>(w[0])?.set(a[1]),
        118 => get::<Flag>(w[0])?.0.lock().unwrap().0 &= a[1],
        90 => {
            let s = Semaphore { state: Mutex::new((w[2] as i32, Queue::new(mem::r32(w[1])))), max: w[3] as i32 };
            return made(insert(0x96, Arc::new(s)));
        }
        91 => {
            if !get::<Semaphore>(w[0])?.state.lock().unwrap().1.list.is_empty() {
                return Err(EBUSY);
            }
            remove(w[0]);
        }
        92 => return get::<Semaphore>(w[0])?.wait(a[1], true),
        93 => return get::<Semaphore>(w[0])?.wait(0, false),
        94 => return get::<Semaphore>(w[0])?.post(w[1] as i32),
        114 => mem::w32(w[1], get::<Semaphore>(w[0])?.state.lock().unwrap().0 as u32),
        100 => return made(insert(0x85, Arc::new(LvMutex::new(mem::r32(w[1]), mem::r32(w[1] + 4) == 0x10)))),
        101 => {
            let m = get::<LvMutex>(w[0])?;
            let s = m.state.lock().unwrap();
            if s.owner != 0 {
                return Err(EBUSY);
            }
            if s.conditions != 0 {
                return Err(EPERM);
            }
            remove(w[0]);
        }
        102 => return get::<LvMutex>(w[0])?.lock(a[1], true),
        103 => return get::<LvMutex>(w[0])?.lock(0, false),
        104 => return get::<LvMutex>(w[0])?.unlock(),
        105 => {
            let mutex = get::<LvMutex>(w[1])?;
            mutex.state.lock().unwrap().conditions += 1;
            return made(insert(0x86, Arc::new(Condition { mutex, queue: Default::default() })));
        }
        106 => {
            let c = get::<Condition>(w[0])?;
            if !c.queue.lock().unwrap().list.is_empty() {
                return Err(EBUSY);
            }
            c.mutex.state.lock().unwrap().conditions -= 1;
            remove(w[0]);
        }
        107 => return get::<Condition>(w[0])?.wait(a[1]),
        108 => get::<Condition>(w[0])?.signal(),
        109 => get::<Condition>(w[0])?.signal_all(),
        110 => return get::<Condition>(w[0])?.signal_to(w[1]),
        120 => return made(insert(0x88, Arc::new(RwObject::default()))),
        121 => {
            let l = get::<RwObject>(w[0])?;
            let s = l.0.lock().unwrap();
            if s.writer != 0 || s.readers != 0 {
                return Err(EBUSY);
            }
            remove(w[0]);
        }
        122 => return get::<RwObject>(w[0])?.lock(false, a[1], true),
        123 => return get::<RwObject>(w[0])?.lock(false, 0, false),
        124 => return get::<RwObject>(w[0])?.unlock(false),
        125 => return get::<RwObject>(w[0])?.lock(true, a[1], true),
        126 => return get::<RwObject>(w[0])?.lock(true, 0, false),
        127 => return get::<RwObject>(w[0])?.unlock(true),
        128 => {
            let mut keys = QUEUE_KEYS.lock().unwrap();
            if a[2] != 0 && keys.as_ref().is_some_and(|k| k.contains_key(&a[2])) {
                return Err(EEXIST);
            }
            if !(1..=127).contains(&w[3]) {
                return Err(EINVAL);
            }
            let id = EventQueue::create(w[3] as usize, mem::r32(w[1]), a[2]);
            if a[2] != 0 {
                keys.get_or_insert_default().insert(a[2], id);
            }
            return made(id);
        }
        129 => {
            if w[1] == 0 && !get::<EventQueue>(w[0])?.state.lock().unwrap().1.list.is_empty() {
                return Err(EBUSY);
            }
            return destroy_queue(w[0]);
        }
        130 => {
            // The event comes back in registers; the library function stores it for its caller.
            let e = get::<EventQueue>(w[0])?.receive(a[2], true)?;
            c.gpr[4..8].copy_from_slice(&e);
        }
        131 => {
            let q = get::<EventQueue>(w[0])?;
            let mut n = 0;
            while n < w[2]
                && let Ok(e) = q.receive(0, false)
            {
                for (i, v) in e.iter().enumerate() {
                    mem::w64(w[1] + n * 32 + i as u32 * 8, *v);
                }
                n += 1;
            }
            mem::w32(w[3], n);
        }
        133 => get::<EventQueue>(w[0])?.state.lock().unwrap().0.clear(),
        134 => return made(insert(0x0e, Arc::new(EventPort { name: a[2], queue: Mutex::new(None) }))),
        135 => {
            if get::<EventPort>(w[0])?.queue.lock().unwrap().is_some() {
                return Err(EISCONN);
            }
            remove(w[0]);
        }
        136 => {
            let (p, q) = (get::<EventPort>(w[0])?, get::<EventQueue>(w[1])?);
            let mut to = p.queue.lock().unwrap();
            if to.is_some() {
                return Err(EISCONN);
            }
            *to = Some(q);
        }
        137 => {
            get::<EventPort>(w[0])?.queue.lock().unwrap().take().ok_or(ENOTCONN)?;
        }
        138 => {
            let p = get::<EventPort>(w[0])?;
            let q = p.queue.lock().unwrap().clone().ok_or(ENOTCONN)?;
            let source = if p.name != 0 { p.name } else { 1 << 32 | w[0] as u64 };
            return q.send([source, a[1], a[2], a[3]]);
        }
        141 => sleep(a[0]),
        142 => sleep(a[0] * 1_000_000),
        144 => {
            mem::w32(w[0], *crate::hle::ZONE as u32);
            mem::w32(w[1], 0);
        }
        145 => {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
            mem::w64(w[0], now.as_secs());
            mem::w64(w[1], now.subsec_nanos() as u64);
        }
        330 => {
            let at = AREAS.lock().unwrap().take_address(w[0], w[2].max(0x1000_0000)).ok_or(ENOMEM)?;
            mem::w32(w[3], at);
        }
        331 => {
            AREAS.lock().unwrap().give(w[0]).ok_or(EINVAL)?;
        }
        332 => {
            let id = new_shared_memory(w[1], a[2])?;
            mem::w32(w[3], id);
        }
        334 => return map(w[0], w[1]),
        337 => {
            let m = get::<SharedMemory>(w[1])?;
            let at = search(w[0], m.size, m.align).ok_or(ENOMEM)?;
            map(at, w[1])?;
            mem::w32(w[3], at);
        }
        341 => return made(insert(0x3f, Arc::new(Container { size: w[1], used: AtomicU32::new(0) }))),
        342 => {
            get::<Container>(w[0])?;
            remove(w[0]);
        }
        343 => {
            let k = get::<Container>(w[1])?;
            mem::w32(w[0], k.size);
            mem::w32(w[0] + 4, k.size - k.used.load(Ordering::SeqCst));
        }
        348 => {
            let at = allocate(w[0], a[1])?;
            mem::w32(w[2], at);
        }
        349 => {
            mem::USER.lock().unwrap().give(w[0]).ok_or(EINVAL)?;
        }
        350 => {
            let k = get::<Container>(w[1])?;
            if k.used.load(Ordering::SeqCst) + w[0] > k.size {
                return Err(ENOMEM);
            }
            let at = allocate(w[0], a[2])?;
            k.used.fetch_add(w[0], Ordering::SeqCst);
            mem::w32(w[3], at);
        }
        351 => {
            // Readable and writable by every processor.
            let page = page_at(w[0]).ok_or(EINVAL)?;
            mem::w64(w[1], 0x4_0000);
            mem::w64(w[1] + 8, 0xf);
            mem::w32(w[1] + 16, page);
            mem::w32(w[1] + 20, 0);
        }
        352 => {
            let used = mem::USER.lock().unwrap().total();
            mem::w32(w[0], USER_MEMORY);
            mem::w32(w[0] + 4, USER_MEMORY - used);
        }
        402 => mem::w32(w[3], 0),
        403 => {
            tty(mem::bytes(w[1], w[2]));
            mem::w32(w[3], w[2]);
        }
        165..=194 | 251 | 252 => return crate::spu::syscall(n, a),
        _ => stop(&format!("system call {n} at {pc:#x} is not implemented; arguments {a:x?}")),
    }
    Ok(())
}

fn search(start: u32, size: u32, align: u32) -> Option<u32> {
    let areas = AREAS.lock().unwrap();
    let length = areas.size_of(start)?;
    drop(areas);
    let mut used = MAPPED.lock().unwrap();
    let mut at = start;
    for (&a, &n) in used.iter() {
        if a >= start && a < start + length {
            if at + size <= a {
                break;
            }
            at = (a + n).next_multiple_of(align);
        }
    }
    (at as u64 + size as u64 <= start as u64 + length as u64).then_some(())?;
    used.insert(at, size);
    Some(at)
}
static MAPPED: Mutex<std::collections::BTreeMap<u32, u32>> = Mutex::new(std::collections::BTreeMap::new());

fn map(at: u32, id: u32) -> R {
    let m = get::<SharedMemory>(id)?;
    let mut to = m.mapped.lock().unwrap();
    if let Some(other) = *to {
        stop(&format!("shared memory {id:#x} is already mapped at {other:#x}; a second view is not supported"));
    }
    mem::commit(at, m.size).map_err(|_| ENOMEM)?;
    MAPPED.lock().unwrap().insert(at, m.size);
    *to = Some(at);
    Ok(())
}
/// Unmaps and returns the number of the shared memory that was at the address.
pub fn unmap(at: u32) -> Result<u32, u32> {
    for s in &SLOTS {
        let s = s.read().unwrap();
        if let (id, Some(o)) = &*s
            && let Some(m) = o.downcast_ref::<SharedMemory>()
        {
            let mut to = m.mapped.lock().unwrap();
            if *to == Some(at) {
                *to = None;
                MAPPED.lock().unwrap().remove(&at);
                return Ok(*id);
            }
        }
    }
    Err(EINVAL)
}
