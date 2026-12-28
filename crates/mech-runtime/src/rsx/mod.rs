//! The graphics chip's command processor.
//!
//! It reads the command stream that the program and its SPU jobs write, keeps the register file, and carries out
//! synchronisation: semaphores, references, reports, flips. Drawing is handed to a renderer.

use crate::{hle::gcm, mem, once, stop, thread, window};
use mech_video::vertex::CHANGING;
use mech_video::{Area, Blit, Renderer, State, Vertices};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Local memory as the program sees it.
pub const LOCAL: u32 = 0xc000_0000;
/// The console gives 249 MB. The rest is for [`crate::room`].
pub const LOCAL_SIZE: u32 = 0x0ff0_0000;
/// Main memory the chip can read: offset 0 is this guest address.
pub static IO_BASE: AtomicU32 = AtomicU32::new(0);
pub static IO_SIZE: AtomicU32 = AtomicU32::new(0);
/// Guest address of the control registers: put, get, reference.
pub static CONTROL: AtomicU32 = AtomicU32::new(0);

pub fn io_address(offset: u32) -> Option<u32> {
    (offset < IO_SIZE.load(Ordering::Relaxed)).then(|| IO_BASE.load(Ordering::Relaxed) + offset)
}
/// Whether the graphics chip can read this main memory, and so its commands may be there.
pub fn is_mapped(address: u32) -> bool {
    address.wrapping_sub(IO_BASE.load(Ordering::Relaxed)) < IO_SIZE.load(Ordering::Relaxed)
}

/// Main memory, as the name of a memory area in registers.
const MAIN: u32 = 0xfeed_0001;
/// Our own method number for a flip. The console's library uses privileged methods here that programs never write.
pub const FLIP: u32 = 0xe944;
/// `cellGcmSetUserCommand`.
const USER_COMMAND: u32 = 0xeb00;

pub static COMMANDS: AtomicU64 = AtomicU64::new(0);
pub static DRAWS: AtomicU64 = AtomicU64::new(0);
/// Pixel counts given to the game, and how many of them were not zero.
pub static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Memory areas that `cellGcmInit` selects before the program's first command.
const FIRST_VALUES: &[(u32, u32)] = &[
    (0x60, 0x6661_6661),  // semaphores of the front end: labels
    (0x180, 0x6660_4200), // notifications
    (0x184, 0xfeed_0000), // textures: local
    (0x188, 0xfeed_0001), // textures: main
    (0x18c, 0xfeed_0000), // colour targets
    (0x194, 0xfeed_0000),
    (0x198, 0xfeed_0000), // depth target
    (0x19c, 0xfeed_0000), // vertices: local
    (0x1a0, 0xfeed_0001), // vertices: main
    (0x1a4, 0x6660_6660), // semaphores of the back end: labels
    (0x1a8, 0x6662_6660), // reports: local
    (0x1b4, 0xfeed_0000),
    (0x1b8, 0xfeed_0000),
];

/// `MECH_CENSUS=file` writes which values each method got, for deciding what the renderer needs.
fn census(m: u32, v: u32) {
    use std::collections::{BTreeMap, BTreeSet};
    static SEEN: std::sync::Mutex<BTreeMap<u32, (u64, BTreeSet<u32>)>> = std::sync::Mutex::new(BTreeMap::new());
    let Some(file) = &*CENSUS else { return };
    let mut s = SEEN.lock().unwrap();
    let e = s.entry(m).or_default();
    e.0 += 1;
    if e.1.len() < 24 {
        e.1.insert(v);
    }
    if m == FLIP {
        let text: String = s.iter().map(|(m, (n, v))| format!("{m:04x} {n} {v:x?}\n")).collect();
        let _ = std::fs::write(file, text);
    }
}

static CENSUS: std::sync::LazyLock<Option<std::ffi::OsString>> =
    std::sync::LazyLock::new(|| std::env::var_os("MECH_CENSUS"));

