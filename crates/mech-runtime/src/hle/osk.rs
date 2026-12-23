//! Text entry (`cellOskDialog…`, part of `cellSysutil`).
//!
//! The console draws a keyboard over the game. Here the text is typed on the host keyboard and shown in the window's
//! title until Enter confirms or Escape cancels.

use super::{Call, sysutil::post};
use crate::{mem, window};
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
fn show(e: &Entry) {
    window::set_title(Some(format!("{}: {}_   (Enter: OK, Esc: cancel)", e.asks, e.text)));
}

pub fn load(c: &mut Call) -> u64 {
    let field = c.arg(2);
    let limit = (mem::r32(field + 8) as usize).min(512);
    let e = Entry { asks: read16(mem::r32(field)), text: read16(mem::r32(field + 4)), limit, result: None };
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
        window::set_title(None);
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
pub fn delete() {
    if let Some(e) = ENTRY.lock().unwrap().as_mut() {
        e.text.pop();
        show(e);
    }
}
