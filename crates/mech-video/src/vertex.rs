//! Vertex programs: from the graphics chip's instructions to WGSL.
//!
//! Each instruction has a vector and a scalar operation that read their sources before either writes.

use crate::quick::Code;
use std::collections::BTreeSet;
use std::fmt::Write;
use std::hash::{Hash, Hasher};

/// How one attribute is stored in memory. Part of what a translated program depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Attribute {
    /// 1 normalized s16, 2 float, 3 half float, 4 normalized u8, 5 s16, 6 packed 11-11-10, 7 u8. 0: a constant.
    pub kind: u8,
    pub size: u8,
    /// Every element starts at a multiple of 4.
    pub aligned: bool,
    /// Divide (1) or wrap (2) the index by the frequency.
    pub step: u8,
}

impl Attribute {
    /// All of it in 16 bits. The numbers are small.
    fn packed(&self) -> u64 {
        self.kind as u64 | (self.size as u64) << 4 | (self.aligned as u64) << 8 | (self.step as u64) << 9
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    /// Instructions that can be reached, from the first one.
    pub code: Code,
    pub attributes: [Attribute; 16],
    /// Outputs the fragment program reads, as bits by its numbering.
    pub wanted: u16,
    /// For points, which become squares: [`POINTS`], [`SIZED`], and a bit for each texture coordinate that runs over them.
    pub points: u16,
}
impl Hash for Key {
    /// Every draw looks its key up, so this is in few pieces.
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.code.hash(h);
        for four in self.attributes.chunks_exact(4) {
            h.write_u64(four.iter().fold(0, |all, a| all << 16 | a.packed()));
        }
        h.write_u32((self.wanted as u32) << 16 | self.points as u32);
    }
}
/// The draw is made of points: `vertex_index` is four times the vertex, plus the corner.
pub const POINTS: u16 = 1 << 15;
/// The program gives the size of its points.
pub const SIZED: u16 = 1 << 14;

pub struct Vertex {
    pub wgsl: String,
}

struct Instruction([u32; 4]);
impl Instruction {
    fn bits(&self, word: usize, at: u32, n: u32) -> u32 {
        self.0[word] >> at & ((1 << n) - 1)
    }
    fn vector_op(&self) -> u32 {
        self.bits(1, 22, 5)
    }
    fn scalar_op(&self) -> u32 {
        self.bits(1, 27, 5)
    }
    fn end(&self) -> bool {
        self.0[3] & 1 != 0
    }
    fn target(&self) -> u32 {
        self.bits(2, 0, 6) << 3 | self.bits(3, 29, 3)
    }
    /// Branch, call: these name another instruction.
    fn jumps(&self) -> bool {
        matches!(self.scalar_op(), 0x8..=0xb | 0x11 | 0x12)
    }
    fn source(&self, n: usize) -> u32 {
        match n {
            0 => self.bits(1, 0, 8) << 9 | self.bits(2, 23, 9),
            1 => self.bits(2, 6, 17),
            _ => self.bits(2, 0, 6) << 11 | self.bits(3, 21, 11),
        }
    }
}

/// The instructions a program can reach. Later ones are leftovers of other programs.
pub fn reachable(program: &[[u32; 4]; 512], start: u32) -> Vec<[u32; 4]> {
    let mut furthest = start as usize;
    let mut n = start as usize;
    while n < 512 {
        let i = Instruction(program[n]);
        if i.jumps() {
            furthest = furthest.max(i.target() as usize);
        }
        if i.end() && n >= furthest {
            return program[start as usize..=n].to_vec();
        }
        n += 1;
    }
    program[start as usize..].to_vec()
}

/// Attributes that a program reads, as bits.
pub fn inputs(code: &[[u32; 4]]) -> u16 {
    let mut m = 0;
    for i in code.iter().map(|c| Instruction(*c)) {
        if (0..3).any(|n| i.source(n) & 3 == 2) {
            m |= 1 << i.bits(1, 8, 4);
        }
    }
    m
}

