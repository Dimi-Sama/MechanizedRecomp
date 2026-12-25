//! How many of the host's pixels stand for one of the program's.
//!
//! The program always draws a picture of 1280x720 and says so in viewports, scissors, copies and texture sizes. Its targets
//! can have more or fewer pixels here, and other proportions: everything that counts in the program's pixels is turned into
//! the host's when it is recorded. Texture coordinates go from 0 to 1 and need nothing.

use std::sync::RwLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// The picture that programs draw.
const PROGRAM: [u32; 2] = [1280, 720];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quality {
    /// Pixels of the whole picture.
    pub picture: [u32; 2],
    /// Pixels along a side of shadow maps, in percent of the program's.
    pub shadows: u32,
    /// The least samples along slanted surfaces for textures that have smaller versions. The program may want more.
    pub anisotropy: u32,
}
impl Default for Quality {
    fn default() -> Quality {
        Quality { picture: PROGRAM, shadows: 100, anisotropy: 0 }
    }
}
/// How often it was changed.
static CHANGES: AtomicU32 = AtomicU32::new(0);
/// How large flat things are in the picture, across and down, as the bits of two numbers.
static MIDDLE: [AtomicU32; 2] = [const { AtomicU32::new(0x3f80_0000) }; 2];
static QUALITY: RwLock<Quality> = RwLock::new(Quality { picture: PROGRAM, shadows: 100, anisotropy: 0 });

/// For what is drawn from now on. Targets of another size start anew, so half a picture can be missing once.
pub fn set_quality(q: Quality) {
    let new = middle_of(q.picture);
    *QUALITY.write().unwrap() = q;
    (0..2).for_each(|n| MIDDLE[n].store(new[n].to_bits(), Ordering::Relaxed));
    CHANGES.fetch_add(1, Ordering::Release);
}
/// Flat things keep the proportions of the program's picture and stay in the middle of one that is wider or taller.
fn middle_of([w, h]: [u32; 2]) -> [f32; 2] {
    let [across, down] = [w * PROGRAM[1], h * PROGRAM[0]].map(|n| n as f32);
    // Sizes are rounded to pixels, and 854x480 is meant to be 16:9.
    if (across / down - 1.0).abs() < 0.005 {
        [1.0; 2]
    } else {
        [f32::min(down / across, 1.0), f32::min(across / down, 1.0)]
    }
}
/// How something flat moves in one direction, as a factor and what is added, when the middle has the size `middle`. It
/// goes from `reach[0]` to `reach[1]`, with the picture from -1 to 1. What can be stretched stays at the edges that it
/// touches, and what is outside of the picture stays there.
pub(crate) fn fit(reach: Option<[f32; 2]>, middle: f32, stretch: bool) -> [f32; 2] {
    let Some([from, to]) = reach.filter(|_| middle != 1.0) else { return [middle, 0.0] };
    if to <= -1.0 || from >= 1.0 {
        return [1.0, 0.0];
    }
    if !stretch || to - from < 1e-4 {
        return [middle, 0.0];
    }
    // Some areas of the program begin a pixel too late.
    const EDGE: f32 = 0.996;
    let new = [
        if from <= -EDGE { from.min(-1.0) } else { from * middle },
        if to >= EDGE { to.max(1.0) } else { to * middle },
    ];
    let factor = (new[1] - new[0]) / (to - from);
    [factor, new[0] - from * factor]
}
pub(crate) fn middle() -> [f32; 2] {
    [0, 1].map(|n| f32::from_bits(MIDDLE[n].load(Ordering::Relaxed)))
}
pub(crate) fn changes() -> u32 {
    CHANGES.load(Ordering::Acquire)
}
pub fn quality() -> Quality {
    *QUALITY.read().unwrap()
}

/// Across and down.
pub(crate) type Scale = [f32; 2];

