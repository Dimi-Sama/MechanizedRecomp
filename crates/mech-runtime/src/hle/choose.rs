//! A list over the picture from which something is chosen, as the console shows for saves. The thread that asks waits for
//! the answer, and the game sees no buttons in the meantime.

use crate::canvas::{CHOSEN, Canvas, DIM, Hold, KEY, LIGHT, WHITE};
use mech_video::Panel;
use std::sync::{Condvar, Mutex};

pub struct Line {
    pub name: String,
    pub detail: String,
}
struct List {
    asks: String,
    lines: Vec<Line>,
    at: usize,
    /// The chosen line or nothing, once it is over.
    answer: Option<Option<usize>>,
}
static LIST: Mutex<Option<List>> = Mutex::new(None);
static ANSWERED: Condvar = Condvar::new();

const SHOWN: usize = 6;
/// As many letters as fit in most cases, and never too many to draw.
fn short(s: &str) -> String {
    s.chars().take(70).collect()
}
fn draw(l: &List) -> Panel {
    let rows = l.lines.len().clamp(1, SHOWN);
    let mut c = Canvas::new([760, 84 + rows as u32 * 50]);
    c.write([20, 23], Hold::Left, 20, &short(&l.asks), LIGHT);
    let first = l.at.saturating_sub(SHOWN - 1);
    for (n, line) in l.lines.iter().enumerate().skip(first).take(SHOWN) {
        let y = 42 + (n - first) as u32 * 50;
        let (back, detail) = if n == l.at { (CHOSEN, WHITE) } else { (KEY, DIM) };
        c.fill([20, y], [720, 46], back);
        c.write([28, y + 14], Hold::Left, 20, &short(&line.name), WHITE);
        c.write([28, y + 34], Hold::Left, 16, &short(&line.detail), detail);
    }
    if l.lines.is_empty() {
        c.write([28, 65], Hold::Left, 20, "Nothing is saved yet.", DIM);
    }
    let y = 64 + rows as u32 * 50;
    let mut x = 32;
    let choose = [(2, "Choose")].into_iter().filter(|_| !l.lines.is_empty());
    for (button, name) in choose.chain([(1, "Back")]) {
        c.button([x, y], button, LIGHT);
        c.write([x + 18, y], Hold::Left, 18, name, DIM);
        x += 50 + Canvas::width(18, name);
    }
    if l.lines.len() > SHOWN {
        c.write([740, y], Hold::Right, 18, &format!("{} / {}", l.at + 1, l.lines.len()), DIM);
    }
    c.panel()
}

/// Shows the list with line `at` marked, and waits. Nothing is chosen when the player goes back.
pub fn ask(asks: &str, lines: Vec<Line>, at: usize) -> Option<usize> {
    let mut l = LIST.lock().unwrap();
    // Another thread's list comes first.
    while l.is_some() {
        l = ANSWERED.wait(l).unwrap();
    }
    let new = List { asks: asks.into(), at: at.min(lines.len().saturating_sub(1)), lines, answer: None };
    mech_video::show_panel(Some(draw(&new)));
    *l = Some(new);
    let answer = loop {
        if let Some(a) = l.as_ref().and_then(|l| l.answer) {
            break a;
        }
        l = ANSWERED.wait(l).unwrap();
    };
    *l = None;
    mech_video::show_panel(None);
    ANSWERED.notify_all();
    answer
}
/// A question to be answered with yes; no is marked first.
pub fn sure(asks: &str, name: &str) -> bool {
    let line = |name: &str, detail: &str| Line { name: name.into(), detail: detail.into() };
    ask(asks, vec![line("Yes", name), line("No", "")], 1) == Some(0)
}

pub fn open() -> bool {
    LIST.lock().unwrap().as_ref().is_some_and(|l| l.answer.is_none())
}
/// Buttons of the controller that went down, as in `Pad::buttons`.
pub fn pressed(buttons: u16) {
    let on = |bit: u16| buttons >> bit & 1 != 0;
    if let Some(l) = LIST.lock().unwrap().as_mut().filter(|l| l.answer.is_none()) {
        let n = l.lines.len();
        if n > 0 {
            l.at = (l.at + on(14) as usize + on(12) as usize * (n - 1)) % n;
        }
        if on(5) {
            l.answer = Some(None);
        } else if n > 0 && (on(6) || on(11)) {
            l.answer = Some(Some(l.at));
        } else {
            mech_video::show_panel(Some(draw(l)));
        }
        ANSWERED.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_answered_with_buttons() {
        let lines = |n: usize| (0..n).map(|n| Line { name: format!("{n}\u{e9}"), detail: "x".repeat(99) }).collect();
        let answer = |n: usize, at: usize, buttons: &'static [u16]| {
            let asker = std::thread::spawn(move || ask("Which?", lines(n), at));
            for b in buttons {
                while !open() {
                    std::thread::yield_now();
                }
                pressed(1 << b);
            }
            asker.join().unwrap()
        };
        // Up from the first line is the last one.
        assert_eq!(answer(9, 0, &[12, 6]), Some(8));
        assert_eq!(answer(3, 1, &[14, 14, 14, 11]), Some(1));
        assert_eq!(answer(3, 1, &[14, 5]), None);
        // Nothing can be chosen from an empty list.
        assert_eq!(answer(0, 4, &[14, 6, 5]), None);
        assert!(!open());
    }
}
