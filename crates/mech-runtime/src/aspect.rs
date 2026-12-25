//! Pictures that are wider or taller than the console's 16:9 show more of the world, and nothing of it is stretched.
//!
//! All cameras of the game are set up by one function, which divides the width of its picture by the height and keeps the
//! result for everything else: the matrices, what is left out because nobody sees it, and the smoke that is drawn smaller.
//! There the proportions of the user's picture go in. A picture that is less wide than 16:9 shows as much to the sides as
//! before and more above and below, which needs a larger angle.
//!
//! Flat things, that is menus and most of the display in a fight, stay in the middle as a picture of 16:9
//! (`mech_video` sees to that). Some of them belong to something in the world, like the frame around an enemy. The game
//! finds out where to put them with another function, which is told here that the picture in the middle goes on outside.
//!
//! In both places an instruction becomes a system call that no other place in the program makes, as in [`crate::look`].

use crate::mem;
use mech_elf::{Elf, PT_LOAD};
use mech_ppu::interp::Cpu;
use std::sync::{Mutex, OnceLock};

const SC: u32 = 0x4400_0002;
/// The console's picture.
const WIDTH: i32 = 1280;
const HEIGHT: i32 = 720;
const USUAL: f64 = 16.0 / 9.0;

/// `fdivs f0, f0, f12`, `fmr f1, f31` and `stfs f0, 0xc0(r3)`: the proportions, half of the angle for a tangent, and the
/// proportions go to the camera.
const CAMERA: [u32; 3] = [0xec00_6024, 0xfc20_f890, 0xd003_00c0];
/// The function that finds the place of something in the picture: from there on it makes a rectangle on its stack, and the
/// last word of it is this one's.
const PLACE: [u32; 5] = [0x7d4b_5050, 0x7c08_0050, 0x9121_0070, 0x9001_007c, 0x9141_0078];
/// `stw r9, 0x74(r1)`, which comes next.
const TOP: u32 = 0x9121_0074;
/// Numbers of the lights: degrees, a half, and the proportions of the picture.
const LIGHTS: [u32; 5] = [0x3c8e_fa35, 0x3f00_0000, 0x3fe3_8e39, 0xc000_0000, 0x3f80_0000];

/// Where the instructions are, in the file and later in memory.
#[derive(Clone, Copy, Default)]
pub struct Places {
    camera: Option<u32>,
    place: Option<u32>,
}
static AT: OnceLock<Places> = OnceLock::new();