/// Constants that nearly every draw changes some of. The others are bound on their own, so that they are seldom copied.
pub const CHANGING: u32 = 64;

/// First constant that a program reads, and the one after the last.
pub fn constants(code: &[[u32; 4]]) -> (u32, u32) {
    let (mut low, mut high) = (512, 0);
    for i in code.iter().map(|c| Instruction(*c)) {
        if (0..3).any(|n| i.source(n) & 3 == 3) {
            if i.bits(3, 1, 1) != 0 {
                return (0, 512);
            }
            let k = i.bits(1, 12, 10).min(511);
            (low, high) = (low.min(k), high.max(k + 1));
        }
    }
    if high == 0 { (0, 0) } else { (low, high) }
}

pub const XYZW: [&str; 4] = ["x", "y", "z", "w"];

/// WGSL that both kinds of program use: a condition code test per component. `bits`: 1 less, 2 equal, 4 greater.
pub fn condition(bits: u32, value: &str) -> String {
    let op = match bits {
        1 => "<",
        2 => "==",
        3 => "<=",
        4 => ">",
        5 => "!=",
        6 => ">=",
        _ => return if bits == 7 { "true".into() } else { "false".into() },
    };
    format!("({value} {op} 0.0)")
}

/// Where outputs go: number in the fragment program's list, and register.
pub const VARYINGS: [(u32, &str); 13] = [
    (1, "o1"),
    (2, "o2"),
    (3, "o5"),
    (4, "o7"),
    (5, "o8"),
    (6, "o9"),
    (7, "o10"),
    (8, "o11"),
    (9, "o12"),
    (10, "o13"),
    (11, "o14"),
    (12, "o15"),
    (13, "o6"),
];

fn fetch(n: usize, a: &Attribute) -> String {
    if a.kind == 0 {
        return format!("d.fixed_value[{n}]");
    }
    let index = match a.step {
        1 => format!("(vi / d.array[{n}].z)"),
        2 => format!("(vi % d.array[{n}].z)"),
        _ => "vi".into(),
    };
    let at = format!("(d.array[{n}].x + {index} * d.array[{n}].y)");
    let read = if a.aligned { "word" } else { "any_word" };
    let size = a.size as usize;
    let word = |k: usize| format!("{read}({at} + {}u)", k * 4);
    // 16-bit elements come in pairs, the first one in the upper half.
    let half = |k: usize| {
        let w = word(k / 2);
        if k.is_multiple_of(2) { format!("({w} >> 16u)") } else { format!("({w} & 0xffffu)") }
    };
    let element = |k: usize| match a.kind {
        2 => format!("bitcast<f32>({})", word(k)),
        1 => format!("max(f32(bitcast<i32>({} << 16u) >> 16u) / 32767.0, -1.0)", half(k)),
        5 => format!("f32(bitcast<i32>({} << 16u) >> 16u)", half(k)),
        3 => format!("unpack2x16float({}).x", half(k)),
        4 => format!("f32({} >> {}u & 0xffu) / 255.0", word(0), 24 - 8 * k),
        7 => format!("f32({} >> {}u & 0xffu)", word(0), 24 - 8 * k),
        _ => ["0.0", "0.0", "0.0", "1.0"][k].into(),
    };
    if a.kind == 6 {
        let w = word(0);
        return format!(
            "vec4f(f32(bitcast<i32>({w} << 21u) >> 21u) / 1023.0, f32(bitcast<i32>({w} << 10u) >> 21u) / 1023.0, \
             f32(bitcast<i32>({w}) >> 22u) / 511.0, 1.0)"
        );
    }
    let v: Vec<String> =
        (0..4).map(|k| if k < size { element(k) } else { ["0.0", "0.0", "0.0", "1.0"][k].to_string() }).collect();
    format!("vec4f({})", v.join(", "))
}

struct Writer<'a> {
    key: &'a Key,
    out: String,
    temps: BTreeSet<u32>,
    inputs: BTreeSet<u32>,
}

