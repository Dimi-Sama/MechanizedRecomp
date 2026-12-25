//! Fragment programs: from the graphics chip's instructions to WGSL.
//!
//! Constants sit between the instructions, and programs patch them there. They are taken out, so that a program with
//! new constants is still the same program.

use crate::quick::Code;
use crate::vertex::{XYZW, condition};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::hash::{Hash, Hasher};

/// What a texture unit holds, as far as the program's code depends on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Unit {
    #[default]
    Flat,
    Volume,
    Cube,
    /// A depth target that is read as if it were a colour texture of the same bits.
    DepthAsColor,
    /// A depth target that is compared with the third coordinate.
    Shadow,
}

/// All kinds, each at its number.
pub const UNITS: [Unit; 5] = [Unit::Flat, Unit::Volume, Unit::Cube, Unit::DepthAsColor, Unit::Shadow];

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Key {
    /// Instructions without the constants between them.
    pub code: Code,
    pub units: [Unit; 16],
    /// Units whose coordinates count texels.
    pub texels: u16,
    /// Shader control: bit 6 full-precision results, bits 1..=3 depth.
    pub control: u32,
    /// Alpha test function (1..=8), or 0.
    pub alpha: u8,
    /// Colour targets that are written.
    pub targets: u8,
}

impl Hash for Key {
    /// Every draw looks its key up, so this is in few pieces.
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.code.hash(h);
        h.write_u64(self.units.iter().fold(0, |all, u| all << 4 | *u as u64));
        h.write_u64(
            (self.control as u64) << 32 | (self.texels as u64) << 16 | (self.alpha as u64) << 8 | self.targets as u64,
        );
    }
}

pub struct Fragment {
    pub wgsl: String,
}

/// Halfwords are exchanged in memory.
fn word(b: &[u8]) -> u32 {
    u32::from_be_bytes(b[..4].try_into().unwrap()).rotate_left(16)
}
fn reads_constant(i: &[u32; 4]) -> bool {
    !branch(i) && (1..4).any(|n| i[n] & 3 == 2)
}
fn branch(i: &[u32; 4]) -> bool {
    i[2] >> 31 != 0
}

/// A program as it lies in memory: instructions, constants, and the byte offset of each instruction.
#[derive(Default, Clone)]
pub struct Parsed {
    pub code: Vec<[u32; 4]>,
    pub constants: Vec<[u32; 4]>,
}
pub fn parse(bytes: &[u8]) -> Option<Parsed> {
    let mut p = Parsed::default();
    let mut at = 0;
    loop {
        let q = bytes.get(at..at + 16)?;
        let i: [u32; 4] = std::array::from_fn(|n| word(&q[n * 4..]));
        at += 16;
        p.code.push(i);
        if reads_constant(&i) {
            let q = bytes.get(at..at + 16)?;
            p.constants.push(std::array::from_fn(|n| word(&q[n * 4..])));
            at += 16;
        }
        if i[0] & 1 != 0 {
            return Some(p);
        }
    }
}

/// Attributes the program reads (bits by number) and texture units it samples.
pub fn uses(code: &[[u32; 4]]) -> (u16, u16) {
    let (mut inputs, mut units) = (0, 0);
    for i in code {
        let op = i[0] >> 24 & 63;
        if !branch(i) {
            if (1..4).any(|n| i[n] & 3 == 1) {
                inputs |= 1 << (i[0] >> 13 & 15);
            }
            if matches!(op, 0x17..=0x19 | 0x2f | 0x31) {
                units |= 1 << (i[0] >> 17 & 15);
            }
        }
    }
    (inputs, units)
}

struct Writer<'a> {
    key: &'a Key,
    out: String,
    /// Registers in use: full ones, and halves by their own numbers.
    full: BTreeSet<u32>,
    half: BTreeSet<u32>,
    constants: usize,
    /// Two halves share the bits of a full register, and the program uses both views of these. For each component of the
    /// full register, as bits: whether it is up to date, and whether the two components of a half are that lie in it.
    shared: BTreeMap<u32, (u32, u32)>,
    /// Numbers names.
    names: u32,
}
/// All components of a register.
const ALL: u32 = 15;
/// The components of a full register that hold these components of half `n`, which is named by its own number.
fn holders(n: u32, components: u32) -> u32 {
    ((components & 3 != 0) as u32 | ((components & 12 != 0) as u32) << 1) << (n % 2 * 2)
}

