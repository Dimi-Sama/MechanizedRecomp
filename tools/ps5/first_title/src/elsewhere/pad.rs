//! Stands for the controller in the test on a PC.
use crate::hle::io::Pad;
use std::sync::Mutex;
use std::time::Duration;

static LATER: Mutex<Option<(u16, Duration)>> = Mutex::new(None);
#[cfg(test)]
pub fn press(buttons: u16, after: Duration) {
    *LATER.lock().unwrap() = Some((buttons, after));
}
pub fn follow(mut tell: impl FnMut(Option<Pad>)) {
    let later = *LATER.lock().unwrap();
    if let Some((buttons, after)) = later {
        std::thread::sleep(after);
        tell(Some(Pad { buttons, sticks: [128; 4] }));
    }
}
pub fn set(_: [u8; 2]) {}
pub fn end() {}