impl Writer<'_> {
    fn address(i: &Instruction) -> String {
        format!("a{}.{}", i.bits(0, 24, 1), XYZW[i.bits(0, 0, 2) as usize])
    }
    fn source(&mut self, i: &Instruction, n: usize) -> Result<String, String> {
        let s = i.source(n);
        let base = match s & 3 {
            1 => {
                let t = s >> 2 & 63;
                self.temps.insert(t);
                format!("t{t}")
            }
            2 => {
                let k = i.bits(1, 8, 4);
                if i.bits(0, 27, 1) != 0 {
                    return Err("indexed vertex input".into());
                }
                self.inputs.insert(k);
                format!("v{k}")
            }
            3 => {
                let k = i.bits(1, 12, 10);
                if i.bits(3, 1, 1) != 0 {
                    format!("constant(clamp({k} + {}, 0, 511))", Self::address(i))
                } else {
                    match k.min(511) {
                        k if k < CHANGING => format!("c[{k}]"),
                        k => format!("others[{}]", k - CHANGING),
                    }
                }
            }
            _ => "vec4f()".into(),
        };
        let mut e = base;
        let swizzle: String = [14, 12, 10, 8].iter().map(|b| XYZW[(s >> b & 3) as usize]).collect();
        if swizzle != "xyzw" {
            e = format!("{e}.{swizzle}");
        }
        if i.bits(0, 21 + n as u32, 1) != 0 {
            e = format!("abs({e})");
        }
        if s >> 16 & 1 != 0 {
            e = format!("(-{e})");
        }
        Ok(e)
    }

    /// Writes `value` to a register under a mask (x is bit 3) and the instruction's condition.
    fn assign(&mut self, i: &Instruction, to: &str, value: &str, mask: u32) {
        let test = i.bits(0, 13, 1) != 0;
        for k in (0..4).filter(|k| mask >> (3 - k) & 1 != 0) {
            let c = XYZW[k];
            let set = format!("{to}.{c} = {value}.{c};");
            if test {
                let swizzle = XYZW[i.bits(0, 8 - 2 * k as u32, 2) as usize];
                let cc = format!("cc{}.{swizzle}", i.bits(0, 25, 1));
                let _ = writeln!(self.out, "if {} {{ {set} }}", condition(i.bits(0, 10, 3), &cc));
            } else {
                let _ = writeln!(self.out, "{set}");
            }
        }
    }

    fn instruction(&mut self, i: &Instruction) -> Result<(), String> {
        let (vector, scalar) = (i.vector_op(), i.scalar_op());
        // Masks with x in the highest bit.
        let mask = |at: u32| i.bits(3, at, 4);
        let _ = writeln!(self.out, "{{");
        let mut writes: Vec<(bool, &str)> = Vec::new();
        if vector != 0 {
            let used: &[usize] = match vector {
                1 | 0xd | 0xe | 0xf | 0x16 | 0x17 => &[0],
                3 => &[0, 2],
                4 => &[0, 1, 2],
                0x11 | 0x15 => &[],
                2 | 5..=0xc | 0x10 | 0x12..=0x14 => &[0, 1],
                _ => return Err(format!("vertex operation {vector:#x}")),
            };
            for n in used {
                let s = self.source(i, *n)?;
                let _ = writeln!(self.out, "let s{n} = {s};");
            }
            let compare = |op: &str| format!("select(vec4f(), vec4f(1.0), s0 {op} s1)");
            let e = match vector {
                1 => "s0".into(),
                2 => "s0 * s1".into(),
                3 => "s0 + s2".into(),
                4 => "s0 * s1 + s2".into(),
                5 => "vec4f(dot(s0.xyz, s1.xyz))".into(),
                6 => "vec4f(dot(s0.xyz, s1.xyz) + s1.w)".into(),
                7 => "vec4f(dot(s0, s1))".into(),
                8 => "vec4f(1.0, s0.y * s1.y, s0.z, s1.w)".into(),
                9 => "min(s0, s1)".into(),
                0xa => "max(s0, s1)".into(),
                0xb => compare("<"),
                0xc => compare(">="),
                0xe => "fract(s0)".into(),
                0xf => "floor(s0)".into(),
                0x10 => compare("=="),
                0x11 => "vec4f()".into(),
                0x12 => compare(">"),
                0x13 => compare("<="),
                0x14 => compare("!="),
                0x15 => "vec4f(1.0)".into(),
                0x16 => "sign(s0)".into(),
                0xd => "floor(s0)".into(),
                _ => "round(s0)".to_string(),
            };
            let _ = writeln!(self.out, "var vec = {e};");
            writes.push((true, "vec"));
        }
        if scalar != 0 && !i.jumps() && scalar != 0xc {
            let s = self.source(i, 2)?;
            let _ = writeln!(self.out, "let q = {s};");
            let one = |e: &str| format!("vec4f({e})");
            let e = match scalar {
                1 => "q".into(),
                2 => one("1.0 / q.x"),
                // Like a reciprocal, but its size stays between 2^-64 and 2^64.
                3 => one("select(-1.0, 1.0, q.x >= 0.0) * clamp(abs(1.0 / q.x), 5.42101e-20, 1.884467e19)"),
                4 => one("inverseSqrt(abs(q.x))"),
                5 => "vec4f(exp2(floor(q.x)), fract(q.x), exp2(q.x), 1.0)".into(),
                6 => "vec4f(floor(log2(abs(q.x))), abs(q.x) / exp2(floor(log2(abs(q.x)))), log2(abs(q.x)), 1.0)".into(),
                7 => "vec4f(1.0, max(q.x, 0.0), select(0.0, pow(max(q.y, 0.0), clamp(q.w, -128.0, 128.0)), \
                      q.x > 0.0 && q.y > 0.0), 1.0)"
                    .into(),
                0xd => one("log2(abs(q.x))"),
                0xe => one("exp2(q.x)"),
                0xf => one("sin(q.x)"),
                0x10 => one("cos(q.x)"),
                _ => return Err(format!("scalar vertex operation {scalar:#x}")),
            };
            let _ = writeln!(self.out, "var sca = {e};");
            writes.push((false, "sca"));
        }
        for (is_vector, name) in writes {
            if i.bits(0, 26, 1) != 0 {
                let _ = writeln!(self.out, "{name} = saturate({name});");
            }
            let m = mask(if is_vector { 13 } else { 17 });
            if m == 0 {
                continue;
            }
            // Condition codes follow whichever result is written.
            let update = if is_vector { i.bits(0, 14, 1) != 0 } else { i.bits(0, 29, 1) != 0 && vector == 0 };
            if is_vector && matches!(vector, 0xd | 0x17) {
                // The temporary field names the address register.
                let to = format!("a{}", i.bits(0, 15, 6) & 1);
                for k in (0..4).filter(|k| m >> (3 - k) & 1 != 0) {
                    let c = XYZW[k];
                    let _ = writeln!(self.out, "{to}.{c} = i32({name}.{c});");
                }
                continue;
            }
            let temp = if is_vector { i.bits(0, 15, 6) } else { i.bits(3, 7, 6) };
            if temp != 63 {
                self.temps.insert(temp);
                self.assign(i, &format!("t{temp}"), name, m);
            }
            let output = i.bits(3, 2, 5);
            if output < 16 && (i.bits(0, 30, 1) != 0) == is_vector {
                self.assign(i, &format!("o{output}"), name, m);
            }
            if update {
                let cc = format!("cc{}", i.bits(0, 25, 1));
                for k in (0..4).filter(|k| m >> (3 - k) & 1 != 0) {
                    let c = XYZW[k];
                    let _ = writeln!(self.out, "{cc}.{c} = {name}.{c};");
                }
            }
        }
        let _ = writeln!(self.out, "}}");
        Ok(())
    }

    fn jump(&mut self, i: &Instruction, n: usize) -> Result<(), String> {
        let bits = i.bits(0, 10, 3);
        let cc = format!("cc{}.{}", i.bits(0, 25, 1), XYZW[i.bits(0, 8, 2) as usize]);
        let when = match i.scalar_op() {
            0x9 | 0xb => condition(bits, &cc),
            0x11 | 0x12 => {
                let on = if i.bits(3, 28, 1) != 0 { "!=" } else { "==" };
                format!("((d.bits.x >> {}u & 1u) {on} 0u)", i.bits(3, 23, 5))
            }
            op => return Err(format!("vertex branch {op:#x}")),
        };
        let push = if matches!(i.scalar_op(), 0xb | 0x12) {
            format!("stack[top & 7u] = {}u; top += 1u; ", n + 1)
        } else {
            String::new()
        };
        let _ = writeln!(self.out, "if {when} {{ {push}pc = {}u; }}", i.target());
        Ok(())
    }
}

