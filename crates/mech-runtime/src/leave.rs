//! Leaving the program with a controller. The console does this with a button of its own, which a program never sees.
//! Here Select and Start together, held for a moment, ask whether to leave.

use crate::canvas::{Canvas, DIM, LIGHT};
use crate::hle::{choose, osk};
use crate::input;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

const SELECT_START: u16 = 1 << 8 | 1 << 11;
const CROSS: u16 = 1 << 6;
const CIRCLE: u16 = 1 << 5;
static ASKING: AtomicBool = AtomicBool::new(false);

/// True while the question is on the screen, so that buttons answer it.
pub fn asking() -> bool {
    ASKING.load(Relaxed)
}

pub fn pressed(buttons: u16) {
    if buttons & CROSS != 0 {
        crate::exit_process(0);
    }
    if buttons & CIRCLE != 0 {
        ASKING.store(false, Relaxed);
        mech_video::show_panel(None);
    }
}

pub fn watch() {
    let mut held = 0;
    loop {
        std::thread::sleep(Duration::from_millis(100));
        held = if input::down() & SELECT_START == SELECT_START { held + 1 } else { 0 };
        // Text entry and lists have the panel.
        if held == 15 && !osk::open() && !choose::open() && !ASKING.swap(true, Relaxed) {
            let mut c = Canvas::new([560, 110]);
            c.write([20, 18], 3, "Leave the game?".chars(), LIGHT);
            c.write([20, 52], 2, "What is not saved is lost.".chars(), DIM);
            c.write([20, 80], 2, "Cross: leave   Circle: go on".chars(), DIM);
            mech_video::show_panel(Some(c.panel()));
        }
    }
}
