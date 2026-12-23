//! MPEG-2 video (ISO/IEC 13818-2), as far as progressive pictures go. Anything else is an error, not a wrong picture.

use crate::bits::Bits;
use crate::tables::{ALTERNATE, END, ESCAPE, INTRA, Kind, SCALES, Tables, ZIGZAG};
use anyhow::{Context, Result, bail, ensure};
use std::sync::{Arc, LazyLock};

static TABLES: LazyLock<Tables> = LazyLock::new(Tables::new);

/// Brightness at full size, and two colour planes at half of it. Sizes are multiples of 16.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub planes: [Vec<u8>; 3],
}
impl Picture {
    fn new(width: usize, height: usize) -> Picture {
        let n = width * height;
        Picture { width, height, planes: [vec![0; n], vec![128; n / 4], vec![128; n / 4]] }
    }
}

struct Sequence {
    size: [usize; 2],
    /// Pictures per second as a fraction.
    rate: (u32, u32),
    /// For intra blocks and others.
    weights: [[u8; 64]; 2],
}

/// What the picture header and its extension say.
#[derive(Clone, Copy, Default)]
struct Header {
    /// 1: I, 2: P, 3: B.
    kind: u32,
    /// Motion vector ranges: forward and backward, horizontal and vertical.
    range: [[u32; 2]; 2],
    precision: u32,
    linear: bool,
    second_table: bool,
    alternate: bool,
}

#[derive(Default)]
pub struct Decoder {
    data: Vec<u8>,
    /// Up to here there is no start code that has not been handled, except the one at the front.
    looked: usize,
    sequence: Option<Sequence>,
    header: Option<Header>,
    current: Option<Picture>,
    /// The last two pictures that others may refer to, in the order they are shown.
    references: [Option<Arc<Picture>>; 2],
    ready: std::collections::VecDeque<Arc<Picture>>,
    ended: bool,
}

impl Decoder {
    pub fn push(&mut self, data: &[u8]) {
        self.data.extend_from_slice(data);
    }
    /// No more data comes.
    pub fn end(&mut self) {
        self.ended = true;
    }
    /// Shown size, and pictures per second as a fraction. Known after the first picture.
    pub fn format(&self) -> Option<([usize; 2], (u32, u32))> {
        self.sequence.as_ref().map(|s| (s.size, s.rate))
    }

    /// The next picture in the order of showing, or `None` if more data is needed or everything was shown.
    pub fn picture(&mut self) -> Result<Option<Arc<Picture>>> {
        while self.ready.is_empty() {
            // The part behind a start code lasts until the next one.
            let Some(next) = self.data[self.looked..].windows(3).position(|w| w == [0, 0, 1]) else {
                self.looked = self.looked.max(self.data.len().saturating_sub(2));
                if self.ended {
                    let rest = std::mem::take(&mut self.data);
                    self.looked = 0;
                    self.part(&rest)?;
                    self.finish();
                    self.ready.extend(self.references[1].take());
                }
                break;
            };
            let at = self.looked + next;
            let part: Vec<u8> = self.data.drain(..at).collect();
            self.looked = 3;
            self.part(&part)?;
        }
        Ok(self.ready.pop_front())
    }

    /// One start code with what follows it.
    fn part(&mut self, d: &[u8]) -> Result<()> {
        if d.len() < 4 || d[..3] != [0, 0, 1] {
            // Before the first start code.
            return Ok(());
        }
        let (code, mut b) = (d[3], Bits::new(&d[4..]));
        match code {
            0 => {
                self.finish();
                b.skip(10);
                self.header = Some(Header { kind: b.get(3), ..Default::default() });
            }
            1..=0xaf => self.slice(code as usize - 1, &mut b).with_context(|| format!("slice {code}"))?,
            0xb3 => {
                self.finish();
                self.sequence(&mut b)?;
            }
            0xb5 => match b.get(4) {
                1 => {
                    b.skip(8);
                    ensure!(b.flag(), "interlaced video");
                    ensure!(b.get(2) == 1, "colour that is not at half size");
                    ensure!(b.get(4) == 0, "a very large picture");
                }
                3 => self.weights(&mut b)?,
                8 => self.extension(&mut b)?,
                _ => {}
            },
            0xb7 | 0xb8 => self.finish(),
            _ => {}
        }
        Ok(())
    }