/// `start` is the program's place in the instruction memory: branches name absolute places.
pub fn translate(key: &Key, start: u32) -> Result<Vertex, String> {
    let mut w = Writer { key, out: String::new(), temps: BTreeSet::new(), inputs: BTreeSet::new() };
    let code: Vec<Instruction> = key.code.iter().map(|c| Instruction(*c)).collect();
    if code.iter().any(|i| i.jumps() || i.scalar_op() == 0xc) {
        // One case for each stretch of code that something can jump to or fall out of.
        let mut starts = BTreeSet::from([0usize]);
        for (n, i) in code.iter().enumerate() {
            if i.jumps() || i.scalar_op() == 0xc {
                starts.insert(n + 1);
                if i.jumps() {
                    starts.insert(i.target().wrapping_sub(start) as usize);
                }
            }
        }
        let _ = writeln!(w.out, "var pc = {start}u;\nvar go = true;\nvar top = 0u;\nvar stack: array<u32, 8>;");
        let _ = writeln!(w.out, "while go {{\nswitch pc {{");
        let starts: Vec<usize> = starts.into_iter().filter(|s| *s < code.len()).collect();
        for (k, &s) in starts.iter().enumerate() {
            let next = starts.get(k + 1).copied().unwrap_or(code.len());
            let _ = writeln!(w.out, "case {}u: {{\npc = {}u;", s + start as usize, next + start as usize);
            for (n, i) in code.iter().enumerate().take(next).skip(s) {
                w.instruction(i)?;
                if i.jumps() {
                    w.jump(i, n + start as usize)?;
                } else if i.scalar_op() == 0xc {
                    let _ =
                        writeln!(w.out, "if top == 0u {{ go = false; }} else {{ top -= 1u; pc = stack[top & 7u]; }}");
                }
                if i.end() {
                    let _ = writeln!(w.out, "go = false;");
                }
            }
            let _ = writeln!(w.out, "}}");
        }
        let _ = writeln!(w.out, "default: {{ go = false; }}\n}}\n}}");
    } else {
        for i in &code {
            w.instruction(i)?;
        }
    }

    let mut s = String::from(COMMON);
    s.push_str("struct Out {\n@builtin(position) position: vec4f,\n");
    let wanted: Vec<_> = VARYINGS.iter().filter(|(n, _)| w.key.wanted >> n & 1 != 0).collect();
    for (n, _) in &wanted {
        let _ = writeln!(s, "@location({n}) p{n}: vec4f,");
    }
    s.push_str("}\n@vertex fn main(@builtin(vertex_index) index: u32) -> Out {\n");
    let points = w.key.points;
    s.push_str(if points & POINTS != 0 {
        "let vi = index >> 2u;\nlet corner = vec2f(f32(index & 1u), f32(index >> 1u & 1u));\n"
    } else {
        "let vi = index;\n"
    });
    for n in &w.inputs {
        let _ = writeln!(s, "let v{n} = {};", fetch(*n as usize, &w.key.attributes[*n as usize]));
    }
    for t in &w.temps {
        let _ = writeln!(s, "var t{t} = vec4f();");
    }
    for o in 0..16 {
        let _ = writeln!(s, "var o{o} = vec4f(0.0, 0.0, 0.0, 1.0);");
    }
    s.push_str("var a0 = vec4i();\nvar a1 = vec4i();\nvar cc0 = vec4f();\nvar cc1 = vec4f();\n");
    s.push_str(&w.out);
    s.push_str("var r: Out;\nr.position = vec4f(o0.xyz * d.scale.xyz + o0.w * d.offset.xyz, o0.w);\n");
    if points & POINTS != 0 {
        // The size counts pixels, and the corners run from the upper left to the lower right.
        let size = if points & SIZED != 0 { "o6.x" } else { "bitcast<f32>(d.bits.y)" };
        let _ = writeln!(s, "let wide = max({size}, 0.0) * 2.0 * o0.w / vec2f(d.bits.zw);");
        s.push_str("r.position = vec4f(r.position.xy + (corner - 0.5) * wide, r.position.zw);\n");
    }
    for (n, o) in &wanted {
        // Texture coordinates begin at 4 in the fragment program's list.
        if *n >= 4 && points & POINTS != 0 && points >> (n - 4) & 1 != 0 {
            let _ = writeln!(s, "r.p{n} = vec4f(corner, 0.0, 1.0);");
        } else {
            let _ = writeln!(s, "r.p{n} = {o};");
        }
    }
    s.push_str("return r;\n}\n");
    Ok(Vertex { wgsl: s })
}

