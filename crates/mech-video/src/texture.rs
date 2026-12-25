//! Textures as they lie in guest memory, and what they become on the host.

use ash::vk::{ComponentMapping, ComponentSwizzle, Format};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shape {
    Flat,
    Volume,
    Cube,
}

/// Everything about a texture except its contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Description {
    /// Place: location (0 local, 1 main) in the top bit, offset below.
    pub place: u32,
    /// Format number without the flags for linear order and texel coordinates.
    pub format: u8,
    pub linear: bool,
    pub shape: Shape,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub levels: u32,
    pub pitch: u32,
}

pub struct Level {
    pub face: u32,
    pub level: u32,
    pub size: [u32; 3],
    pub data: Vec<u8>,
}

impl Description {
    /// From the registers of one unit; `None` if it is off or describes nothing.
    pub fn new(r: &[u32; 8], control3: u32) -> Option<Description> {
        let (format, size) = (r[1], r[6]);
        if r[3] >> 31 == 0 || size >> 16 == 0 || size & 0xffff == 0 {
            return None;
        }
        let kind = (format >> 8) as u8;
        let dimension = format >> 4 & 15;
        let shape = match dimension {
            _ if format & 4 != 0 => Shape::Cube,
            3 => Shape::Volume,
            _ => Shape::Flat,
        };
        let (width, height) = (size >> 16, if dimension == 1 { 1 } else { size & 0xffff });
        let depth = if shape == Shape::Volume { (control3 >> 20).max(1) } else { 1 };
        let most = 32 - width.max(height).max(depth).leading_zeros();
        Some(Description {
            place: (format & 3 == 2) as u32 * (1 << 31) | r[0] & 0x7fff_ffff,
            format: kind & !0x60,
            linear: kind & 0x20 != 0,
            shape,
            width,
            height,
            depth,
            levels: (format >> 16 & 0xffff).clamp(1, most),
            pitch: control3 & 0xf_ffff,
        })
    }

    /// Bytes of one element, and texels along its side.
    pub fn element(&self) -> Option<(u32, u32)> {
        Some(match self.format {
            0x81 => (1, 1),
            0x82..=0x84 | 0x8b | 0x8f | 0x92..=0x94 | 0x97 | 0x9d => (2, 1),
            0x85 | 0x90 | 0x91 | 0x95 | 0x9c | 0x9e | 0x9f => (4, 1),
            0x86 => (8, 4),
            0x87 | 0x88 => (16, 4),
            0x9a => (8, 1),
            0x9b => (16, 1),
            _ => return None,
        })
    }

    fn faces(&self) -> u32 {
        if self.shape == Shape::Cube { 6 } else { 1 }
    }
    fn level_size(&self, l: u32) -> [u32; 3] {
        [self.width, self.height, self.depth].map(|n| (n >> l).max(1))
    }
    /// Bytes from one row of elements to the next.
    fn row(&self, l: u32, bytes: u32, side: u32) -> u32 {
        let tight = self.level_size(l)[0].div_ceil(side) * bytes;
        if self.linear && self.pitch != 0 { self.pitch } else { tight }
    }
    fn face_bytes(&self) -> Option<u32> {
        let (bytes, side) = self.element()?;
        let level = |l| {
            let [_, h, d] = self.level_size(l);
            self.row(l, bytes, side) * h.div_ceil(side) * d
        };
        let n: u32 = (0..self.levels).map(level).sum();
        Some(if self.faces() == 6 { n.next_multiple_of(128) } else { n })
    }
    /// Size in guest memory.
    pub fn bytes(&self) -> Option<u32> {
        Some(self.face_bytes()? * self.faces())
    }

    /// Whether it holds depth, which units compare with or read as a colour.
    pub fn is_depth(&self) -> bool {
        matches!(self.format, 0x90..=0x93)
    }