    fn sequence(&mut self, b: &mut Bits) -> Result<()> {
        let size = [b.get(12) as usize, b.get(12) as usize];
        ensure!(size[0] > 0 && size[1] > 0, "a picture without size");
        b.skip(4);
        let rate = match b.get(4) {
            1 => (24000, 1001),
            2 => (24, 1),
            3 => (25, 1),
            4 => (30000, 1001),
            5 => (30, 1),
            6 => (50, 1),
            7 => (60000, 1001),
            8 => (60, 1),
            n => bail!("picture rate {n}"),
        };
        b.skip(18 + 1 + 10 + 1);
        if self.sequence.as_ref().is_some_and(|s| s.size != size) {
            self.references = [None, None];
        }
        self.sequence = Some(Sequence { size, rate, weights: [INTRA, [16; 64]] });
        self.weights(b)
    }
    fn weights(&mut self, b: &mut Bits) -> Result<()> {
        let s = self.sequence.as_mut().context("weights before a sequence")?;
        for w in &mut s.weights {
            if b.flag() {
                for at in ZIGZAG {
                    w[at as usize] = b.get(8) as u8;
                }
            }
        }
        Ok(())
    }
    fn extension(&mut self, b: &mut Bits) -> Result<()> {
        let h = self.header.as_mut().context("an extension before a picture")?;
        for v in h.range.iter_mut().flatten() {
            *v = b.get(4);
        }
        h.precision = b.get(2);
        ensure!(b.get(2) == 3, "a picture made of fields");
        b.skip(1);
        ensure!(b.flag(), "a picture with parts predicted from fields");
        ensure!(!b.flag(), "motion vectors for concealment");
        h.linear = !b.flag();
        h.second_table = b.flag();
        h.alternate = b.flag();
        Ok(())
    }

    /// The picture in work is complete.
    fn finish(&mut self) {
        let (Some(p), Some(h)) = (self.current.take(), self.header.take()) else { return };
        let p = Arc::new(p);
        if h.kind == 3 {
            self.ready.push_back(p);
        } else {
            // Pictures between it and the last one follow in the data but are shown before it.
            let [_, last] = std::mem::take(&mut self.references);
            self.ready.extend(last.clone());
            self.references = [last, Some(p)];
        }
    }

