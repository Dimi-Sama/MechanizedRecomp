//! The first title of our own: whether the renderer's picture, the controller, the sound and the end of the program work
//! on the console. It holds the runtime's own files for these, and nothing of a game.
//!
//! A bar runs over the picture. Below it is one field for each button, bright while the button is down, and a mark for each
//! stick. Cross gives a sound and runs the motors. Options ends the program, and so does [`LONGEST`].
//! After that it tries the parts of the engine that `rust_probe` tries as a payload: a title gets its memory in another way.
//! What happened is in `first-title.txt` in the title's folder.

/// What the runtime's files find around them there.
mod hle {
    pub mod io {
        #[derive(Clone, Copy)]
        pub struct Pad {
            pub buttons: u16,
            pub sticks: [u8; 4],
        }
    }
}
mod sound {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex, atomic::AtomicBool};
    pub const RATE: u32 = 48_000;
    pub const WANTED: usize = 1920;
    #[derive(Default)]
    pub struct Queue {
        pub frames: VecDeque<[f32; 2]>,
        #[cfg_attr(not(mech_ps5), expect(dead_code, reason = "the console's output uses it"))]
        pub going: bool,
        pub empty: u32,
    }
    pub type Shared = Arc<(Mutex<Queue>, AtomicBool)>;
    #[cfg_attr(mech_ps5, path = "../../../../../crates/mech-runtime/src/ps5/speaker.rs")]
    #[cfg_attr(not(mech_ps5), path = "../elsewhere/speaker.rs")]
    pub mod speaker;
}
#[path = "../../rust_probe/src/engine.rs"]
mod engine;
#[cfg_attr(mech_ps5, path = "../../../../crates/mech-runtime/src/ps5/pad.rs")]
#[cfg_attr(not(mech_ps5), path = "elsewhere/pad.rs")]
mod pad;
#[cfg_attr(mech_ps5, path = "../../../../crates/mech-runtime/src/ps5/window.rs")]
#[cfg_attr(not(mech_ps5), path = "elsewhere/window.rs")]
mod window;

use anyhow::{Context, Result};
use hle::io::Pad;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

const SIZE: [usize; 2] = [1280, 720];
const LONGEST: Duration = Duration::from_secs(30);
const CROSS: u16 = 1 << 6;
const START: u16 = 1 << 11;

/// The picture as the game's memory would hold it: alpha, red, green, blue.
static PICTURE: Mutex<&'static [u8]> = Mutex::new(&[]);
static NUMBER: AtomicU32 = AtomicU32::new(0);
static PAD: Mutex<Pad> = Mutex::new(Pad { buttons: 0, sticks: [128; 4] });

fn fetch(_: bool, offset: u32, len: u32) -> Option<&'static [u8]> {
    PICTURE.lock().unwrap().get(offset as usize..)?.get(..len as usize)
}
fn version(_: bool, _: u32, _: u32) -> Option<u32> {
    Some(NUMBER.load(Relaxed))
}
fn store(_: bool, _: u32, _: &[u8]) {}

fn draw(to: &mut [u8], n: usize, pad: Pad) {
    let [w, h] = SIZE;
    let mut fill = |x: usize, y: usize, wide: usize, high: usize, colour: [u8; 3]| {
        for y in y..(y + high).min(h) {
            for x in x..(x + wide).min(w) {
                let [r, g, b] = colour;
                to[(y * w + x) * 4..][..4].copy_from_slice(&[255, r, g, b]);
            }
        }
    };
    for y in 0..18 {
        let v = y as u8;
        fill(0, y * 40, w, 40, [10 + v, 16 + v * 2, 30 + v * 4]);
    }
    fill(n * 8 % w, 100, 40, 200, [240, 140, 20]);
    for b in 0..16 {
        let colour = if pad.buttons >> b & 1 != 0 { [90, 240, 120] } else { [60, 70, 90] };
        fill(80 + b * 70, 400, 50, 50, colour);
    }
    let [rx, ry, lx, ly] = pad.sticks.map(|v| v as usize * 150 / 255);
    for (x, dx, dy) in [(300, lx, ly), (820, rx, ry)] {
        fill(x, 500, 160, 160, [40, 48, 66]);
        fill(x + dx, 500 + dy, 10, 10, [255; 3]);
    }
}

