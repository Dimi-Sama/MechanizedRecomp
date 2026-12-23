//! `sysPrxForUser`: light-weight locks, thread creation, the C runtime's helpers.

use super::{Call, Library, done};
use crate::lv2::{self, EBUSY, EDEADLK, EINVAL, EPERM, ETIMEDOUT, R};
use crate::{mem, stop, thread};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const LIBRARY: Library = &[
    ("sys_lwmutex_create", |c| done(lwmutex_create(c.arg(0), c.arg(1)))),
    ("sys_lwmutex_destroy", |c| done(lwmutex_destroy(c.arg(0)))),
    ("sys_lwmutex_lock", |c| done(lwmutex_lock(c.arg(0), c.long(1)))),
    ("sys_lwmutex_trylock", |c| done(lwmutex_trylock(c.arg(0)))),
    ("sys_lwmutex_unlock", |c| done(lwmutex_unlock(c.arg(0)))),
    ("sys_lwcond_create", |c| {
        let id = lv2::insert(0x97, Arc::new(LwCond::default()));
        mem::w32(c.arg(0), c.arg(1));
        mem::w32(c.arg(0) + 4, id);
        0
    }),
    ("sys_lwcond_destroy", |c| {
        lv2::remove(mem::r32(c.arg(0) + 4));
        0
    }),
    ("sys_lwcond_signal", |c| done(lwcond(c.arg(0)).map(|l| _ = l.signal()))),
    ("sys_lwcond_signal_all", |c| done(lwcond(c.arg(0)).map(|l| while l.signal() {}))),
    ("sys_lwcond_wait", |c| done(lwcond_wait(c.arg(0), c.long(1)))),
    ("sys_spinlock_initialize", |c| {
        mem::store32(c.arg(0), 0);
        0
    }),
    ("sys_spinlock_lock", |c| {
        while !mem::cas32(c.arg(0), 0, 1) {
            std::thread::yield_now();
        }
        0
    }),
    ("sys_spinlock_trylock", |c| done(if mem::cas32(c.arg(0), 0, 1) { Ok(()) } else { Err(EBUSY) })),
    ("sys_spinlock_unlock", |c| {
        mem::store32(c.arg(0), 0);
        0
    }),
    ("sys_ppu_thread_create", |c| done(thread_create(c))),
    ("sys_ppu_thread_get_id", |c| {
        mem::w64(c.arg(0), thread::current().id as u64);
        0
    }),
    ("sys_ppu_thread_exit", |c| thread::exit(c.long(0))),
    ("sys_initialize_tls", |c| {
        // The start code runs this once for the main thread, before anything uses thread-local storage.
        if c.cpu.gpr[13] == 0 {
            c.cpu.gpr[13] = thread::new_tls() as u64;
        }
        0
    }),
    ("sys_time_get_system_time", |_| thread::since_boot().as_micros() as u64),
    ("sys_process_exit", |c| crate::exit_process(c.int(0))),
    ("sys_process_is_stack", |c| {
        let t = thread::current();
        (c.arg(0).wrapping_sub(t.stack.0) < t.stack.1) as u64
    }),
    ("_sys_process_atexitspawn", |_| 0),
    ("_sys_process_at_Exitspawn", |_| 0),
    ("sys_get_random_number", |c| {
        use std::hash::{BuildHasher, Hasher, RandomState};
        for b in mem::bytes(c.arg(0), c.arg(1)).chunks_mut(8) {
            let v = RandomState::new().build_hasher().finish().to_ne_bytes();
            b.copy_from_slice(&v[..b.len()]);
        }
        0
    }),
    ("sys_mmapper_allocate_memory", |c| {
        done(lv2::new_shared_memory(c.arg(0), c.long(1)).map(|id| mem::w32(c.arg(2), id)))
    }),
    ("sys_mmapper_unmap_memory", |c| done(lv2::unmap(c.arg(0)).map(|id| mem::w32(c.arg(1), id)))),
    ("sys_mmapper_free_memory", |c| {
        let r = lv2::get::<lv2::SharedMemory>(c.arg(0))
            .and_then(|m| if m.mapped.lock().unwrap().is_some() { Err(EBUSY) } else { Ok(()) });
        if r.is_ok() {
            lv2::remove(c.arg(0));
        }
        done(r)
    }),
    ("_sys_heap_create_heap", |_| lv2::insert(0x70, Arc::new(())) as u64),
    ("_sys_heap_delete_heap", |c| {
        lv2::remove(c.arg(0));
        0
    }),
    ("_sys_heap_malloc", |c| heap(c.arg(1), 16)),
    ("_sys_heap_memalign", |c| heap(c.arg(2), c.arg(1).max(16))),
    ("_sys_heap_free", |c| {
        mem::SYSTEM.lock().unwrap().give(c.arg(1));
        0
    }),
    ("sys_prx_register_library", |_| 0),
    ("sys_prx_get_module_id_by_name", |_| 0x8001_112e_u32 as i32 as i64 as u64),
    ("sys_process_get_paramsfo", |_| done(Err(lv2::ENOENT))),
    ("sys_spu_image_import", |c| done(crate::spu::image_import(c.arg(0), c.arg(1), c.arg(2)))),
    ("sys_spu_image_close", |c| done(crate::spu::image_close(c.arg(0)))),
    ("_sys_memset", |c| {
        mem::bytes(c.arg(0), c.arg(2)).fill(c.arg(1) as u8);
        c.long(0)
    }),
    ("_sys_memcpy", |c| {
        copy(c.arg(0), c.arg(1), c.arg(2));
        c.long(0)
    }),
    ("_sys_memcmp", |c| {
        let o = mem::bytes(c.arg(0), c.arg(2)).cmp(&mem::bytes(c.arg(1), c.arg(2)));
        o as i64 as u64
    }),
    ("_sys_strlen", |c| length(c.arg(0), u32::MAX) as u64),
    ("_sys_strcpy", |c| {
        copy(c.arg(0), c.arg(1), length(c.arg(1), u32::MAX) + 1);
        c.long(0)
    }),
    ("_sys_strncpy", |c| {
        let n = length(c.arg(1), c.arg(2));
        copy(c.arg(0), c.arg(1), n);
        mem::bytes(c.arg(0) + n, c.arg(2) - n).fill(0);
        c.long(0)
    }),
    ("_sys_strcat", |c| {
        let end = c.arg(0) + length(c.arg(0), u32::MAX);
        copy(end, c.arg(1), length(c.arg(1), u32::MAX) + 1);
        c.long(0)
    }),
    ("_sys_strncat", |c| {
        let (end, n) = (c.arg(0) + length(c.arg(0), u32::MAX), length(c.arg(1), c.arg(2)));
        copy(end, c.arg(1), n);
        mem::w8(end + n, 0);
        c.long(0)
    }),
    ("_sys_strncmp", |c| {
        let (a, b) = (c.arg(0), c.arg(1));
        for n in 0..c.arg(2) {
            let (x, y) = (mem::r8(a + n), mem::r8(b + n));
            if x != y || x == 0 {
                return (x as i64 - y as i64) as u64;
            }
        }
        0
    }),
    ("_sys_snprintf", |c| {
        let mut n = 2;
        let s = format(&c.text(2), || {
            n += 1;
            c.long(n)
        });
        put(c.arg(0), c.arg(1), &s)
    }),
    ("_sys_vsnprintf", |c| {
        let s = format(&c.text(2), list(c.arg(3)));
        put(c.arg(0), c.arg(1), &s)
    }),
    ("_sys_printf", |c| {
        let mut n = 0;
        let s = format(&c.text(0), || {
            n += 1;
            c.long(n)
        });
        lv2::tty(s.as_bytes());
        s.len() as u64
    }),
    ("_sys_vprintf", |c| {
        let s = format(&c.text(0), list(c.arg(1)));
        lv2::tty(s.as_bytes());
        s.len() as u64
    }),
];