    /// Host format, and which of its channels the chip's A, R, G, B come from.
    pub fn host(&self) -> Option<(Format, [ComponentSwizzle; 4])> {
        use ComponentSwizzle as C;
        let plain = [C::A, C::R, C::G, C::B];
        let solid = [C::ONE, C::R, C::G, C::B];
        Some(match self.format {
            0x81 => (Format::R8_UNORM, [C::ONE, C::R, C::R, C::R]),
            0x82 => (Format::A1R5G5B5_UNORM_PACK16, plain),
            0x9d => (Format::A1R5G5B5_UNORM_PACK16, solid),
            0x83 | 0x85 => (Format::B8G8R8A8_UNORM, plain),
            0x9e => (Format::B8G8R8A8_UNORM, solid),
            0x84 => (Format::R5G6B5_UNORM_PACK16, solid),
            0x86 => (Format::BC1_RGBA_UNORM_BLOCK, plain),
            0x87 => (Format::BC2_UNORM_BLOCK, plain),
            0x88 => (Format::BC3_UNORM_BLOCK, plain),
            0x8b => (Format::R8G8_UNORM, [C::G, C::R, C::G, C::R]),
            0x90 => (Format::D32_SFLOAT, plain),
            0x94 => (Format::R16_UNORM, [C::R, C::ONE, C::R, C::ONE]),
            0x95 => (Format::R16G16_UNORM, [C::G, C::R, C::G, C::R]),
            0x97 => (Format::R5G5B5A1_UNORM_PACK16, plain),
            0x9a => (Format::R16G16B16A16_SFLOAT, plain),
            0x9b => (Format::R32G32B32A32_SFLOAT, plain),
            0x9c => (Format::R32_SFLOAT, [C::R; 4]),
            0x9f => (Format::R16G16_SFLOAT, [C::R, C::G, C::R, C::G]),
            _ => return None,
        })
    }

    /// Face, level, place and pitch of every level, if they are plain rectangles in memory.
    pub fn rectangles(&self) -> Option<Vec<(u32, u32, u32, u32)>> {
        let (bytes, side) = self.element()?;
        if !self.linear || side != 1 || self.shape == Shape::Volume {
            return None;
        }
        let face = self.face_bytes()?;
        let mut out = Vec::new();
        for f in 0..self.faces() {
            let mut place = self.place.checked_add(f * face)?;
            for l in 0..self.levels {
                let row = self.row(l, bytes, side);
                out.push((f, l, place, row));
                place += row * self.level_size(l)[1];
            }
        }
        Some(out)
    }
    pub fn size_of_level(&self, l: u32) -> [u32; 2] {
        [self.width, self.height].map(|n| (n >> l).max(1))
    }

    /// Every level of every face, in the host's order and byte order.
    pub fn decode(&self, data: &[u8]) -> Option<Vec<Level>> {
        let (bytes, side) = self.element()?;
        let face = self.face_bytes()?;
        let mut out = Vec::new();
        for f in 0..self.faces() {
            let mut at = (f * face) as usize;
            for l in 0..self.levels {
                let size = self.level_size(l);
                let (w, h) = (size[0].div_ceil(side), size[1].div_ceil(side));
                let row = self.row(l, bytes, side);
                let whole = (row * h * size[2]) as usize;
                let from = data.get(at..at + whole)?;
                let mut to = vec![0; (w * h * size[2] * bytes) as usize];
                if self.linear || side == 4 {
                    let tight = (w * bytes) as usize;
                    for (t, f) in to.chunks_exact_mut(tight).zip(from.chunks_exact(row as usize)) {
                        t.copy_from_slice(&f[..tight]);
                    }
                } else {
                    unswizzle(from, &mut to, [w, h, size[2]], bytes as usize);
                }
                self.order(&mut to);
                out.push(Level { face: f, level: l, size, data: to });
                at += whole;
            }
        }
        Some(out)
    }

    /// Turns big-endian elements into the host format.
    fn order(&self, d: &mut Vec<u8>) {
        match self.format {
            0x81 | 0x86..=0x88 => {}
            0x83 => {
                *d = d
                    .chunks_exact(2)
                    .flat_map(|c| [c[1] & 15, c[1] >> 4, c[0] & 15, c[0] >> 4].map(|n| n * 17))
                    .collect();
            }
            // 24 bits of depth, then 8 of stencil, which sampling does not see.
            0x90 => d.chunks_exact_mut(4).for_each(|c| {
                let v = u32::from_be_bytes([0, c[0], c[1], c[2]]);
                c.copy_from_slice(&(v as f32 / 0xff_ffff as f32).to_le_bytes());
            }),
            0x85 | 0x9b | 0x9c | 0x9e => d.chunks_exact_mut(4).for_each(<[u8]>::reverse),
            _ => d.chunks_exact_mut(2).for_each(|c| c.swap(0, 1)),
        }
    }
}

