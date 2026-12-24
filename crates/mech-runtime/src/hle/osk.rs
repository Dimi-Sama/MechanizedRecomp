//! Text entry (`cellOskDialog…`, part of `cellSysutil`).
//!
//! The console draws a keyboard over the game, and so does this. The first controller moves on it and types, or the host
//! keyboard does, with Enter to confirm and Escape to cancel. The game sees no buttons in the meantime.

use super::{Call, sysutil::post};
use crate::canvas::{CHOSEN, Canvas, DIM, KEY, LIGHT};
use crate::mem;
use mech_video::Panel;
use std::sync::Mutex;

const LOADED: u64 = 0x502;
const FINISHED: u64 = 0x503;
const UNLOADED: u64 = 0x504;

struct Entry {
    asks: String,
    text: String,
    limit: usize,
    /// 0 confirmed, 1 cancelled, once it is over.
    result: Option<u32>,
    /// Column and row on the keyboard.
    at: [usize; 2],
    page: usize,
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
/// The keys: small letters, capitals, the rest.
const PAGES: [[&str; 4]; 3] = [
    ["1234567890", "qwertyuiop", "asdfghjkl-", "zxcvbnm,._"],
    ["1234567890", "QWERTYUIOP", "ASDFGHJKL-", "ZXCVBNM,._"],
    ["!\"#$%&'()*", "+,-./:;<=>", "?@[\\]^_`{|", "}~        "],
];
const COLUMNS: usize = 10;
const SIZE: [usize; 2] = [760, 330];
fn draw(e: &Entry) -> Panel {
    let mut c = Canvas::new(SIZE);
    c.write([20, 16], 2, e.asks.chars().take(58), DIM);
    c.fill([20, 40], [720, 34], KEY);
    // The end of the text, since that is where letters are added.
    let letters: Vec<char> = e.text.chars().collect();
    let start = letters.len().saturating_sub(37);
    c.write([28, 47], 3, letters[start..].iter().copied().chain(['_']), LIGHT);
    for (y, row) in PAGES[e.page].iter().enumerate() {
        for (x, key) in row.chars().enumerate() {
            let place = [20 + x * 72, 88 + y * 46];
            let (back, letter) = if e.at == [x, y] { (CHOSEN, 0xffffff) } else { (KEY, LIGHT) };
            c.fill(place, [68, 42], back);
            c.write([place[0] + 27, place[1] + 10], 3, [key].into_iter(), letter);
        }
    }
    let help = ["Cross: type   Square: delete   Triangle: space", "L1/R1: other keys   Start: OK   Circle: cancel"];
    for (n, h) in help.iter().enumerate() {
        c.write([20, 280 + n * 22], 2, h.chars(), DIM);
    }
    c.panel()
}
fn show(e: &Entry) {
    mech_video::show_panel(Some(draw(e)));
}

pub fn load(c: &mut Call) -> u64 {
    let field = c.arg(2);
    let limit = (mem::r32(field + 8) as usize).min(512);
    let e = Entry {
        asks: read16(mem::r32(field)),
        text: read16(mem::r32(field + 4)),
        limit,
        result: None,
        at: [0, 1],
        page: 0,
    };
    eprintln!("the program asks for text: {}", e.asks);
    show(&e);
    *ENTRY.lock().unwrap() = Some(e);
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
        let units: Vec<u16> = e.text.encode_utf16().take(e.limit).collect();
        let result = match e.result {
            Some(0) if units.is_empty() => 3,
            r => r.unwrap_or(2),
        };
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
pub fn typed(text: &str) {
    if let Some(e) = ENTRY.lock().unwrap().as_mut().filter(|e| e.result.is_none()) {
        for c in text.chars().filter(|c| !c.is_control()) {
            if e.text.encode_utf16().count() + c.len_utf16() <= e.limit {
                e.text.push(c);
            }
        }
        show(e);
    }
}
/// Buttons of the controller that went down, as in `Pad::buttons`.
pub fn pressed(buttons: u16) {
    const UP: u16 = 1 << 12;
    const RIGHT: u16 = 1 << 13;
    const DOWN: u16 = 1 << 14;
    const LEFT: u16 = 1 << 15;
    let on = |bit: u16| buttons & bit != 0;
    let mut key = None;
    if let Some(e) = ENTRY.lock().unwrap().as_mut().filter(|e| e.result.is_none()) {
        let [x, y] = &mut e.at;
        let rows = PAGES[0].len();
        *x = (*x + on(RIGHT) as usize + on(LEFT) as usize * (COLUMNS - 1)) % COLUMNS;
        *y = (*y + on(DOWN) as usize + on(UP) as usize * (rows - 1)) % rows;
        // L1 and R1.
        e.page = (e.page + on(1 << 3) as usize + on(1 << 2) as usize * (PAGES.len() - 1)) % PAGES.len();
        key = PAGES[e.page][e.at[1]].chars().nth(e.at[0]);
        show(e);
    }
    let mut letter = [0; 4];
    match key {
        Some(k) if on(1 << 6) => typed(k.encode_utf8(&mut letter)),
        _ if on(1 << 4) => typed(" "),
        _ if on(1 << 7) => delete(),
        _ if on(1 << 11) => finish(0),
        _ if on(1 << 5) => finish(1),
        _ => {}
    }
}
pub fn delete() {
    if let Some(e) = ENTRY.lock().unwrap().as_mut().filter(|e| e.result.is_none()) {
        e.text.pop();
        show(e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_controller_can_type() {
        *ENTRY.lock().unwrap() =
            Some(Entry { asks: "Name".into(), text: String::new(), limit: 3, result: None, at: [0, 1], page: 0 });
        let button = |names: &[u16]| names.iter().for_each(|b| pressed(1 << b));
        // q, one to the left of it, a capital, one too many, and one taken back.
        button(&[6, 15, 6, 3, 13, 6, 6, 7]);
        assert!(open());
        let text = || ENTRY.lock().unwrap().as_ref().map(|e| (e.text.clone(), e.result));
        assert_eq!(text(), Some(("qp".into(), None)));
        button(&[4, 11, 6]);
        assert_eq!(text(), Some(("qp ".into(), Some(0))));
        assert!(!open());
        *ENTRY.lock().unwrap() = None;
    }
    #[test]
    fn every_key_is_drawn() {
        for (page, keys) in PAGES.iter().enumerate() {
            assert!(keys.iter().all(|k| k.len() == COLUMNS && k.is_ascii()));
            let e = Entry { asks: "\u{e9}".into(), text: "x".repeat(99), limit: 99, result: None, at: [9, 3], page };
            assert_eq!(draw(&e).pixels.len(), SIZE[0] * SIZE[1]);
        }
    }
}
