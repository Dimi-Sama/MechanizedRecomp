//! The programs' own icon, drawn here: a helmet with a lit visor. Nothing of it comes from the game.
//!
//! `mech-launcher/build.rs` uses this file as well, so it depends on nothing.

/// A shape as corners on a square of 64 by 64, and its colour at the top and at the bottom.
struct Shape {
    corners: &'static [[f32; 2]],
    top: [f32; 3],
    bottom: [f32; 3],
}
const fn same(corners: &'static [[f32; 2]], c: [f32; 3]) -> Shape {
    Shape { corners, top: c, bottom: c }
}

const SHAPES: [Shape; 7] = [
    // The plate behind, with its corners cut off.
    Shape {
        corners: &[[10., 1.], [54., 1.], [63., 10.], [63., 54.], [54., 63.], [10., 63.], [1., 54.], [1., 10.]],
        top: [44., 52., 62.],
        bottom: [14., 17., 21.],
    },
    // The helmet, and its shadowed right half.
    Shape {
        corners: &[
            [32., 8.],
            [47., 15.],
            [54., 33.],
            [49., 48.],
            [38., 57.],
            [26., 57.],
            [15., 48.],
            [10., 33.],
            [17., 15.],
        ],
        top: [206., 212., 218.],
        bottom: [120., 128., 138.],
    },
    Shape {
        corners: &[[32., 8.], [47., 15.], [54., 33.], [49., 48.], [38., 57.], [32., 57.]],
        top: [166., 173., 181.],
        bottom: [88., 95., 104.],
    },
    // The crest.
    same(&[[30., 4.], [34., 4.], [35., 22.], [29., 22.]], [226., 88., 34.]),
    // The slit, and the light in it.
    same(&[[11., 27.], [32., 33.], [53., 27.], [51., 39.], [32., 43.], [13., 39.]], [16., 19., 24.]),
    same(&[[17., 32.], [29., 35.5], [29., 39.], [18., 36.5]], [255., 150., 40.]),
    same(&[[47., 32.], [35., 35.5], [35., 39.], [46., 36.5]], [255., 150., 40.]),
];

fn inside(corners: &[[f32; 2]], x: f32, y: f32) -> bool {
    let mut odd = false;
    for (n, a) in corners.iter().enumerate() {
        let b = corners[(n + 1) % corners.len()];
        if (a[1] > y) != (b[1] > y) && x < (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) + a[0] {
            odd = !odd;
        }
    }
    odd
}

/// The icon with this many pixels along each side, as red, green, blue and opacity.
pub fn picture(side: u32) -> Vec<u8> {
    const PARTS: u32 = 4;
    let step = 64.0 / (side * PARTS) as f32;
    let mut out = Vec::with_capacity((side * side * 4) as usize);
    for py in 0..side {
        for px in 0..side {
            let (mut sum, mut covered) = ([0.0f32; 3], 0.0f32);
            for n in 0..PARTS * PARTS {
                let x = ((px * PARTS + n % PARTS) as f32 + 0.5) * step;
                let y = ((py * PARTS + n / PARTS) as f32 + 0.5) * step;
                if let Some(s) = SHAPES.iter().rev().find(|s| inside(s.corners, x, y)) {
                    for (c, sum) in sum.iter_mut().enumerate() {
                        *sum += s.top[c] + (s.bottom[c] - s.top[c]) * y / 64.0;
                    }
                    covered += 1.0;
                }
            }
            let share = covered.max(1.0);
            out.extend(sum.map(|c| (c / share).round() as u8));
            out.push((covered * 255.0 / (PARTS * PARTS) as f32).round() as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_whole_at_every_size() {
        for side in [16, 64, 256] {
            let p = picture(side);
            assert_eq!(p.len(), (side * side * 4) as usize);
            let at = |x: u32, y: u32| &p[((y * side + x) * 4) as usize..][..4];
            assert_eq!(at(0, 0)[3], 0, "the corner is cut off");
            let [r, g, b, a] = at(side * 24 / 64, side * 36 / 64) else { unreachable!() };
            assert!(*a == 255 && r > g && g > b, "the visor is lit");
        }
    }
}
