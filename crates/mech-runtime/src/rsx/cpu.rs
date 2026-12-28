//! Per-picture CPU time. Read clocks at flips only, without suspending guest threads.
use crate::{spu::Spu, thread::Ppu};
use std::sync::{Arc, Mutex, atomic::Ordering};

pub(crate) enum Guest {
    Ppu(Arc<Ppu>),
    Spu(Arc<Spu>),
}
struct Entry {
    clock: Clock,
    last: u64,
    guest: Guest,
}
static ACTIVE: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
#[cfg(unix)]
type Id = libc::clockid_t;
#[cfg(windows)]
type Id = usize;
pub(crate) struct Registration(Id);

pub(crate) fn register(guest: Guest) -> Option<Registration> {
    if !*super::COUNTED {
        return None;
    }
    let Some((clock, last)) = Clock::current().and_then(|c| c.ns().map(|n| (c, n))) else {
        crate::once!("a thread CPU clock is unavailable, slow picture details are incomplete");
        return None;
    };
    let id = clock.0;
    ACTIVE.lock().unwrap().push(Entry { clock, last, guest });
    Some(Registration(id))
}
impl Drop for Registration {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap().retain(|e| e.clock.0 != self.0);
    }
}

pub(super) fn sample(line: Option<&mut String>) {
    use std::fmt::Write;
    let mut active = ACTIVE.lock().unwrap();
    let mut top = [(0, 0); 6];
    for (i, e) in active.iter_mut().enumerate() {
        let Some(now) = e.clock.ns() else {
            crate::once!("a thread CPU time could not be read, slow picture details are incomplete");
            continue;
        };
        let delta = now.saturating_sub(e.last);
        e.last = now;
        if line.is_some() && delta > top[5].0 {
            top[5] = (delta, i);
            top.sort_unstable_by_key(|x| std::cmp::Reverse(x.0));
        }
    }
    if let Some(line) = line {
        for (ns, i) in top {
            if ns == 0 {
                break;
            }
            let ms = ns as f64 / 1e6;
            match &active[i].guest {
                Guest::Ppu(p) => {
                    let state = if p.log.inside() { "in call" } else { "last call" };
                    let _ = write!(line, "; ppu {:x} {} {ms:.1} cpu ms", p.id, p.name);
                    if let Some(what) = p.log.latest() {
                        let _ = write!(line, " ({state} {} lr={:x})", crate::hle::name(what), p.log.place().1);
                    }
                }
                Guest::Spu(s) => {
                    let _ = write!(
                        line,
                        "; spu {:x} {ms:.1} cpu ms ({} pc={:x})",
                        s.id,
                        s.name,
                        s.pc.load(Ordering::Relaxed)
                    );
                }
            }
        }
    }
}
struct Clock(Id);
#[cfg(unix)]
impl Clock {
    fn current() -> Option<Self> {
        let mut id = 0;
        // SAFETY: this live thread owns the registration and id is writable.
        (unsafe { libc::pthread_getcpuclockid(libc::pthread_self(), &mut id) } == 0).then_some(Self(id))
    }
    fn ns(&self) -> Option<u64> {
        let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: t is writable and the registry lock prevents removal during sampling.
        (unsafe { libc::clock_gettime(self.0, &mut t) } == 0)
            .then(|| t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64)
    }
}

#[cfg(windows)]
impl Clock {
    fn current() -> Option<Self> {
        use windows_sys::Win32::System::Threading::*;
        // SAFETY: the current thread is live and the returned handle is owned by Clock.
        let h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, GetCurrentThreadId()) };
        if h.is_null() { None } else { Some(Self(h as usize)) }
    }
    fn ns(&self) -> Option<u64> {
        use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetThreadTimes};
        let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
        // SAFETY: the handle stays open and all four outputs are distinct and writable.
        let ok = unsafe { GetThreadTimes(self.0 as _, &mut start, &mut end, &mut kernel, &mut user) };
        let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
        (ok != 0).then(|| 100 * (ticks(kernel) + ticks(user)))
    }
}
#[cfg(windows)]
impl Drop for Clock {
    fn drop(&mut self) {
        // SAFETY: each successful OpenThread is paired with exactly one close.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0 as _);
        }
    }
}