/// Whether a method does something. Most only keep their value for the next draw: `Processor::method` has nothing for
/// them, and the command loop does not ask it. Every method that has an arm there must be here.
const fn acts(m: u32) -> bool {
    matches!(
        m,
        0x50 | 0x68
            | 0x6c
            | 0xb80..0xc00
            | 0x1500..0x1600
            | 0x17c8
            | 0x17cc
            | 0x1800..0x1828
            | 0x1880..0x1a00
            | 0x1c00..0x1d00
            | 0x1d70
            | 0x1d74
            | 0x1d94
            | 0x1e40..0x1e80
            | 0x1f00..0x1f80
            | 0x2300..
    )
}
/// The same for methods below its end, by their address divided by 4.
static ACTS: [bool; 0x2300 / 4] = {
    let mut all = [false; 0x2300 / 4];
    let mut n = 0;
    while n < all.len() {
        all[n] = acts(n as u32 * 4);
        n += 1;
    }
    all
};

fn words(raw: &[u8; 16]) -> [u32; 4] {
    let (words, _) = raw.as_chunks::<4>();
    [0, 1, 2, 3].map(|n| u32::from_be_bytes(words[n]))
}

/// Host view of memory that the chip reads.
fn fetch(main: bool, offset: u32, len: u32) -> Option<&'static [u8]> {
    let end = offset.checked_add(len)?;
    let (base, size) =
        if main { (IO_BASE.load(Ordering::Relaxed), IO_SIZE.load(Ordering::Relaxed)) } else { (LOCAL, LOCAL_SIZE) };
    (end <= size).then(|| &*mem::bytes(base + offset, len))
}

/// See [`mech_video::Version`]. Only the drawing thread asks.
fn version(main: bool, offset: u32, len: u32) -> Option<u32> {
    static WATCH: std::sync::Mutex<Option<mech_memory::Watch>> = std::sync::Mutex::new(None);
    let base = if main { IO_BASE.load(Ordering::Relaxed) } else { LOCAL };
    let mut w = WATCH.lock().unwrap();
    w.get_or_insert_with(|| mech_memory::Watch::new(mem::base())).version(base + offset, len)
}

fn store(main: bool, offset: u32, data: &[u8]) {
    let base = if main { IO_BASE.load(Ordering::Relaxed) } else { LOCAL };
    mem::bytes(base + offset, data.len() as u32).copy_from_slice(data);
}

struct Processor {
    fps: crate::fps::Meter,
    state: State,
    renderer: Renderer,
    /// Primitive of the draw in work, or 0.
    primitive: u32,
    arrays: Vec<(u32, u32)>,
    indexed: Vec<(u32, u32)>,
    inline: Vec<u32>,
    get: u32,
    /// How far the commands went when it was last looked at. The program writes that all the time, so looking at it for
    /// each command would mostly wait for the other processor's cache.
    put: u32,
    /// Counts the changes of `get`.
    steps: u32,
    back: Option<u32>,
    /// The vertex program and its constants as they were in the command stream, 16 bytes for each. Most draws bring what
    /// is there already, and comparing bytes is all that takes.
    program: Box<[[u8; 16]; 512]>,
    constants: Box<[[u8; 16]; 512]>,
    /// Whether [`census`] wants to hear of every method.
    counted: bool,
}

/// File for what [`Renderer::remember`] keeps.
pub static REMEMBER: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

pub fn renderer() -> Renderer {
    Renderer::new(window::handles(), fetch, store, version).unwrap_or_else(|e| stop(&format!("graphics: {e:#}")))
}
/// Runs for as long as the program does.
pub fn run() {
    follow(renderer());
}
/// As [`run`], with a renderer that is there already.
pub fn follow(mut renderer: Renderer) {
    crate::profile::watch("rsx", None, None);
    let control = CONTROL.load(Ordering::Relaxed);
    let mut state = State::default();
    for (at, v) in FIRST_VALUES {
        state.r[*at as usize / 4] = *v;
    }
    if let Some(file) = REMEMBER.get()
        && let Err(e) = renderer.remember(file, crate::processor::spare())
    {
        eprintln!("note: nothing is remembered of what is drawn: {e:#}");
    }
    let mut p = Processor {
        fps: crate::fps::Meter::default(),
        state,
        renderer,
        primitive: 0,
        arrays: Vec::new(),
        indexed: Vec::new(),
        inline: Vec::new(),
        get: mem::load32(control + 4),
        put: mem::load32(control + 4),
        steps: 0,
        back: None,
        program: Box::new([[0; 16]; 512]),
        constants: Box::new([[0; 16]; 512]),
        counted: CENSUS.is_some(),
    };
    RUNNING.store(true, Ordering::Release);
    loop {
        p.steps(control);
    }
}

