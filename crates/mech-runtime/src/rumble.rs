//! The motors in the user's controller, as the program sets them.

use gilrs::{GamepadId, Gilrs};
use motors::Motors;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A light motor that only knows on and off, and the strength of a heavy one.
type Strength = [u8; 2];

struct State {
    /// What the program asked for last, and when the motors were told.
    asked: Strength,
    told: Option<Instant>,
    /// The controller that the user has in the hands, which is the one touched last.
    held: Option<GamepadId>,
    touched: Option<Instant>,
    all: Vec<(GamepadId, Motors)>,
}
static STATE: Mutex<State> =
    Mutex::new(State { asked: [0; 2], told: None, held: None, touched: None, all: Vec::new() });
/// Motors stop by themselves some time after they were told, so that none runs forever.
const AGAIN: Duration = Duration::from_secs(1);
/// Another controller only takes over when the first one rests this long. Steam shows some a second time, and both say
/// the same.
const RESTS: Duration = Duration::from_secs(1);

impl State {
    fn tell(&mut self) {
        self.told = Some(Instant::now());
        for (id, m) in &self.all {
            m.run(if self.held == Some(*id) { self.asked } else { [0; 2] });
        }
    }
}

/// From the program, which says the same again with every picture.
pub fn set(asked: Strength) {
    let mut s = STATE.lock().unwrap();
    let old = asked != [0; 2] && s.told.is_none_or(|t| t.elapsed() > AGAIN);
    if s.asked != asked || old {
        s.asked = asked;
        s.tell();
    }
}

/// The user touched this controller.
pub fn held(g: &mut Gilrs, id: GamepadId) {
    let mut s = STATE.lock().unwrap();
    let busy = s.touched.is_some_and(|t| t.elapsed() < RESTS);
    if s.held == Some(id) || s.held.is_some() && busy {
        if s.held == Some(id) {
            s.touched = Some(Instant::now());
        }
        return;
    }
    (s.held, s.touched) = (Some(id), Some(Instant::now()));
    if !s.all.iter().any(|m| m.0 == id)
        && let Some(m) = Motors::of(g, id)
    {
        s.all.push((id, m));
    }
    s.tell();
}
pub fn gone(id: GamepadId) {
    let mut s = STATE.lock().unwrap();
    s.all.retain(|m| m.0 != id);
    if s.held == Some(id) {
        s.held = None;
    }
}