/// Where these words lie in the file, if they are there exactly once.
fn find(words: &[u32], file: &[u8]) -> Option<usize> {
    let words: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
    let mut found = (0..file.len()).step_by(4).filter(|n| file[*n..].starts_with(&words));
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// Changes the program in memory before it is compiled, and returns where in the file.
pub fn adjust(file: &mut [u8]) -> Places {
    let whole = [&PLACE[..], &[TOP]].concat();
    let (Some(camera), Some(place), Some(lights)) = (find(&CAMERA, file), find(&whole, file), find(&LIGHTS, file))
    else {
        eprintln!("note: this version of the game is not known well enough for other proportions than 16:9");
        return Places::default();
    };
    let (camera, place, lights) = (camera + 4 * (CAMERA.len() - 1), place + 4 * PLACE.len(), lights + 8);
    let mut put = |at: usize, word: u32| file[at..at + 4].copy_from_slice(&word.to_be_bytes());
    put(camera, SC);
    put(place, SC);
    put(lights, (proportions().max(USUAL) as f32).to_bits());
    Places { camera: Some(camera as u32), place: Some(place as u32) }
}
/// Takes note of where the changed instructions lie in memory.
pub fn expect(elf: &Elf, places: Places) {
    let address = |at: u32| {
        let at = at as u64;
        let s = elf.segments.iter().find(|s| s.kind == PT_LOAD && at.wrapping_sub(s.offset) < s.file_size)?;
        Some((s.vaddr + at - s.offset) as u32)
    };
    let _ = AT.set(Places { camera: places.camera.and_then(address), place: places.place.and_then(address) });
}

/// Of the user's picture.
fn proportions() -> f64 {
    let [w, h] = mech_video::quality().picture;
    w as f64 / h as f64
}

/// Whether the system call at `pc` is one from here. It then does what the instruction did, and more.
pub fn shaped(c: &mut Cpu, pc: u32) -> bool {
    let Some(at) = AT.get() else { return false };
    if at.camera == Some(pc) {
        camera(c);
    } else if at.place == Some(pc) {
        let sp = c.gpr[1] as u32;
        let mut rectangle = [0, 0, WIDTH, HEIGHT];
        // What the engine asks for itself, like the way to a light, is for the whole picture. The game is below it.
        let (game, size) = ((mem::r64(sp + 0x90) as u32) < pc, [mem::r32(sp + 0x78), mem::r32(sp + 0x7c)]);
        if game && size == [WIDTH as u32, HEIGHT as u32] {
            rectangle = around(proportions());
        } else {
            rectangle[2] = size[0] as i32;
            rectangle[3] = size[1] as i32;
        }
        for (n, v) in rectangle.into_iter().enumerate() {
            mem::w32(sp + 0x70 + 4 * n as u32, v as u32);
        }
    } else {
        return false;
    }
    true
}

/// Left, top, right and bottom of a picture with these proportions, when 1280x720 of its pixels are in the middle.
fn around(proportions: f64) -> [i32; 4] {
    let (wider, taller) = ((proportions / USUAL).max(1.0), (USUAL / proportions).max(1.0));
    let (x, y) = ((WIDTH as f64 * (wider - 1.0) / 2.0).round(), (HEIGHT as f64 * (taller - 1.0) / 2.0).round());
    [-x as i32, -y as i32, WIDTH + x as i32, HEIGHT + y as i32]
}

/// `stfs f0, 0xc0(r3)`, for a camera whose picture has the console's proportions with those of the user. The others are for
/// shadows, reflections and the like.
fn camera(c: &mut Cpu) {
    let f = |n: usize| f64::from_bits(c.fpr[n]);
    let (camera, now, wanted) = (c.gpr[3] as u32, f(0), proportions());
    let usual = (now - USUAL).abs() < 0.001;
    mem::w32(camera + 0xc0, ((if usual { wanted } else { now }) as f32).to_bits());
    if usual && wanted < USUAL - 0.001 {
        let angle = opened(f(28), USUAL / wanted);
        (c.fpr[28], c.fpr[31], c.fpr[1]) = (angle.to_bits(), (angle / 2.0).to_bits(), (angle / 2.0).to_bits());
    }
}

/// An angle from top to bottom that shows `more` times as much. Cameras are copied from each other with their angles, so
/// one that comes from here is not opened again.
fn opened(angle: f64, more: f64) -> f64 {
    static MADE: Mutex<([f64; 64], usize)> = Mutex::new(([0.0; 64], 0));
    let mut made = MADE.lock().unwrap();
    let same = |a: &f64| (a - angle).abs() < 1e-6 * angle;
    if made.0.iter().any(same) {
        return angle;
    }
    let new = ((angle / 2.0).tan() * more).atan() as f32 as f64 * 2.0;
    let n = made.1;
    if !made.0.iter().any(|a| (a - new).abs() < 1e-7 * new) {
        made.0[n % 64] = new;
        made.1 += 1;
    }
    new
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_middle_stays_where_it_is() {
        assert_eq!(around(USUAL), [0, 0, 1280, 720]);
        assert_eq!(around(32.0 / 9.0), [-640, 0, 1920, 720]);
        assert_eq!(around(1.6), [0, -40, 1280, 760]);
    }

    #[test]
    fn an_angle_is_opened_once() {
        let new = opened(0.8, 10.0 / 9.0);
        assert!((new / 2.0).tan() / 0.4f64.tan() - 10.0 / 9.0 < 1e-6 && new > 0.8);
        assert_eq!(opened(new, 10.0 / 9.0), new);
    }

    #[test]
    fn changes_only_what_it_knows() {
        let all = [&[7][..], &CAMERA, &[8], &PLACE, &[TOP, 9], &LIGHTS].concat();
        let bytes = |w: &[u32]| w.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
        let mut file = bytes(&all);
        let p = adjust(&mut file);
        assert_eq!((p.camera, p.place), (Some(12), Some(40)));
        let mut new = all.clone();
        (new[3], new[10]) = (SC, SC);
        assert_eq!(file, bytes(&new));
        let mut other = bytes(&all[..all.len() - 1]);
        let before = other.clone();
        assert!(adjust(&mut other).camera.is_none());
        assert_eq!(other, before);
    }
}
