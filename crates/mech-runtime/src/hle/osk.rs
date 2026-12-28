//! Text entry (`cellOskDialog…`, part of `cellSysutil`).
//!
//! The console draws a keyboard over the game, and so does this. The first controller moves on it and types, or the host
//! keyboard does, with Enter to confirm and Escape to cancel. The game sees no buttons in the meantime.
//!
//! The controller works as on newer consoles: keys that are held repeat, the left stick moves too, and what is needed often
//! has a button of its own, which its key shows.

use super::sysutil::{Speech, speech};
use super::{Call, sysutil::post};
use crate::canvas::{CHOSEN, Canvas, DIM, Hold, KEY, LIGHT, SPECIAL, WHITE};
use crate::{input, mem};
use mech_video::Panel;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const LOADED: u64 = 0x502;
const FINISHED: u64 = 0x503;
const UNLOADED: u64 = 0x504;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Shift {
    Off,
    /// For one letter.
    Once,
    Lock,
}
struct Entry {
    asks: String,
    text: Vec<char>,
    /// Letters before the place where new ones go.
    cursor: usize,
    /// In units of UTF-16.
    limit: usize,
    /// 0 confirmed, 1 cancelled, once it is over.
    result: Option<u32>,
    /// The row, and how far to the right, in halves of a key. A narrow key below a wide one is found again that way.
    row: usize,
    x: usize,
    page: usize,
    shift: Shift,
}
impl Entry {
    fn new(asks: String, text: &str, limit: usize) -> Entry {
        let text: Vec<char> = text.chars().collect();
        // Names begin with a capital.
        let shift = if text.is_empty() { Shift::Once } else { Shift::Off };
        Entry { asks, cursor: text.len(), text, limit, result: None, row: 1, x: 0, page: 0, shift }
    }
    fn length(&self) -> usize {
        self.text.iter().map(|c| c.len_utf16()).sum()
    }
}
static ENTRY: Mutex<Option<Entry>> = Mutex::new(None);

fn read16(at: u32) -> String {
    let mut v = Vec::new();
    while at != 0 && v.len() < 512 {
        match mem::r16(at + v.len() as u32 * 2) {
            0 => break,
            c => v.push(c),
        }
    }
    String::from_utf16_lossy(&v)
}
/// Rows of ten keys: letters as on keyboards of the game's language, signs, letters with accents.
const QWERTY: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl-", "zxcvbnm,.'"];
const QWERTZ: [&str; 4] = ["1234567890", "qwertzuiop", "asdfghjkl-", "yxcvbnm,.'"];
const AZERTY: [&str; 4] = ["1234567890", "azertyuiop", "qsdfghjklm", "wxcvbn,.-'"];
const SIGNS: [&str; 4] = ["1234567890", "!?@#$%&*+=", "-_/\\|:;'\"~", "()[]<>{}^`"];
const ACCENTS: [&str; 4] = ["1234567890", "àâäçèéêëîï", "ôöùûüÿœæñß", "áíóúãõ¿¡«»"];
const PAGES: usize = 3;
fn letters(page: usize) -> [&'static str; 4] {
    match page {
        0 if speech() == Speech::French => AZERTY,
        0 if speech() == Speech::German => QWERTZ,
        0 => QWERTY,
        1 => SIGNS,
        _ => ACCENTS,
    }
}
/// What the key for the next page shows.
const NEXT: [&str; PAGES] = ["#+=", "éàñ", "abc"];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Key {
    Letter(char),
    Shift,
    Page,
    Space,
    Delete,
    Done,
}
/// The last row, with widths in halves of a letter's key.
const SPECIALS: [(Key, usize); 5] =
    [(Key::Shift, 4), (Key::Page, 3), (Key::Space, 6), (Key::Delete, 4), (Key::Done, 3)];
#[cfg(test)]
const WIDTH: usize = 20;
const ROWS: usize = 5;

/// The keys of a row, each with its left edge and width.
fn row(page: usize, n: usize) -> Vec<(Key, usize, usize)> {
    match letters(page).get(n) {
        Some(r) => r.chars().enumerate().map(|(x, c)| (Key::Letter(c), x * 2, 2)).collect(),
        None => {
            let mut x = 0;
            let place = |&(key, w): &(Key, usize)| {
                x += w;
                (key, x - w, w)
            };
            SPECIALS.iter().map(place).collect()
        }
    }
}
fn at(e: &Entry) -> usize {
    row(e.page, e.row).iter().rposition(|k| k.1 <= e.x).unwrap_or(0)
}
fn capital(c: char, shift: Shift) -> char {
    let mut up = c.to_uppercase();
    match (up.next(), up.next()) {
        // Not for letters that would become two.
        (Some(u), None) if shift != Shift::Off => u,
        _ => c,
    }
}