const COMMON: &str = "
struct Draw {
    scale: vec4f,
    offset: vec4f,
    bits: vec4u,
    array: array<vec4u, 16>,
    fixed_value: array<vec4f, 16>,
}
@group(0) @binding(0) var<storage, read> vertices: array<u32>;
@group(0) @binding(1) var<uniform> d: Draw;
@group(0) @binding(2) var<uniform> c: array<vec4f, 64>;
@group(0) @binding(5) var<uniform> others: array<vec4f, 448>;
fn constant(n: i32) -> vec4f {
    if n < 64 { return c[n]; }
    return others[n - 64];
}
fn swapped(v: u32) -> u32 {
    return (v << 24u) | (v & 0xff00u) << 8u | (v >> 8u & 0xff00u) | (v >> 24u);
}
fn word(at: u32) -> u32 {
    return swapped(vertices[at >> 2u]);
}
fn any_word(at: u32) -> u32 {
    let k = (at & 3u) * 8u;
    let low = vertices[at >> 2u];
    if k == 0u { return swapped(low); }
    return swapped((low >> k) | (vertices[(at >> 2u) + 1u] << (32u - k)));
}
";

#[cfg(test)]
mod tests {
    use super::*;

    /// `MOV o0, v0` and `MAD o7.xy, v0, c5, t1` with an end mark, checked by the shader compiler.
    #[test]
    fn a_small_program_translates() {
        let mov = [0x401f_9c6c, 0x0040_000d, 0x8106_c083, 0x6041_ff80];
        let end = [mov[0], mov[1], mov[2], mov[3] | 1 | 7 << 2];
        let mut attributes = [Attribute::default(); 16];
        for kind in 1..=7 {
            for (aligned, step) in [(true, 0), (false, 1), (false, 2)] {
                attributes[0] = Attribute { kind, size: 3, aligned, step };
                for points in [0, POINTS, POINTS | SIZED | 1] {
                    let key = Key { code: vec![mov, end].into(), attributes, wanted: 1 << 4, points };
                    let v = translate(&key, 0).unwrap();
                    assert_eq!(v.wgsl.contains("r.p4 = vec4f(corner"), points & 1 != 0);
                    crate::shader::compile(&v.wgsl, crate::shader::Stage::Vertex).unwrap();
                }
            }
        }
    }

    #[test]
    fn unused_code_behind_the_end_is_left_out() {
        let mut p = [[0u32; 4]; 512];
        p[3][3] = 1;
        p[9][3] = 1;
        assert_eq!(reachable(&p, 0).len(), 4);
        assert_eq!(reachable(&p, 4).len(), 6);
        // A branch at 1 to 8 keeps the code up to the end mark behind its target.
        p[1][1] = 9 << 27;
        p[1][2] = 1;
        assert_eq!(reachable(&p, 0).len(), 10);
    }
}