/// A place in local memory that a thread of the program is about to look at: offset and bytes from row to row.
static WANTED: std::sync::Mutex<Option<(u32, u32)>> = std::sync::Mutex::new(None);
static SHOWN: std::sync::Condvar = std::sync::Condvar::new();
/// Whether `WANTED` holds something, for the drawing thread, which asks after every few commands.
static LOOKS: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Returns when guest memory holds what was drawn there.
pub fn show(offset: u32, pitch: u32) {
    if !RUNNING.load(Ordering::Acquire) {
        return;
    }
    let mut w = WANTED.lock().unwrap();
    // One thread after the other.
    while w.is_some() {
        w = SHOWN.wait(w).unwrap();
    }
    *w = Some((offset, pitch));
    LOOKS.store(true, Ordering::Release);
    // The drawing thread clears the flag and the place together.
    while LOOKS.load(Ordering::Acquire) {
        w = SHOWN.wait(w).unwrap();
    }
}

/// Commands after which the program hears how far they are read, unless there is something to wait for first.
const STEPS: u32 = 64;
/// How long to look again and again before sleeping.
const PATIENCE: Duration = Duration::from_millis(1);
/// Nanoseconds spent waiting.
pub static IDLE: AtomicU64 = AtomicU64::new(0);
/// Waits for something another thread will do: first by spinning, then in short sleeps. `idle` runs again and again.
fn wait_until(what: impl Fn() -> bool, mut idle: impl FnMut(), name: impl Fn() -> String) {
    if what() {
        return;
    }
    let start = Instant::now();
    let mut said = false;
    let mut n = 0u32;
    while !what() {
        idle();
        n += 1;
        if n < 200 {
            std::hint::spin_loop();
        } else if start.elapsed() < PATIENCE {
            // SPUs write the command stream while it is read: most waits are shorter than the shortest sleep.
            for _ in 0..32 {
                std::hint::spin_loop();
            }
        } else {
            std::thread::sleep(Duration::from_micros(50));
        }
        if !said && start.elapsed() > Duration::from_secs(5) {
            said = true;
            eprintln!("note: the command stream has waited 5 s for {}", name());
            if std::env::var_os("MECH_DUMP").is_some() {
                crate::hle::describe();
            }
        }
    }
    let time = start.elapsed().as_nanos() as u64;
    IDLE.fetch_add(time, Ordering::Relaxed);
    if *COUNTED {
        let mut w = WAITS.lock().unwrap();
        // Offsets and values differ every time; the kind of wait and the label do not.
        let name = name();
        let kind = name.split(" to become").next().unwrap().split(" at offset").next().unwrap();
        let e = w.entry(kind.into()).or_default();
        (e.0, e.1) = (e.0 + 1, e.1 + time);
    }
}
pub(crate) static COUNTED: std::sync::LazyLock<bool> =
    std::sync::LazyLock::new(|| std::env::var_os("MECH_STATS").is_some());
/// For each reason to wait: how often, and nanoseconds in all.
static WAITS: std::sync::Mutex<std::collections::BTreeMap<String, (u64, u64)>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());
/// The longest waits since the last question.
pub fn waits() -> Vec<(String, u64, u64)> {
    let all = std::mem::take(&mut *WAITS.lock().unwrap());
    let mut all: Vec<_> = all.into_iter().map(|(name, (n, time))| (name, n, time)).collect();
    all.sort_by_key(|w| std::cmp::Reverse(w.2));
    all.truncate(6);
    all
}

