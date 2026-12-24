//! Finds a number of the running program in its memory and holds it, for tests of what comes after a fight that a script
//! would lose. Only [`crate::input`]'s control file reaches this. A run that used it says so when it does.

use crate::{launcher, mem};
use std::sync::Mutex;
use std::time::Duration;

const PAGE: u32 = 0x1000;
/// Above are the graphics chip's memory, stacks and devices.
const END: u32 = 0x4000_0000;

/// A place, whether it holds a floating-point number, and what it held at the last look.
type Place = (u32, bool, u32);
static FOUND: Mutex<Option<Vec<Place>>> = Mutex::new(None);
static HELD: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());

fn bits(n: u32, float: bool) -> u32 {
    if float { (n as f32).to_bits() } else { n }
}
fn number(bits: u32, float: bool) -> f64 {
    if float { f32::from_bits(bits) as f64 } else { bits as f64 }
}

/// Keeps the places that hold `n` now, of all places or of those that are left from the calls before.
pub fn find(n: u32) {
    let old = FOUND.lock().unwrap().take();
    let left = match old {
        Some(old) => keep(old, |v, f, _| v == bits(n, f)),
        None => (0..END)
            .step_by(PAGE as usize)
            .filter(|p| mem::is_mapped(*p, PAGE))
            .flat_map(|p| (p..p + PAGE).step_by(4))
            .flat_map(|a| [(a, false), (a, true)])
            .map(|(a, f)| (a, f, bits(n, f)))
            .filter(|(a, _, v)| mem::load32(*a) == *v)
            .collect(),
    };
    say(&n.to_string(), left);
}
/// Keeps the places whose number went down since the last look, but by less than half.
pub fn less() {
    let old = FOUND.lock().unwrap().take().unwrap_or_default();
    let down = |v, f, before| {
        let (v, before) = (number(v, f), number(before, f));
        v < before && v * 2.0 > before
    };
    say("less", keep(old, down));
}
fn keep(old: Vec<Place>, fits: impl Fn(u32, bool, u32) -> bool) -> Vec<Place> {
    let look = |(a, f, before)| {
        let v = mem::is_mapped(a, 4).then(|| mem::load32(a))?;
        fits(v, f, before).then_some((a, f, v))
    };
    old.into_iter().filter_map(look).collect()
}
fn say(what: &str, left: Vec<Place>) {
    let some: Vec<String> = left.iter().take(12).map(|(a, f, v)| format!("{a:x} {}", number(*v, *f))).collect();
    eprintln!("found {what} in {} places: {}", left.len(), some.join(", "));
    *FOUND.lock().unwrap() = Some(left);
}

pub fn forget() {
    *FOUND.lock().unwrap() = None;
}

/// Writes `n` again and again to every place that is left. These should be few, and have followed the number for a while:
/// memory that is used for something else later is overwritten as well.
pub fn hold(n: u32) {
    let found = FOUND.lock().unwrap().clone().unwrap_or_default();
    eprintln!("note: the program's memory is changed from outside: {n} stays in {} places", found.len());
    launcher::casual("cheats");
    let mut held = HELD.lock().unwrap();
    if held.is_empty() && !found.is_empty() {
        std::thread::spawn(|| {
            loop {
                for (a, v) in HELD.lock().unwrap().iter() {
                    if mem::is_mapped(*a, 4) {
                        mem::store32(*a, *v);
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
    }
    held.extend(found.iter().map(|(a, f, _)| (*a, bits(n, *f))));
}

pub fn let_go() {
    HELD.lock().unwrap().clear();
}
