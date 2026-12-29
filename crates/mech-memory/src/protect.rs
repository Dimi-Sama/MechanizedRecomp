//! Which parts of guest memory were written, for systems that do not tell: a PS5, and Linux before 6.7.
//!
//! Chunks that somebody asks about are made read-only. The first write to one faults, and the handler opens it again and
//! lets the write go on. Chunks that are written all the time would cost a fault each time, so they are left open for a
//! while and the caller compares contents, as it would without all this.
//!
//! The system does not fault when it writes for us, as in `read`: it refuses. Such memory has to be [`hold`]ed.

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// A multiple of the page size of every system this is for, and what a PS5 hands out memory in.
const CHUNK: usize = 1 << 16;
const CHUNKS: usize = super::SIZE / CHUNK;

/// Chunks that are read-only now.
static CLOSED: [AtomicBool; CHUNKS] = [const { AtomicBool::new(false) }; CHUNKS];
/// Chunks that were read-only at some time. Only these can fault because of us.
static KNOWN: [AtomicBool; CHUNKS] = [const { AtomicBool::new(false) }; CHUNKS];
/// How many [`Held`] cover a chunk.
static HOLDS: [AtomicU8; CHUNKS] = [const { AtomicU8::new(0) }; CHUNKS];
/// Chunks that are committed from end to end. Others are never closed, as opening them again would commit the rest.
static WHOLE: [AtomicBool; CHUNKS] = [const { AtomicBool::new(false) }; CHUNKS];
/// Start of the first reservation of the process, the only one that can be watched this way, or 0.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// Writes that faulted, for statistics.
pub static FAULTS: AtomicU64 = AtomicU64::new(0);

/// Keeps `CLOSED` and the system's protection the same. The handler takes it too, so whoever has it may not touch guest
/// memory, allocate or wait for anything.
static BUSY: AtomicBool = AtomicBool::new(false);
struct Busy;
impl Busy {
    fn take() -> Busy {
        let mut n = 0u32;
        while BUSY.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            n += 1;
            if n < 200 {
                std::hint::spin_loop();
            } else {
                // SAFETY: gives up the processor for a moment; allowed in a signal handler.
                unsafe { libc::sched_yield() };
            }
        }
        Busy
    }
}
impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

/// # Safety
/// The chunks must be committed memory of the reservation at `base`. `BUSY` must be taken.
unsafe fn allow(base: usize, first: usize, count: usize, write: bool) -> bool {
    let at = (base + first * CHUNK) as *mut libc::c_void;
    #[cfg(mech_ps5)]
    // SAFETY: as the caller promises.
    return unsafe { super::console::allow(at, count * CHUNK, write) };
    #[cfg(not(mech_ps5))]
    // SAFETY: as the caller promises.
    return unsafe {
        libc::mprotect(at, count * CHUNK, libc::PROT_READ | if write { libc::PROT_WRITE } else { 0 }) == 0
    };
}

struct Before(UnsafeCell<MaybeUninit<[libc::sigaction; 2]>>);
// SAFETY: written once in `install`, before the handler that reads it can see a chunk of ours.
unsafe impl Sync for Before {}
static BEFORE: Before = Before(UnsafeCell::new(MaybeUninit::zeroed()));
/// The system reports a write to a read-only page as one or the other.
const SIGNALS: [i32; 2] = [libc::SIGSEGV, libc::SIGBUS];

/// The number of the last error, which the interrupted code may be about to read.
fn errno() -> *mut i32 {
    #[cfg(target_os = "linux")]
    // SAFETY: gives the calling thread's own variable.
    return unsafe { libc::__errno_location() };
    #[cfg(not(target_os = "linux"))]
    // SAFETY: as above.
    return unsafe { libc::__error() };
}