pub(crate) mod cpu;
fn threshold(value: &str) -> Option<f64> {
    value.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)
}
#[test]
fn slow_threshold() {
    assert_eq!(threshold("24.5"), Some(24.5));
    for v in ["0", "-1", "NaN", "inf", "oops"] {
        assert_eq!(threshold(v), None);
    }
}
static LIMIT: std::sync::LazyLock<f64> = std::sync::LazyLock::new(|| {
    std::env::var("MECH_SLOW_MS").map_or(40., |v| {
        threshold(&v).unwrap_or_else(|| {
            eprintln!("invalid MECH_SLOW_MS={v}, using 40 ms");
            40.
        })
    })
});
fn slow_picture() {
    use mech_video::{NEW, NEW_NAMES, TIME_NAMES, TIMES};
    type Seen = (Instant, [u64; TIME_NAMES.len()], [[u64; 3]; NEW_NAMES.len()], [u64; 5]);
    static LAST: std::sync::Mutex<Option<Seen>> = std::sync::Mutex::new(None);
    let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let spu = &crate::spu::LIBRARY;
    let new = NEW.each_ref().map(|k| k.each_ref().map(get));
    let now = (
        Instant::now(),
        TIMES.each_ref().map(get),
        new,
        [get(&IDLE), get(&spu.compiled), get(&spu.nanoseconds), get(&DRAWS), get(&gcm::PACING)],
    );
    let Some(last) = LAST.lock().unwrap().replace(now) else {
        cpu::sample(None);
        return;
    };
    let ms = |a: u64, b: u64| (a - b) as f64 / 1e6;
    let all = (now.0 - last.0).as_secs_f64() * 1e3;
    if all < *LIMIT {
        cpu::sample(None);
        return;
    }
    let mut line =
        format!("slow picture at {:.2?}: {all:.2} ms, idle {:.1}", thread::since_boot(), ms(now.3[0], last.3[0]));
    line += &format!(", {} draws", now.3[3] - last.3[3]);
    if now.3[4] != last.3[4] {
        line += &format!(", rate cap {:.1} ms", ms(now.3[4], last.3[4]));
    }
    cpu::sample(Some(&mut line));
    for (k, name) in TIME_NAMES.iter().enumerate().filter(|(k, _)| ms(now.1[*k], last.1[*k]) >= 2.0) {
        line += &format!(", {name} {:.1}", ms(now.1[k], last.1[k]));
    }
    for (k, name) in NEW_NAMES.iter().enumerate().filter(|(k, _)| now.2[*k] != last.2[*k]) {
        let (n, l) = (now.2[k], last.2[k]);
        line += &format!("; {} {name} in {:.1} ms, {} kB", n[0] - l[0], ms(n[1], l[1]), (n[2] - l[2]) / 1024);
    }
    if now.3[1] != last.3[1] {
        line += &format!("; {} new SPU regions in {:.1} ms", now.3[1] - last.3[1], ms(now.3[2], last.3[2]));
    }
    eprintln!("{line}");
}

impl Processor {
    fn graphics_error(&self, e: anyhow::Error) -> ! {
        stop(&format!(
            "graphics at RSX offset {:#x}, flip {}, {} draws so far: {e:#}",
            self.get,
            self.renderer.flips,
            DRAWS.load(Ordering::Relaxed)
        ))
    }

    /// Waits, and serves threads that want to look at something in the meantime: what is waited for may come from them.
    fn wait(&mut self, what: impl Fn() -> bool, name: impl Fn() -> String) {
        if !what() {
            // What is waited for may depend on how far the commands are read.
            mem::store32(CONTROL.load(Ordering::Relaxed) + 4, self.get);
            wait_until(what, || self.look(), name);
        }
    }
    /// Copies what a thread of the program wants to look at into guest memory.
    fn look(&mut self) {
        if !LOOKS.load(Ordering::Acquire) {
            return;
        }
        let mut w = WANTED.lock().unwrap();
        if let Some((offset, pitch)) = w.take() {
            let done = self.renderer.write_drawn(offset, pitch);
            done.unwrap_or_else(|e| self.graphics_error(e));
        }
        LOOKS.store(false, Ordering::Release);
        SHOWN.notify_all();
    }

    /// Goes on somewhere else. The program does not hear of every step: it reads the place all the time to see how much
    /// room there is for commands, so each time it is written costs both sides more than most commands.
    fn move_to(&mut self, control: u32, get: u32) {
        self.get = get;
        self.steps += 1;
        if self.steps.is_multiple_of(STEPS) {
            COMMANDS.fetch_add(STEPS as u64, Ordering::Relaxed);
            mem::store32(control + 4, get);
        }
    }