/// Keeps the sound's queue filled: a tone while cross is down, else silence.
fn hum(q: &sound::Shared, at: &mut u32) {
    let on = PAD.lock().unwrap().buttons & CROSS != 0;
    let mut q = q.0.lock().unwrap();
    while q.frames.len() < 2 * sound::WANTED {
        *at = (*at + 1) % sound::RATE;
        let v = (*at as f32 * 440.0 * std::f32::consts::TAU / sound::RATE as f32).sin() * 0.15;
        q.frames.push_back([if on { v } else { 0.0 }; 2]);
    }
}

fn show() -> Result<()> {
    let start = Instant::now();
    let mut renderer = mech_video::Renderer::new(window::handles(), fetch, store, version)?;
    eprintln!("the renderer is there after {:?}", start.elapsed());
    std::thread::Builder::new().name("gamepads".into()).spawn(|| {
        pad::follow(|p| {
            let p = p.unwrap_or(Pad { buttons: 0, sticks: [128; 4] });
            let on = p.buttons & CROSS != 0;
            *PAD.lock().unwrap() = p;
            pad::set([on as u8, if on { 160 } else { 0 }]);
        });
    })?;
    let speaker = sound::speaker::open().map_err(|e| eprintln!("no sound: {e}")).ok();
    let (mut tone, mut seen) = (0, 0u16);
    // One is written while the renderer may still read the other.
    let mut pictures = [(); 2].map(|()| vec![0u8; SIZE[0] * SIZE[1] * 4].leak() as *mut [u8]);
    let start = Instant::now();
    let (mut n, mut last, mut longest) = (0usize, Instant::now(), Duration::ZERO);
    loop {
        let pad = *PAD.lock().unwrap();
        seen |= pad.buttons;
        if pad.buttons & START != 0 || start.elapsed() > LONGEST {
            break;
        }
        pictures.swap(0, 1);
        // SAFETY: from `leak`. The renderer copies what it fetches before `flip` returns, and the last `flip` was given the
        // other one, so nothing else refers to this one.
        let to = unsafe { &mut *pictures[0] };
        draw(to, n, pad);
        *PICTURE.lock().unwrap() = to;
        NUMBER.fetch_add(1, Relaxed);
        if let Some((_, q)) = &speaker {
            hum(q, &mut tone);
        }
        renderer.flip(0, SIZE[0] as u32 * 4, SIZE[0] as u32, SIZE[1] as u32).context("showing a picture")?;
        n += 1;
        if n > 10 {
            longest = longest.max(last.elapsed());
        }
        last = Instant::now();
        if n == 1 {
            eprintln!("the first picture is shown");
        }
    }
    let time = start.elapsed();
    eprintln!("{n} pictures in {time:?}, {:.2} for each second, longest {longest:?}", n as f64 / time.as_secs_f64());
    eprintln!("buttons that were down: {seen:#06x}");
    if let Some((_, q)) = &speaker {
        eprintln!("the sound ran empty {} times, gone: {}", q.0.lock().unwrap().empty, q.1.load(Relaxed));
    }
    pad::end();
    Ok(())
}

/// Called by the console's start code.
#[cfg(mech_ps5)]
#[unsafe(no_mangle)]
pub extern "C" fn main(_: i32, _: *const *const std::ffi::c_char) -> i32 {
    unsafe extern "C" {
        fn mech_ps5_log(path: *const std::ffi::c_char) -> i32;
    }
    // SAFETY: a fixed path. Messages go to the file from here.
    if unsafe { mech_ps5_log(c"/app0/first-title.txt".as_ptr()) } != 0 {
        window::tell(&format!("no log: {}", std::io::Error::last_os_error()));
    }
    eprintln!("MechanizedRecomp, first title");
    // The system's picture goes away and this thread sleeps, as in the game.
    let drawing = std::thread::Builder::new().name("rsx".into()).stack_size(8 << 20).spawn(|| {
        match show() {
            Ok(()) => eprintln!("good"),
            Err(e) => eprintln!("failed: {e:#}"),
        }
        let failed = engine::check("/app0/engine-test.bin", &|m| eprintln!("{m}"));
        eprintln!("engine: {failed} steps failed");
        window::tell(&format!("MechanizedRecomp test: over. Engine: {failed} steps failed"));
        window::leave()
    });
    if let Err(e) = drawing {
        eprintln!("no thread: {e}");
        window::leave()
    }
    window::run(String::new())
}

#[cfg(test)]
#[test]
fn pictures_are_drawn_without_a_console() {
    pad::press(START, Duration::from_secs(2));
    show().unwrap();
    assert!(NUMBER.load(Relaxed) > 10);
}