const SIZE: [u32; 2] = [840, 420];
fn draw(e: &Entry) -> Panel {
    let mut c = Canvas::new(SIZE);
    let count = format!("{} / {}", e.length(), e.limit);
    c.write([20, 24], Hold::Left, 22, &e.asks.chars().take(70).collect::<String>(), LIGHT);
    c.write([820, 24], Hold::Right, 18, &count, DIM);
    c.fill([20, 44], [800, 44], KEY);
    // As much before the cursor as fits.
    let wide = |from: usize, to: usize| Canvas::width(26, &e.text[from..to].iter().collect::<String>());
    let start = (0..e.cursor).find(|n| wide(*n, e.cursor) < 740).unwrap_or(e.cursor);
    let end = (start..=e.text.len()).rev().find(|n| wide(start, *n) < 770).unwrap_or(start);
    let before = wide(start, e.cursor);
    c.write([32, 66], Hold::Left, 26, &e.text[start..e.cursor].iter().collect::<String>(), WHITE);
    c.write([32 + before, 66], Hold::Left, 26, &e.text[e.cursor..end.max(e.cursor)].iter().collect::<String>(), WHITE);
    c.fill([32 + before, 52], [2, 28], CHOSEN);
    let words = match speech() {
        Speech::French => ["Espace", "Effacer", "Annuler", "Curseur"],
        Speech::Spanish => ["Espacio", "Borrar", "Cancelar", "Cursor"],
        Speech::German => ["Leertaste", "Löschen", "Abbrechen", "Cursor"],
        Speech::Italian => ["Spazio", "Cancella", "Annulla", "Cursore"],
        Speech::English => ["Space", "Delete", "Cancel", "Cursor"],
    };
    let chosen = at(e);
    for y in 0..ROWS {
        for (n, (key, x, w)) in row(e.page, y).into_iter().enumerate() {
            let here = (e.row, chosen) == (y, n);
            let (x, y, w) = (20 + x as u32 * 40, 98 + y as u32 * 55, w as u32 * 40 - 4);
            let lit = key == Key::Shift && e.shift != Shift::Off;
            let back = match key {
                _ if here => CHOSEN,
                Key::Letter(_) => KEY,
                _ => SPECIAL,
            };
            c.fill([x, y], [w, 51], back);
            if lit {
                c.fill(
                    [x, y + 47],
                    [if e.shift == Shift::Lock { w } else { w / 2 }, 4],
                    if here { WHITE } else { CHOSEN },
                );
            }
            let (color, dim) = if here { (WHITE, WHITE) } else { (LIGHT, DIM) };
            let middle = [x + w / 2, y + 25];
            // The button that does the same, and beside it what it does.
            let mut named = |button: &str, name: &str| {
                c.write([x + 10, middle[1]], Hold::Left, 17, button, dim);
                c.write([x + w - 12, middle[1]], Hold::Right, 21, name, color);
            };
            match key {
                Key::Letter(l) => c.write(middle, Hold::Middle, 29, &capital(l, e.shift).to_string(), color),
                Key::Shift => named("L2", if e.shift == Shift::Lock { "ABC" } else { "Abc" }),
                Key::Page => named("L3", NEXT[e.page]),
                Key::Done => named("R2", "OK"),
                Key::Space | Key::Delete => {
                    let space = key == Key::Space;
                    c.button([x + 20, middle[1]], if space { 0 } else { 3 }, dim);
                    c.write([x + w - 12, middle[1]], Hold::Right, 21, words[!space as usize], color);
                }
            }
        }
    }
    c.write([20, 396], Hold::Left, 19, &format!("L1 / R1   {}", words[3]), LIGHT);
    let left = 820 - Canvas::width(19, words[2]);
    c.write([left, 396], Hold::Left, 19, words[2], LIGHT);
    c.button([left - 20, 396], 1, LIGHT);
    c.panel()
}
fn show(e: &Entry) {
    mech_video::show_panel(Some(draw(e)));
}