fn heap(size: u32, align: u32) -> u64 {
    mem::SYSTEM.lock().unwrap().take(size.max(16).next_multiple_of(16), align).unwrap_or(0) as u64
}
fn copy(to: u32, from: u32, n: u32) {
    // The ranges may overlap, so the source is copied out first.
    let v = mem::bytes(from, n).to_vec();
    mem::bytes(to, n).copy_from_slice(&v);
}
fn length(at: u32, max: u32) -> u32 {
    (0..max).find(|n| mem::r8(at + n) == 0).unwrap_or(max)
}
/// Variable arguments in memory, 8 bytes each.
fn list(mut at: u32) -> impl FnMut() -> u64 {
    move || {
        at += 8;
        mem::r64(at - 8)
    }
}
fn put(at: u32, size: u32, s: &str) -> u64 {
    if size > 0 {
        mem::put_cstr(at, size, s);
    }
    s.len() as u64
}

/// The C `printf` formats, with every argument in a 64-bit general register.
pub fn format(f: &str, mut next: impl FnMut() -> u64) -> String {
    let mut out = String::new();
    let mut it = f.chars().peekable();
    while let Some(ch) = it.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let (mut left, mut zero, mut plus, mut alt) = (false, false, false, false);
        while let Some(&x) = it.peek() {
            match x {
                '-' => left = true,
                '0' => zero = true,
                '+' => plus = true,
                '#' => alt = true,
                ' ' => {}
                _ => break,
            }
            it.next();
        }
        let mut number = |it: &mut std::iter::Peekable<std::str::Chars>| {
            if it.peek() == Some(&'*') {
                it.next();
                return Some(next() as i32 as usize);
            }
            let mut n = None;
            while let Some(d) = it.peek().and_then(|c| c.to_digit(10)) {
                n = Some(n.unwrap_or(0) * 10 + d as usize);
                it.next();
            }
            n
        };
        let width = number(&mut it).unwrap_or(0);
        let mut precision = None;
        if it.peek() == Some(&'.') {
            it.next();
            precision = Some(number(&mut it).unwrap_or(0));
        }
        let mut long = 0;
        while let Some(&x) = it.peek() {
            match x {
                'l' | 'j' => long += 1,
                'h' => long -= 1,
                'z' | 't' => {}
                _ => break,
            }
            it.next();
        }
        let kind = it.next().unwrap_or('%');
        let digits =
            |s: String| precision.map_or(s.clone(), |p| format!("{}{s}", "0".repeat(p.saturating_sub(s.len()))));
        let wide = |v: u64| if long > 0 { v } else { v as u32 as u64 };
        let s = match kind {
            '%' => "%".to_string(),
            'd' | 'i' => {
                let v = next();
                let v = if long > 0 { v as i64 } else { v as i32 as i64 };
                let d = digits(v.unsigned_abs().to_string());
                format!(
                    "{}{d}",
                    if v < 0 {
                        "-"
                    } else if plus {
                        "+"
                    } else {
                        ""
                    }
                )
            }
            'u' => {
                let v = wide(next());
                digits(v.to_string())
            }
            'x' | 'X' | 'p' => {
                let v = wide(next());
                let s = if kind == 'X' { format!("{v:X}") } else { format!("{v:x}") };
                format!("{}{}", if alt || kind == 'p' { "0x" } else { "" }, digits(s))
            }
            'o' => format!("{:o}", wide(next())),
            'c' => (next() as u8 as char).to_string(),
            's' => {
                let s = mem::cstr(next() as u32);
                precision.map_or(s.clone(), |p| s.chars().take(p).collect())
            }
            'f' | 'F' | 'g' | 'e' | 'G' | 'E' => format!("{:.*}", precision.unwrap_or(6), f64::from_bits(next())),
            other => format!("%{other}"),
        };
        let pad = width.saturating_sub(s.chars().count());
        if left {
            out += &s;
            out.extend(std::iter::repeat_n(' ', pad));
        } else if zero && !matches!(kind, 's' | 'c') {
            let sign = s.len() - s.trim_start_matches(['-', '+']).len();
            out += &s[..sign];
            out.extend(std::iter::repeat_n('0', pad));
            out += &s[sign..];
        } else {
            out.extend(std::iter::repeat_n(' ', pad));
            out += &s;
        }
    }
    out
}

