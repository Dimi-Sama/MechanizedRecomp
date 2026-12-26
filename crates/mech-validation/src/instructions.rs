//! Every kind of instruction the game uses, alone, on operands chosen to hit edges: equal values, extremes, zero
//! shifts, carries, unaligned addresses, signed zeros, infinities and denormals.

use crate::{Rng, compare_cpu, crash, on_import, on_missing, on_step};
use anyhow::Result;
use mech_analysis::Function;
use mech_analysis::functions::Code;
use mech_codegen::run::{Callbacks, Loaded};
use mech_memory::GuestMemory;
use mech_ppu::interp::{Cpu, Memory, Next};
use mech_ppu::{Insn, Op, decode};
use std::collections::BTreeMap;

const BASE: u32 = 0x1_0000;
const DATA: u32 = 0x4000_0000;
const DATA_LEN: u32 = 0x3000;
const BLR: u32 = 0x4e80_0020;

const EDGES: [u64; 20] = [
    0,
    1,
    2,
    31,
    32,
    33,
    63,
    64,
    65,
    0x7fff_ffff,
    0x8000_0000,
    0xffff_ffff,
    0x1_0000_0000,
    i64::MAX as u64,
    i64::MIN as u64,
    u64::MAX,
    u64::MAX - 1,
    0xffff_ffff_8000_0000,
    0x0000_0000_ffff_8000,
    0x1234_5678_9abc_def0,
];
const SINGLES: [u32; 16] = [
    0,
    0x8000_0000,
    0x3f80_0000,
    0xbf80_0000,
    0x7f7f_ffff,
    0xff7f_ffff,
    0x7f80_0000,
    0xff80_0000,
    0x7fc0_0000,
    1,
    0x007f_ffff,
    0x0080_0000,
    0x4f00_0000,
    0xcf00_0000,
    0x5f00_0000,
    0x3eaa_aaab,
];

struct Checked<'a>(&'a mut GuestMemory);
impl Memory for Checked<'_> {
    fn read(&mut self, a: u32, out: &mut [u8]) -> Option<()> {
        out.copy_from_slice(self.0.get(a, out.len())?);
        Some(())
    }
    fn write(&mut self, a: u32, d: &[u8]) -> Option<()> {
        self.0.get_mut(a, d.len())?.copy_from_slice(d);
        Some(())
    }
}

fn state(rng: &mut Rng, i: Insn, op: Op) -> Cpu {
    let mut c = Cpu::default();
    let single = |rng: &mut Rng| {
        if rng.below(3) == 0 { SINGLES[rng.below(16) as usize] } else { rng.single().to_bits() }
    };
    // Documented deviation: generated code rounds in `stfs`, the console truncates. They agree on every value that is a
    // single, which is all that compilers store this way.
    let stores_single = matches!(op, Op::Stfs | Op::Stfsu | Op::Stfsx);
    for r in 0..32 {
        c.gpr[r] = if rng.below(3) == 0 { rng.next() } else { EDGES[rng.below(20) as usize] };
        c.fpr[r] = match rng.below(6) {
            0 if !stores_single => rng.next(),
            1 if !stores_single => (rng.next() as i64 as f64 / 3.0).to_bits(),
            _ => (f32::from_bits(single(rng)) as f64).to_bits(),
        };
        c.vr[r] = match rng.below(3) {
            0 => (rng.next() as u128) << 64 | rng.next() as u128,
            _ => (0..4).fold(0, |v, _| v << 32 | single(rng) as u128),
        };
    }
    // Equal operands are an edge of their own.
    if rng.below(4) == 0 {
        c.gpr[i.rb()] = c.gpr[i.ra()];
        c.fpr[i.rb()] = c.fpr[i.ra()];
        c.vr[i.rb()] = c.vr[i.ra()];
    }
    // So is a register next to the immediate it is added to or compared with.
    if matches!(i.0 >> 26, 7..=15) && rng.below(4) == 0 {
        let near = [0, 1, u64::MAX][rng.below(3) as usize];
        let immediate = if i.0 >> 26 == 10 { i.0 as u64 & 0xffff } else { i.si() as u64 };
        let high = if rng.below(4) == 0 { rng.next() << 32 } else { 0 };
        c.gpr[i.ra()] = immediate.wrapping_add(near) ^ high;
        if rng.below(4) == 0 {
            c.gpr[i.ra()] = c.gpr[i.ra()].wrapping_neg();
        }
    }
    for b in &mut c.cr {
        *b = rng.below(2) as u8;
    }
    (c.ca, c.so, c.ov) = (rng.below(2) as u8, rng.below(2) as u8, rng.below(2) as u8);
    (c.lr, c.ctr) = (rng.next(), rng.next());
    let name = op.mnemonic();
    let memory = matches!(i.0 >> 26, 32..=55 | 58 | 62)
        || op == Op::Dcbz
        || i.0 >> 26 == 31 && (name.starts_with('l') || name.starts_with("st")) && !name.starts_with("lvs");
    if memory {
        // The effective address lands in the middle of the data, at any alignment.
        let want = (DATA + 0x1000 + rng.below(0x1000)) as u64;
        let indexed = i.0 >> 26 == 31;
        let d = if indexed {
            0
        } else if i.0 >> 26 >= 56 {
            i.ds()
        } else {
            i.si()
        };
        if indexed && i.ra() == i.rb() {
            c.gpr[i.ra()] = want / 2;
        } else if indexed {
            let part = rng.below(0x100) as u64;
            c.gpr[i.rb()] = if i.ra() == 0 { want } else { part };
            if i.ra() != 0 {
                c.gpr[i.ra()] = want - part;
            }
        } else if i.ra() != 0 {
            c.gpr[i.ra()] = want.wrapping_sub(d as u64);
        }
    }
    c
}