/// Components of source `n` that decide the result, when the instruction writes the components in `mask`.
fn lanes(op: u32, n: usize, mask: u32) -> u32 {
    match op {
        0x1..=0x4 | 0x8..=0x11 | 0x15 | 0x16 | 0x1f => mask,
        0x3a | 0x3b if n == 1 => mask,
        0x5 | 0x36 | 0x39 => 7,
        0x24 | 0x29 | 0x38 => 3,
        0x2e if n < 3 => 3,
        0x14 | 0x1a..=0x1d | 0x22 | 0x23 | 0x25 | 0x26 | 0x28 | 0x2a | 0x2d | 0x2e | 0x3a | 0x3b => 1,
        _ => ALL,
    }
}

impl Writer<'_> {
    fn register(&mut self, n: u32, half: bool) -> String {
        if half {
            self.half.insert(n);
            format!("h{n}")
        } else {
            self.full.insert(n);
            format!("r{n}")
        }
    }

    /// Makes components of a register current that were last written under the register's other name.
    fn need(&mut self, n: u32, half: bool, components: u32) {
        let full = if half { n / 2 } else { n };
        let wanted = if half { holders(n, components) } else { components };
        let Some((whole, halves)) = self.shared.get_mut(&full) else { return };
        let current = if half { halves } else { whole };
        let missing = wanted & !*current;
        *current |= wanted;
        for k in (0..4).filter(|k| missing >> k & 1 != 0) {
            let r = self.register(full, false);
            let h = self.register(full * 2 + k / 2, true);
            let (x, [a, b]) = (XYZW[k as usize], if k % 2 == 0 { ["x", "y"] } else { ["z", "w"] });
            if half {
                self.names += 1;
                let t = self.names;
                let _ = writeln!(self.out, "let t{t} = unpack2x16float(bitcast<u32>({r}.{x}));");
                let _ = writeln!(self.out, "{h}.{a} = t{t}.x; {h}.{b} = t{t}.y;");
            } else {
                let _ = writeln!(self.out, "{r}.{x} = bitcast<f32>(pack2x16float({h}.{a}{b}));");
            }
        }
    }
    /// Makes everything current under both names. Ways through the program that meet have to agree about this.
    fn settle(&mut self) {
        for n in self.shared.keys().copied().collect::<Vec<_>>() {
            self.need(n, false, ALL);
            self.need(n * 2, true, ALL);
            self.need(n * 2 + 1, true, ALL);
        }
    }
    /// Before an instruction writes these components, and may leave them as they are.
    fn change(&mut self, n: u32, half: bool, components: u32, always: bool) {
        // What stays has to be current: all of it, or the other component of a pair.
        let split = [3, 12].into_iter().filter(|p| components & p != 0 && components & p != *p).sum();
        self.need(
            n,
            half,
            if !always {
                components
            } else if half {
                split
            } else {
                0
            },
        );
        let full = if half { n / 2 } else { n };
        if let Some((whole, halves)) = self.shared.get_mut(&full) {
            let touched = if half { holders(n, components) } else { components };
            let (new, old) = if half { (halves, whole) } else { (whole, halves) };
            *new |= touched;
            *old &= !touched;
        }
    }

    fn source(&mut self, i: &[u32; 4], n: usize, constant: usize) -> String {
        let s = i[n];
        let mut e = match s & 3 {
            0 => self.register(s >> 2 & 63, s >> 8 & 1 != 0),
            1 => match i[0] >> 13 & 15 {
                0 => "wpos".into(),
                14 => "facing".into(),
                15 => "vec4f()".into(),
                k => format!("in{k}"),
            },
            _ => format!("k[{constant}]"),
        };
        let swizzle: String = [9, 11, 13, 15].iter().map(|b| XYZW[(s >> b & 3) as usize]).collect();
        if swizzle != "xyzw" {
            e = format!("{e}.{swizzle}");
        }
        if s >> if n == 1 { 29 } else { 18 } & 1 != 0 {
            e = format!("abs({e})");
        }
        if s >> 17 & 1 != 0 {
            e = format!("(-{e})");
        }
        e
    }

    fn sample(&self, i: &[u32; 4], op: u32) -> Result<String, String> {
        let unit = i[0] >> 17 & 15;
        let kind = self.key.units[unit as usize];
        let mut at = if op == 0x18 { "(s0 / s0.w)".to_string() } else { "s0".to_string() };
        if self.key.texels >> unit & 1 != 0 {
            at = format!("({at} * px.size[{unit}])");
        }
        let (texture, sampler) = (format!("tex{unit}"), format!("smp{unit}"));
        let place = match kind {
            Unit::Volume | Unit::Cube => format!("{at}.xyz"),
            _ => format!("{at}.xy"),
        };
        if kind == Unit::Shadow {
            return Ok(format!("vec4f(textureSampleCompareLevel({texture}, {sampler}, {place}, {at}.z))"));
        }
        let (function, more) = match op {
            0x17 | 0x18 => ("textureSample", String::new()),
            0x2f => ("textureSampleLevel", ", s0.w".into()),
            0x31 => ("textureSampleBias", ", clamp(s0.w, -16.0, 15.99)".into()),
            0x19 if matches!(kind, Unit::Volume | Unit::Cube) => ("textureSampleGrad", ", s1.xyz, s2.xyz".into()),
            0x19 => ("textureSampleGrad", ", s1.xy, s2.xy".into()),
            _ => return Err(format!("texture operation {op:#x}")),
        };
        let e = format!("{function}({texture}, {sampler}, {place}{more})");
        Ok(if kind == Unit::DepthAsColor { format!("depth_bits({e}.x)") } else { e })
    }

    /// The condition that guards an instruction, or `None` if it always runs.
    fn guard(i: &[u32; 4]) -> Option<(u32, [usize; 4], u32)> {
        let bits = i[1] >> 18 & 7;
        let swizzle = [21, 23, 25, 27].map(|b| (i[1] >> b & 3) as usize);
        (bits != 7).then_some((bits, swizzle, i[1] >> 31))
    }
    fn guard_any(i: &[u32; 4]) -> String {
        let Some((bits, swizzle, cc)) = Self::guard(i) else { return "true".into() };
        let t: BTreeSet<String> = swizzle.iter().map(|k| condition(bits, &format!("cc{cc}.{}", XYZW[*k]))).collect();
        format!("({})", t.into_iter().collect::<Vec<_>>().join(" || "))
    }

    fn instruction(&mut self, i: &[u32; 4], constant: usize) -> Result<(), String> {
        let op = i[0] >> 24 & 63;
        if matches!(op, 0 | 0x3d | 0x3e) {
            return Ok(());
        }
        if op == 0x12 {
            let _ = writeln!(self.out, "if {} {{ discard; }}", Self::guard_any(i));
            return Ok(());
        }
        let sources: &[usize] = match op {
            0x1
            | 0x10
            | 0x11
            | 0x13..=0x18
            | 0x1a..=0x1e
            | 0x22..=0x25
            | 0x27..=0x2a
            | 0x2c
            | 0x2d
            | 0x2f
            | 0x31
            | 0x39 => &[1],
            0x20 | 0x21 => &[],
            0x4 | 0x19 | 0x1f | 0x2b | 0x2e => &[1, 2, 3],
            0x2 | 0x3 | 0x5..=0xf | 0x26 | 0x36 | 0x38 | 0x3a | 0x3b => &[1, 2],
            _ => return Err(format!("fragment operation {op:#x}")),
        };
        let guard = Self::guard(i);
        let store = i[0] >> 30 & 1 == 0;
        let (n, half, mask) = (i[0] >> 1 & 63, i[0] >> 7 & 1 != 0, i[0] >> 9 & 15);
        for k in sources.iter().filter(|k| i[**k] & 3 == 0) {
            let s = i[*k];
            let read =
                (0..4).filter(|l| lanes(op, *k, mask) >> l & 1 != 0).fold(0, |m, l| m | 1 << (s >> (9 + 2 * l) & 3));
            self.need(s >> 2 & 63, s >> 8 & 1 != 0, read);
        }
        if store {
            self.change(n, half, mask, guard.is_none());
        }
        let _ = writeln!(self.out, "{{");
        if let Some((_, _, r)) = guard {
            // The guard may read the code that this instruction sets, so it tests the old one.
            let _ = writeln!(self.out, "let old{r} = cc{r};");
        }
        for n in sources {
            let s = self.source(i, *n, constant);
            let _ = writeln!(self.out, "let s{} = {s};", n - 1);
        }
        let all = |e: &str| format!("vec4f({e})");
        let compare = |op: &str| format!("select(vec4f(), vec4f(1.0), s0 {op} s1)");
        let e = match op {
            0x1 => "s0".into(),
            0x2 => "s0 * s1".into(),
            0x3 => "s0 + s1".into(),
            0x4 => "s0 * s1 + s2".into(),
            0x5 => all("dot(s0.xyz, s1.xyz)"),
            0x6 => all("dot(s0, s1)"),
            0x7 => "vec4f(1.0, s0.y * s1.y, s0.z, s1.w)".into(),
            0x8 => "min(s0, s1)".into(),
            0x9 => "max(s0, s1)".into(),
            0xa => compare("<"),
            0xb => compare(">="),
            0xc => compare("<="),
            0xd => compare(">"),
            0xe => compare("!="),
            0xf => compare("=="),
            0x10 => "fract(s0)".into(),
            0x11 => "floor(s0)".into(),
            0x13 => all("bitcast<f32>(pack4x8snorm(s0))"),
            0x14 => "unpack4x8snorm(bitcast<u32>(s0.x))".into(),
            0x15 => "dpdx(s0)".into(),
            0x16 => "dpdy(s0)".into(),
            0x17..=0x19 | 0x2f | 0x31 => self.sample(i, op)?,
            0x1a => all("1.0 / s0.x"),
            0x1b => all("inverseSqrt(abs(s0.x))"),
            0x1c => all("exp2(s0.x)"),
            0x1d => all("log2(abs(s0.x))"),
            0x1e => {
                "vec4f(1.0, max(s0.x, 0.0), select(0.0, exp2(s0.w * log2(max(s0.y, 1e-30))), s0.x > 0.0), 1.0)".into()
            }
            0x1f => "s0 * s1 + (vec4f(1.0) - s0) * s2".into(),
            0x20 => "vec4f(1.0)".into(),
            0x21 => "vec4f()".into(),
            0x22 => all("cos(s0.x)"),
            0x23 => all("sin(s0.x)"),
            0x24 => all("bitcast<f32>(pack2x16float(s0.xy))"),
            0x25 => "unpack2x16float(bitcast<u32>(s0.x)).xyxy".into(),
            0x26 => all("pow(abs(s0.x), s1.x)"),
            0x27 | 0x2c => all("bitcast<f32>(pack4x8unorm(s0))"),
            0x28 | 0x2d => "unpack4x8unorm(bitcast<u32>(s0.x))".into(),
            0x29 => all("bitcast<f32>(pack2x16snorm(s0.xy))"),
            0x2a => "unpack2x16snorm(bitcast<u32>(s0.x)).xyxy".into(),
            0x2b => "(s0.xyxy + s1.xxxx * s2.xzxz + s1.yyyy * s2.ywyw)".into(),
            0x2e => all("dot(s0.xy, s1.xy) + s2.x"),
            0x36 => "vec4f(2.0 * dot(s0.xyz, s1.xyz) / dot(s0.xyz, s0.xyz) * s0.xyz - s1.xyz, 0.0)".into(),
            0x38 => all("dot(s0.xy, s1.xy)"),
            0x39 => "vec4f(s0.xyz * inverseSqrt(dot(s0.xyz, s0.xyz)), 0.0)".into(),
            0x3a => "s0 / s1.xxxx".into(),
            // Safe where the divisor is zero and the dividend too.
            _ => "select(s0 * inverseSqrt(abs(s1.x)), vec4f(), s0 == vec4f())".to_string(),
        };
        let mut e = e;
        if matches!(op, 0x17..=0x19 | 0x2f | 0x31) && i[0] >> 21 & 1 != 0 {
            e = format!("({e}) * 2.0 - 1.0");
        }
        let scale = ["", "2.0", "4.0", "8.0", "", "0.5", "0.25", "0.125"][(i[2] >> 28 & 7) as usize];
        if !scale.is_empty() {
            e = format!("({e}) * {scale}");
        }
        e = match (i[0] >> 31, i[0] >> 22 & 3) {
            (1, _) => format!("saturate({e})"),
            (_, 2) => format!("clamp({e}, vec4f(-2.0), vec4f(2.0))"),
            (_, 3) => format!("clamp({e}, vec4f(-1.0), vec4f(1.0))"),
            _ => e,
        };
        let _ = writeln!(self.out, "let v = {e};");
        let to = store.then(|| self.register(n, half));
        let cc = (i[0] >> 8 & 1 != 0).then(|| format!("cc{}", i[1] >> 30 & 1));
        for to in to.iter().chain(&cc) {
            if mask == ALL && guard.is_none() {
                let _ = writeln!(self.out, "{to} = v;");
                continue;
            }
            for (k, c) in XYZW.iter().enumerate().filter(|(k, _)| mask >> k & 1 != 0) {
                let _ = match guard {
                    Some((bits, swizzle, r)) => {
                        let condition = condition(bits, &format!("old{r}.{}", XYZW[swizzle[k]]));
                        writeln!(self.out, "{to}.{c} = select({to}.{c}, v.{c}, {condition});")
                    }
                    None => writeln!(self.out, "{to}.{c} = v.{c};"),
                };
            }
        }
        let _ = writeln!(self.out, "}}");
        Ok(())
    }
}