// Light-weight mutexes --------------------------------------------------------------------------------------------
//
// sys_lwmutex_t: owner (+0), waiters (+4), attributes (+8), recursion count (+12), number of the sleep object (+16).

const FREE: u32 = 0xffff_ffff;
const DEAD: u32 = 0xffff_fffe;
const RECURSIVE: u32 = 0x10;

/// Where threads sleep that did not get the mutex.
#[derive(Default)]
struct Sleep {
    gate: Mutex<()>,
    signal: Condvar,
}

fn lwmutex_create(m: u32, attributes: u32) -> R {
    let flags = mem::r32(attributes) | mem::r32(attributes + 4);
    mem::w32(m + 4, 0);
    mem::w32(m + 8, flags);
    mem::w32(m + 12, 0);
    mem::w32(m + 16, lv2::insert(0x95, Arc::new(Sleep::default())));
    mem::w32(m + 20, 0);
    mem::store32(m, FREE);
    Ok(())
}
/// With `MECH_LOCKS`: who destroyed each mutex last, to explain a later use of it.
static GRAVES: Mutex<BTreeMap<u32, (u32, Duration, Vec<u32>)>> = Mutex::new(BTreeMap::new());
fn explain_locks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MECH_LOCKS").is_some())
}
fn lwmutex_destroy(m: u32) -> R {
    if explain_locks() {
        let grave = (thread::current().id, thread::since_boot(), crate::fault::backtrace());
        GRAVES.lock().unwrap().insert(m, grave);
    }
    if !mem::cas32(m, FREE, DEAD) {
        return Err(if mem::load32(m) == DEAD { EINVAL } else { EBUSY });
    }
    lv2::remove(mem::r32(m + 16));
    Ok(())
}
fn lwmutex_trylock(m: u32) -> R {
    let me = thread::current().id;
    if mem::cas32(m, FREE, me) {
        return Ok(());
    }
    match mem::load32(m) {
        DEAD => Err(EINVAL),
        o if o == me && mem::r32(m + 8) & RECURSIVE != 0 => {
            mem::w32(m + 12, mem::r32(m + 12) + 1);
            Ok(())
        }
        o if o == me => Err(EDEADLK),
        _ => Err(EBUSY),
    }
}
fn lwmutex_lock(m: u32, micros: u64) -> R {
    match lwmutex_trylock(m) {
        Err(EBUSY) => {}
        r => {
            if r.is_err() && explain_locks() {
                let words: Vec<u32> = (0..6).map(|n| mem::r32(m + n * 4)).collect();
                eprintln!("lock of {m:#x} {words:x?} fails, from {:x?}", crate::fault::backtrace());
                eprintln!("  destroyed (thread, time, from): {:x?}", GRAVES.lock().unwrap().get(&m));
            }
            return r;
        }
    }
    let me = thread::current().id;
    // Most are held for a moment only, so a short spin is cheaper than sleeping.
    for _ in 0..100 {
        std::hint::spin_loop();
        if mem::load32(m) == FREE && mem::cas32(m, FREE, me) {
            return Ok(());
        }
    }
    let sleep = lv2::get::<Sleep>(mem::r32(m + 16))?;
    let end = (micros != 0).then(|| Instant::now() + Duration::from_micros(micros));
    let waiters = mem::atomic32(m + 4);
    let count = |by: i32| {
        waiters
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| Some(u32::from_be(v).wrapping_add_signed(by).to_be()))
    };
    let mut gate = sleep.gate.lock().unwrap();
    // Announced before the last try: whoever unlocks after that try sees a waiter and passes through the gate.
    let _ = count(1);
    let r = loop {
        if mem::cas32(m, FREE, me) {
            break Ok(());
        }
        if mem::load32(m) == DEAD {
            break Err(EINVAL);
        }
        gate = match end {
            None => sleep.signal.wait(gate).unwrap(),
            Some(end) => {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break Err(ETIMEDOUT);
                }
                sleep.signal.wait_timeout(gate, left).unwrap().0
            }
        };
    };
    let _ = count(-1);
    r
}
fn lwmutex_unlock(m: u32) -> R {
    if mem::load32(m) != thread::current().id {
        return Err(EPERM);
    }
    let n = mem::r32(m + 12);
    if n > 0 {
        mem::w32(m + 12, n - 1);
        return Ok(());
    }
    let sleep = mem::r32(m + 16);
    mem::store32(m, FREE);
    if mem::load32(m + 4) != 0
        && let Ok(s) = lv2::get::<Sleep>(sleep)
    {
        let _gate = s.gate.lock().unwrap();
        s.signal.notify_one();
    }
    Ok(())
}

