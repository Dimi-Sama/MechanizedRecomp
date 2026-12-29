//! `cellGcmSys`: the graphics chip's set-up library.

use super::{Call, Library, sysutil::error};
use crate::rsx::{self, FLIP, LOCAL, LOCAL_SIZE};
use crate::{mem, once, stop, thread};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

const FAILURE: u32 = 0x8021_00ff;
const INVALID: u32 = 0x8021_0002;
/// Start of the command area that the library keeps for itself.
const RESERVED: u32 = 0x1000;
/// Vertical blanks per 1000 s. `refresh` in `MECH_CONTROL` changes it.
pub static REFRESH: AtomicU64 = AtomicU64::new(59_940);

/// Guest memory the library shares with the program.
struct Shared {
    context: u32,
    labels: u32,
    reports: u32,
    tiles: u32,
    io: u32,
    io_size: u32,
}
static SHARED: OnceLock<Shared> = OnceLock::new();
/// Size of one part of the command area; the default callback moves from part to part.
static SEGMENT: AtomicU32 = AtomicU32::new(0x8000);
static FIFO: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Default)]
pub struct Display {
    pub offset: u32,
    pub pitch: u32,
    pub width: u32,
    pub height: u32,
}
pub static DISPLAYS: Mutex<[Display; 8]> = Mutex::new([Display { offset: 0, pitch: 0, width: 0, height: 0 }; 8]);

#[derive(Default)]
struct Handlers {
    flip: u32,
    vblank: u32,
    user: u32,
}
static HANDLERS: Mutex<Handlers> = Mutex::new(Handlers { flip: 0, vblank: 0, user: 0 });
/// Flips that wait for the next vertical blank.
static PENDING: Mutex<Vec<u32>> = Mutex::new(Vec::new());
static LAST_FLIP: AtomicU64 = AtomicU64::new(0);
/// The most flips per second if they do not wait for a vertical blank, or 0 if they do. `rate` in `MECH_CONTROL`
/// changes it.
pub static LIMIT: AtomicU64 = AtomicU64::new(0);
/// Pictures so far.
pub static FLIPS: AtomicU64 = AtomicU64::new(0);
/// Time spent sleeping for the rate cap, included in the following flip interval.
pub static PACING: AtomicU64 = AtomicU64::new(0);
/// When flips were asked for since the last report.
static ASKED: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
/// Handlers to call, for the guest thread that calls them.
static INTERRUPTS: OnceLock<mpsc::Sender<(u32, u64)>> = OnceLock::new();

fn shared() -> &'static Shared {
    SHARED.get().unwrap_or_else(|| stop("graphics used before cellGcmInit"))
}
pub fn label(n: u32) -> u32 {
    shared().labels + n * 16
}
pub fn report(n: u32) -> u32 {
    shared().reports + n * 16
}
fn interrupt(handler: u32, arg: u64) {
    if handler != 0 {
        let _ = INTERRUPTS.get().unwrap().send((handler, arg));
    }
}