    /// Some commands, of which there is at least one.
    fn steps(&mut self, control: u32) {
        self.look();
        let get = self.get;
        if self.put == get {
            self.wait(|| mem::load32(control) != get, || "new commands".into());
            self.put = mem::load32(control);
        }
        for _ in 0..16 {
            self.step(control);
            if self.put == self.get {
                break;
            }
        }
    }
    fn step(&mut self, control: u32) {
        let get = self.get;
        let Some(at) = io_address(get) else { stop(&format!("command stream at offset {get:#x}")) };
        let word = mem::load32(at);
        if word == 0 {
            return self.move_to(control, get + 4);
        }
        // Jumps have two forms; calls and returns are one level deep.
        if word & 0xe000_0003 == 0x2000_0000 {
            return self.jump(control, word, word & 0x1fff_fffc);
        }
        match word & 3 {
            1 => return self.jump(control, word, word & !3),
            2 => {
                if self.back.replace(get + 4).is_some() {
                    stop("nested call in the command stream");
                }
                return self.jump(control, word, word & !3);
            }
            _ => {}
        }
        if word & 0xffff_0003 == 0x0002_0000 {
            let back = self.back.take().unwrap_or_else(|| stop("return without a call in the command stream"));
            return self.jump(control, word, back);
        }
        let (count, method, fixed) = (word >> 18 & 0x7ff, word & 0xfffc, word & 0x4000_0000 != 0);
        if word & 0xa003_0003 != 0 {
            stop(&format!("command {word:#010x} at offset {get:#x} is not known"));
        }
        // The arguments may be written after the header became visible, but never after `put` passed them.
        let end = get + 4 + count * 4;
        let fours = |count: u32| !fixed && count.is_multiple_of(4) && count <= 32 && is_mapped(at + 4 + count * 4);
        if method == 0xb80 && fours(count) {
            self.program_part(mem::bytes(at + 4, count * 4));
            return self.done(control, end);
        }
        if method == 0x1efc && count > 1 && fours(count - 1) {
            self.method(method, mem::load32(at + 4));
            self.constants_part(mem::bytes(at + 8, count * 4 - 4));
            return self.done(control, end);
        }
        if method == 0x100 && fixed {
            // Fills room that is left, and its arguments mean nothing.
            return self.done(control, end);
        }
        let step = if fixed { 0 } else { 4 };
        for n in 0..count {
            let (m, v) = (method + n * step, mem::load32(at + 4 + n * 4));
            if ACTS.get(m as usize / 4) == Some(&false) && !self.counted {
                self.state.r[m as usize / 4] = v;
            } else {
                self.method(m, v);
            }
        }
        self.done(control, end);
    }
    fn done(&mut self, control: u32, end: u32) {
        self.move_to(control, end);
    }

    /// Instructions for the vertex program from the current place on, which moves on.
    fn program_part(&mut self, raw: &[u8]) {
        let at = self.state.get(0x1e9c);
        self.state.r[0x1e9c / 4] = at + raw.len() as u32 / 16;
        let (new, _) = raw.as_chunks::<16>();
        let room = self.program.get_mut(at as usize..).unwrap_or_default();
        let n = new.len().min(room.len());
        if room[..n] != new[..n] {
            room[..n].copy_from_slice(&new[..n]);
            for (to, raw) in self.state.program[at as usize..].iter_mut().zip(&new[..n]) {
                *to = words(raw);
            }
            self.state.program_version += 1;
        }
    }
    /// The same for its constants, whose place stays.
    fn constants_part(&mut self, raw: &[u8]) {
        let at = self.state.get(0x1efc);
        let (new, _) = raw.as_chunks::<16>();
        let room = self.constants.get_mut(at as usize..).unwrap_or_default();
        let n = new.len().min(room.len());
        let split = (CHANGING.saturating_sub(at) as usize).min(n);
        for (part, range) in [0..split, split..n].into_iter().enumerate() {
            let (room, new) = (&mut room[range.clone()], &new[range.clone()]);
            if room != new {
                room.copy_from_slice(new);
                for (to, raw) in self.state.constants[at as usize + range.start..].iter_mut().zip(new) {
                    *to = words(raw);
                }
                self.state.constants_version[part] += 1;
            }
        }
    }