    fn slice(&mut self, row: usize, b: &mut Bits) -> Result<()> {
        let s = self.sequence.as_ref().context("no sequence before it")?;
        let h = self.header.context("no picture before it")?;
        ensure!((1..=3).contains(&h.kind) && h.range[0][0] != 0, "a picture of kind {}", h.kind);
        let [columns, rows] = s.size.map(|n| n.div_ceil(16));
        ensure!(row < rows, "outside of the picture");
        let sources = match h.kind {
            3 => [self.references[0].as_deref(), self.references[1].as_deref()],
            2 => [self.references[1].as_deref(), None],
            _ => [None, None],
        };
        let picture = self.current.get_or_insert_with(|| Picture::new(columns * 16, rows * 16));
        let mut scale = scaled(&h, b.get(5));
        if b.flag() {
            b.skip(8);
            while b.flag() {
                b.skip(8);
            }
        }
        let t = &*TABLES;
        let first = 1 << (7 + h.precision);
        let mut dc = [first; 3];
        let mut vectors = [[0i32; 2]; 2];
        let mut last = Kind::default();
        let mut column = 0;
        let mut started = false;
        while b.peek(23) != 0 && !b.is_past_end() {
            let mut step = 0;
            loop {
                match t.step.get(b).context("macroblock address")? {
                    34 => step += 33,
                    n => break step += n as usize,
                }
            }
            // At the start of the slice the step says where it begins; later, how many blocks are left out.
            for _ in 1..step {
                if started {
                    ensure!(column < columns, "too many blocks");
                    dc = [first; 3];
                    if h.kind == 2 {
                        vectors = [[0; 2]; 2];
                        last = Kind { forward: true, ..Default::default() };
                    }
                    ensure!(last.forward || last.backward, "a block left out where it cannot be");
                    predict(picture, sources, last, &vectors, column, row)?;
                }
                column += 1;
            }
            started = true;
            ensure!(column < columns, "too many blocks");
            let k = t.kind[h.kind as usize - 1].get(b).context("macroblock type")?;
            if k.quant {
                scale = scaled(&h, b.get(5));
            }
            for (n, on) in [k.forward, k.backward].into_iter().enumerate() {
                if on {
                    for axis in 0..2 {
                        vector(b, h.range[n][axis], &mut vectors[n][axis])?;
                    }
                }
            }
            let mut to_draw = k;
            if k.intra {
                vectors = [[0; 2]; 2];
            } else {
                dc = [first; 3];
                if h.kind == 2 && !k.forward {
                    vectors = [[0; 2]; 2];
                    to_draw.forward = true;
                }
                predict(picture, sources, to_draw, &vectors, column, row)?;
            }
            let pattern = match k {
                Kind { intra: true, .. } => 63,
                Kind { pattern: true, .. } => t.pattern.get(b).context("block pattern")?,
                _ => 0,
            };
            for n in (0..6).filter(|n| pattern >> (5 - n) & 1 != 0) {
                let plane = [0, 0, 0, 0, 1, 2][n];
                let mut block = [0i32; 64];
                let w = &s.weights[!k.intra as usize];
                coefficients(b, &h, k.intra.then_some(&mut dc[plane]), plane != 0, w, scale, &mut block)?;
                let (x, y, stride) = match n {
                    0..=3 => (column * 16 + n % 2 * 8, row * 16 + n / 2 * 8, picture.width),
                    _ => (column * 8, row * 8, picture.width / 2),
                };
                add(&mut picture.planes[plane][y * stride + x..], stride, &transform(&block), k.intra);
            }
            last = to_draw;
            column += 1;
        }
        ensure!(!b.is_past_end(), "the data ends too early");
        Ok(())
    }
}

fn scaled(h: &Header, code: u32) -> i32 {
    if h.linear { code as i32 * 2 } else { SCALES[code as usize] }
}

/// Reads the difference to the last vector and applies it.
fn vector(b: &mut Bits, range: u32, v: &mut i32) -> Result<()> {
    ensure!((1..=9).contains(&range), "motion vector range {range}");
    let code = TABLES.motion.get(b).context("motion vector")?;
    let f = 1 << (range - 1);
    let more = if code != 0 { b.get(range - 1) as i32 } else { 0 };
    let size = if code != 0 { (code.abs() - 1) * f + more + 1 } else { 0 };
    let new = *v + size * code.signum();
    // Vectors wrap around at the ends of their range.
    *v = (new + 16 * f).rem_euclid(32 * f) - 16 * f;
    Ok(())
}

