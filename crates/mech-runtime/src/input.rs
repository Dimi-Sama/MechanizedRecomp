//! Host input: keyboard and gamepads, merged into the program's first controller.

use crate::hle::io::{PAD, Pad};
use crate::hle::{choose, osk};
#[cfg(feature = "desktop")]
use crate::icons::{self, Look};
#[cfg(feature = "desktop")]
use crate::keys::{Does, Key, Keys};
use crate::{aim, leave, menu, rumble, search, thread};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
#[cfg(feature = "desktop")]
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

/// Bits of `Pad::buttons`.
pub const NAMES: [(&str, u16); 16] = [
    ("l2", 0),
    ("r2", 1),
    ("l1", 2),
    ("r1", 3),
    ("triangle", 4),
    ("circle", 5),
    ("cross", 6),
    ("square", 7),
    ("select", 8),
    ("l3", 9),
    ("r3", 10),
    ("start", 11),
    ("up", 12),
    ("right", 13),
    ("down", 14),
    ("left", 15),
];

/// Names of `Pad::sticks`.
pub const STICKS: [&str; 4] = ["rx", "ry", "lx", "ly"];

/// The game has a mission on the screen and not a menu, as far as it says.
pub static MISSION: AtomicBool = AtomicBool::new(false);

const MIDDLE: Pad = Pad { buttons: 0, sticks: [128; 4] };
/// Keyboard and mouse, gamepad, and `MECH_INPUT`.
static SOURCES: Mutex<[Pad; 3]> = Mutex::new([MIDDLE; 3]);

/// All of them as one.
fn merge<'a>(pads: impl IntoIterator<Item = &'a Pad>) -> Pad {
    let mut all = MIDDLE;
    for p in pads {
        all.buttons |= p.buttons;
        for (a, v) in all.sticks.iter_mut().zip(p.sticks) {
            // The source that pushes a stick furthest wins.
            if v.abs_diff(128) > a.abs_diff(128) {
                *a = v;
            }
        }
    }
    all
}

fn update(n: usize, change: impl FnOnce(&mut Pad)) {
    let mut s = SOURCES.lock().unwrap();
    change(&mut s[n]);
    let all = merge(s.iter());
    let leaving = leave::asking();
    let choosing = choose::open();
    let typing = osk::open();
    let changing = menu::open();
    let entry = match () {
        _ if leaving => leave::pressed,
        _ if choosing => choose::pressed,
        _ if typing => osk::pressed,
        _ => menu::pressed,
    };
    *PAD.lock().unwrap() = HELD.lock().unwrap().filter(all, leaving || choosing || typing || changing, entry);
}

/// True while something of ours lies over the picture and has the buttons.
pub fn covered() -> bool {
    leave::asking() || choose::open() || osk::open() || menu::open()
}
/// What the program sees when it asks.
pub fn seen() -> Pad {
    let mut p = *PAD.lock().unwrap();
    if covered() {
        aim::forget();
        return p;
    }
    let turn = aim::stick();
    // A thumb on the stick comes first, but a stick that only rests a little beside its middle does not count.
    if turn != [128; 2] && p.sticks[..2].iter().all(|v| v.abs_diff(128) < 40) {
        p.sticks[..2].copy_from_slice(&turn);
    }
    p
}

/// The buttons that are down now, also those that the program does not see.
pub fn down() -> u16 {
    HELD.lock().unwrap().down
}
/// All controllers and keys as one, also what the program does not see.
pub fn all() -> Pad {
    merge(SOURCES.lock().unwrap().iter())
}

/// Which buttons are down, and which of them the program must not see.
struct Held {
    down: u16,
    hidden: u16,
}
static HELD: Mutex<Held> = Mutex::new(Held { down: 0, hidden: 0 });
impl Held {
    /// What the program sees of `all`. While text is entered that is nothing, and buttons that go down are for the entry.
    /// What is still down when it ends stays hidden until it is let go.
    fn filter(&mut self, all: Pad, entering: bool, entry: impl FnOnce(u16)) -> Pad {
        const FPS_BUTTONS: u16 = (1 << 8) | (1 << 10);
        let new = all.buttons & !self.down;
        let chord = |b: u16| !entering && new & b != 0 && all.buttons & b == b;
        let (fps_chord, menu_chord) = (chord(FPS_BUTTONS), chord(menu::CHORD));
        self.down = all.buttons;
        self.hidden = if entering { all.buttons } else { all.buttons & self.hidden };
        if fps_chord {
            crate::fps::cycle();
            self.hidden |= FPS_BUTTONS;
        }
        if menu_chord {
            menu::toggle();
            self.hidden = all.buttons;
            return MIDDLE;
        }
        if entering {
            if new != 0 {
                entry(new);
            }
            return MIDDLE;
        }
        Pad { buttons: all.buttons & !self.hidden, ..all }
    }
}

