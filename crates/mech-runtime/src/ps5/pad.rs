//! The controller of a PS5, and its motors.

use crate::aim::{self, Rest};
use crate::hle::io::Pad;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// What the system tells of a controller, as far as it is known.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct Sample {
    buttons: u32,
    /// Left and right stick, each across and down.
    sticks: [u8; 4],
    triggers: [u8; 2],
    unknown: [u8; 2],
    /// How it is held, as a quaternion, and how it is pulled, with gravity.
    held: [f32; 4],
    pulled: [f32; 3],
    /// How fast it turns, in radians per second: about the axis to the right, the one up, and the one to the player.
    turns: [f32; 3],
    touched: [u8; 24],
    connected: i32,
    rest: [u8; 40],
}
const _: () = assert!(size_of::<Sample>() == 120 && std::mem::offset_of!(Sample, connected) == 0x4c);
const _: () = assert!(std::mem::offset_of!(Sample, turns) == 0x28);

#[repr(C)]
struct Vibration {
    heavy: u8,
    light: u8,
}

unsafe extern "C" {
    fn sceUserServiceInitialize(options: *const c_void) -> i32;
    fn sceUserServiceGetInitialUser(user: *mut i32) -> i32;
    fn scePadInit() -> i32;
    fn scePadOpen(user: i32, kind: i32, index: i32, options: *const c_void) -> i32;
    fn scePadRead(pad: i32, samples: *mut Sample, most: i32) -> i32;
    fn scePadSetMotionSensorState(pad: i32, on: bool) -> i32;
    fn scePadSetVibrationMode(pad: i32, mode: i32) -> i32;
    fn scePadSetVibration(pad: i32, how: *const Vibration) -> i32;
}

/// The system has the controller, for its own menus.
const TAKEN: u32 = 1 << 31;
/// Bits there, and the bits of `Pad::buttons`. The touch pad's button is Select.
const BUTTONS: [(u32, u16); 14] = [
    (0x400, 2),
    (0x800, 3),
    (0x1000, 4),
    (0x2000, 5),
    (0x4000, 6),
    (0x8000, 7),
    (0x10_0000, 8),
    (0x2, 9),
    (0x4, 10),
    (0x8, 11),
    (0x10, 12),
    (0x20, 13),
    (0x40, 14),
    (0x80, 15),
];

fn pad(s: &Sample) -> Pad {
    let mut buttons = BUTTONS.iter().fold(0, |m, (from, to)| m | ((s.buttons & from != 0) as u16) << to);
    // Triggers count from a third of their way.
    for (n, t) in s.triggers.iter().enumerate() {
        buttons |= ((*t > 84) as u16) << n;
    }
    let [lx, ly, rx, ry] = s.sticks;
    Pad { buttons, sticks: [rx, ry, lx, ly] }
}

static OPEN: AtomicI32 = AtomicI32::new(-1);

fn open() -> Result<i32, String> {
    let good = |what: &str, answer: i32| if answer < 0 { Err(format!("{what}: {answer:#x}")) } else { Ok(answer) };
    let mut user = 0;
    // SAFETY: `user` lives through the calls, and no options are given.
    unsafe {
        // Fails if something else did it before, which is as good.
        sceUserServiceInitialize(std::ptr::null());
        good("no user", sceUserServiceGetInitialUser(&mut user))?;
        good("no controllers", scePadInit())?;
    }
    let mut last = Err(String::new());
    // The system can take a moment until it knows the controller.
    for _ in 0..10 {
        // SAFETY: no options are given.
        last = good("no controller", unsafe { scePadOpen(user, 0, 0, std::ptr::null()) });
        if last.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    last
}

/// Tells of the controller for as long as the program runs.
pub fn follow(mut tell: impl FnMut(Option<Pad>)) {
    let handle = match open() {
        Ok(h) => h,
        Err(e) => return eprintln!("note: {e}"),
    };
    // SAFETY: an open controller. 1 is the way of controllers with two motors.
    unsafe { scePadSetVibrationMode(handle, 1) };
    OPEN.store(handle, Relaxed);
    // SAFETY: an open controller.
    let answer = unsafe { scePadSetMotionSensorState(handle, true) };
    if answer < 0 {
        eprintln!("note: no motion sensors: {answer:#x}");
    }
    // SAFETY: numbers only, for which nothing but zeros is good.
    let mut samples: [Sample; 16] = unsafe { std::mem::zeroed() };
    let (mut rest, mut last) = (Rest::NEW, Instant::now());
    loop {
        // SAFETY: there is room for as many samples as it says.
        let n = unsafe { scePadRead(handle, samples.as_mut_ptr(), samples.len() as i32) };
        // Each one, so that no short press is lost.
        let new = &samples[..n.clamp(0, samples.len() as i32) as usize];
        if let Some(s) = new.last().filter(|s| s.connected != 0 && s.buttons & TAKEN == 0) {
            let time = last.elapsed().as_secs_f32();
            last = Instant::now();
            crate::once!("motion sensors at first: pulled {:?}, turns {:?}", s.pulled, s.turns);
            let [x, y, _] = s.turns.map(f32::to_degrees);
            // After a pause nobody knows how long it turned like this, and what is not a number is no answer.
            if aim::gyro() > 0 && time < 0.05 && x.is_finite() && y.is_finite() {
                aim::tilted(rest.clean([-y, -x], time), time);
            }
        }
        for s in new {
            let there = s.connected != 0 && s.buttons & TAKEN == 0;
            tell(there.then(|| pad(s)));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

static ASKED: Mutex<[u8; 2]> = Mutex::new([0; 2]);
/// From the program: a light motor that only knows on and off, and the strength of the heavy one.
pub fn set(asked: [u8; 2]) {
    let mut last = ASKED.lock().unwrap();
    let handle = OPEN.load(Relaxed);
    if *last == asked || handle < 0 {
        return;
    }
    *last = asked;
    let how = Vibration { heavy: asked[1], light: if asked[0] != 0 { 255 } else { 0 } };
    // SAFETY: an open controller, and `how` lives through the call.
    unsafe { scePadSetVibration(handle, &how) };
}
/// Before the process ends.
pub fn end() {
    set([0; 2]);
}