/// The command stream asks for a flip. It happens at the next vertical blank; until then label 1 is not zero, and
/// a program that waits for the flip waits for that label.
pub fn flip(id: u32) {
    mem::store32(label(1), 0x8000_0000);
    ASKED.lock().unwrap().push(Instant::now());
    let most = LIMIT.load(Ordering::Relaxed);
    if most == 0 {
        return PENDING.lock().unwrap().push(id);
    }
    // As soon as the picture is there, but no more often than asked for.
    static NEXT: Mutex<Option<Instant>> = Mutex::new(None);
    let mut next = NEXT.lock().unwrap();
    let now = Instant::now();
    let due = due(*next, now, Duration::from_secs(1) / most as u32);
    std::thread::sleep(due.saturating_duration_since(now));
    if *rsx::COUNTED && due > now {
        PACING.fetch_add(now.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    *next = Some(due + Duration::from_secs(1) / most as u32);
    flipped(1);
}
/// When a picture that is there `now` is due, if `next` was the plan. A picture that is late keeps its old time, up to one
/// picture back, so that the next ones make up for it. Otherwise pictures that take now a little more and now a little less
/// than the limit allows would stay below it.
fn due(next: Option<Instant>, now: Instant, picture: Duration) -> Instant {
    next.map_or(now, |n| n.max(now.checked_sub(picture).unwrap_or(now)))
}
fn flipped(n: usize) {
    FLIPS.fetch_add(n as u64, Ordering::Relaxed);
    LAST_FLIP.store(thread::since_boot().as_micros() as u64, Ordering::Relaxed);
    mem::bytes(label(1), 16).fill(0);
    let flip = HANDLERS.lock().unwrap().flip;
    interrupt(flip, 1);
}
/// Offset, pitch, width and height of a display buffer.
pub fn display(id: u32) -> Option<[u32; 4]> {
    let d = DISPLAYS.lock().unwrap();
    d.get(id as usize).map(|d| [d.offset, d.pitch, d.width, d.height])
}
pub fn user_command(cause: u32) {
    let h = HANDLERS.lock().unwrap().user;
    interrupt(h, cause as u64);
}

fn vertical_blank() {
    let mut due = Instant::now();
    let mut n = 0u64;
    loop {
        n += 1;
        due += Duration::from_secs_f64(1000.0 / REFRESH.load(Ordering::Relaxed) as f64);
        let now = Instant::now();
        std::thread::sleep(due.saturating_duration_since(now));
        // The computer slept, or the process was stopped. The program does not get all blanks of that time at once.
        if now.saturating_duration_since(due) > Duration::from_millis(500) {
            due = now;
        }
        let flips = std::mem::take(&mut *PENDING.lock().unwrap());
        if !flips.is_empty() {
            flipped(flips.len());
        }
        let vblank = HANDLERS.lock().unwrap().vblank;
        interrupt(vblank, 1);
        if n.is_multiple_of(300) && std::env::var_os("MECH_STATS").is_none() {
            ASKED.lock().unwrap().clear();
        }
        if n.is_multiple_of(300) && std::env::var_os("MECH_STATS").is_some() {
            let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
            let spu = &crate::spu::LIBRARY;
            eprintln!(
                "{:.1?}: {} flips, {} draws, {} commands, {} SPU regions in {} ms and {} from the file, {} pixel counts, {} not zero",
                thread::since_boot(),
                get(&FLIPS),
                get(&rsx::DRAWS),
                get(&rsx::COMMANDS),
                get(&spu.compiled),
                get(&spu.nanoseconds) / 1_000_000,
                get(&spu.taken),
                get(&rsx::COUNTS[0]),
                get(&rsx::COUNTS[1])
            );
            let asked = std::mem::take(&mut *ASKED.lock().unwrap());
            let between = asked.windows(2).map(|w| format!(" {:.1}", (w[1] - w[0]).as_secs_f64() * 1e3));
            eprintln!("  ms between flips:{}", between.collect::<String>());
            static LAST: Mutex<([u64; mech_video::TIME_NAMES.len()], u64, u64)> =
                Mutex::new(([0; mech_video::TIME_NAMES.len()], 0, 0));
            let mut last = LAST.lock().unwrap();
            let now = (std::array::from_fn(|k| get(&mech_video::TIMES[k])), get(&rsx::IDLE), get(&FLIPS));
            let flips = (now.2 - last.2).max(1) as f64 * 1e6;
            let mut line = format!("  ms per picture: idle {:.1}", (now.1 - last.1) as f64 / flips);
            for (k, name) in mech_video::TIME_NAMES.iter().enumerate() {
                line += &format!(", {name} {:.1}", (now.0[k] - last.0[k]) as f64 / flips);
            }
            static BEFORE: Mutex<Option<Instant>> = Mutex::new(None);
            let time = BEFORE.lock().unwrap().replace(Instant::now()).map_or(0.0, |t| t.elapsed().as_secs_f64());
            eprintln!("{line}, all {:.1}", time * 1e9 / flips);
            for (name, n, time) in rsx::waits() {
                let pictures = flips / 1e6;
                eprintln!("  waited for {name}: {:.1} times, {:.1} ms", n as f64 / pictures, time as f64 / flips);
            }
            *last = now;
        }
    }
}

fn init(c: &mut Call) -> u64 {
    let (out, io_size, io) = (c.arg(0), c.arg(2), c.arg(3));
    if SHARED.get().is_some() {
        return error(FAILURE);
    }
    if io & 0xf_ffff != 0 || io_size & 0xf_ffff != 0 || io_size == 0 {
        return error(FAILURE);
    }
    if let Err(e) = mem::commit(LOCAL, LOCAL_SIZE) {
        stop(&format!("graphics memory: {e}"));
    }
    rsx::IO_BASE.store(io, Ordering::Relaxed);
    rsx::IO_SIZE.store(io_size, Ordering::Relaxed);
    let block = mem::system(0x1000);
    // As on the console: labels at the start of a megabyte, reports behind them. Programs take the offset of a label
    // for the chip from the low bits of its address, so this must be aligned.
    let labels = mem::system_aligned(0x1400 + 0x8000, 0x10_0000);
    let s = Shared { context: block, labels, reports: labels + 0x1400, tiles: block + 0x800, io, io_size };
    let control = block + 0x40;
    for n in 0..256 {
        // What the console leaves in unused labels.
        for (w, v) in [0x1337_c0d3u32, 0x1337_babe, 0x1337_beef, 0x1337_f001].into_iter().enumerate() {
            mem::w32(s.labels + n * 16 + w as u32 * 4, v);
        }
    }
    mem::bytes(s.labels + 16, 16).fill(0);
    let callback = super::own_descriptor("cellGcmCallback", context_full);
    FIFO.store(io, Ordering::Relaxed);
    let segment = SEGMENT.load(Ordering::Relaxed);
    for (n, v) in [io + RESERVED, io + segment - 4, io + RESERVED, callback].into_iter().enumerate() {
        mem::w32(s.context + n as u32 * 4, v);
    }
    mem::w32(out, s.context);
    mem::w32(control, RESERVED);
    mem::w32(control + 4, RESERVED);
    mem::w32(control + 8, 0xffff_ffff);
    rsx::CONTROL.store(control, Ordering::Relaxed);
    let _ = SHARED.set(s);

    let (send, receive) = mpsc::channel::<(u32, u64)>();
    let _ = INTERRUPTS.set(send);
    let t = thread::create("gcm interrupts".into(), 1, 0x1_0000, false).unwrap_or_else(|| stop("no stack left"));
    thread::start_host(t, thread::new_tls(), move |cpu| {
        for (handler, arg) in receive {
            thread::call(cpu, handler, &[arg]);
        }
    });
    let spawn = |name: &str, f: fn()| {
        std::thread::Builder::new().name(name.into()).spawn(f).expect("host thread");
    };
    if !crate::starting::over() {
        spawn("rsx", rsx::run);
    }
    let most = crate::rate::LIMIT.unwrap_or(0);
    LIMIT.store(most as u64, Ordering::Relaxed);
    mech_video::faster_than_screen(most > 60);
    REFRESH.store(59_940 * crate::rate::blanks() as u64, Ordering::Relaxed);
    spawn("vblank", vertical_blank);
    0
}

/// Called when the program has filled its part of the command area: go on in the next one, once the chip has left it.
fn context_full(c: &mut Call) -> u64 {
    let (context, s) = (c.arg(0), shared());
    let segment = SEGMENT.load(Ordering::Relaxed);
    let control = rsx::CONTROL.load(Ordering::Relaxed);
    let (begin, end, current) = (mem::r32(context), mem::r32(context + 4), mem::r32(context + 8));
    let fifo_size = segment * (FIFO_SIZE.load(Ordering::Relaxed) / segment).max(1);
    let mut next = (end + 4).next_multiple_of(4);
    if next >= s.io + fifo_size {
        next = s.io;
    }
    // The first part starts behind what the library keeps for itself.
    let (new_begin, new_end) = (if next == s.io { s.io + RESERVED } else { next }, next + segment - 4);
    let _ = begin;
    mem::store32(current, 0x2000_0000 | (new_begin - s.io));
    // Up to and including the jump, everything written so far may run.
    mem::store32(control, new_begin - s.io);
    let busy = || {
        let get = mem::load32(control + 4);
        get != new_begin - s.io && (new_begin - s.io..=new_end - s.io).contains(&get)
            || get != new_begin - s.io
                && mem::load32(control) != get
                && !(new_begin - s.io..=new_end - s.io).contains(&get)
    };
    let mut n = 0;
    while busy() {
        n += 1;
        if n < 1000 { std::hint::spin_loop() } else { std::thread::sleep(Duration::from_micros(30)) }
    }
    mem::w32(context, new_begin);
    mem::w32(context + 4, new_end);
    mem::w32(context + 8, new_begin);
    0
}
static FIFO_SIZE: AtomicU32 = AtomicU32::new(0x1_0000);

/// Makes room for `words` commands in a context, through the context's own callback if it is full.
fn reserve(c: &mut Call, context: u32, words: u32) -> bool {
    let (end, current, callback) = (mem::r32(context + 4), mem::r32(context + 8), mem::r32(context + 12));
    current + words * 4 <= end || c.guest(callback, &[context as u64, words as u64]) as i32 == 0
}
fn emit(context: u32, words: &[u32]) {
    let at = mem::r32(context + 8);
    for (n, w) in words.iter().enumerate() {
        mem::w32(at + n as u32 * 4, *w);
    }
    mem::w32(context + 8, at + words.len() as u32 * 4);
}
fn set_flip(c: &mut Call, wait: Option<(u32, u32)>) -> Result<(), u64> {
    let (context, id) = (c.arg(0), c.arg(1));
    if id > 7 || DISPLAYS.lock().unwrap()[id as usize].width == 0 {
        return Err(error(INVALID));
    }
    if !reserve(c, context, 8) {
        return Err(error(FAILURE));
    }
    if let Some((label, value)) = wait {
        emit(context, &[2 << 18 | 0x64, label * 16, value]);
    }
    emit(context, &[1 << 18 | FLIP, id]);
    Ok(())
}

fn pitch(size: u32) -> u32 {
    const SIZES: [u32; 32] = [
        0x200, 0x300, 0x400, 0x500, 0x600, 0x700, 0x800, 0xa00, 0xc00, 0xd00, 0xe00, 0x1000, 0x1400, 0x1800, 0x1a00,
        0x1c00, 0x2000, 0x2800, 0x3000, 0x3400, 0x3800, 0x4000, 0x5000, 0x6000, 0x6800, 0x7000, 0x8000, 0xa000, 0xc000,
        0xd000, 0xe000, 0x1_0000,
    ];
    SIZES.into_iter().find(|s| *s >= size).unwrap_or(0)
}

/// Tiled regions only change how the console lays pixels out in its own memory; programs see them linearly.
fn tile(c: &mut Call) -> u64 {
    let [index, location, offset, size, pitch, compression, base, bank] = std::array::from_fn(|n| c.arg(n));
    if index > 14 {
        return error(INVALID);
    }
    let at = shared().tiles + index * 16;
    let location = location & 1;
    mem::w32(at, location + 1 | bank << 4 | (offset >> 16) << 16 | location << 31);
    mem::w32(at + 4, ((offset + size - 1) >> 16) << 16 | location << 31);
    mem::w32(at + 8, pitch & !0xff);
    mem::w32(at + 12, base | base + (size - 1 >> 16) << 13 | compression << 26 | 1 << 30);
    0
}

pub const LIBRARY: Library = &[
    ("_cellGcmInitBody", init),
    ("cellGcmSetDefaultFifoSize", |c| {
        FIFO_SIZE.store(c.arg(0), Ordering::Relaxed);
        SEGMENT.store(c.arg(1), Ordering::Relaxed);
        0
    }),
    ("cellGcmGetDefaultCommandWordSize", |_| 0x400),
    ("cellGcmGetDefaultSegmentWordSize", |_| 0x100),
    ("cellGcmGetConfiguration", |c| {
        let s = shared();
        for (n, v) in [LOCAL, s.io, LOCAL_SIZE, s.io_size, 650_000_000, 500_000_000].into_iter().enumerate() {
            mem::w32(c.arg(0) + n as u32 * 4, v);
        }
        0
    }),
    ("cellGcmGetControlRegister", |_| rsx::CONTROL.load(Ordering::Relaxed) as u64),
    ("cellGcmGetLabelAddress", |c| label(c.arg(0) & 0xff) as u64),
    ("cellGcmGetReport", |c| mem::r32(report(c.arg(1)) + 8) as u64),
    ("cellGcmGetTimeStamp", |c| mem::r64(report(c.arg(0)))),
    ("cellGcmAddressToOffset", |c| {
        let (a, s) = (c.arg(0), shared());
        let offset = if a.wrapping_sub(LOCAL) < LOCAL_SIZE {
            a - LOCAL
        } else if a.wrapping_sub(s.io) < s.io_size {
            a - s.io
        } else {
            return error(FAILURE);
        };
        mem::w32(c.arg(1), offset);
        0
    }),
    ("cellGcmGetTiledPitchSize", |c| pitch(c.arg(0)) as u64),
    ("cellGcmSetTileInfo", tile),
    ("cellGcmBindTile", |_| 0),
    ("cellGcmUnbindTile", |_| 0),
    ("cellGcmGetTileInfo", |_| shared().tiles as u64),
    ("cellGcmBindZcull", |_| 0),
    ("cellGcmUnbindZcull", |_| 0),
    ("cellGcmSetDisplayBuffer", |c| {
        let mut d = DISPLAYS.lock().unwrap();
        let Some(d) = d.get_mut(c.arg(0) as usize) else { return error(FAILURE) };
        *d = Display { offset: c.arg(1), pitch: c.arg(2), width: c.arg(3), height: c.arg(4) };
        0
    }),
    ("cellGcmSetFlipMode", |c| {
        // The game's own function has this call at its end, and what it was asked for is still in the next register: 1 for
        // the pace of menus and 2 for that of missions. Its title has the pace of missions too, before any menu, and
        // menus for less than a picture at the very start. Seen in both versions.
        static MENUS: AtomicBool = AtomicBool::new(false);
        let pace = c.arg(1);
        MENUS.fetch_or(pace == 1 && FLIPS.load(Ordering::Relaxed) > 60, Ordering::Relaxed);
        crate::input::MISSION.store(pace == 2 && MENUS.load(Ordering::Relaxed), Ordering::Relaxed);
        if c.arg(0) != 2 {
            once!("flips always wait for the vertical blank; the program asked for mode {}", c.arg(0));
        }
        0
    }),
    ("cellGcmSetFlipHandler", |c| {
        HANDLERS.lock().unwrap().flip = c.arg(0);
        0
    }),
    ("cellGcmSetVBlankHandler", |c| {
        HANDLERS.lock().unwrap().vblank = c.arg(0);
        0
    }),
    ("cellGcmSetUserHandler", |c| {
        HANDLERS.lock().unwrap().user = c.arg(0);
        0
    }),
    // Called for errors of the chip, which do not happen here.
    ("cellGcmSetGraphicsHandler", |_| 0),
    ("cellGcmSetSecondVHandler", |_| 0),
    ("cellGcmSetSecondVFrequency", |_| 0),
    ("cellGcmSetVBlankFrequency", |_| 0),
    ("cellGcmGetLastFlipTime", |_| LAST_FLIP.load(Ordering::Relaxed)),
    ("cellGcmSetPrepareFlip", |c| match set_flip(c, None) {
        Ok(()) => c.long(1),
        Err(e) => e,
    }),
    ("_cellGcmSetFlipCommand", |c| set_flip(c, None).err().unwrap_or(0)),
    ("_cellGcmSetFlipCommandWithWaitLabel", |c| {
        let wait = (c.arg(2), c.arg(3));
        set_flip(c, Some(wait)).err().unwrap_or(0)
    }),
    ("cellGcmSetFlipImmediate", |c| {
        flip(c.arg(0));
        0
    }),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Shows pictures that take these times to make, in ms, at one per 10 ms. Returns when each is shown.
    fn shown(work: &[u64]) -> Vec<u64> {
        let (start, picture) = (Instant::now(), Duration::from_millis(10));
        let (mut now, mut next) = (start, None);
        let one = |w: &u64| {
            now += Duration::from_millis(*w);
            let due = due(next, now, picture);
            (now, next) = (now.max(due), Some(due + picture));
            (now - start).as_millis() as u64
        };
        work.iter().map(one).collect()
    }
    #[test]
    fn late_pictures_are_made_up_for() {
        assert_eq!(shown(&[0, 5, 5, 5]), [0, 10, 20, 30]);
        assert_eq!(shown(&[0, 13, 7, 13, 7]), [0, 13, 20, 33, 40]);
        // Only one picture is made up for after a long wait.
        assert_eq!(shown(&[0, 500, 1, 1, 1]), [0, 500, 501, 510, 520]);
    }
}
