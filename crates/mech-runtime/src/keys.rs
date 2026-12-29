//! Which keys and mouse buttons stand for which buttons of the controller: `keys.toml` in the data folder.

use crate::input::{NAMES, STICKS};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use winit::event::MouseButton;
use winit::keyboard::KeyCode;

/// A button by its bit, or a stick by its place in `Pad::sticks` and how it is pushed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Does {
    Button(u16),
    Stick(usize, u8),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Key {
    Board(KeyCode),
    Mouse(MouseButton),
    WheelUp,
    WheelDown,
}
pub struct Keys {
    all: BTreeMap<Key, Does>,
    /// With their names, in the order of the file.
    names: Vec<(Does, Key, String)>,
}

/// Letters that keys turned out to have, where the system cannot be asked.
#[cfg(not(windows))]
static LETTERS: std::sync::Mutex<BTreeMap<KeyCode, String>> = std::sync::Mutex::new(BTreeMap::new());
/// What a key wrote when it was pressed. True if that is new.
#[cfg(not(windows))]
pub fn wrote(key: KeyCode, text: &str) -> bool {
    let text = text.to_uppercase();
    let good = text.chars().count() == 1 && text.chars().all(char::is_alphanumeric);
    good && LETTERS.lock().unwrap().insert(key, text.clone()) != Some(text)
}
/// The letter that is printed on a key of this keyboard, if the system knows it.
fn letter(key: KeyCode) -> Option<String> {
    #[cfg(not(windows))]
    return LETTERS.lock().unwrap().get(&key).cloned();
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_CHAR, MAPVK_VSC_TO_VK_EX, MapVirtualKeyW};
        use winit::platform::scancode::PhysicalKeyExtScancode;
        let code = winit::keyboard::PhysicalKey::Code(key).to_scancode()?;
        // SAFETY: plain questions with numbers.
        let c = unsafe { MapVirtualKeyW(MapVirtualKeyW(code, MAPVK_VSC_TO_VK_EX), MAPVK_VK_TO_CHAR) };
        // The highest bit is for accents that wait for a letter.
        char::from_u32(c & 0xffff).filter(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string())
    }
}