/// Texels in the chip's own order: the bits of the coordinates take turns, as long as each still has some.
fn unswizzle(from: &[u8], to: &mut [u8], [w, h, d]: [u32; 3], bytes: usize) {
    let spread = |axis: usize| -> Vec<u32> {
        let bits = [w, h, d].map(|n| n.ilog2());
        let mut place = Vec::new();
        let mut next = 0;
        for b in 0..16 {
            for (a, n) in bits.iter().enumerate() {
                if b < *n {
                    if a == axis {
                        place.push(next);
                    }
                    next += 1;
                }
            }
        }
        (0..[w, h, d][axis]).map(|v| place.iter().enumerate().map(|(i, p)| (v >> i & 1) << p).sum()).collect()
    };
    let (sx, sy, sz) = (spread(0), spread(1), spread(2));
    let mut out = to.chunks_exact_mut(bytes);
    for z in &sz {
        for y in &sy {
            for x in &sx {
                let i = (x + y + z) as usize * bytes;
                if let (Some(o), Some(f)) = (out.next(), from.get(i..i + bytes)) {
                    o.copy_from_slice(f);
                }
            }
        }
    }
}

/// The unit's own rearrangement of channels on top of the format's.
pub fn mapping(remap: u32, argb: [ComponentSwizzle; 4]) -> ComponentMapping {
    let pick = |n: u32| match remap >> (8 + 2 * n) & 3 {
        0 => ComponentSwizzle::ZERO,
        1 => ComponentSwizzle::ONE,
        _ => argb[(remap >> (2 * n) & 3) as usize],
    };
    ComponentMapping { a: pick(0), r: pick(1), g: pick(2), b: pick(3) }
}

/// A quick 64-bit digest for noticing that memory changed.
pub fn digest(d: &[u8]) -> u64 {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut lanes = [K, K << 1, K << 2, K << 3];
    let mut chunks = d.chunks_exact(32);
    for c in &mut chunks {
        for (n, l) in lanes.iter_mut().enumerate() {
            let v = u64::from_le_bytes(c[n * 8..n * 8 + 8].try_into().unwrap());
            *l = (*l ^ v).wrapping_mul(K).rotate_left(29);
        }
    }
    let mut h = d.len() as u64;
    for b in chunks.remainder() {
        h = (h ^ *b as u64).wrapping_mul(K);
    }
    for l in lanes {
        h = (h ^ l).wrapping_mul(K);
        h ^= h >> 32;
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(format: u8, w: u32, h: u32, levels: u32) -> Description {
        Description {
            place: 0,
            format,
            linear: false,
            shape: Shape::Flat,
            width: w,
            height: h,
            depth: 1,
            levels,
            pitch: 0,
        }
    }

    #[test]
    fn swizzled_texels_find_their_place() {
        // 4x2: x0 y0 x1 make up the index.
        let t = flat(0x81, 4, 2, 1);
        let l = t.decode(&[0, 1, 2, 3, 4, 5, 6, 7]).unwrap();
        assert_eq!(l[0].data, [0, 1, 4, 5, 2, 3, 6, 7]);
    }

    #[test]
    fn depth_loses_its_stencil() {
        let l = flat(0x90, 2, 1, 1).decode(&[0xff, 0xff, 0xff, 0x12, 0x80, 0, 0, 0xff]).unwrap();
        let v: Vec<f32> = l[0].data.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        assert_eq!(v[0], 1.0);
        assert_eq!((v[1] * 16777215.0).round(), 8388608.0);
    }

    #[test]
    fn sizes_of_levels_add_up() {
        assert_eq!(flat(0x85, 8, 4, 4).bytes(), Some((32 + 8 + 2 + 1) * 4));
        assert_eq!(flat(0x86, 8, 8, 4).bytes(), Some(32 + 8 + 8 + 8));
        let cube = Description { shape: Shape::Cube, ..flat(0x86, 8, 8, 1) };
        assert_eq!(cube.bytes(), Some(6 * 128));
        assert_eq!(cube.decode(&[0; 768]).unwrap().len(), 6);
        let pitched = Description { linear: true, pitch: 64, ..flat(0x85, 8, 4, 1) };
        assert_eq!(pitched.bytes(), Some(256));
    }

    #[test]
    fn colours_come_out_in_host_order() {
        assert_eq!(flat(0x85, 1, 1, 1).decode(&[1, 2, 3, 4]).unwrap()[0].data, [4, 3, 2, 1]);
        // A4R4G4B4 0x1234: alpha 1, red 2, green 3, blue 4.
        assert_eq!(flat(0x83, 1, 1, 1).decode(&[0x12, 0x34]).unwrap()[0].data, [0x44, 0x33, 0x22, 0x11]);
    }

    #[test]
    fn a_plain_remap_keeps_the_channels() {
        use ComponentSwizzle as C;
        let m = mapping(0xaae4, [C::A, C::R, C::G, C::B]);
        assert_eq!((m.r, m.g, m.b, m.a), (C::R, C::G, C::B, C::A));
        assert_eq!(mapping(0xa9e4, [C::A, C::R, C::G, C::B]).a, C::ONE);
    }
}