/// Full registers whose halves the program uses under their own names as well.
fn shared(code: &[[u32; 4]], outputs: &[(u32, bool)]) -> BTreeSet<u32> {
    let (mut full, mut half) = (BTreeSet::new(), BTreeSet::new());
    let mut note = |n: u32, h: bool| {
        if h {
            half.insert(n / 2)
        } else {
            full.insert(n)
        };
    };
    for i in code.iter().filter(|i| !branch(i)) {
        if i[0] >> 30 & 1 == 0 && !matches!(i[0] >> 24 & 63, 0 | 0x12 | 0x3d | 0x3e) {
            note(i[0] >> 1 & 63, i[0] >> 7 & 1 != 0);
        }
        for s in &i[1..] {
            // Unused operands have the pattern of register 0 with a plain swizzle; counting them costs little.
            if s & 3 == 0 && s >> 2 & 63 < 48 {
                note(s >> 2 & 63, s >> 8 & 1 != 0);
            }
        }
    }
    for (n, h) in outputs {
        note(*n, *h);
    }
    full.intersection(&half).copied().collect()
}

pub fn translate(key: &Key) -> Result<Fragment, String> {
    let wide = key.control & 0x40 != 0;
    let outputs: Vec<(u32, bool)> =
        if wide { [0, 2, 3, 4].map(|n| (n, false)).to_vec() } else { [0, 4, 6, 8].map(|n| (n, true)).to_vec() };
    let outputs: Vec<_> = outputs.into_iter().enumerate().filter(|(n, _)| key.targets >> n & 1 != 0).collect();
    let depth = key.control & 0xe != 0;
    let mut used: Vec<(u32, bool)> = outputs.iter().map(|o| o.1).collect();
    if depth {
        used.push((1, false));
    }
    let mut w = Writer {
        key,
        out: String::new(),
        full: BTreeSet::new(),
        half: BTreeSet::new(),
        constants: 0,
        shared: shared(&key.code, &used).into_iter().map(|n| (n, (ALL, ALL))).collect(),
        names: 0,
    };
    // Byte offset of the next instruction, for blocks that end at one.
    let mut at = 0;
    let (mut elses, mut ends): (Vec<u32>, Vec<(u32, bool)>) = (Vec::new(), Vec::new());
    for i in key.code.iter() {
        if ends.last().is_some_and(|e| e.0 == at) || elses.last() == Some(&at) || branch(i) {
            w.settle();
        }
        while ends.last().is_some_and(|e| e.0 == at) {
            // An else that starts where the block ends has nothing in it.
            if elses.last() == Some(&at) {
                elses.pop();
            }
            ends.pop();
            w.out.push_str("}\n");
        }
        if elses.last() == Some(&at) {
            elses.pop();
            w.out.push_str("} else {\n");
        }
        if branch(i) {
            at += 16;
            match i[0] >> 24 & 63 {
                0x0 => {
                    let _ = writeln!(w.out, "if {} {{ break; }}", Writer::guard_any(i));
                }
                0x2 => {
                    let (other, end) = ((i[2] & 0x7fff_ffff) << 2, (i[3] & 0x7fff_ffff) << 2);
                    let _ = writeln!(w.out, "if {} {{", Writer::guard_any(i));
                    if other != end {
                        elses.push(other);
                    }
                    ends.push((end, false));
                }
                0x3 | 0x4 => {
                    let (last, first, step) = (i[2] >> 2 & 255, i[2] >> 10 & 255, (i[2] >> 19 & 255).max(1));
                    let n = ends.len();
                    let _ = writeln!(w.out, "for (var l{n} = {first}u; l{n} < {last}u; l{n} += {step}u) {{");
                    ends.push(((i[3] & 0x7fff_ffff) << 2, true));
                }
                0x5 if ends.is_empty() && Writer::guard(i).is_none() => break,
                0x5 => drop(writeln!(w.out, "if {} {{\n{RETURN}}}", Writer::guard_any(i))),
                op => return Err(format!("fragment branch {op:#x}")),
            }
        } else {
            let constant = w.constants;
            at += 16;
            if reads_constant(i) {
                w.constants += 1;
                at += 16;
            }
            w.instruction(i, constant)?;
        }
    }
    if !ends.is_empty() {
        w.settle();
    }
    for _ in ends {
        w.out.push_str("}\n");
    }

    for (n, half) in &used {
        w.need(*n, *half, ALL);
    }
    let results: Vec<(usize, String)> = outputs.iter().map(|(t, (n, half))| (*t, w.register(*n, *half))).collect();
    let deep = depth.then(|| w.register(1, false));
    let mut s = String::new();
    let constants = w.constants.max(1);
    let _ = writeln!(
        s,
        "@group(0) @binding(3) var<uniform> k: array<vec4f, {constants}>;
struct Pixel {{ fog: vec4f, alpha: vec4f, wpos: vec4f, size: array<vec4f, 16> }}
@group(0) @binding(4) var<uniform> px: Pixel;
fn depth_bits(d: f32) -> vec4f {{
    let v = u32(round(saturate(d) * 16777215.0));
    return vec4f(f32(v >> 8u & 255u), f32(v & 255u), 0.0, f32(v >> 16u)) / 255.0;
}}"
    );
    let (inputs, units) = uses(&key.code);
    for u in (0..16).filter(|u| units >> u & 1 != 0) {
        let (t, p) = match key.units[u] {
            Unit::Flat | Unit::DepthAsColor => ("texture_2d<f32>", "sampler"),
            Unit::Volume => ("texture_3d<f32>", "sampler"),
            Unit::Cube => ("texture_cube<f32>", "sampler"),
            Unit::Shadow => ("texture_depth_2d", "sampler_comparison"),
        };
        let _ = writeln!(s, "@group(0) @binding({}) var tex{u}: {t};", 8 + u);
        let _ = writeln!(s, "@group(0) @binding({}) var smp{u}: {p};", 24 + u);
    }
    s.push_str("struct In {\n@builtin(position) position: vec4f,\n@builtin(front_facing) front: bool,\n");
    for n in (1..14).filter(|n| inputs >> n & 1 != 0) {
        let _ = writeln!(s, "@location({n}) p{n}: vec4f,");
    }
    s.push_str("}\n");
    // A program that only draws depth gives nothing back.
    let nothing = results.is_empty() && !depth;
    if !nothing {
        s.push_str("struct Out {\n");
    }
    for (t, _) in &results {
        let _ = writeln!(s, "@location({t}) c{t}: vec4f,");
    }
    if depth {
        s.push_str("@builtin(frag_depth) depth: f32,\n");
    }
    s.push_str(if nothing { "@fragment fn main(in: In) {\n" } else { "}\n@fragment fn main(in: In) -> Out {\n" });
    if inputs & 1 != 0 {
        s.push_str("let wpos = vec4f(in.position.xy * px.wpos.xy + px.wpos.zw, in.position.zw);\n");
    }
    if inputs >> 14 & 1 != 0 {
        s.push_str("let facing = vec4f(select(-1.0, 1.0, in.front));\n");
    }
    for n in (1..14).filter(|n| inputs >> n & 1 != 0) {
        match n {
            3 => s.push_str(FOG),
            _ => drop(writeln!(s, "let in{n} = in.p{n};")),
        }
    }
    for r in &w.full {
        let _ = writeln!(s, "var r{r} = vec4f();");
    }
    for r in &w.half {
        let _ = writeln!(s, "var h{r} = vec4f();");
    }
    s.push_str("var cc0 = vec4f();\nvar cc1 = vec4f();\n");
    let mut end = String::new();
    if !nothing {
        end.push_str("var o: Out;\n");
    }
    for (t, r) in &results {
        let _ = writeln!(end, "o.c{t} = {r};");
    }
    if let Some(r) = deep {
        let _ = writeln!(end, "o.depth = {r}.z;");
    }
    if key.alpha != 0
        && let Some((_, r)) = results.first()
    {
        // The usual order of comparison functions, from never (1) to always (8).
        let pass = match key.alpha {
            1 => "false".into(),
            8 => "true".into(),
            n => format!("{r}.w {} px.alpha.x", ["<", "==", "<=", ">", "!=", ">="][n as usize - 2]),
        };
        let _ = writeln!(end, "if !({pass}) {{ discard; }}");
    }
    end.push_str(if nothing { "return;\n" } else { "return o;\n" });
    s.push_str(&w.out.replace(RETURN, &end));
    s.push_str(&end);
    s.push_str("}\n");
    Ok(Fragment { wgsl: s })
}

