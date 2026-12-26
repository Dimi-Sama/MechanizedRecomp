//! Which registers an instruction reads and writes, and the per-block facts that follow from it: which registers may
//! hold a value not yet in the shared state ("dirty"), and which will be read before they are written ("live").

use mech_ppu::{Insn, Op};
use std::ops::{BitAnd, BitOr, Not};

pub const FPR: usize = 32;
pub const VR: usize = 64;
pub const CR: usize = 96;
pub const LR: usize = 128;
pub const CTR: usize = 129;
pub const CA: usize = 130;
pub const OV: usize = 131;
pub const SO: usize = 132;
pub const REGS: usize = 133;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Set([u64; 3]);

impl Set {
    pub const EMPTY: Set = Set([0; 3]);
    pub const ALL: Set = Set([!0; 3]);
    pub const fn with(mut self, r: usize) -> Set {
        self.0[r / 64] |= 1 << (r % 64);
        self
    }
    pub const fn has(self, r: usize) -> bool {
        self.0[r / 64] >> (r % 64) & 1 != 0
    }
    pub fn iter(self) -> impl Iterator<Item = usize> {
        (0..REGS).filter(move |r| self.has(*r))
    }
    pub fn of(regs: impl IntoIterator<Item = usize>) -> Set {
        regs.into_iter().fold(Set::EMPTY, Set::with)
    }
}
impl BitOr for Set {
    type Output = Set;
    fn bitor(self, o: Set) -> Set {
        Set(std::array::from_fn(|i| self.0[i] | o.0[i]))
    }
}
impl BitAnd for Set {
    type Output = Set;
    fn bitand(self, o: Set) -> Set {
        Set(std::array::from_fn(|i| self.0[i] & o.0[i]))
    }
}
impl Not for Set {
    type Output = Set;
    fn not(self) -> Set {
        Set(self.0.map(|x| !x))
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Effects {
    pub reads: Set,
    pub writes: Set,
    /// Someone else sees or changes the state here: a call, or an instruction left to the interpreter.
    pub barrier: bool,
}

/// Instructions that are carried out by the interpreter from generated code: rare ones, and those that need the runtime.
pub fn interpreted(op: Op) -> bool {
    use Op::*;
    matches!(
        op,
        Lwarx
            | Stwcx
            | Ldarx
            | Stdcx
            | Mftb
            | Sc
            | Mffs
            | Mtfsf
            | Lvlx
            | Lvrx
            | Vctsxs
            | Vctuxs
            | Vcfux
            | Vcmpbfp
            | Vsubsws
            | Dcbz
            | Srad
            | Vrfin
            | Vrfiz
            | Vrfim
            | Vrfip
            | Mulhd
            | Mulhdu
    )
}

/// Whether this reads all 32 flags at once. Together they are faster to get from the shared state, where changed ones have
/// to be written first.
pub fn saves_flags(op: Op, i: Insn) -> bool {
    op == Op::Mfcr && i.0 & 1 << 20 == 0
}
pub const FLAGS: Set = Set([0, 0xffff_ffff << (CR - 64), 0]);

fn cr_field(f: usize) -> [usize; 4] {
    std::array::from_fn(|n| CR + f * 4 + n)
}

/// `None` for an instruction the translator does not handle.
pub fn effects(op: Op, i: Insn) -> Option<Effects> {
    use Op::*;
    if interpreted(op) {
        return Some(Effects { barrier: true, ..Default::default() });
    }
    let (rt, ra, rb, rc) = (i.rt(), i.ra(), i.rb(), i.rc());
    let mut r = Set::EMPTY;
    let mut w = Set::EMPTY;
    let mut barrier = false;
    let base = |r: Set| if ra == 0 { r } else { r.with(ra) };
    let set_cr = |w: Set, f: usize| cr_field(f).into_iter().fold(w, Set::with);
    match op {
        B => barrier = i.lk(),
        Bc | Bclr | Bcctr => {
            if rt & 0x10 == 0 {
                r = r.with(CR + ra);
            }
            if rt & 4 == 0 {
                (r, w) = (r.with(CTR), w.with(CTR));
            }
            if op == Bcctr {
                r = r.with(CTR);
            }
            barrier = i.lk();
        }
        Twi => r = r.with(ra),
        Addi | Addis => (r, w) = (base(r), w.with(rt)),
        Mulli => (r, w) = (r.with(ra), w.with(rt)),
        Addic | Subfic => (r, w) = (r.with(ra), w.with(rt).with(CA)),
        AddicRc => (r, w) = (r.with(ra).with(SO), set_cr(w.with(rt).with(CA), 0)),
        Add | Subf | Mullw | Mulld | Mulhw | Mulhwu | Divw | Divwu | Divd | Divdu => {
            (r, w) = (r.with(ra).with(rb), w.with(rt))
        }
        Subfc | Addc => (r, w) = (r.with(ra).with(rb), w.with(rt).with(CA)),
        Subfe | Adde => (r, w) = (r.with(ra).with(rb).with(CA), w.with(rt).with(CA)),
        Addze => (r, w) = (r.with(ra).with(CA), w.with(rt).with(CA)),
        Neg => (r, w) = (r.with(ra), w.with(rt)),
        Cmpi | Cmpli => (r, w) = (r.with(ra).with(SO), set_cr(w, i.crfd())),
        Cmp | Cmpl => (r, w) = (r.with(ra).with(rb).with(SO), set_cr(w, i.crfd())),
        Ori | Oris | Xori | Xoris | Rldicl | Rldicr | Rldic | Rlwinm | Extsb | Extsh | Extsw | Cntlzw | Cntlzd => {
            (r, w) = (r.with(rt), w.with(ra))
        }
        Andi | Andis => (r, w) = (r.with(rt).with(SO), set_cr(w.with(ra), 0)),
        Rldimi | Rlwimi => (r, w) = (r.with(rt).with(ra), w.with(ra)),
        And | Andc | Or | Orc | Xor | Nor | Nand | Eqv | Slw | Srw | Sld | Srd | Rlwnm => {
            (r, w) = (r.with(rt).with(rb), w.with(ra))
        }
        Sraw => (r, w) = (r.with(rt).with(rb), w.with(ra).with(CA)),
        Srawi | Sradi => (r, w) = (r.with(rt), w.with(ra).with(CA)),
        Cror => (r, w) = (r.with(CR + ra).with(CR + rb), w.with(CR + rt)),
        Mcrf => (r, w) = (set_cr(r, i.crfs()), set_cr(w, i.crfd())),
        Mfcr => {
            // The whole register comes from the shared state: see `saves_flags`.
            if !saves_flags(op, i) {
                r = (0..8).filter(|f| i.crm() & 0x80 >> f != 0).fold(r, set_cr);
            }
            w = w.with(rt);
        }
        Mtcrf => {
            r = r.with(rt);
            w = (0..8).filter(|f| i.crm() & 0x80 >> f != 0).fold(w, set_cr);
        }
        Mfspr | Mtspr => {
            let s = match i.spr() {
                8 => LR,
                9 => CTR,
                _ => return Some(Effects { barrier: true, ..Default::default() }),
            };
            (r, w) = if op == Mfspr { (r.with(s), w.with(rt)) } else { (r.with(rt), w.with(s)) };
        }
        Sync | Isync | Eieio | Dcbt | Dcbtst | Dcbst | Dcbf => {}
        Lwz | Lbz | Lhz | Lha | Ld | Lwa => (r, w) = (base(r), w.with(rt)),
        Lwzx | Lbzx | Lhzx | Lhax | Lwax | Ldx | Lwbrx | Lhbrx => (r, w) = (base(r).with(rb), w.with(rt)),
        Lwzu | Lbzu | Lhzu | Ldu => (r, w) = (r.with(ra), w.with(rt).with(ra)),
        Stw | Stb | Sth | Std => r = base(r).with(rt),
        Stwx | Stbx | Sthx | Stdx => r = base(r).with(rb).with(rt),
        Stwu | Stbu | Sthu | Stdu => (r, w) = (r.with(ra).with(rt), w.with(ra)),
        Stdux => (r, w) = (r.with(ra).with(rb).with(rt), w.with(ra)),
        Lfs | Lfd => (r, w) = (base(r), w.with(FPR + rt)),
        Lfsx | Lfdx => (r, w) = (base(r).with(rb), w.with(FPR + rt)),
        Lfsu => (r, w) = (r.with(ra), w.with(FPR + rt).with(ra)),
        Stfs | Stfd => r = base(r).with(FPR + rt),
        Stfsx | Stfiwx => r = base(r).with(rb).with(FPR + rt),
        Stfsu | Stfdu => (r, w) = (r.with(ra).with(FPR + rt), w.with(ra)),
        Fadd | Fsub | Fdiv | Fadds | Fsubs | Fdivs => (r, w) = (r.with(FPR + ra).with(FPR + rb), w.with(FPR + rt)),
        Fmul | Fmuls => (r, w) = (r.with(FPR + ra).with(FPR + rc), w.with(FPR + rt)),
        Fsqrt | Fsqrts | Frsp | Fmr | Fneg | Fabs | Fcfid | Fctidz | Fctiwz => {
            (r, w) = (r.with(FPR + rb), w.with(FPR + rt))
        }
        Fmadd | Fmsub | Fmadds | Fmsubs | Fnmadds | Fnmsubs | Fsel => {
            (r, w) = (r.with(FPR + ra).with(FPR + rb).with(FPR + rc), w.with(FPR + rt))
        }
        Fcmpu => (r, w) = (r.with(FPR + ra).with(FPR + rb), set_cr(w, i.crfd())),
        Lvx | Lvewx => (r, w) = (base(r).with(rb), w.with(VR + rt)),
        Stvx | Stvewx => r = base(r).with(rb).with(VR + rt),
        Lvsl | Lvsr => (r, w) = (base(r).with(rb), w.with(VR + rt)),
        Vaddfp | Vsubfp | Vmaxfp | Vminfp | Vadduwm | Vsubuwm | Vslw | Vsrw | Vrlw | Vand | Vandc | Vor | Vnor
        | Vxor | Vsldoi | Vmrghw | Vmrglw => (r, w) = (r.with(VR + ra).with(VR + rb), w.with(VR + rt)),
        Vcmpequw | Vcmpeqfp | Vcmpgefp | Vcmpgtfp => {
            (r, w) = (r.with(VR + ra).with(VR + rb), w.with(VR + rt));
            if i.vrecord() {
                w = set_cr(w, 6);
            }
        }
        Vmaddfp | Vnmsubfp | Vsel | Vperm => (r, w) = (r.with(VR + ra).with(VR + rb).with(VR + rc), w.with(VR + rt)),
        Vrefp | Vrsqrtefp | Vcfsx | Vspltw | Vspltb => (r, w) = (r.with(VR + rb), w.with(VR + rt)),
        Vspltisw => w = w.with(VR + rt),
        _ => return None,
    }
    if records(op, i) {
        r = r.with(SO);
        w = set_cr(w, 0);
    }
    if barrier {
        w = w.with(LR);
    }
    Some(Effects { reads: r, writes: w, barrier })
}

/// Integer instructions with the record bit, which also compare their result with zero.
pub fn records(op: Op, i: Insn) -> bool {
    use Op::*;
    i.record()
        && matches!(
            op,
            Add | Subf
                | Mullw
                | Mulld
                | Mulhw
                | Mulhwu
                | Divw
                | Divwu
                | Divd
                | Divdu
                | Subfc
                | Addc
                | Subfe
                | Adde
                | Addze
                | Neg
                | Rldicl
                | Rldicr
                | Rldic
                | Rlwinm
                | Extsb
                | Extsh
                | Extsw
                | Cntlzw
                | Cntlzd
                | Rldimi
                | Rlwimi
                | And
                | Andc
                | Or
                | Orc
                | Xor
                | Nor
                | Nand
                | Eqv
                | Slw
                | Srw
                | Sld
                | Srd
                | Rlwnm
                | Sraw
                | Srawi
                | Sradi
        )
}