extern "C" fn handler(signal: i32, about: *mut libc::siginfo_t, _: *mut libc::c_void) {
    // SAFETY: a plain number of this thread, which nothing else uses meanwhile.
    let error = unsafe { *errno() };
    if !ours(about) {
        // Whoever was there before gets it, when the instruction faults again after this.
        let n = (signal == SIGNALS[1]) as usize;
        // SAFETY: `install` has written both, and they are what the system gave.
        unsafe { libc::sigaction(signal, &(*BEFORE.0.get()).assume_init_ref()[n], std::ptr::null_mut()) };
    }
    // SAFETY: as above.
    unsafe { *errno() = error };
}
/// Opens the chunk if that is why the write faulted.
fn ours(about: *mut libc::siginfo_t) -> bool {
    // SAFETY: the system passes a valid record.
    let at = unsafe { about.as_ref() }.map_or(0, |a| {
        #[cfg(target_os = "linux")]
        // SAFETY: these signals have an address.
        return unsafe { a.si_addr() } as usize;
        #[cfg(not(target_os = "linux"))]
        return a.si_addr as usize;
    });
    let base = BASE.load(Ordering::Acquire);
    let chunk = at.wrapping_sub(base) / CHUNK;
    if base != 0 && at >= base && chunk < CHUNKS && KNOWN[chunk].load(Ordering::Acquire) {
        // A thread that comes second finds the chunk open, and only tries again.
        let _busy = Busy::take();
        if !CLOSED[chunk].load(Ordering::Relaxed) {
            return true;
        }
        // SAFETY: closed chunks are committed, and `BUSY` is taken.
        if unsafe { allow(base, chunk, 1, true) } {
            CLOSED[chunk].store(false, Ordering::Release);
            FAULTS.fetch_add(1, Ordering::Relaxed);
            return true;
        }
    }
    false
}

/// A new reservation. The first one can be watched.
pub fn begin(base: *mut u8) {
    let _ = BASE.compare_exchange(0, base as usize, Ordering::AcqRel, Ordering::Relaxed);
}
/// The reservation is about to go.
pub fn end(base: *mut u8) {
    let _busy = Busy::take();
    if BASE.load(Ordering::Acquire) == base as usize {
        for n in 0..CHUNKS {
            CLOSED[n].store(false, Ordering::Relaxed);
            KNOWN[n].store(false, Ordering::Relaxed);
            WHOLE[n].store(false, Ordering::Relaxed);
        }
        BASE.store(0, Ordering::Release);
    }
}
/// A chunk by its guest address has memory from end to end.
pub fn whole(base: *mut u8, addr: usize) {
    if BASE.load(Ordering::Acquire) == base as usize {
        WHOLE[addr / CHUNK].store(true, Ordering::Release);
    }
}

/// Puts the handler in front of whatever there is, unless it is in front already.
fn install() -> bool {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap();
    SIGNALS.iter().enumerate().all(|(n, signal)| {
        // SAFETY: the handler has the signature that SA_SIGINFO asks for and stays valid. `BEFORE` is written here only,
        // under the lock and while no chunk is closed, so the handler does not need it meanwhile for a fault of ours.
        unsafe {
            let mut now: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(*signal, std::ptr::null(), &mut now) != 0 {
                return false;
            }
            let own = handler as *const () as usize;
            if now.sa_sigaction == own {
                return true;
            }
            BEFORE.0.get().cast::<libc::sigaction>().add(n).write(now);
            let mut a: libc::sigaction = std::mem::zeroed();
            a.sa_sigaction = own;
            a.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            libc::sigaction(*signal, &a, std::ptr::null_mut()) == 0
        }
    })
}

/// Tries once whether this system lets a program go on after such a fault, and says how long one takes. Where it does not,
/// the process ends here. So the file is there while this is tried, and if it is still there at the next start of the same version,
/// nothing is tried and the answer is no.
pub fn trial(file: &std::path::Path, version: &str) -> Result<Duration, String> {
    if std::fs::read_to_string(file).is_ok_and(|t| t == version) {
        return Err("an earlier start ended while this was tried".into());
    }
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    }
    std::fs::write(file, version).map_err(|e| e.to_string())?;
    let tried = faults();
    std::fs::remove_file(file).map_err(|e| e.to_string())?;
    tried
}
fn faults() -> Result<Duration, String> {
    const TIMES: u32 = 100;
    let mut m = super::GuestMemory::new().map_err(|e| e.to_string())?;
    m.commit(0, CHUNK as u32).map_err(|e| e.to_string())?;
    let mut p = Protect::new(m.base()).ok_or("signals cannot be handled")?;
    p.impatient();
    let mut spent = Duration::ZERO;
    for n in 0..TIMES {
        let before = p.version(0, 4).ok_or("memory cannot be protected")?;
        let start = Instant::now();
        // SAFETY: committed above, and nobody else knows this memory.
        let there = unsafe {
            m.base().cast::<u32>().write_volatile(n);
            m.base().cast::<u32>().read_volatile()
        };
        spent += start.elapsed();
        if there != n || p.version(0, 4).is_none_or(|v| v == before) {
            return Err("a write was not noticed".into());
        }
    }
    Ok(spent / TIMES)
}