/// Names in the file. Letters stand for places on a QWERTY keyboard, so that W A S D is Z Q S D on an AZERTY one.
fn key(name: &str) -> Option<Key> {
    use KeyCode as K;
    use MouseButton as M;
    const LETTERS: [KeyCode; 26] = [
        K::KeyA,
        K::KeyB,
        K::KeyC,
        K::KeyD,
        K::KeyE,
        K::KeyF,
        K::KeyG,
        K::KeyH,
        K::KeyI,
        K::KeyJ,
        K::KeyK,
        K::KeyL,
        K::KeyM,
        K::KeyN,
        K::KeyO,
        K::KeyP,
        K::KeyQ,
        K::KeyR,
        K::KeyS,
        K::KeyT,
        K::KeyU,
        K::KeyV,
        K::KeyW,
        K::KeyX,
        K::KeyY,
        K::KeyZ,
    ];
    const DIGITS: [KeyCode; 10] =
        [K::Digit0, K::Digit1, K::Digit2, K::Digit3, K::Digit4, K::Digit5, K::Digit6, K::Digit7, K::Digit8, K::Digit9];
    const OTHERS: [(&str, Key); 36] = [
        ("Space", Key::Board(K::Space)),
        ("Enter", Key::Board(K::Enter)),
        ("Escape", Key::Board(K::Escape)),
        ("Backspace", Key::Board(K::Backspace)),
        ("Tab", Key::Board(K::Tab)),
        ("CapsLock", Key::Board(K::CapsLock)),
        ("ShiftLeft", Key::Board(K::ShiftLeft)),
        ("ShiftRight", Key::Board(K::ShiftRight)),
        ("CtrlLeft", Key::Board(K::ControlLeft)),
        ("CtrlRight", Key::Board(K::ControlRight)),
        ("AltLeft", Key::Board(K::AltLeft)),
        ("AltRight", Key::Board(K::AltRight)),
        ("Up", Key::Board(K::ArrowUp)),
        ("Down", Key::Board(K::ArrowDown)),
        ("Left", Key::Board(K::ArrowLeft)),
        ("Right", Key::Board(K::ArrowRight)),
        ("Insert", Key::Board(K::Insert)),
        ("Delete", Key::Board(K::Delete)),
        ("Home", Key::Board(K::Home)),
        ("End", Key::Board(K::End)),
        ("PageUp", Key::Board(K::PageUp)),
        ("PageDown", Key::Board(K::PageDown)),
        ("Comma", Key::Board(K::Comma)),
        ("Period", Key::Board(K::Period)),
        ("Slash", Key::Board(K::Slash)),
        ("Semicolon", Key::Board(K::Semicolon)),
        ("Quote", Key::Board(K::Quote)),
        ("Backquote", Key::Board(K::Backquote)),
        ("IntlBackslash", Key::Board(K::IntlBackslash)),
        ("MouseLeft", Key::Mouse(M::Left)),
        ("MouseRight", Key::Mouse(M::Right)),
        ("MouseMiddle", Key::Mouse(M::Middle)),
        ("MouseBack", Key::Mouse(M::Back)),
        ("MouseForward", Key::Mouse(M::Forward)),
        ("WheelUp", Key::WheelUp),
        ("WheelDown", Key::WheelDown),
    ];
    match name.as_bytes() {
        [c] if c.is_ascii_alphabetic() => Some(Key::Board(LETTERS[(c.to_ascii_uppercase() - b'A') as usize])),
        [c] if c.is_ascii_digit() => Some(Key::Board(DIGITS[(c - b'0') as usize])),
        _ => OTHERS.iter().find(|o| o.0.eq_ignore_ascii_case(name)).map(|o| o.1),
    }
}
/// A button like `cross`, or a stick like `lx-`.
fn does(name: &str) -> Option<Does> {
    let button = NAMES.iter().find(|n| n.0 == name).map(|n| Does::Button(n.1));
    button.or_else(|| {
        let stick = STICKS.iter().position(|s| name.strip_suffix(['-', '+']) == Some(s))?;
        Some(Does::Stick(stick, if name.ends_with('-') { 0 } else { 255 }))
    })
}

const FIRST: &str = "\
# Keys and mouse buttons in the game. A line has a button of the controller and what stands for it, one or more names.
# Letters are places on a QWERTY keyboard: W A S D are the same keys as Z Q S D on an AZERTY one.
# Other names: Space Enter Escape Backspace Tab CapsLock ShiftLeft ShiftRight CtrlLeft CtrlRight AltLeft AltRight Up Down
# Left Right Insert Delete Home End PageUp PageDown Comma Period Slash Semicolon Quote Backquote IntlBackslash
# MouseLeft MouseRight MouseMiddle MouseBack MouseForward WheelUp WheelDown
# In menus, the left mouse button is always Cross, the right one Circle, and the wheel goes up and down.
# Delete this file to get the first one back. It is read when the game starts.
\"ly-\" = \"W\"
\"ly+\" = \"S\"
\"lx-\" = \"A\"
\"lx+\" = \"D\"
\"ry-\" = \"I\"
\"ry+\" = \"K\"
\"rx-\" = \"J\"
\"rx+\" = \"L\"
cross = \"Space X\"
circle = \"C Escape\"
square = \"Z\"
triangle = \"V\"
l1 = \"Q MouseLeft\"
r1 = \"E MouseRight\"
l2 = \"1 ShiftLeft\"
r2 = \"3 MouseBack\"
l3 = \"F MouseForward\"
r3 = \"G MouseMiddle\"
start = \"Enter\"
select = \"Backspace Tab\"
up = \"Up\"
right = \"Right\"
down = \"Down\"
left = \"Left\"
";

/// The player's file, which is made if there is none.
pub fn file(data: &Path) -> std::io::Result<PathBuf> {
    let file = data.join("keys.toml");
    if !file.exists() {
        std::fs::create_dir_all(data)?;
        std::fs::write(&file, FIRST)?;
    }
    Ok(file)
}