    /// A jump to itself is how the program parks the chip until it has written more.
    fn jump(&mut self, control: u32, word: u32, to: u32) {
        if to == self.get {
            let at = io_address(to).unwrap_or(0);
            // `word` is what was read there before: reading it again here could already give what it was replaced with.
            let start = Instant::now();
            self.wait(|| mem::load32(at) != word, || format!("the jump at offset {to:#x} to be replaced"));
            crate::spu::log(0, || {
                format!("jump {to:x} replaced after {:.1} us", start.elapsed().as_nanos() as f64 / 1e3)
            });
            return;
        }
        self.move_to(control, to);
    }

    fn semaphore(&self, dma: u32, offset: u32) -> u32 {
        match dma {
            // The two names of the label area.
            0x6660_6660 | 0x6661_6661 | 0x5661_6660 | 0x5661_6661 => gcm::label(0) + (offset & 0xfff),
            _ => stop(&format!("semaphore in memory {dma:#x}")),
        }
    }
    fn report(&self, v: u32) -> u32 {
        match self.state.get(0x1a8) {
            0xbad6_8000 => {
                io_address(0x0e00_0000 + (v & 0xff_ffff)).unwrap_or_else(|| stop("report in unmapped main memory"))
            }
            _ => gcm::report(0) + (v & 0xff_ffff),
        }
    }

    fn method(&mut self, m: u32, v: u32) {
        self.state.r[m as usize / 4] = v;
        census(m, v);
        let r = |at: u32| self.state.get(at);
        match m {
            0x50 => {
                self.show_memory();
                mem::store32(CONTROL.load(Ordering::Relaxed) + 8, v)
            }
            0x68 => {
                let (at, label) = (self.semaphore(r(0x60), r(0x64)), r(0x64));
                self.wait(|| mem::load32(at) == v, || format!("label {label:#x} to become {v:#x}"));
            }
            0x6c => {
                let at = self.semaphore(r(0x60), r(0x64));
                self.show_memory();
                mem::store32(at, v)
            }
            // The back end writes with the red and blue bytes exchanged.
            0x1d70 => {
                let swapped = v & 0xff00_ff00 | (v & 0xff) << 16 | v >> 16 & 0xff;
                let at = self.semaphore(r(0x1a4), r(0x1d6c));
                self.show_memory();
                mem::store32(at, swapped);
            }
            0x1d74 => {
                crate::spu::log(0, || format!("label {:x} {v:x} at {:x}", r(0x1d6c), self.get));
                let at = self.semaphore(r(0x1a4), r(0x1d6c));
                self.show_memory();
                mem::store32(at, v)
            }
            0x1800 => {
                let at = self.report(v);
                mem::w64(at, thread::since_boot().as_nanos() as u64);
                mem::w32(at + 12, 0);
                if v >> 24 == 1 {
                    // The count itself follows when it is known, but the program may not wait that long.
                    mem::w32(at + 8, self.renderer.report(at));
                } else {
                    // What the chip's early depth test did. Games only measure themselves with these.
                    mem::w32(at + 8, 0);
                }
            }
            0x17c8 if v == 1 => self.renderer.count_from_zero(),
            0x17cc => self.renderer.count(v != 0),
            // Programs and constants, which move on by themselves.
            0xb80..0xc00 => {
                let (at, part) = (r(0x1e9c), m >> 2 & 3);
                // Most programs are loaded again and again for every draw.
                if at < 512 && self.state.program[at as usize][part as usize] != v {
                    self.state.program[at as usize][part as usize] = v;
                    self.program[at as usize][part as usize * 4..][..4].copy_from_slice(&v.to_be_bytes());
                    self.state.program_version += 1;
                }
                if part == 3 {
                    self.state.r[0x1e9c / 4] = at + 1;
                }
            }
            0x1f00..0x1f80 => {
                let (at, part) = (r(0x1efc) + (m - 0x1f00) / 16, m >> 2 & 3);
                if at < 512 && self.state.constants[at as usize][part as usize] != v {
                    self.state.constants[at as usize][part as usize] = v;
                    self.constants[at as usize][part as usize * 4..][..4].copy_from_slice(&v.to_be_bytes());
                    self.state.constants_version[(at >= CHANGING) as usize] += 1;
                }
            }
            // Attributes without an array.
            0x1c00..0x1d00 => self.attribute(m - 0x1c00 >> 4, m >> 2 & 3, f32::from_bits(v)),
            0x1880..0x1900 => self.attribute(m - 0x1880 >> 3, m >> 2 & 1, f32::from_bits(v)),
            0x1e40..0x1e80 => self.attribute(m - 0x1e40 >> 2, 0, f32::from_bits(v)),
            0x1940..0x1980 => {
                for k in 0..4 {
                    self.attribute(m - 0x1940 >> 2, k, (v >> (8 * k) & 255) as f32 / 255.0);
                }
            }
            0x1500..0x1600 | 0x1900..0x1940 | 0x1980..0x1a00 => once!("vertex attribute method {m:#x} is not written"),
            0x1808 if v != 0 => {
                DRAWS.fetch_add(1, Ordering::Relaxed);
                self.primitive = v;
            }
            0x1808 => self.draw(),
            0x1814 => self.arrays.push((v & 0xff_ffff, (v >> 24) + 1)),
            0x1824 => self.indexed.push((v & 0xff_ffff, (v >> 24) + 1)),
            0x1818 => self.inline.push(v),
            0x180c | 0x1810 => once!("indices in the command stream are not written"),
            0x1d94 => {
                let done = self.renderer.clear(&self.state, v);
                done.unwrap_or_else(|e| self.graphics_error(e));
            }
            0x2328 => self.copy_lines(),
            0xa400..0xc000 => self.inline_pixels(m - 0xa400 >> 2, v),
            0xc40c => self.scaled_copy(v),
            // These only keep their values.
            0x2184 | 0x2188 | 0x230c..=0x2324 | 0x6188 | 0x6300..=0x630c | 0xa304..=0xa30c | 0xc184 | 0xc198 => {}
            0xc2fc..=0xc408 => {}
            0x2300.. if m < 0xe000 => once!("the 2D engines are not written: method {m:#x}"),
            FLIP => {
                if let Some([offset, pitch, w, h]) = gcm::display(v) {
                    self.fps.flip(&mut self.renderer);
                    let done = self.renderer.flip(offset, pitch, w, h);
                    done.unwrap_or_else(|e| self.graphics_error(e));
                    self.write_counts();
                }
                if *COUNTED {
                    slow_picture();
                }
                gcm::flip(v)
            }
            USER_COMMAND => gcm::user_command(v),
            _ => {}
        }
    }