/// What is remembered of a chunk between questions.
#[derive(Clone, Copy, Default)]
struct Chunk {
    /// Changes whenever the chunk is closed.
    version: u32,
    closed: Option<Instant>,
    open_until: Option<Instant>,
    /// How often in a row it was written soon after it was closed.
    soon: u32,
}
const SOON: Duration = Duration::from_millis(250);

pub struct Protect {
    chunks: Vec<Chunk>,
    count: u32,
    works: bool,
    /// Leaves chunks alone for a while that are written often. Only a test wants it otherwise.
    patient: bool,
}
impl Protect {
    /// `None` if it is not the first reservation or the system does not let us.
    pub fn new(base: *mut u8) -> Option<Protect> {
        (BASE.load(Ordering::Acquire) == base as usize && install()).then(|| Protect {
            chunks: vec![Chunk::default(); CHUNKS],
            count: 0,
            works: true,
            patient: true,
        })
    }

    pub fn impatient(&mut self) {
        self.patient = false;
    }

    /// As [`super::Watch::version`], for whole committed chunks around the range.
    pub fn version(&mut self, addr: u32, len: u32) -> Option<u32> {
        let (first, last) = (addr as usize / CHUNK, (addr as usize + len.max(1) as usize - 1) / CHUNK);
        if last >= CHUNKS || !self.works {
            return None;
        }
        let mut newest = 0;
        let mut now = None;
        for n in first..=last {
            if !CLOSED[n].load(Ordering::Acquire) {
                let now = *now.get_or_insert_with(Instant::now);
                let c = &mut self.chunks[n];
                if let Some(closed) = c.closed.take() {
                    c.soon = if self.patient && now - closed < SOON { (c.soon + 1).min(6) } else { 0 };
                    c.open_until = (c.soon > 0).then(|| now + Duration::from_millis(50) * (1 << c.soon));
                }
                if c.open_until.is_some_and(|t| now < t) || !self.close(n, now) {
                    return None;
                }
            }
            newest = newest.max(self.chunks[n].version);
        }
        Some(newest)
    }

    fn close(&mut self, n: usize, now: Instant) -> bool {
        let Some(count) = self.count.checked_add(1) else { return false };
        KNOWN[n].store(true, Ordering::Release);
        let _busy = Busy::take();
        if HOLDS[n].load(Ordering::Relaxed) != 0 || !WHOLE[n].load(Ordering::Acquire) {
            return false;
        }
        // Before the protection, so that whoever faults finds it. All of this happens under `BUSY`.
        CLOSED[n].store(true, Ordering::Release);
        // SAFETY: the chunk is committed from end to end, and `BUSY` is taken.
        if !unsafe { allow(BASE.load(Ordering::Relaxed), n, 1, false) } {
            CLOSED[n].store(false, Ordering::Release);
            self.works = false;
            return false;
        }
        self.count = count;
        self.chunks[n] = Chunk { version: count, closed: Some(now), ..self.chunks[n] };
        true
    }
}
/// Memory that stays writable for the system while this lives.
pub struct Held(std::ops::Range<usize>);
/// For a range of guest memory at its host address that the system is going to write to. Counts as written.
pub fn hold(at: *const u8, len: usize) -> Held {
    let base = BASE.load(Ordering::Acquire);
    let from = (at as usize).wrapping_sub(base);
    if base == 0 || len == 0 || from >= super::SIZE {
        return Held(0..0);
    }
    let range = from / CHUNK..((from + len - 1) / CHUNK + 1).min(CHUNKS);
    let _busy = Busy::take();
    for n in range.clone() {
        HOLDS[n].fetch_add(1, Ordering::Relaxed);
        // SAFETY: closed chunks are committed, and `BUSY` is taken.
        if CLOSED[n].load(Ordering::Relaxed) && unsafe { allow(base, n, 1, true) } {
            CLOSED[n].store(false, Ordering::Release);
        }
    }
    Held(range)
}
impl Drop for Held {
    fn drop(&mut self) {
        for n in self.0.clone() {
            HOLDS[n].fetch_sub(1, Ordering::Release);
        }
    }
}