#[derive(Debug, Default)]
pub struct Report {
    pub kinds: usize,
    pub words: usize,
    pub cases: usize,
    pub nan_only: usize,
    /// Not runnable alone, by reason.
    pub skipped: BTreeMap<String, usize>,
    pub mismatches: Vec<String>,
}

/// `words` are instruction words found in the game; up to `per_kind` different ones of each kind are run.
pub fn check(words: impl Iterator<Item = u32>, per_kind: usize, cases: usize, seed: u64) -> Result<Report> {
    crash::install();
    let mut kinds: BTreeMap<(Op, bool), Vec<u32>> = BTreeMap::new();
    for w in words {
        let Some(op) = decode(Insn(w)) else { continue };
        if matches!(op, Op::B | Op::Bc | Op::Bclr | Op::Bcctr | Op::Sc | Op::Mftb | Op::Twi | Op::Tdi) {
            continue;
        }
        let v = kinds.entry((op, w & 1 != 0)).or_default();
        if v.len() < per_kind && !v.contains(&w) {
            v.push(w);
        }
    }
    let list: Vec<u32> = kinds.values().flatten().copied().collect();
    let code = Code::from_words(BASE, list.iter().flat_map(|w| [*w, BLR]).collect());
    let functions: Vec<Function> = (0..list.len() as u32)
        .map(|n| {
            let start = BASE + n * 8;
            Function {
                start,
                limit: start + 8,
                ranges: vec![(start, start + 8)],
                blocks: [start].into(),
                ..Default::default()
            }
        })
        .collect();
    let image = mech_codegen::compile_functions(&code, &functions.iter().collect::<Vec<_>>(), true, None)?;
    let mut r = Report { kinds: kinds.len(), words: list.len(), ..Default::default() };
    for (e, n) in &image.stats.failed {
        r.mismatches.push(format!("{n} not compiled: {e}"));
    }
    let loaded = Loaded::new(&image)?;
    let mut memory = GuestMemory::new()?;
    memory.commit(DATA, DATA_LEN)?;
    let mut rng = Rng::new(seed);
    let mut thread = loaded.thread(&image, Callbacks { step: on_step, import: on_import, missing: on_missing });
    'words: for (n, w) in list.iter().enumerate() {
        let i = Insn(*w);
        let op = decode(i).unwrap();
        for _ in 0..cases {
            let before = state(&mut rng, i, op);
            let mut data: Vec<u8> = Vec::with_capacity(DATA_LEN as usize);
            while data.len() < DATA_LEN as usize {
                let v = if rng.below(2) == 0 { SINGLES[rng.below(16) as usize] } else { rng.single().to_bits() };
                data.extend(v.to_be_bytes());
            }
            memory.get_mut(DATA, DATA_LEN as usize).unwrap().copy_from_slice(&data);
            let mut want = before.clone();
            match want.step(BASE, i, &mut Checked(&mut memory)) {
                Ok(Next::Sequential) => {}
                other => {
                    *r.skipped.entry(format!("{}: {other:?}", op.mnemonic())).or_default() += 1;
                    continue 'words;
                }
            }
            let after = memory.get(DATA, DATA_LEN as usize).unwrap().to_vec();
            memory.get_mut(DATA, DATA_LEN as usize).unwrap().copy_from_slice(&data);
            thread.cpu = before.clone();
            crate::RUNNING.set(BASE + n as u32 * 8);
            let offset = image.dispatch[n * 2];
            // SAFETY: the interpreter just ran the same instruction inside the committed data.
            unsafe { loaded.call(&mut thread, memory.base(), offset) };
            r.cases += 1;
            let result = compare_cpu(&want, &thread.cpu).and_then(|nan| {
                let got = memory.get(DATA, DATA_LEN as usize).unwrap();
                match (0..got.len()).find(|n| got[*n] != after[*n]) {
                    None => Ok(nan),
                    Some(at) => {
                        let f = |b: &[u8]| u32::from_be_bytes(b[at & !3..(at & !3) + 4].try_into().unwrap());
                        let (x, y) = (f(&after), f(got));
                        if crate::nan32(x, y) {
                            Ok(true)
                        } else {
                            Err(format!("memory +{at:#x}: want {x:#x}, got {y:#x}"))
                        }
                    }
                }
            });
            match result {
                Ok(nan) => r.nan_only += nan as usize,
                Err(e) => {
                    let f = |x: usize| format!("{:#x}/{:#x}/{:#x}", before.gpr[x], before.fpr[x], before.vr[x]);
                    r.mismatches.push(format!(
                        "{} {w:#010x}: {e}; a={} b={} c={}",
                        op.mnemonic(),
                        f(i.ra()),
                        f(i.rb()),
                        f(i.rc())
                    ));
                    continue 'words;
                }
            }
        }
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mech_codegen::effects::effects;

    /// Every instruction with a translation, with random registers and immediates. Needs no game data.
    #[test]
    fn generated_code_agrees_with_the_interpreter() {
        let mut rng = Rng::new(42);
        let mut words = Vec::new();
        for (op, name, primary, mask, value) in mech_ppu::table() {
            for _ in 0..24 {
                let mut w = primary << 26 | rng.next() as u32 & 0x03ff_ffff & !mask | value;
                if matches!(op, Op::Mfspr | Op::Mtspr) {
                    w = w & !0x001f_f800 | [8, 9][rng.below(2) as usize] << 16;
                }
                let i = Insn(w);
                let updates = name.starts_with(['l', 's']) && (name.ends_with('u') || name.ends_with("ux"));
                // Without a base register the address is the displacement itself, outside the test's data.
                let absolute = i.ra() == 0 && matches!(primary, 32..=55 | 58 | 62);
                let invalid = absolute
                    || updates && (i.ra() == 0 || i.ra() == i.rt())
                    || op.is_float() && matches!(primary, 59 | 63) && i.record()
                    || primary == 31 && i.oe() && mask == 0x3fe;
                if !invalid && effects(op, i).is_some() {
                    words.push(w);
                }
            }
        }
        let r = check(words.into_iter(), 24, 100, 7).unwrap();
        assert!(r.kinds > 180, "only {} kinds were run", r.kinds);
        assert!(r.mismatches.is_empty(), "{:#?}", r.mismatches);
        let real: Vec<_> = r.skipped.keys().filter(|k| !k.contains("Unimplemented")).collect();
        assert!(real.is_empty(), "{real:?}");
    }
}