impl Keys {
    /// Lines that make no sense lose only themselves, and are named.
    fn parse(text: &str) -> Keys {
        let (mut all, mut order) = (BTreeMap::new(), Vec::new());
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let Some((what, names)) = line.split_once('=') else {
                eprintln!("note: keys.toml: {line}");
                continue;
            };
            let bare = |s: &str| s.trim().trim_matches('"').to_string();
            let Some(does) = does(&bare(what).to_ascii_lowercase()) else {
                eprintln!("note: keys.toml: no button is called {}", what.trim());
                continue;
            };
            for name in bare(names).split_whitespace() {
                match key(name) {
                    Some(k) => {
                        all.insert(k, does);
                        order.push((does, k, name.to_string()));
                    }
                    None => eprintln!("note: keys.toml: no key is called {name}"),
                }
            }
        }
        // A key that stands there twice does what comes last.
        order.retain(|(does, k, _)| all.get(k) == Some(does));
        Keys { all, names: order }
    }
    /// The name of the key for a button or a push of a stick, for pictures of it. Parts of the mouse come first.
    pub fn name_of(&self, name: &str) -> Option<String> {
        let does = does(name)?;
        let mut keys = self.names.iter().filter(|n| n.0 == does);
        let mouse = keys.clone().find(|n| matches!(n.1, Key::Mouse(_)));
        let (_, key, name) = mouse.or_else(|| keys.next())?;
        match key {
            // Digits are always written so, also where they need Shift.
            Key::Board(k) if name.len() == 1 && !name.as_bytes()[0].is_ascii_digit() => {
                letter(*k).or(Some(name.to_uppercase()))
            }
            _ => Some(name.clone()),
        }
    }
    pub fn load(data: &Path) -> Keys {
        let text = file(data).and_then(std::fs::read_to_string);
        Keys::parse(&text.unwrap_or_else(|e| {
            eprintln!("note: keys.toml: {e}");
            FIRST.into()
        }))
    }
    /// What a key does, in a mission or in a menu.
    pub fn of(&self, key: Key, mission: bool) -> Option<Does> {
        let button = |name| does(name);
        match key {
            _ if mission => self.all.get(&key).copied(),
            Key::Mouse(MouseButton::Left) => button("cross"),
            Key::Mouse(MouseButton::Right) => button("circle"),
            Key::WheelUp => button("up"),
            Key::WheelDown => button("down"),
            _ => self.all.get(&key).copied(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_file_has_every_button_and_no_key_twice() {
        let k = Keys::parse(FIRST);
        let names: usize = FIRST
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| l.split_once('=').unwrap().1.trim().trim_matches('"').split(' ').count())
            .sum();
        assert_eq!(k.all.len(), names, "a key stands there twice or is not known");
        for (name, bit) in NAMES {
            assert!(k.all.values().any(|d| *d == Does::Button(bit)), "{name}");
        }
        for n in 0..4 {
            assert!([0, 255].iter().all(|v| k.all.values().any(|d| *d == Does::Stick(n, *v))));
        }
    }

    #[test]
    fn buttons_have_names_of_keys() {
        let k = Keys::parse(FIRST);
        let name = |n| k.name_of(n).unwrap();
        assert_eq!([name("cross"), name("l1"), name("up")], ["Space", "MouseLeft", "Up"]);
        assert_eq!(name("ly-").chars().count(), 1);
        assert_eq!(Keys::parse("cross = \"X\"\ncircle = \"X\"").name_of("cross"), None);
    }

    #[test]
    fn a_bad_line_loses_only_itself() {
        let k = Keys::parse("cross = \"Nothing mouseleft\"\nfire = \"A\"\noops\nR1=e\n\"rx+\" = \"7\"");
        assert_eq!(k.all.len(), 3);
        assert_eq!(k.of(Key::Mouse(MouseButton::Left), true), Some(Does::Button(6)));
        assert_eq!(k.of(Key::Board(KeyCode::KeyE), false), Some(Does::Button(3)));
        assert_eq!(k.of(Key::Board(KeyCode::Digit7), true), Some(Does::Stick(0, 255)));
        assert_eq!(k.of(Key::WheelUp, true), None);
        assert_eq!(k.of(Key::WheelUp, false), Some(Does::Button(12)));
    }
}
