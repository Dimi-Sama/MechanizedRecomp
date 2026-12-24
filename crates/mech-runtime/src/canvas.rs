//! Draws the panels that lie over the picture.

use mech_video::Panel;

const BACK: u32 = 0x0a1a20;
pub const KEY: u32 = 0x12303a;
pub const LIGHT: u32 = 0xd8e8e8;
pub const DIM: u32 = 0x7fa0a4;
pub const CHOSEN: u32 = 0xc87830;

/// Printable characters of ASCII from the space on: seven rows of five dots, the top one in the highest byte.
#[rustfmt::skip]
const FONT: [u64; 95] = [
    0x00_0000_0000_0000, 0x04_0404_0404_0004, 0x0a_0a0a_0000_0000, 0x0a_0a1f_0a1f_0a0a, 0x04_0f14_0e05_1e04, 0x18_1902_0408_1303,
    0x0c_1214_0815_120d, 0x04_0408_0000_0000, 0x02_0408_0808_0402, 0x08_0402_0202_0408, 0x00_0415_0e15_0400, 0x00_0404_1f04_0400,
    0x00_0000_000c_0408, 0x00_0000_1f00_0000, 0x00_0000_0000_0c0c, 0x00_0102_0408_1000, 0x0e_1113_1519_110e, 0x04_0c04_0404_040e,
    0x0e_1101_0204_081f, 0x1f_0204_0201_110e, 0x02_060a_121f_0202, 0x1f_101e_0101_110e, 0x06_0810_1e11_110e, 0x1f_0102_0408_0808,
    0x0e_1111_0e11_110e, 0x0e_1111_0f01_020c, 0x00_0c0c_000c_0c00, 0x00_0c0c_000c_0408, 0x02_0408_1008_0402, 0x00_001f_001f_0000,
    0x08_0402_0102_0408, 0x0e_1101_0204_0004, 0x0e_1101_0d15_150e, 0x0e_1111_111f_1111, 0x1e_1111_1e11_111e, 0x0e_1110_1010_110e,
    0x1c_1211_1111_121c, 0x1f_1010_1e10_101f, 0x1f_1010_1e10_1010, 0x0e_1110_1711_110f, 0x11_1111_1f11_1111, 0x0e_0404_0404_040e,
    0x07_0202_0202_120c, 0x11_1214_1814_1211, 0x10_1010_1010_101f, 0x11_1b15_1511_1111, 0x11_1119_1513_1111, 0x0e_1111_1111_110e,
    0x1e_1111_1e10_1010, 0x0e_1111_1115_120d, 0x1e_1111_1e14_1211, 0x0f_1010_0e01_011e, 0x1f_0404_0404_0404, 0x11_1111_1111_110e,
    0x11_1111_1111_0a04, 0x11_1111_1515_150a, 0x11_110a_040a_1111, 0x11_1111_0a04_0404, 0x1f_0102_0408_101f, 0x0e_0808_0808_080e,
    0x00_1008_0402_0100, 0x0e_0202_0202_020e, 0x04_0a11_0000_0000, 0x00_0000_0000_001f, 0x08_0402_0000_0000, 0x00_000e_010f_110f,
    0x10_1016_1911_111e, 0x00_000e_1010_110e, 0x01_010d_1311_110f, 0x00_000e_111f_100e, 0x06_0908_1c08_0808, 0x00_0f11_110f_010e,
    0x10_1016_1911_1111, 0x04_000c_0404_040e, 0x02_0006_0202_120c, 0x10_1012_1418_1412, 0x0c_0404_0404_040e, 0x00_001a_1515_1111,
    0x00_0016_1911_1111, 0x00_000e_1111_110e, 0x00_001e_111e_1010, 0x00_000d_130f_0101, 0x00_0016_1910_1010, 0x00_000e_100e_011e,
    0x08_081c_0808_0906, 0x00_0011_1111_130d, 0x00_0011_1111_0a04, 0x00_0011_1115_150a, 0x00_0011_0a04_0a11, 0x00_0011_110f_010e,
    0x00_001f_0204_081f, 0x02_0404_0804_0402, 0x04_0404_0404_0404, 0x08_0404_0204_0408, 0x00_0008_1502_0000,
];

pub struct Canvas {
    size: [usize; 2],
    pixels: Vec<u32>,
}
impl Canvas {
    pub fn new(size: [usize; 2]) -> Canvas {
        let mut c = Canvas { size, pixels: vec![BACK; size[0] * size[1]] };
        for y in [0, size[1] - 2] {
            c.fill([0, y], [size[0], 2], CHOSEN);
        }
        c
    }
    pub fn fill(&mut self, [x, y]: [usize; 2], [w, h]: [usize; 2], color: u32) {
        for row in self.pixels.chunks_exact_mut(self.size[0]).skip(y).take(h) {
            row[x..x + w].fill(color);
        }
    }
    /// Every dot of a letter is `dot` pixels wide and high.
    pub fn write(&mut self, [x, y]: [usize; 2], dot: usize, text: impl Iterator<Item = char>, color: u32) {
        for (n, c) in text.enumerate() {
            // Something else than ASCII is a box.
            let rows = (c as usize).checked_sub(32).and_then(|c| FONT.get(c)).copied().unwrap_or(0x1f_1111_1111_111f);
            for (row, column) in (0..7).flat_map(|row| (0..5).map(move |column| (row, column))) {
                if rows >> ((6 - row) * 8 + 4 - column) & 1 != 0 {
                    self.fill([x + (n * 6 + column) * dot, y + row * dot], [dot; 2], color);
                }
            }
        }
    }
    pub fn panel(self) -> Panel {
        Panel { size: self.size.map(|n| n as u32), pixels: self.pixels }
    }
}
