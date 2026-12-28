//! The sound output of a PS5, which takes blocks of 256 frames at 48 kHz.

use super::{RATE, Shared, WANTED};
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

unsafe extern "C" {
    fn sceAudioOutInit() -> i32;
    fn sceAudioOutOpen(user: i32, kind: i32, index: i32, frames: u32, rate: u32, format: u32) -> i32;
    fn sceAudioOutOutput(port: i32, frames: *const c_void) -> i32;
    fn sceAudioOutClose(port: i32) -> i32;
}
const FRAMES: usize = 256;
/// The user that stands for the system.
const SYSTEM: i32 = 0xff;
/// Two channels of 16 bits.
const STEREO: u32 = 1;

/// Plays until it is dropped.
pub struct Stream(Arc<AtomicBool>);
impl Drop for Stream {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

pub fn open() -> anyhow::Result<(Stream, Shared)> {
    // SAFETY: plain values. The first call fails if it was done before; then the second one works all the same.
    let (first, port) = unsafe { (sceAudioOutInit(), sceAudioOutOpen(SYSTEM, 0, 0, FRAMES as u32, RATE, STEREO)) };
    anyhow::ensure!(port >= 0, "the system gives no output: {port:#x}, after {first:#x}");
    let (q, end) = (Shared::default(), Arc::new(AtomicBool::new(false)));
    let (from, ending) = (q.clone(), end.clone());
    std::thread::Builder::new().name("speaker".into()).spawn(move || {
        while !ending.load(Relaxed) {
            let block = next(&from);
            // Waits until there is room for the next block, which sets the pace.
            // SAFETY: an open port, and as many frames as it was opened with.
            let answer = unsafe { sceAudioOutOutput(port, block.as_ptr().cast()) };
            if answer < 0 {
                eprintln!("note: sound output: {answer:#x}");
                from.1.store(true, Relaxed);
                break;
            }
        }
        // SAFETY: nobody else knows the port.
        unsafe { sceAudioOutClose(port) };
    })?;
    Ok((Stream(end), q))
}

fn next(from: &Shared) -> [[i16; 2]; FRAMES] {
    let mut q = from.0.lock().unwrap();
    q.going |= q.frames.len() >= WANTED;
    std::array::from_fn(|_| {
        let new = if q.going { q.frames.pop_front() } else { None };
        q.empty += (q.going && new.is_none()) as u32;
        q.going &= new.is_some();
        new.unwrap_or([0.0; 2]).map(|v| (v.clamp(-1.0, 1.0) * 32767.0) as i16)
    })
}