/// The coefficients of one block, ready for the transform. `dc` is there for intra blocks.
fn coefficients(
    b: &mut Bits,
    h: &Header,
    dc: Option<&mut i32>,
    colour: bool,
    weights: &[u8; 64],
    scale: i32,
    out: &mut [i32; 64],
) -> Result<()> {
    let t = &*TABLES;
    let scan = if h.alternate { &ALTERNATE } else { &ZIGZAG };
    let intra = dc.is_some();
    let codes = &t.coefficients[(intra && h.second_table) as usize];
    let mut n = 0;
    let mut sum = 0;
    if let Some(dc) = dc {
        let size = t.dc[colour as usize].get(b).context("first coefficient")? as u32;
        if size > 0 {
            let v = b.get(size) as i32;
            *dc += if v >> (size - 1) != 0 { v } else { v - (1 << size) + 1 };
        }
        out[0] = *dc * (8 >> h.precision);
        sum = out[0];
        n = 1;
    } else if b.peek(1) == 1 {
        // There is no end before the first coefficient, so this one has a shorter code.
        b.skip(1);
        let v = put(if b.flag() { -1 } else { 1 }, weights[0], scale, false);
        (out[0], sum, n) = (v, v, 1);
    }
    loop {
        let (run, level) = match codes.get(b).context("coefficient")? {
            END => break,
            ESCAPE => (b.get(6) as u8, (b.get(12) as i32) << 20 >> 20),
            (run, level) => (run, if b.flag() { -(level as i32) } else { level as i32 }),
        };
        n += run as usize;
        ensure!(n < 64, "too many coefficients");
        let at = scan[n] as usize;
        out[at] = put(level, weights[at], scale, intra);
        sum += out[at];
        n += 1;
    }
    // Keeps the errors of different decoders from adding up.
    if sum & 1 == 0 {
        out[63] ^= 1;
    }
    Ok(())
}
fn put(level: i32, weight: u8, scale: i32, intra: bool) -> i32 {
    let v = 2 * level + if intra { 0 } else { level.signum() };
    (v * weight as i32 * scale / 32).clamp(-2048, 2047)
}

/// The inverse cosine transform.
fn transform(block: &[i32; 64]) -> [i32; 64] {
    type Row = [f32; 8];
    // cos(k * pi / 16) / 2
    const C: [f32; 8] =
        [0.5, 0.490_392_64, 0.461_939_77, 0.415_734_8, 0.353_553_4, 0.277_785_12, 0.191_341_72, 0.097_545_16];
    // Eight lanes at once: every lane is a column.
    fn pass(x: &[Row; 8]) -> [Row; 8] {
        let mut out = [[0.0; 8]; 8];
        for n in 0..8 {
            let f = |k: usize| x[k][n];
            let (a, b) = ((f(0) + f(4)) * C[4], (f(0) - f(4)) * C[4]);
            let (c, d) = (f(2) * C[2] + f(6) * C[6], f(2) * C[6] - f(6) * C[2]);
            let even = [a + c, b + d, b - d, a - c];
            let odd = [
                f(1) * C[1] + f(3) * C[3] + f(5) * C[5] + f(7) * C[7],
                f(1) * C[3] - f(3) * C[7] - f(5) * C[1] - f(7) * C[5],
                f(1) * C[5] - f(3) * C[1] + f(5) * C[7] + f(7) * C[3],
                f(1) * C[7] - f(3) * C[5] + f(5) * C[3] - f(7) * C[1],
            ];
            for k in 0..4 {
                out[k][n] = even[k] + odd[k];
                out[7 - k][n] = even[k] - odd[k];
            }
        }
        out
    }
    let turn = |x: &[Row; 8]| -> [Row; 8] { std::array::from_fn(|r| std::array::from_fn(|c| x[c][r])) };
    let x: [Row; 8] = std::array::from_fn(|r| std::array::from_fn(|c| block[r * 8 + c] as f32));
    let x = turn(&pass(&turn(&pass(&x))));
    std::array::from_fn(|n| (x[n / 8][n % 8] + 1024.5) as i32 - 1024)
}

fn add(to: &mut [u8], stride: usize, block: &[i32; 64], replace: bool) {
    for (line, from) in to.chunks_mut(stride).zip(block.chunks_exact(8)) {
        for (o, v) in line.iter_mut().zip(from) {
            *o = (if replace { 0 } else { *o as i32 } + v).clamp(0, 255) as u8;
        }
    }
}