/// Stands for the end of a program where one returns early.
const RETURN: &str = "<return>\n";

/// The fog input: distance, and the factor for the mode in `px.fog.z`.
const FOG: &str = "
var in3 = vec4f(in.p3.x, 0.0, 0.0, 1.0);
{
    let mode = u32(px.fog.z);
    var c = in3.x;
    if mode >= 3u { c = abs(c); }
    let e = px.fog.y * c + px.fog.x - 1.5;
    switch mode % 3u {
        case 0u: { in3.y = px.fog.y * c + px.fog.x - 1.0; }
        case 1u: { in3.y = exp(11.084 * e); }
        default: { in3.y = exp(-(4.709 * e) * (4.709 * e)); }
    }
    in3.y = saturate(in3.y);
}
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::{Stage, compile};

    const PLAIN: u32 = 7 << 18 | 0b11_10_01_00 << 9 | 0b11_10_01_00 << 21;
    fn op(op: u32, to: u32, half: bool) -> u32 {
        op << 24 | 0xf << 9 | to << 1 | (half as u32) << 7
    }

    #[test]
    fn every_operation_gives_a_valid_shader() {
        let sources = [PLAIN | 1, PLAIN & !(7 << 18) | 2, 0b11_10_01_00 << 9 | 1 << 8 | 4];
        for o in (1..0x3c).filter(|o| !matches!(o, 0x30 | 0x32..=0x35 | 0x37)) {
            for unit in [Unit::Flat, Unit::Volume, Unit::Cube, Unit::DepthAsColor, Unit::Shadow] {
                let mut key = Key { control: 0x40, targets: 1, alpha: 5, texels: 1, ..Default::default() };
                key.units[0] = unit;
                let i = [op(o, 0, false) | 4 << 13 | 1, sources[0], sources[1], sources[2]];
                key.code = vec![[op(1, 1, true), PLAIN, 0, 0], i].into();
                if unit != Unit::Flat && !matches!(o, 0x17..=0x19 | 0x2f | 0x31) {
                    continue;
                }
                let f = translate(&key).unwrap_or_else(|e| panic!("{o:#x}: {e}"));
                compile(&f.wgsl, Stage::Fragment).unwrap_or_else(|e| panic!("{o:#x} {unit:?}: {e}\n{}", f.wgsl));
            }
        }
    }

    #[test]
    fn conditions_and_blocks_nest() {
        // Set the condition code, write under it, and an if with an else.
        let set = [op(1, 0, true) | 1 << 8, PLAIN, 0, 0];
        let guarded = [op(1, 2, true), PLAIN & !(7 << 18) | 4 << 18, 0, 0];
        let choose = [2 << 24, PLAIN & !(7 << 18) | 1 << 18, 1 << 31 | (4 * 16 >> 2), 5 * 16 >> 2];
        let last = [op(1, 0, true) | 1, PLAIN | 2 << 2 | 1 << 8, 0, 0];
        let key =
            Key { code: vec![set, guarded, choose, guarded, guarded, last].into(), targets: 1, ..Default::default() };
        let f = translate(&key).unwrap();
        assert!(f.wgsl.contains("} else {"), "{}", f.wgsl);
        compile(&f.wgsl, Stage::Fragment).unwrap_or_else(|e| panic!("{e}\n{}", f.wgsl));
    }

    #[test]
    fn halves_and_whole_registers_share_only_what_is_written() {
        // One component: r0.y, then h0.x, which lies in r0.x, and then all of r0 is read.
        let one = |to: u32, half: bool, component: u32| op(1, to, half) & !(0xf << 9) | 1 << (9 + component);
        let whole = [one(0, false, 1), PLAIN, 0, 0];
        let part = [one(0, true, 0), PLAIN, 0, 0];
        let last = [op(1, 0, true) | 1, PLAIN, 0, 0];
        let text = |code: Vec<[u32; 4]>| {
            let key = Key { code: code.into(), targets: 1, ..Default::default() };
            let f = translate(&key).unwrap();
            compile(&f.wgsl, Stage::Fragment).unwrap_or_else(|e| panic!("{e}\n{}", f.wgsl));
            f.wgsl
        };
        let t = text(vec![whole, part, last]);
        // Going through two short numbers and back would change r0.y.
        assert_eq!(t.matches("pack2x16float(").count() - t.matches("unpack2x16float(").count(), 1, "{t}");
        assert!(t.contains("r0.x = bitcast<f32>(pack2x16float(h0.xy));") && !t.contains("r0.y = bitcast"), "{t}");
        // The other component of a pair is made current before one is written.
        let t = text(vec![[one(0, false, 0), PLAIN, 0, 0], part, last]);
        let (read, write) = (t.find("h0.y = t1.y;").unwrap(), t.find("h0.x = v.x;").unwrap());
        assert!(read < write, "{t}");
        // What a branch leaves behind is current under both names.
        let choose = [2 << 24, PLAIN & !(7 << 18) | 1 << 18, 1 << 31 | (3 * 16 >> 2), 3 * 16 >> 2];
        let t = text(vec![whole, choose, part, last]);
        let (inside, end) = (t.find("r0.x = bitcast").unwrap(), t.rfind("}\n{").unwrap());
        assert!(inside < end, "{t}");
    }

    #[test]
    fn an_early_return_keeps_what_follows() {
        let set = [op(1, 0, true) | 1 << 8, PLAIN, 0, 0];
        let back = [5 << 24, PLAIN & !(7 << 18) | 3 << 18, 1 << 31, 0];
        let last = [op(1, 0, true) | 1, PLAIN | 2 << 2 | 1 << 8, 0, 0];
        let key = Key { code: vec![set, back, last].into(), targets: 1, alpha: 5, ..Default::default() };
        let f = translate(&key).unwrap();
        assert_eq!(f.wgsl.matches("return o;").count(), 2, "{}", f.wgsl);
        assert!(f.wgsl.contains("let s0 = h2;"), "{}", f.wgsl);
        compile(&f.wgsl, Stage::Fragment).unwrap_or_else(|e| panic!("{e}\n{}", f.wgsl));
    }

    #[test]
    fn constants_are_taken_out() {
        let i = [op(1, 0, false) | 1, PLAIN | 2, 0, 0];
        let raw: Vec<u8> = i.iter().chain(&[1, 2, 3, 4]).flat_map(|w| w.rotate_left(16).to_be_bytes()).collect();
        let p = parse(&raw).unwrap();
        assert_eq!((p.code, p.constants), (vec![i], vec![[1, 2, 3, 4]]));
        assert!(parse(&raw[..20]).is_none());
    }
}