/// Which keys are down, and what each of them did then.
#[cfg(feature = "desktop")]
static KEYS_HELD: Mutex<Vec<(Key, Does)>> = Mutex::new(Vec::new());
/// A key or mouse button went down or up.
#[cfg(feature = "desktop")]
pub fn key(key: Key, down: bool) {
    let mut held = KEYS_HELD.lock().unwrap();
    // What it did when it went down is what ends, also when a mission has begun since.
    let before = held.iter().position(|h| h.0 == key).map(|n| held.swap_remove(n).1);
    let Some(does) = before.or_else(|| keys().of(key, MISSION.load(Relaxed))) else { return };
    if down {
        icons::touched(Look::Keyboard);
        held.push((key, does));
    } else if held.iter().any(|h| h.1 == does) {
        // Another key for the same is still down.
        return;
    }
    update(0, |p| match does {
        Does::Button(bit) if down => p.buttons |= 1 << bit,
        Does::Button(bit) => p.buttons &= !(1 << bit),
        Does::Stick(n, v) if down => p.sticks[n] = v,
        Does::Stick(n, v) if p.sticks[n] == v => p.sticks[n] = 128,
        Does::Stick(..) => {}
    });
}
#[cfg(feature = "desktop")]
static KEYS: std::sync::OnceLock<Keys> = std::sync::OnceLock::new();
#[cfg(feature = "desktop")]
/// The key that a button or a push of a stick has, by its name on this keyboard.
#[cfg(feature = "desktop")]
pub fn key_of(name: &str) -> Option<String> {
    keys().name_of(name)
}
#[cfg(feature = "desktop")]
fn keys() -> &'static Keys {
    KEYS.get_or_init(|| Keys::load(crate::vfs::data()))
}
/// One step of the wheel. The program would miss a button that is let go at once.
#[cfg(feature = "desktop")]
pub fn wheel(up: bool) {
    static STEPS: std::sync::LazyLock<std::sync::mpsc::Sender<bool>> = std::sync::LazyLock::new(|| {
        let (to, from) = std::sync::mpsc::channel();
        let press = move || {
            for up in from {
                let k = if up { Key::WheelUp } else { Key::WheelDown };
                key(k, true);
                std::thread::sleep(Duration::from_millis(50));
                key(k, false);
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        std::thread::Builder::new().name("wheel".into()).spawn(press).expect("host thread");
        to
    });
    let _ = STEPS.send(up);
}

/// Bits for names like `up+cross`; sticks as `lx-`, `lx+`, `ly-`, ... for a full push.
fn parse(names: &str) -> Pad {
    let mut pad = MIDDLE;
    for name in names.split('&').flat_map(|n| if n.ends_with('+') { vec![n] } else { n.split('+').collect() }) {
        let stick = STICKS.iter().position(|s| name.starts_with(s));
        if let Some(n) = NAMES.iter().find(|n| n.0 == name) {
            pad.buttons |= 1 << n.1;
        } else if let Some(n) = stick {
            pad.sticks[n] = if name.ends_with('-') { 0 } else { 255 };
        } else {
            eprintln!("no button is called {name}");
        }
    }
    pad
}
fn press(names: &str, time: f64) {
    let pad = parse(names);
    update(2, |p| *p = pad);
    std::thread::sleep(Duration::from_secs_f64(time.clamp(0.0, 600.0)));
    update(2, |p| *p = MIDDLE);
}

/// `MECH_INPUT="12.5:cross 14:start+up"` presses buttons at these seconds, for runs that nobody watches.
fn script(text: &str) {
    for part in text.split_whitespace() {
        let Some((at, names)) = part.split_once(':') else { continue };
        let Ok(at) = at.parse::<f64>() else { continue };
        std::thread::sleep(Duration::from_secs_f64(at.max(0.0)).saturating_sub(thread::since_boot()));
        press(names, 0.12);
    }
}

/// `MECH_CONTROL=file` follows a file while it grows. Lines: `press cross 0.2`, `wait 1`, `pictures 60`,
/// `say name` (prints the time and the number of pictures), `shot name.png`, `text name`,
/// `frame folder` (records a frame), `state` (says where all threads are),
/// `samples folder 2` (for two seconds, keeps states of SPU programs for `spu_replay`), `refresh 120` (vertical blanks per second),
/// `rate 60` (flips at once, but at most so many per second; 0 for flips at vertical blanks), `quit`.
/// For tests, `find 123` lists where the number is in memory, and once more with another number which of these places changed to
/// it (`find less`: which went down; `find new` starts over); `hold 500` keeps them at a number until `hold nothing`.
fn follow(path: &str) {
    let mut done = 0;
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let whole = text.rfind('\n').map_or(0, |n| n + 1);
        for line in text.get(done..whole).unwrap_or_default().lines() {
            let words: Vec<&str> = line.split_whitespace().collect();
            let number = |n: usize, or: f64| words.get(n).and_then(|w| w.parse().ok()).unwrap_or(or);
            match words[..] {
                ["press", names, ..] => {
                    press(names, number(2, 0.12));
                    std::thread::sleep(Duration::from_millis(80));
                }
                // Holds a stick: `stick rx 150 0.5`, or `both` ways of the right one.
                ["stick", name, ..] => {
                    let held = |s: &str| s == name || (name == "both" && s.starts_with('r'));
                    let set = |v: u8| {
                        let ways = (0..4).filter(|n| held(STICKS[*n]));
                        ways.for_each(|n| update(2, |p| p.sticks[n] = v));
                    };
                    set(number(2, 128.0) as u8);
                    std::thread::sleep(Duration::from_secs_f64(number(3, 1.0).clamp(0.0, 600.0)));
                    set(128);
                }
                // Whose buttons the game shows: `buttons xbox`.
                #[cfg(feature = "desktop")]
                ["buttons", name] => icons::choose(name),
                // As if the mouse moved: counts to the right and down, in so many steps of 8 ms.
                #[cfg(feature = "desktop")]
                ["mouse", ..] => {
                    let steps = number(3, 25.0).max(1.0);
                    for _ in 0..steps as u32 {
                        aim::moved([number(1, 0.0) / steps, number(2, 0.0) / steps]);
                        std::thread::sleep(Duration::from_millis(8));
                    }
                }
                ["wait", ..] => std::thread::sleep(Duration::from_secs_f64(number(1, 1.0).clamp(0.0, 600.0))),
                // Steadier than a time when the computer is busy.
                ["pictures", n] => {
                    let flips = || crate::hle::gcm::FLIPS.load(std::sync::atomic::Ordering::Relaxed);
                    let end = flips() + n.parse().unwrap_or(0);
                    while flips() < end {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                ["say", what] => eprintln!(
                    "{what}: {:.3} s, {} pictures, {}",
                    thread::since_boot().as_secs_f64(),
                    crate::hle::gcm::FLIPS.load(std::sync::atomic::Ordering::Relaxed),
                    if MISSION.load(std::sync::atomic::Ordering::Relaxed) { "mission" } else { "menu" }
                ),
                ["shot", name] => mech_video::ask_picture(name.into()),
                ["frame", folder] => mech_video::ask_record(folder.into()),
                ["text", text] => {
                    osk::typed(text);
                    osk::finish(0);
                }
                ["rate", ..] => crate::hle::gcm::LIMIT
                    .store(number(1, 0.0).clamp(0.0, 1000.0) as u64, std::sync::atomic::Ordering::Relaxed),
                ["fps", mode] => crate::fps::set(mode),
                ["size", w, h, ..] => {
                    let size = crate::screen::parse_size(&format!("{w}x{h}"));
                    let q = mech_video::quality();
                    mech_video::set_quality(mech_video::Quality { picture: size.unwrap_or(q.picture), ..q });
                    #[cfg(feature = "desktop")]
                    icons::resized();
                }
                ["shadows", ..] => mech_video::set_quality(mech_video::Quality {
                    shadows: number(1, 100.0).clamp(25.0, 400.0) as u32,
                    ..mech_video::quality()
                }),
                ["refresh", ..] => crate::hle::gcm::REFRESH.store(
                    (number(1, 59.94).clamp(10.0, 1000.0) * 1000.0) as u64,
                    std::sync::atomic::Ordering::Relaxed,
                ),
                ["samples", folder, ..] => {
                    use mech_codegen::spu::sample;
                    let r = sample::start(folder.into());
                    std::thread::sleep(Duration::from_secs_f64(number(2, 2.0).clamp(0.0, 60.0)));
                    if let Err(e) = r.and_then(|()| sample::stop()) {
                        eprintln!("MECH_CONTROL: {folder}: {e}");
                    }
                }
                // Rounds, seconds: takes turns with and without the parts of SPU programs that are done natively, or with
                // `record` after that, the recording thread, or with `copies`, copies of depth that last, and says how long a picture takes: the middle one of all
                // rounds, and between which times half of them are. Other programs disturb some rounds.
                ["turns", ..] => {
                    use std::sync::atomic::Ordering;
                    let what = match words.get(3) {
                        Some(&"record") => &mech_video::record::APART,
                        Some(&"copies") => &mech_video::COPIES_LAST,
                        _ => &crate::spu::NATIVE,
                    };
                    let flips = || crate::hle::gcm::FLIPS.load(Ordering::Relaxed);
                    let mut all = [const { Vec::new() }; 2];
                    for n in 0..number(1, 8.0) as usize * 2 {
                        // Neither is always the first of a pair.
                        let native = n % 4 == 1 || n % 4 == 2;
                        what.store(native, Ordering::Relaxed);
                        std::thread::sleep(Duration::from_millis(200));
                        let (start, before) = (std::time::Instant::now(), flips());
                        std::thread::sleep(Duration::from_secs_f64(number(2, 1.0).clamp(0.1, 60.0)));
                        let time = start.elapsed().as_secs_f64() * 1e3;
                        all[native as usize].push(time / (flips() - before).max(1) as f64);
                    }
                    what.store(true, Ordering::Relaxed);
                    let [without, with] = all.map(|mut ms: Vec<f64>| {
                        ms.sort_by(f64::total_cmp);
                        let part = |n: usize| ms.get(ms.len() * n / 4).copied().unwrap_or_default();
                        format!("{:.2} ms ({:.2} to {:.2})", part(2), part(1), part(3))
                    });
                    eprintln!("turns: a picture takes {without} without, {with} with");
                }
                ["native", on] => crate::spu::NATIVE.store(on != "0", std::sync::atomic::Ordering::Relaxed),
                ["copies", on] => mech_video::COPIES_LAST.store(on != "0", std::sync::atomic::Ordering::Relaxed),
                ["record", on] => {
                    mech_video::record::APART.store(on != "0", std::sync::atomic::Ordering::Relaxed);
                }
                // Where every thread is, without stopping.
                ["state"] => crate::hle::describe(),
                ["find", "new"] => search::forget(),
                ["find", "less"] => search::less(),
                ["find", n] => search::find(n.parse().unwrap_or(0)),
                ["hold", "nothing"] => search::let_go(),
                ["hold", n] => search::hold(n.parse().unwrap_or(0)),
                ["rumble", light, heavy] => rumble::set([light, heavy].map(|n| n.parse().unwrap_or(0))),
                ["quit"] => crate::exit_process(0),
                _ => eprintln!("MECH_CONTROL: {line}"),
            }
        }
        done = whole.max(done);
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[cfg(all(unix, not(mech_ps5), feature = "desktop"))]
fn gamepads() {
    let mut g = match gilrs::Gilrs::new() {
        Ok(g) => g,
        Err(e) => return eprintln!("note: no gamepads: {e}"),
    };
    // Each by itself, so that one which lies on the table does not let go what is held on another.
    let mut all: Vec<(gilrs::GamepadId, Pad)> = Vec::new();
    let first = g.gamepads().next().map(|(_, p)| icons::of_maker(p.vendor_id()));
    icons::touched(first.unwrap_or(Look::Keyboard));
    loop {
        let Some(e) = g.next_event_blocking(None) else { continue };
        use gilrs::{Axis, Button as B};
        let pad = g.gamepad(e.id);
        let on = [
            (B::LeftTrigger, 2),
            (B::RightTrigger, 3),
            (B::North, 4),
            (B::East, 5),
            (B::South, 6),
            (B::West, 7),
            (B::Select, 8),
            (B::LeftThumb, 9),
            (B::RightThumb, 10),
            (B::Start, 11),
            (B::DPadUp, 12),
            (B::DPadRight, 13),
            (B::DPadDown, 14),
            (B::DPadLeft, 15),
        ];
        let mut buttons = on.iter().fold(0, |m, (b, bit)| m | (pad.is_pressed(*b) as u16) << bit);
        // Analog triggers count from a third of their way.
        for (b, bit) in [(B::LeftTrigger2, 0), (B::RightTrigger2, 1)] {
            let deep = pad.button_data(b).is_some_and(|d| d.value() > 0.33);
            buttons |= (deep as u16) << bit;
        }
        let axis = |a, sign: f32| (128.0 + pad.value(a) * sign * 127.5).clamp(0.0, 255.0) as u8;
        let sticks = [
            axis(Axis::RightStickX, 1.0),
            axis(Axis::RightStickY, -1.0),
            axis(Axis::LeftStickX, 1.0),
            axis(Axis::LeftStickY, -1.0),
        ];
        let gone = !pad.is_connected();
        let touched = buttons != 0 || sticks.iter().any(|v| v.abs_diff(128) > 40);
        if gone {
            rumble::gone(e.id);
        } else if touched {
            icons::touched(icons::of_maker(g.gamepad(e.id).vendor_id()));
            rumble::held(&mut g, e.id);
        }
        all.retain(|p| p.0 != e.id);
        if !gone {
            all.push((e.id, Pad { buttons, sticks }));
        }
        update(1, |p| *p = merge(all.iter().map(|p| &p.1)));
    }
}

#[cfg(all(windows, feature = "desktop"))]
fn gamepads() {
    use crate::pads::{self, Event};
    let mut all: Vec<(pads::Id, Pad)> = Vec::new();
    let mut turning = Vec::new();
    icons::touched(Look::Keyboard);
    pads::watch(
        || aim::gyro() > 0,
        |id, e| {
            let s = match e {
                Event::Turns(speed) => {
                    let at = turning.iter().position(|(n, _)| *n == id).unwrap_or_else(|| {
                        turning.push((id, crate::gyro::Turning::new()));
                        turning.len() - 1
                    });
                    turning[at].1.says(speed);
                    return true;
                }
                Event::Is(s) => Some(s),
                Event::Gone => None,
            };
            // Each by itself, so that one which lies on the table does not let go what is held on another.
            let new = !all.iter().any(|p| p.0 == id);
            all.retain(|p| p.0 != id);
            if let Some(s) = s {
                if new || s.buttons != 0 || s.sticks.iter().any(|v| v.abs_diff(128) > 40) {
                    icons::touched(icons::of_maker(s.maker));
                }
                if s.buttons != 0 || s.sticks.iter().any(|v| v.abs_diff(128) > 40) {
                    rumble::held(id);
                }
                all.push((id, Pad { buttons: s.buttons, sticks: s.sticks }));
            } else {
                rumble::gone(id);
                turning.retain(|t| t.0 != id);
            }
            update(1, |p| *p = merge(all.iter().map(|p| &p.1)));
            true
        },
    );
}

/// The controller goes on being heard of from here.
#[cfg(mech_ps5)]
fn gamepads() {
    rumble::follow(|p| update(1, |to| *to = p.unwrap_or(MIDDLE)));
}

/// No key is down any more.
#[cfg(feature = "desktop")]
pub fn let_go() {
    KEYS_HELD.lock().unwrap().clear();
    update(0, |p| *p = MIDDLE);
}

/// Only the first call does something: it can be needed before the program is there.
pub fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(begin);
}
fn begin() {
    let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
        std::thread::Builder::new().name(name.into()).spawn(f).expect("host thread");
    };
    #[cfg(any(mech_ps5, feature = "desktop"))]
    spawn("gamepads", Box::new(gamepads));
    #[cfg(all(unix, feature = "desktop"))]
    spawn("motion sensors", Box::new(crate::gyro::follow));
    spawn("leaving", Box::new(leave::watch));
    if let Ok(text) = std::env::var("MECH_INPUT") {
        spawn("input script", Box::new(move || script(&text)));
    }
    if let Ok(path) = std::env::var("MECH_CONTROL") {
        spawn("control", Box::new(move || follow(&path)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_controller_at_rest_changes_nothing() {
        let used = Pad { buttons: 0x40, sticks: [128, 128, 255, 20] };
        let rests = Pad { buttons: 0, sticks: [129, 127, 128, 130] };
        for both in [[used, rests], [rests, used]] {
            let all = merge(&both);
            assert_eq!((all.buttons, all.sticks[2], all.sticks[3]), (0x40, 255, 20));
        }
        assert_eq!(merge(&[]).sticks, MIDDLE.sticks);
    }

    #[test]
    fn text_entry_takes_the_buttons() {
        let mut h = Held { down: 0, hidden: 0 };
        let mut taken = Vec::new();
        let mut step =
            |buttons, entering| h.filter(Pad { buttons, sticks: [0; 4] }, entering, |b| taken.push(b)).buttons;
        // The button that asked for the entry is still down when it begins.
        assert_eq!(step(0x40, false), 0x40);
        assert_eq!(step(0x40, true), 0);
        assert_eq!(step(0, true), 0);
        assert_eq!(step(0x800, true), 0);
        // The entry is over, and its last button is let go only now.
        assert_eq!(step(0x801, false), 1);
        assert_eq!(step(0, false), 0);
        assert_eq!(step(0x800, false), 0x800);
        assert_eq!(taken, [0x800]);
    }
}
