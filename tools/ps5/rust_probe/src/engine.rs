//! Parts of the engine itself, with a small program made for this and nothing of the game.

use mech_codegen::spu::{Library, run, store};
use mech_memory::{CodeMemory, GuestMemory};
use mech_spu::interp::{Environment, LocalStore, Registers};
use std::fmt::Display;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::Instant;

type Step = (&'static str, fn(&str) -> Result<String, String>);
const STEPS: [Step; 7] = [
    ("file sizes", file_sizes),
    ("small numbers", small_numbers),
    ("memory of the game", guest_memory),
    ("code that stays", code_that_stays),
    ("code that is added", code_that_is_added),
    ("local store", local_store),
    ("SPU compiler", spu_compiler),
];

/// Tells of each step before it starts, so that one which ends the program is known. Gives the number of failed steps.
pub fn check(path: &str, say: &dyn Fn(&str)) -> u32 {
    let mut failed = 0;
    for (name, step) in STEPS {
        say(&format!("{name} ..."));
        let path = path.to_string();
        // On another thread, as in the engine, and with room for the compiler.
        let t = std::thread::Builder::new().stack_size(8 << 20).spawn(move || step(&path));
        let r = t.map_err(text).and_then(|t| t.join().unwrap_or_else(|_| Err("panicked".into())));
        failed += r.is_err() as u32;
        match r {
            Ok(m) => say(&format!("{name}: good, {m}")),
            Err(e) => say(&format!("{name}: FAILED, {e}")),
        }
    }
    failed
}
fn text(e: impl Display) -> String {
    format!("{e:#}")
}
fn same<T: PartialEq + std::fmt::Debug>(what: &str, is: T, wanted: T) -> Result<(), String> {
    if is == wanted { Ok(()) } else { Err(format!("{what}: {is:x?} and not {wanted:x?}")) }
}

fn file_sizes(path: &str) -> Result<String, String> {
    const LEN: usize = 100_003;
    std::fs::write(path, vec![7; LEN]).map_err(text)?;
    same("bytes read", std::fs::read(path).map_err(text)?.len(), LEN)?;
    let m = std::fs::metadata(path).map_err(text)?;
    same("size", m.len(), LEN as u64)?;
    same("is a file", m.is_file(), true)?;
    let path = std::path::Path::new(path);
    let folder = std::fs::read_dir(path.parent().ok_or("no folder")?).map_err(text)?;
    let entry = folder.flatten().find(|e| Some(e.file_name().as_os_str()) == path.file_name());
    same("listed with its size", entry.and_then(|e| e.metadata().ok()).map(|m| m.len()), Some(LEN as u64))?;
    Ok(format!("{LEN} bytes"))
}

fn small_numbers(_: &str) -> Result<String, String> {
    let half = std::hint::black_box(f32::MIN_POSITIVE) / std::hint::black_box(2.0);
    same("half of the smallest usual number", half.to_bits(), 0x40_0000)?;
    Ok("kept on a new thread".into())
}

fn guest_memory(_: &str) -> Result<String, String> {
    let begin = Instant::now();
    let mut m = GuestMemory::new().map_err(text)?;
    m.commit(0x1_1000, 0x1000).map_err(text)?;
    m.get_mut(0x1_1000, 0x1000).ok_or("not there")?.fill(0x5a);
    // The next page of the console, in the same page of this system, and a larger range over both.
    m.commit(0x1_2000, 0x1000).map_err(text)?;
    m.commit(0x1_0000, 0x4_0000).map_err(text)?;
    m.commit(0xffff_f000, 0x1000).map_err(text)?;
    let all = m.get(0x1_0000, 0x4_0000).ok_or("not there")?;
    same("written bytes that are left", all.iter().filter(|b| **b == 0x5a).count(), 0x1000)?;
    same("bytes that are not empty", all.iter().filter(|b| **b != 0).count(), 0x1000)?;
    same("last page", m.get(0xffff_f000, 0x1000).map(|p| p.iter().all(|b| *b == 0)), Some(true))?;
    let base = m.base() as usize;
    m.commit(0x2000_0000, 32 << 20).map_err(text)?;
    Ok(format!("4 GB at {base:#x}, {:?}", begin.elapsed()))
}

/// `mov eax, n; ret`
fn small(n: u8) -> [u8; 6] {
    [0xb8, n, 0, 0, 0, 0xc3]
}
/// # Safety
/// `at` must hold the code of [`small`].
unsafe fn call(at: *const u8) -> u32 {
    // SAFETY: the code is a function without parameters that returns a number.
    unsafe { std::mem::transmute::<*const u8, extern "C" fn() -> u32>(at)() }
}
fn code_that_stays(_: &str) -> Result<String, String> {
    let m = CodeMemory::with(&small(7)).map_err(text)?;
    // SAFETY: placed there just now.
    same("answer", unsafe { call(m.start()) }, 7)?;
    Ok(format!("at {:#x}", m.start() as usize))
}
fn code_that_is_added(_: &str) -> Result<String, String> {
    let m = CodeMemory::open(1 << 20).map_err(text)?;
    for n in 0..100u8 {
        // SAFETY: inside the memory, which is open for writing, and nothing runs there yet.
        let answer = unsafe {
            let at = m.start().add(n as usize * 4096);
            at.copy_from_nonoverlapping(small(n).as_ptr(), 6);
            call(at)
        };
        same("answer", answer, n as u32)?;
    }
    Ok(format!("at {:#x}", m.start() as usize))
}

fn local_store(_: &str) -> Result<String, String> {
    const LEN: usize = 256 << 10;
    let m = store().map_err(text)?;
    let p = m.middle();
    // SAFETY: the memory is seen before and after `p` too, and more follows, as `Mirror` promises.
    let seen = unsafe {
        p.add(16).write_volatile(7);
        p.add(2 * LEN + 100).write_volatile(9);
        [p.add(16 + LEN), p.sub(LEN - 16), p.add(100), p.add(2 * LEN + 100)].map(|a| a.read_volatile())
    };
    same("views", seen, [7, 7, 0, 9])?;
    Ok("one memory in three places".into())
}

struct Nothing;
impl Environment for Nothing {
    fn read_channel(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> Option<u32> {
        None
    }
    fn write_channel(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32, _: u32) -> Option<()> {
        None
    }
    fn channel_count(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> u32 {
        0
    }
    fn stop(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> Option<()> {
        None
    }
    fn fail(&mut self, _: &Registers, _: u32, _: &str) {}
}
/// Adds up the numbers from 1 to 30000 and stores the sum.
const PROGRAM: [u32; 7] = [
    0x4080_0003,                            // il r3, 0
    0x4080_0004 | 30_000 << 7,              // il r4, 30000
    0x1800_0000 | 4 << 14 | 3 << 7 | 3,     // a r3, r3, r4
    0x1c00_0000 | 0x3ff << 14 | 4 << 7 | 4, // ai r4, r4, -1
    0x2100_0000 | 0xfffe << 7 | 4,          // brnz r4, two back
    0x2080_0003 | 0x400 << 7,               // stqa r3, 0x1000
    0,                                      // stop
];
fn spu_compiler(_: &str) -> Result<String, String> {
    const SUM: u32 = 30_000 * 30_001 / 2;
    let mut times = Vec::new();
    // With every result compared to the interpreter's, and then without.
    for check in [true, false] {
        let library = Library::new(check);
        let room = store().map_err(text)?;
        // SAFETY: made for this, and `room` outlives it.
        let mut ls = unsafe { LocalStore::new(room.middle()) };
        for (to, w) in ls.all().chunks_exact_mut(4).zip(PROGRAM) {
            to.copy_from_slice(&w.to_be_bytes());
        }
        for _ in 0..2 {
            let begin = Instant::now();
            let mut s = Registers::default();
            run(&library, &mut s, &mut ls, &mut Nothing, &AtomicBool::new(false), &AtomicU32::new(0)).map_err(text)?;
            times.push(begin.elapsed());
            same("sum", s.preferred(3), SUM)?;
            same("sum in memory", ls.quad(0x1000) >> 96, SUM as u128)?;
            ls.set_quad(0x1000, 0);
        }
        same("something was compiled", library.compiled.load(Relaxed) > 0, true)?;
    }
    Ok(format!("compiled and run in {:?}, then in {:?}", times[2], times[3]))
}

#[cfg(test)]
mod tests {
    #[test]
    fn all_steps_work_here() {
        let path = std::env::temp_dir().join(format!("mech-probe-{}", std::process::id()));
        assert_eq!(super::check(path.to_str().unwrap(), &|m| println!("{m}")), 0);
        std::fs::remove_file(path).unwrap();
    }
}