pub fn load(c: &mut Call) -> u64 {
    let field = c.arg(2);
    let limit = (mem::r32(field + 8) as usize).min(512);
    let e = Entry::new(read16(mem::r32(field)), &read16(mem::r32(field + 4)), limit);
    eprintln!("the program asks for text: {}", e.asks);
    show(&e);
    *ENTRY.lock().unwrap() = Some(e);
    let repeat = std::thread::Builder::new().name("held keys".into()).spawn(repeat);
    if let Err(e) = repeat {
        eprintln!("note: held keys do not repeat: {e}");
    }
    post(LOADED, 0);
    0
}
pub fn abort(_: &mut Call) -> u64 {
    finish(1);
    0
}
/// (where the result goes: result, length, text)
pub fn unload(c: &mut Call) -> u64 {
    let out = c.arg(0);
    mech_video::show_panel(None);
    if let Some(e) = ENTRY.lock().unwrap().take() {
        let units: Vec<u16> = e.text.iter().collect::<String>().encode_utf16().take(e.limit).collect();
        // There is a result for no text at all, 3, but this program does not know it and waits forever after it. An empty
        // text is confirmed like any other.
        let result = e.result.unwrap_or(2);
        eprintln!("text entry is over: result {result}, {} letters", units.len());
        mem::w32(out, result);
        let at = mem::r32(out + 8);
        if at != 0 && result == 0 {
            for (n, u) in units.iter().chain(&[0]).enumerate().take(mem::r32(out + 4).max(1) as usize) {
                mem::w16(at + n as u32 * 2, *u);
            }
        }
    }
    post(UNLOADED, 0);
    0
}

/// True while text is being typed, so that keys do not press buttons.
pub fn open() -> bool {
    ENTRY.lock().unwrap().as_ref().is_some_and(|e| e.result.is_none())
}
pub fn finish(result: u32) {
    if let Some(e) = ENTRY.lock().unwrap().as_mut().filter(|e| e.result.is_none()) {
        e.result = Some(result);
        mech_video::show_panel(None);
        post(FINISHED, 0);
    }
}
/// Does something with the entry in work, and shows it.
fn change(what: impl FnOnce(&mut Entry)) {
    if let Some(e) = ENTRY.lock().unwrap().as_mut().filter(|e| e.result.is_none()) {
        what(e);
        show(e);
    }
}
pub fn typed(text: &str) {
    change(|e| {
        for c in text.chars().filter(|c| !c.is_control()) {
            if e.length() + c.len_utf16() <= e.limit {
                e.text.insert(e.cursor, c);
                e.cursor += 1;
            }
        }
    });
}
pub fn delete() {
    change(|e| {
        if e.cursor > 0 {
            e.cursor -= 1;
            e.text.remove(e.cursor);
        }
    });
}

const L2: u16 = 1;
const R2: u16 = 1 << 1;
const L1: u16 = 1 << 2;
const R1: u16 = 1 << 3;
const TRIANGLE: u16 = 1 << 4;
const CIRCLE: u16 = 1 << 5;
const CROSS: u16 = 1 << 6;
const SQUARE: u16 = 1 << 7;
const L3: u16 = 1 << 9;
const START: u16 = 1 << 11;
const UP: u16 = 1 << 12;
const RIGHT: u16 = 1 << 13;
const DOWN: u16 = 1 << 14;
const LEFT: u16 = 1 << 15;

/// Buttons of the controller that went down, as in `Pad::buttons`.
pub fn pressed(buttons: u16) {
    let on = |bit: u16| buttons & bit != 0;
    let mut key = None;
    change(|e| {
        e.row = (e.row + on(DOWN) as usize + on(UP) as usize * (ROWS - 1)) % ROWS;
        if on(LEFT) || on(RIGHT) {
            let keys = row(e.page, e.row);
            let n = (at(e) + on(RIGHT) as usize + on(LEFT) as usize * (keys.len() - 1)) % keys.len();
            e.x = keys[n].1;
        }
        e.cursor = (e.cursor + on(R1) as usize).min(e.text.len()).saturating_sub(on(L1) as usize);
        key = Some(row(e.page, e.row)[at(e)].0);
    });
    let Some(key) = key else { return };
    let key = match () {
        _ if on(CROSS) => key,
        _ if on(TRIANGLE) => Key::Space,
        _ if on(SQUARE) => Key::Delete,
        _ if on(L2) => Key::Shift,
        _ if on(L3) => Key::Page,
        _ if on(R2 | START) => Key::Done,
        _ if on(CIRCLE) => return finish(1),
        _ => return,
    };
    match key {
        Key::Letter(c) => {
            let mut shift = Shift::Off;
            change(|e| shift = e.shift);
            typed(capital(c, shift).encode_utf8(&mut [0; 4]));
            change(|e| e.shift = if e.shift == Shift::Once { Shift::Off } else { e.shift });
        }
        Key::Space => typed(" "),
        Key::Delete => delete(),
        Key::Done => finish(0),
        Key::Page => change(|e| e.page = (e.page + 1) % PAGES),
        Key::Shift => change(|e| {
            e.shift = match e.shift {
                Shift::Off => Shift::Once,
                Shift::Once => Shift::Lock,
                Shift::Lock => Shift::Off,
            }
        }),
    }
}

/// Buttons that do their work again while they are held.
const REPEAT: u16 = UP | DOWN | LEFT | RIGHT | SQUARE | L1 | R1;
const WAIT: Duration = Duration::from_millis(380);
const AGAIN: Duration = Duration::from_millis(75);