/// Before the process ends. On Linux closing the device is enough.
pub fn end() {
    // The program may end while another thread is in here.
    if cfg!(windows)
        && let Ok(mut s) = STATE.try_lock()
        && s.asked != [0; 2]
        && !s.all.is_empty()
    {
        s.asked = [0; 2];
        s.tell();
        // The thread that speaks to controllers looks every 50 ms.
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[cfg(windows)]
mod motors {
    use super::Strength;
    use gilrs::ff::{BaseEffect, BaseEffectType, Effect, EffectBuilder, Repeat, Replay, Ticks};
    use gilrs::{GamepadId, Gilrs};

    /// One effect for each motor. They run all the time, and their gain is how strongly.
    pub struct Motors([Effect; 2]);

    impl Motors {
        /// `None` for a controller without motors.
        pub fn of(g: &mut Gilrs, id: GamepadId) -> Option<Motors> {
            if !g.gamepad(id).is_ff_supported() {
                return None;
            }
            let mut start = |kind| {
                let scheduling = Replay { play_for: Ticks::from_ms(1000), ..Default::default() };
                let effect = EffectBuilder::new()
                    .add_effect(BaseEffect { kind, scheduling, ..Default::default() })
                    .repeat(Repeat::Infinitely)
                    .gain(0.0)
                    .gamepads(&[id])
                    .finish(g)
                    .and_then(|e| e.play().map(|()| e));
                effect.map_err(|e| eprintln!("note: the controller does not vibrate: {e}")).ok()
            };
            let magnitude = u16::MAX;
            Some(Motors([start(BaseEffectType::Weak { magnitude })?, start(BaseEffectType::Strong { magnitude })?]))
        }
        pub fn run(&self, [light, heavy]: Strength) {
            for (e, gain) in self.0.iter().zip([(light != 0) as u8 as f32, heavy as f32 / 255.0]) {
                // Fails only when the controllers' thread is gone.
                let _ = e.set_gain(gain);
            }
        }
    }
}

/// `gilrs` only lets controllers vibrate that can do more than that, and the one that Steam makes cannot. It stands
/// before every other one on a Steam Deck.
#[cfg(unix)]
mod motors {
    use super::Strength;
    use gilrs::{GamepadId, Gilrs};
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{Receiver, Sender, channel};

    const EV_FF: u16 = 0x15;
    const FF_RUMBLE: u16 = 0x50;
    /// `EVIOCSFF`: gives a device an effect, or changes it.
    const SET_EFFECT: u32 = 0x4030_4580;
    /// How long the motors run when nothing more is said, in milliseconds.
    const LONGEST: u16 = 3000;

    /// `struct ff_effect` of Linux on 64-bit computers, with the part for motors.
    #[repr(C, align(8))]
    struct Effect {
        kind: u16,
        id: i16,
        direction: u16,
        trigger: [u16; 2],
        length: u16,
        delay: u16,
        gap: u16,
        strong: u16,
        weak: u16,
        rest: [u16; 14],
    }
    const _: () = assert!(size_of::<Effect>() == 48);

    /// Speaks to the thread that owns the device. A device can take its time to answer, and the program must not wait.
    pub struct Motors(Sender<Strength>);

    impl Motors {
        /// `None` for a controller without motors.
        pub fn of(g: &mut Gilrs, id: GamepadId) -> Option<Motors> {
            let pad = g.gamepad(id);
            let device = find(Path::new("/sys/class/input"), pad.os_name(), [pad.vendor_id()?, pad.product_id()?])?;
            let file = File::options().write(true).open(&device);
            let file = file.map_err(|e| eprintln!("note: the controller does not vibrate: {}: {e}", device.display()));
            let (to, from) = channel();
            let file = file.ok()?;
            std::thread::Builder::new().name("rumble".into()).spawn(move || serve(file, from)).ok()?;
            Some(Motors(to))
        }
        pub fn run(&self, s: Strength) {
            // Nobody listens any more once the device failed.
            let _ = self.0.send(s);
        }
    }

    fn serve(mut file: File, from: Receiver<Strength>) {
        let mut id = -1;
        while let Ok(mut s) = from.recv() {
            // Only the newest counts.
            while let Ok(newer) = from.try_recv() {
                s = newer;
            }
            if let Err(e) = play(&mut file, &mut id, s) {
                return eprintln!("note: the controller does not vibrate any more: {e}");
            }
        }
    }

    fn play(file: &mut File, id: &mut i16, [light, heavy]: Strength) -> std::io::Result<()> {
        let mut e = Effect {
            kind: FF_RUMBLE,
            id: *id,
            direction: 0,
            trigger: [0; 2],
            length: LONGEST,
            delay: 0,
            gap: 0,
            strong: heavy as u16 * 257,
            weak: if light != 0 { u16::MAX } else { 0 },
            rest: [0; 14],
        };
        // SAFETY: `e` has the size and layout that this request reads and writes, and lives until it is done.
        if unsafe { libc::ioctl(file.as_raw_fd(), SET_EFFECT as _, &mut e) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        *id = e.id;
        // `struct input_event`: a time that is not read, kind, code and value.
        let mut event = [0; 24];
        event[16..18].copy_from_slice(&EV_FF.to_ne_bytes());
        event[18..20].copy_from_slice(&e.id.to_ne_bytes());
        event[20..].copy_from_slice(&1i32.to_ne_bytes());
        file.write_all(&event)
    }

    /// The device file of a controller with motors.
    fn find(devices: &Path, name: &str, ids: [u16; 2]) -> Option<PathBuf> {
        std::fs::read_dir(devices).ok()?.flatten().find_map(|e| {
            let file = e.file_name();
            if !file.to_str()?.starts_with("event") {
                return None;
            }
            let read = |what: &str| std::fs::read_to_string(e.path().join("device").join(what)).unwrap_or_default();
            let is = |what: &str, n: u16| u16::from_str_radix(read(what).trim(), 16) == Ok(n);
            let same = read("name").trim() == name.trim() && is("id/vendor", ids[0]) && is("id/product", ids[1]);
            (same && has_motors(&read("capabilities/ff"))).then(|| Path::new("/dev/input").join(file))
        })
    }
    /// From numbers of 64 bits, the highest first.
    fn has_motors(effects: &str) -> bool {
        let bit = FF_RUMBLE as usize;
        let word = effects.split_whitespace().rev().nth(bit / 64);
        word.and_then(|w| u64::from_str_radix(w, 16).ok()).is_some_and(|w| w >> (bit % 64) & 1 != 0)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn finds_the_device_with_motors() {
            assert!(has_motors("10000 0\n") && has_motors("107030000 0"));
            assert!(!has_motors("0") && !has_motors("") && !has_motors("10000"));
            let top = std::env::temp_dir().join(format!("mech-rumble-{}", std::process::id()));
            for (n, name, effects) in [(3, "Pad 0", "0"), (4, "Pad 1", "10000 0"), (5, "Pad 2", "10000 0")] {
                let d = top.join(format!("event{n}/device"));
                std::fs::create_dir_all(d.join("id")).unwrap();
                std::fs::create_dir_all(d.join("capabilities")).unwrap();
                for (f, text) in
                    [("name", name), ("id/vendor", "28de"), ("id/product", "11ff"), ("capabilities/ff", effects)]
                {
                    std::fs::write(d.join(f), format!("{text}\n")).unwrap();
                }
            }
            let ids = [0x28de, 0x11ff];
            assert_eq!(find(&top, "Pad 2", ids), Some("/dev/input/event5".into()));
            assert_eq!(find(&top, "Pad 0", ids), None);
            assert_eq!(find(&top, "Pad 1", [0x28de, 1]), None);
            std::fs::remove_dir_all(&top).unwrap();
        }
    }
}