#[derive(Default)]
struct LwCond(Mutex<VecDeque<Arc<lv2::Waiter>>>);
impl LwCond {
    /// Wakes one thread; false if none was waiting.
    fn signal(&self) -> bool {
        let w = self.0.lock().unwrap().pop_front();
        w.inspect(|w| w.wake([0; 4])).is_some()
    }
}
fn lwcond(at: u32) -> Result<Arc<LwCond>, u32> {
    lv2::get(mem::r32(at + 4))
}
fn lwcond_wait(at: u32, micros: u64) -> R {
    let (m, cond, me) = (mem::r32(at), lwcond(at)?, thread::current());
    if mem::load32(m) != me.id {
        return Err(EPERM);
    }
    cond.0.lock().unwrap().push_back(me.waiter.clone());
    let depth = mem::r32(m + 12);
    mem::w32(m + 12, 0);
    lwmutex_unlock(m)?;
    let mut r = Ok(());
    if me.waiter.sleep(micros).is_none() {
        let mut q = cond.0.lock().unwrap();
        match q.iter().position(|w| Arc::ptr_eq(w, &me.waiter)) {
            Some(n) => {
                q.remove(n);
                r = Err(ETIMEDOUT);
            }
            None => {
                drop(q);
                me.waiter.sleep(0);
            }
        }
    }
    lwmutex_lock(m, 0)?;
    mem::w32(m + 12, depth);
    r
}