/// The left stick as buttons for directions: only the stronger of the two, so that nobody slips into another row.
fn stick([_, _, x, y]: [u8; 4]) -> u16 {
    let (x, y) = (x as i32 - 128, y as i32 - 128);
    match () {
        _ if x.abs().max(y.abs()) < 70 => 0,
        _ if x.abs() > y.abs() => {
            if x < 0 {
                LEFT
            } else {
                RIGHT
            }
        }
        _ => {
            if y < 0 {
                UP
            } else {
                DOWN
            }
        }
    }
}
/// What to press now, if these buttons are down. `held` are those from the last look, and when they are due again.
fn due(held: &mut (u16, Instant), down: u16, now: Instant) -> u16 {
    if down != held.0 {
        *held = (down, now + WAIT);
        0
    } else if down != 0 && now >= held.1 {
        held.1 = now + AGAIN;
        down
    } else {
        0
    }
}
/// Runs while text is entered.
fn repeat() {
    let now = Instant::now();
    let (mut buttons, mut pushed) = ((0, now), (0, now));
    // A stick that is still held from the game before does nothing until it was let go.
    let mut free = false;
    while open() {
        std::thread::sleep(Duration::from_millis(8));
        let (pad, now) = (input::all(), Instant::now());
        // The first press of a button comes from elsewhere.
        let again = due(&mut buttons, pad.buttons & REPEAT, now);
        let way = stick(pad.sticks);
        free |= way == 0;
        let way = if free { way } else { 0 };
        let first = if way != pushed.0 { way } else { 0 };
        let all = again | first | due(&mut pushed, way, now);
        if all != 0 {
            pressed(all);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_controller_can_type() {
        *ENTRY.lock().unwrap() = Some(Entry::new("Name".into(), "", 4));
        let button = |names: &[u16]| names.iter().for_each(|b| pressed(*b));
        let text = || ENTRY.lock().unwrap().as_ref().map(|e| (e.text.iter().collect::<String>(), e.result));
        // The first letter is a capital, the second is not. Left of the first key is the last one.
        button(&[CROSS, LEFT, CROSS]);
        assert_eq!(text(), Some(("Qp".into(), None)));
        // One letter in front of the last one, then a lock, one too many, and one taken back.
        button(&[L1, L2, CROSS, L2, L2, CROSS, CROSS, CROSS]);
        assert_eq!(text(), Some(("QPPp".into(), None)));
        button(&[SQUARE, SQUARE, TRIANGLE]);
        assert_eq!(text(), Some(("Q p".into(), None)));
        assert!(open());
        // The letter above a wide key is found again.
        button(&[DOWN, DOWN, DOWN, UP]);
        assert_eq!(ENTRY.lock().unwrap().as_ref().map(|e| (e.row, at(e))), Some((3, 9)));
        button(&[DOWN, CROSS, CROSS]);
        assert_eq!(text(), Some(("Q p".into(), Some(0))));
        assert!(!open());
        *ENTRY.lock().unwrap() = None;
    }
    #[test]
    fn every_key_is_drawn() {
        for page in 0..PAGES {
            assert!(letters(page).iter().all(|r| r.chars().count() * 2 == WIDTH));
            for (row, shift) in (0..ROWS).zip([Shift::Off, Shift::Once, Shift::Lock, Shift::Off, Shift::Once]) {
                let long = Entry::new("\u{e9}".repeat(200), &"W".repeat(200), 512);
                let e = Entry { page, row, x: 19, shift, cursor: 150, ..long };
                let p = draw(&e);
                assert_eq!(p.pixels.len(), (p.size[0] * p.size[1]) as usize);
            }
        }
        assert_eq!(SPECIALS.iter().map(|k| k.1).sum::<usize>(), WIDTH);
        assert!(AZERTY.iter().chain(&QWERTZ).all(|r| r.chars().count() == 10));
        // Every printable character of ASCII can be typed.
        let there: String = [QWERTY, SIGNS].concat().concat();
        assert!((33..127u8).all(|c| there.contains((c as char).to_ascii_lowercase())));
        assert_eq!([capital('é', Shift::Once), capital('ß', Shift::Lock), capital('a', Shift::Off)], ['É', 'ß', 'a']);
    }
    #[test]
    fn held_keys_repeat() {
        let start = Instant::now();
        let mut held = (0, start);
        let mut presses = 0;
        for ms in 0..1000 {
            presses += (due(&mut held, LEFT, start + Duration::from_millis(ms)) == LEFT) as u32;
        }
        assert_eq!(presses, 9);
        assert_eq!(due(&mut held, 0, start), 0);
        assert_eq!([[128, 128, 10, 60], [0, 0, 130, 255], [128, 128, 150, 100]].map(stick), [LEFT, DOWN, 0]);
    }
}