/// Fills one macroblock from the reference pictures.
fn predict(
    to: &mut Picture,
    sources: [Option<&Picture>; 2],
    k: Kind,
    vectors: &[[i32; 2]; 2],
    column: usize,
    row: usize,
) -> Result<()> {
    let mut second = false;
    for (n, on) in [k.forward, k.backward].into_iter().enumerate() {
        if !on {
            continue;
        }
        // The first pictures after a cut may refer to some that are not there.
        let from = sources[n].context("a picture that others refer to is missing")?;
        for plane in 0..3 {
            let (size, half) = if plane == 0 { (16, 1) } else { (8, 2) };
            let (w, h) = (to.width / half, to.height / half);
            let [vx, vy] = vectors[n].map(|v| v / half as i32);
            let (x, y) = ((column * size) as i32 + (vx >> 1), (row * size) as i32 + (vy >> 1));
            let more = [(vx & 1) as usize, (vy & 1) as usize];
            let (fits_x, fits_y) = (x + (size + more[0]) as i32 <= w as i32, y + (size + more[1]) as i32 <= h as i32);
            ensure!(x >= 0 && y >= 0 && fits_x && fits_y, "a motion vector that leaves the picture");
            let from = &from.planes[plane][y as usize * w + x as usize..];
            let to = &mut to.planes[plane][row * size * w + column * size..];
            if size == 16 { copy::<16>(to, from, w, more, second) } else { copy::<8>(to, from, w, more, second) }
        }
        second = true;
    }
    Ok(())
}

/// `more` asks for the middle between a texel and its neighbour; `mean` for the middle with what is there.
fn copy<const N: usize>(to: &mut [u8], from: &[u8], stride: usize, more: [usize; 2], mean: bool) {
    for y in 0..N {
        let row =
            |down: usize, right: usize| -> &[u8; N] { from[(y + down) * stride + right..][..N].try_into().unwrap() };
        let out: &mut [u8; N] = (&mut to[y * stride..][..N]).try_into().unwrap();
        let (a, b, c, d) = (row(0, 0), row(0, more[0]), row(more[1], 0), row(more[1], more[0]));
        let mut line = [0u8; N];
        match more {
            [0, 0] => line = *a,
            [1, 1] => {
                for n in 0..N {
                    line[n] = ((a[n] as u16 + b[n] as u16 + c[n] as u16 + d[n] as u16 + 2) >> 2) as u8;
                }
            }
            _ => {
                for n in 0..N {
                    line[n] = ((a[n] as u16 + d[n] as u16 + 1) >> 1) as u8;
                }
            }
        }
        if mean {
            for n in 0..N {
                line[n] = ((out[n] as u16 + line[n] as u16 + 1) >> 1) as u8;
            }
        }
        *out = line;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transform_is_the_one_of_the_standard() {
        let mut seed = 7u32;
        for _ in 0..200 {
            let mut f = [0i32; 64];
            for v in &mut f {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                *v = (seed >> 16) as i32 % 300 - 150;
            }
            let got = transform(&f);
            let k = |u: usize| if u == 0 { 0.5f64.sqrt() } else { 1.0 };
            let c = |x: usize, u: usize| ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0).cos();
            for (n, v) in got.iter().enumerate() {
                let (y, x) = (n / 8, n % 8);
                let sum: f64 =
                    (0..64).map(|m| k(m / 8) * k(m % 8) * f[m] as f64 * c(y, m / 8) * c(x, m % 8)).sum::<f64>() / 4.0;
                assert!((*v as f64 - sum).abs() < 0.51, "{v} for {sum}");
            }
        }
    }

    #[test]
    fn vectors_wrap_around() {
        // Code for +1, then the same again at the end of the range.
        let mut v = 14;
        let d = [0b0100_1000];
        let mut b = Bits::new(&d);
        vector(&mut b, 1, &mut v).unwrap();
        assert_eq!(v, 15);
        vector(&mut b, 1, &mut v).unwrap();
        assert_eq!(v, -16);
    }

    #[test]
    fn halfway_samples_are_rounded_up() {
        let from: Vec<u8> = (0..81).map(|n| (n % 9 + n / 9 * 2) as u8).collect();
        let mut to = vec![0; 81];
        copy::<8>(&mut to, &from, 9, [1, 1], false);
        // (0 + 1 + 2 + 3 + 2) / 4
        assert_eq!(to[0], 2);
        copy::<8>(&mut to, &from, 9, [1, 0], true);
        assert_eq!(to[0], 2);
    }
}