/// For new targets of this size. `deep` means that nothing but depth is drawn.
pub(crate) fn of(q: &Quality, [w, h]: [u32; 2], deep: bool) -> Scale {
    if w * PROGRAM[1] == h * PROGRAM[0] {
        // The picture itself, and smaller ones on the way to it.
        [0, 1].map(|n| q.picture[n] as f32 / PROGRAM[n] as f32)
    } else if deep && w == h && w >= 1024 {
        [q.shadows as f32 / 100.0; 2]
    } else {
        // Textures that the program draws itself, and tables: their pixels have a meaning of their own.
        [1.0; 2]
    }
}

/// The host's pixel at which this one of the program's begins.
pub(crate) fn at(n: u32, scale: f32) -> u32 {
    (n as f32 * scale).round() as u32
}
pub(crate) fn size(program: [u32; 2], scale: Scale) -> [u32; 2] {
    [0, 1].map(|n| at(program[n], scale[n]).max(1))
}
/// A rectangle as place and size, so that neighbours still touch.
pub(crate) fn rectangle([x, y, w, h]: [u32; 4], [across, down]: Scale) -> [u32; 4] {
    let (left, top) = (at(x, across), at(y, down));
    [left, top, at(x + w, across) - left, at(y + h, down) - top]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pictures_and_shadows_change_their_size() {
        let q = Quality { picture: [3440, 1440], shadows: 200, anisotropy: 0 };
        let real = |s, deep| size(s, of(&q, s, deep));
        assert_eq!(real([1280, 720], false), [3440, 1440]);
        assert_eq!(real([640, 360], true), [1720, 720]);
        assert_eq!(real([160, 90], false), [430, 180]);
        assert_eq!(real([1280, 1280], true), [2560, 2560]);
        assert_eq!(real([1280, 1280], false), [1280, 1280]);
        assert_eq!(real([32, 32], true), [32, 32]);
        assert_eq!(real([512, 256], false), [512, 256]);
        assert_eq!(of(&Quality::default(), [1280, 720], false), [1.0, 1.0]);
    }

    #[test]
    fn the_middle_has_the_programs_proportions() {
        assert_eq!(middle_of([1280, 720]), [1.0, 1.0]);
        assert_eq!(middle_of([854, 480]), [1.0, 1.0]);
        assert_eq!(middle_of([5120, 1440]), [0.5, 1.0]);
        assert_eq!(middle_of([1280, 800]), [1.0, 0.9]);
    }

    #[test]
    fn edges_stay_edges() {
        assert_eq!(fit(Some([-0.5, 0.5]), 0.5, true), [0.5, 0.0]);
        assert_eq!(fit(Some([-1.0, 1.0]), 0.5, true), [1.0, 0.0]);
        assert_eq!(fit(Some([-1.0, 1.0]), 0.5, false), [0.5, 0.0]);
        let [factor, more] = fit(Some([-0.9984, 1.0]), 0.5, true);
        assert!((-0.9984 * factor + more + 1.0).abs() < 1e-6 && (factor + more - 1.0).abs() < 1e-6);
        assert_eq!(fit(Some([-1.5, -1.0]), 0.5, false), [1.0, 0.0]);
        assert_eq!(fit(None, 0.5, true), [0.5, 0.0]);
        let [factor, more] = fit(Some([-1.0, 0.0]), 0.5, true);
        assert_eq!([-factor + more, more], [-1.0, 0.0]);
        let [factor, more] = fit(Some([0.5, 1.0]), 0.5, true);
        assert_eq!([0.5 * factor + more, factor + more], [0.25, 1.0]);
    }

    #[test]
    fn neighbours_touch() {
        let s = [854.0 / 1280.0, 480.0 / 720.0];
        for x in 1..1279 {
            let (a, b) = (rectangle([0, 0, x, 9], s), rectangle([x, 0, 1280 - x, 9], s));
            assert_eq!(a[2], b[0]);
            assert_eq!(b[0] + b[2], 854);
        }
    }
}