    /// Pixels in the command stream. Programs use this to change constants inside fragment programs.
    fn inline_pixels(&mut self, n: u32, v: u32) {
        let r = |at: u32| self.state.get(at);
        let (width, bytes) = (r(0xa30c) & 0xffff, if r(0x6300) == 4 { 2 } else { 4 });
        if bytes != 4 || r(0xa308) != r(0xa30c) || width == 0 {
            return once!("pixels in the command stream: format {:#x}, size {:#x}", r(0x6300), r(0xa30c));
        }
        let (x, y) = ((r(0xa304) & 0xffff) + n % width, (r(0xa304) >> 16) + n / width);
        if n / width >= r(0xa30c) >> 16 {
            return;
        }
        let (main, at) = (r(0x6188) == MAIN, r(0x630c) + y * (r(0x6304) >> 16) + x * 4);
        if fetch(main, at, 4).is_none() {
            stop(&format!("pixels written outside of memory at {at:#x}"));
        }
        store(main, at, &v.to_be_bytes());
    }

    /// Lines of bytes from one place to another.
    fn copy_lines(&mut self) {
        let r = |at: u32| self.state.get(at);
        let (length, count) = (r(0x231c), r(0x2320));
        if r(0x2324) != 0x0101 {
            return once!("copy with element steps {:#x}", r(0x2324));
        }
        // As pixels if possible: the source may be something that was drawn.
        let bytes = if length % 4 == 0 { 4 } else { 1 };
        let area = |dma, offset, pitch| Area {
            main: r(dma) == MAIN,
            offset: r(offset),
            pitch: r(pitch),
            width: length / bytes,
            height: count,
        };
        let b = Blit { from: area(0x2184, 0x230c, 0x2314), to: area(0x2188, 0x2310, 0x2318), bytes, linear: false };
        let done = self.renderer.blit(&b);
        done.unwrap_or_else(|e| self.graphics_error(e));
    }

