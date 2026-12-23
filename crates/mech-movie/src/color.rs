//! From brightness and two colour differences to red, green and blue.

use crate::Picture;
use anyhow::{Result, bail};

/// How the colour differences were made. The numbers are for 8 fractional bits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matrix {
    red: i32,
    green: [i32; 2],
    blue: i32,
}
impl Matrix {
    /// `code` is `matrix_coefficients` of the video standards.
    pub fn new(code: u8) -> Result<Matrix> {
        match code {
            // BT.709
            1 => Ok(Matrix { red: 459, green: [55, 136], blue: 541 }),
            // BT.601, with two names
            5 | 6 => Ok(Matrix { red: 409, green: [100, 208], blue: 516 }),
            n => bail!("colour matrix {n}"),
        }
    }
}

impl Picture {
    /// Writes red, green, blue and 255 for each point, line after line without gaps.
    pub fn rgba(&self, m: Matrix, out: &mut [u8]) {
        let half = self.width / 2;
        let [light, blue, red] = &self.planes;
        for (y, line) in out.chunks_exact_mut(self.width * 4).take(self.height).enumerate() {
            let light = &light[y * self.width..][..self.width];
            let (blue, red) = (&blue[y / 2 * half..][..half], &red[y / 2 * half..][..half]);
            for (((out, light), u), v) in line.chunks_exact_mut(8).zip(light.chunks_exact(2)).zip(blue).zip(red) {
                let (u, v) = (*u as i32 - 128, *v as i32 - 128);
                let add = [m.red * v, -m.green[0] * u - m.green[1] * v, m.blue * u];
                for (out, l) in out.chunks_exact_mut(4).zip(light) {
                    let l = 298 * (*l as i32 - 16) + 128;
                    let [r, g, b] = add.map(|a| ((l + a) >> 8).clamp(0, 255) as u8);
                    out.copy_from_slice(&[r, g, b, 255]);
                }
            }
        }
    }
}

#[test]
fn known_colors() {
    // Values of the standards for full red, green, blue, white and black, at the usual range 16 to 235.
    let sd = Matrix::new(6).unwrap();
    let hd = Matrix::new(1).unwrap();
    for (m, [y, u, v], want) in [
        (sd, [81, 90, 240], [255, 0, 0]),
        (sd, [145, 54, 34], [0, 255, 0]),
        (sd, [41, 240, 110], [0, 0, 255]),
        (hd, [63, 102, 240], [255, 0, 0]),
        (hd, [173, 42, 26], [0, 255, 0]),
        (hd, [32, 240, 118], [0, 0, 255]),
        (hd, [235, 128, 128], [255, 255, 255]),
        (hd, [16, 128, 128], [0, 0, 0]),
    ] {
        let p = Picture { width: 16, height: 16, planes: [vec![y; 256], vec![u; 64], vec![v; 64]] };
        let mut out = vec![0; 1024];
        p.rgba(m, &mut out);
        for c in out.chunks_exact(4) {
            assert!((0..3).all(|n| c[n].abs_diff(want[n]) <= 2) && c[3] == 255, "{c:?} instead of {want:?}");
        }
    }
}