fn thread_create(c: &mut Call) -> R {
    let (out, entry, arg) = (c.arg(0), c.arg(1), c.long(2));
    let (priority, stack, flags) = (c.int(3), c.arg(4), c.long(5));
    let t = thread::create(c.text(6), priority, stack, flags & 1 != 0).ok_or(lv2::ENOMEM)?;
    if flags & 2 != 0 {
        stop("interrupt threads are not supported");
    }
    mem::w64(out, t.id as u64);
    thread::start(t, entry, thread::new_tls(), move |cpu| cpu.gpr[3] = arg);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::format;

    #[test]
    fn printf_formats() {
        let run = |f: &str, a: &[u64]| {
            let mut i = a.iter();
            format(f, || *i.next().unwrap())
        };
        assert_eq!(run("%d|%5d|%-5d|%05d", &[-3i64 as u64, 42, 42, -42i64 as u64]), "-3|   42|42   |-0042");
        assert_eq!(run("%08x %X %#x %p", &[0xbeef, 0xbeef, 16, 32]), "0000beef BEEF 0x10 0x20");
        assert_eq!(run("%lld %u %%", &[u64::MAX, u64::MAX]), "-1 4294967295 %");
        assert_eq!(run("%.2f %*d", &[1.5f64.to_bits(), 4, 7]), "1.50    7");
        assert_eq!(run("%.3d", &[7]), "007");
    }
}