    /// A rectangle from one surface to another, with scaling.
    fn scaled_copy(&mut self, start: u32) {
        let r = |at: u32| self.state.get(at);
        // To a surface with rows of pixels; the other kind has the texture order.
        if r(0xc198) != 0x3133_71c3 {
            return once!("scaled copy to a surface of kind {:#x}", r(0xc198));
        }
        let (from, to) = (r(0xc300), r(0x6300));
        let bytes = match (from, to) {
            (3 | 4, 0xa | 0xb) => 4,
            (7, 4) => 2,
            _ => return once!("scaled copy from format {from} to {to}"),
        };
        let (clip, size) = (r(0xc308), r(0xc30c));
        let (out, out_size) = (r(0xc310), r(0xc314));
        let low = |v: u32| v & 0xffff;
        // The part that both the clip rectangle and the output rectangle hold.
        let part = |clip: u32, size: u32, out: u32, out_size: u32| {
            let (a, b) = (clip.max(out), (clip + size).min(out + out_size));
            (a, b.saturating_sub(a), a - out)
        };
        let (x, w, skip_x) = part(low(clip), low(size), low(out), low(out_size));
        let (y, h, skip_y) = part(clip >> 16, size >> 16, out >> 16, out_size >> 16);
        // Steps have 20 bits behind the point, the start 4.
        let (dx, dy) = (r(0xc318) as u64, r(0xc31c) as u64);
        let place = |start: u32, skip: u32, step: u64| (start as u64 / 16 + (skip as u64 * step >> 20)) as u32;
        let (sx, sy) = (place(low(start), skip_x, dx), place(start >> 16, skip_y, dy));
        let long = |n: u32, step: u64| ((n as u64 * step + (1 << 19)) >> 20) as u32;
        let (input, input_pitch) = (r(0xc400), low(r(0xc404)));
        let b = Blit {
            from: Area {
                main: r(0xc184) == MAIN,
                offset: r(0xc408) + sy * input_pitch + sx * bytes,
                pitch: input_pitch,
                width: long(w, dx).min(low(input).saturating_sub(sx)),
                height: long(h, dy).min((input >> 16).saturating_sub(sy)),
            },
            to: Area {
                main: r(0x6188) == MAIN,
                offset: r(0x630c) + y * (r(0x6304) >> 16) + x * bytes,
                pitch: r(0x6304) >> 16,
                width: w,
                height: h,
            },
            bytes,
            linear: r(0xc404) >> 24 != 0,
        };
        let done = self.renderer.blit(&b);
        done.unwrap_or_else(|e| self.graphics_error(e));
    }

    /// The program is about to be told that drawing is done, and may look at what was drawn into its memory.
    fn show_memory(&mut self) {
        let done = self.renderer.write_targets();
        done.unwrap_or_else(|e| self.graphics_error(e));
    }

    fn write_counts(&mut self) {
        for (at, count) in self.renderer.counted() {
            mem::w32(at + 8, count);
            COUNTS[0].fetch_add(1, Ordering::Relaxed);
            COUNTS[1].fetch_add((count != 0) as u64, Ordering::Relaxed);
        }
    }

    fn attribute(&mut self, n: u32, part: u32, v: f32) {
        if self.primitive != 0 {
            once!("vertices given one attribute at a time are not written");
        }
        let a = &mut self.state.attributes[n as usize & 15];
        if part == 0 {
            // Shorter forms leave the rest at its usual values.
            *a = [0.0, 0.0, 0.0, 1.0];
        }
        a[part as usize] = v;
    }

    fn draw(&mut self) {
        let vertices = if !self.indexed.is_empty() {
            Vertices::Indexed(&self.indexed)
        } else if !self.arrays.is_empty() {
            Vertices::Arrays(&self.arrays)
        } else {
            Vertices::Inline(&self.inline)
        };
        let done = self.renderer.draw(&self.state, self.primitive, vertices);
        done.unwrap_or_else(|e| self.graphics_error(e));
        self.primitive = 0;
        self.arrays.clear();
        self.indexed.clear();
        self.inline.clear();
    }
}
