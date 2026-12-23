//! A reference interpreter for the PPU instructions Verdict Day uses.
//!
//! It is written from the architecture manuals, separately from the code generator, so that each can check the other.
//! An instruction it does not implement is an error, never a no-op.
//!
//! Known deviations from the console, all shared with the code generator:
//! - `vrefp` and `vrsqrtefp` return the correctly rounded value, not the Cell's estimate.
//! - Vector arithmetic does not flush denormals.
//! - A NaN made by an operation has the host's sign (negative on x86; the console's is positive), and negated
//!   multiply-adds also flip the sign of a NaN.
//! - FPSCR holds what is written to it; arithmetic does not set its status bits.

use crate::{Insn, Op, decode, mask32, mask64};

/// The registers of one guest thread. Generated code addresses the fields by offset, so the layout is fixed.
#[repr(C, align(16))]
#[derive(Clone, Debug, PartialEq)]
pub struct Cpu {
    /// Vector registers as 128-bit numbers: element 0 is the most significant.
    pub vr: [u128; 32],
    pub gpr: [u64; 32],
    /// Floating-point registers as bits, so that comparing states also compares NaNs.
    pub fpr: [u64; 32],
    pub lr: u64,
    pub ctr: u64,
    /// One byte per condition bit: `cr[4 * field + {0: lt, 1: gt, 2: eq, 3: so}]`.
    pub cr: [u8; 32],
    pub ca: u8,
    pub ov: u8,
    pub so: u8,
    pub has_reservation: u8,
    pub reservation: u32,
    pub reservation_value: u64,
    pub fpscr: u64,
    pub vscr: u32,
    pub vrsave: u32,
}

impl Default for Cpu {
    fn default() -> Self {
        // SAFETY: every field is a plain integer or an array of them, for which all-zero is a value.
        unsafe { std::mem::zeroed() }
    }
}

/// Guest memory as the interpreter sees it. `None` is an access outside mapped memory.
pub trait Memory {
    fn read(&mut self, addr: u32, out: &mut [u8]) -> Option<()>;
    fn write(&mut self, addr: u32, data: &[u8]) -> Option<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trap {
    /// Not a known instruction, or one the interpreter lacks.
    Unimplemented(u32),
    BadAddress(u32),
    Syscall,
    /// A trap instruction whose condition held.
    TrapTaken,
}

/// What follows an instruction that was executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Sequential,
    Jump(u32),
    Call(u32),
    Return(u32),
}

/// Flips the sign bit. `-x` would leave the sign of a NaN to the Rust compiler, which may merge the negation into a
/// fused multiply; the reference has to be deterministic.
fn negate(v: f64) -> f64 {
    f64::from_bits(std::hint::black_box(v).to_bits() ^ 1 << 63)
}

fn lanes4(v: u128) -> [u32; 4] {
    [(v >> 96) as u32, (v >> 64) as u32, (v >> 32) as u32, v as u32]
}
fn from4(l: [u32; 4]) -> u128 {
    l.iter().fold(0, |a, x| a << 32 | *x as u128)
}
fn map2(a: u128, b: u128, f: impl Fn(u32, u32) -> u32) -> u128 {
    let (a, b) = (lanes4(a), lanes4(b));
    from4(std::array::from_fn(|i| f(a[i], b[i])))
}
fn mapf(a: u128, b: u128, c: u128, f: impl Fn(f32, f32, f32) -> f32) -> u128 {
    let (a, b, c) = (lanes4(a), lanes4(b), lanes4(c));
    from4(std::array::from_fn(|i| f(f32::from_bits(a[i]), f32::from_bits(b[i]), f32::from_bits(c[i])).to_bits()))
}
/// VMX maximum and minimum: a NaN operand wins, and +0 is greater than -0.
fn vmx_max(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        a
    } else if b.is_nan() {
        b
    } else if a == b {
        if a.is_sign_negative() { b } else { a }
    } else if a > b {
        a
    } else {
        b
    }
}
fn vmx_min(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() { vmx_max(a, b) } else { -vmx_max(-a, -b) }
}

impl Cpu {
    pub fn cr_field(&self, f: usize) -> u32 {
        (0..4).fold(0, |a, i| a << 1 | self.cr[f * 4 + i] as u32)
    }
    pub fn set_cr_field(&mut self, f: usize, v: u32) {
        for i in 0..4 {
            self.cr[f * 4 + i] = (v >> (3 - i) & 1) as u8;
        }
    }
    fn compare<T: PartialOrd>(&mut self, f: usize, a: T, b: T) {
        self.cr[f * 4] = (a < b) as u8;
        self.cr[f * 4 + 1] = (a > b) as u8;
        self.cr[f * 4 + 2] = (a == b) as u8;
        self.cr[f * 4 + 3] = self.so;
    }
    fn f(&self, i: usize) -> f64 {
        f64::from_bits(self.fpr[i])
    }
    fn ra0(&self, i: Insn) -> u64 {
        if i.ra() == 0 { 0 } else { self.gpr[i.ra()] }
    }
    fn condition(&mut self, i: Insn) -> bool {
        let bo = i.rt();
        if bo & 4 == 0 {
            self.ctr = self.ctr.wrapping_sub(1);
        }
        let ctr_ok = bo & 4 != 0 || (self.ctr != 0) != (bo & 2 != 0);
        ctr_ok && (bo & 0x10 != 0 || (self.cr[i.ra()] != 0) == (bo & 8 != 0))
    }

    /// Executes one instruction at `pc`.
    pub fn step(&mut self, pc: u32, i: Insn, m: &mut impl Memory) -> Result<Next, Trap> {
        use Op::*;
        let op = decode(i).ok_or(Trap::Unimplemented(i.0))?;
        let (rt, ra, rb, rc) = (i.rt(), i.ra(), i.rb(), i.rc());
        let (a, b, s) = (self.gpr[ra], self.gpr[rb], self.gpr[rt]);
        // Effective addresses wrap to 32 bits: the console's user space is 4 GB.
        let d_ea = self.ra0(i).wrapping_add(i.si() as u64) as u32;
        let ds_ea = self.ra0(i).wrapping_add(i.ds() as u64) as u32;
        let x_ea = self.ra0(i).wrapping_add(b) as u32;

        macro_rules! load {
            ($ea:expr, $t:ty) => {{
                let mut buf = [0u8; size_of::<$t>()];
                m.read($ea, &mut buf).ok_or(Trap::BadAddress($ea))?;
                <$t>::from_be_bytes(buf)
            }};
        }
        macro_rules! store {
            ($ea:expr, $v:expr) => {
                m.write($ea, &$v.to_be_bytes()).ok_or(Trap::BadAddress($ea))?
            };
        }
        // Record form of integer instructions: compare the 64-bit result with zero.
        macro_rules! set {
            ($r:expr, $v:expr) => {{
                let v: u64 = $v;
                self.gpr[$r] = v;
                if i.record() {
                    self.compare(0, v as i64, 0);
                }
            }};
        }
        macro_rules! setf {
            ($v:expr) => {{
                if i.record() {
                    return Err(Trap::Unimplemented(i.0));
                }
                self.fpr[rt] = ($v).to_bits()
            }};
        }
        macro_rules! add_ca {
            ($x:expr, $y:expr, $c:expr) => {{
                let wide = $x as u128 + $y as u128 + $c as u128;
                self.ca = (wide >> 64) as u8;
                wide as u64
            }};
        }
        macro_rules! vcmp {
            ($v:expr) => {{
                let v: u128 = $v;
                self.vr[rt] = v;
                if i.vrecord() {
                    self.cr[24..28].copy_from_slice(&[(v == u128::MAX) as u8, 0, (v == 0) as u8, 0]);
                }
            }};
        }
        let (va, vb, vc) = (self.vr[ra], self.vr[rb], self.vr[rc]);
        let has_oe = i.oe()
            && matches!(
                op,
                Add | Addc
                    | Adde
                    | Addme
                    | Addze
                    | Subf
                    | Subfc
                    | Subfe
                    | Subfme
                    | Subfze
                    | Neg
                    | Mullw
                    | Mulld
                    | Divw
                    | Divwu
                    | Divd
                    | Divdu
            );
        if has_oe {
            return Err(Trap::Unimplemented(i.0));
        }
        match op {
            // Branches
            B => {
                let t = i.branch_target(pc);
                if i.lk() {
                    self.lr = pc as u64 + 4;
                    return Ok(Next::Call(t));
                }
                return Ok(Next::Jump(t));
            }
            Bc => {
                let taken = self.condition(i);
                let t = i.branch_target(pc);
                if i.lk() {
                    self.lr = pc as u64 + 4;
                }
                return Ok(match (taken, i.lk()) {
                    (false, _) => Next::Sequential,
                    (true, false) => Next::Jump(t),
                    (true, true) => Next::Call(t),
                });
            }
            Bclr => {
                let t = self.lr as u32 & !3;
                let taken = self.condition(i);
                if i.lk() {
                    self.lr = pc as u64 + 4;
                }
                return Ok(match (taken, i.lk()) {
                    (false, _) => Next::Sequential,
                    (true, false) => Next::Return(t),
                    (true, true) => Next::Call(t),
                });
            }
            Bcctr => {
                let taken = rt & 0x10 != 0 || (self.cr[ra] != 0) == (rt & 8 != 0);
                let t = self.ctr as u32 & !3;
                if i.lk() {
                    self.lr = pc as u64 + 4;
                }
                return Ok(match (taken, i.lk()) {
                    (false, _) => Next::Sequential,
                    (true, false) => Next::Jump(t),
                    (true, true) => Next::Call(t),
                });
            }
            Sc => return Err(Trap::Syscall),
            Twi | Tdi => {
                let (x, y) = if op == Twi { (a as i32 as i64, i.si()) } else { (a as i64, i.si()) };
                let (ux, uy) = if op == Twi { (x as u32 as u64, y as u32 as u64) } else { (x as u64, y as u64) };
                let hit = [x < y, x > y, x == y, ux < uy, ux > uy];
                if (0..5).any(|n| rt >> (4 - n) & 1 != 0 && hit[n]) {
                    return Err(Trap::TrapTaken);
                }
            }

            // Integer arithmetic
            Addi => self.gpr[rt] = self.ra0(i).wrapping_add(i.si() as u64),
            Addis => self.gpr[rt] = self.ra0(i).wrapping_add((i.si() << 16) as u64),
            Addic => self.gpr[rt] = add_ca!(a, i.si() as u64, 0u8),
            AddicRc => {
                self.gpr[rt] = add_ca!(a, i.si() as u64, 0u8);
                self.compare(0, self.gpr[rt] as i64, 0);
            }
            Subfic => self.gpr[rt] = add_ca!(!a, i.si() as u64, 1u8),
            Mulli => self.gpr[rt] = a.wrapping_mul(i.si() as u64),
            Add => set!(rt, a.wrapping_add(b)),
            Addc => set!(rt, add_ca!(a, b, 0u8)),
            Adde => set!(rt, add_ca!(a, b, self.ca)),
            Addze => set!(rt, add_ca!(a, 0u64, self.ca)),
            Subf => set!(rt, b.wrapping_sub(a)),
            Subfc => set!(rt, add_ca!(!a, b, 1u8)),
            Subfe => set!(rt, add_ca!(!a, b, self.ca)),
            Neg => set!(rt, a.wrapping_neg()),
            Mullw => set!(rt, (a as i32 as i64 * b as i32 as i64) as u64),
            Mulld => set!(rt, a.wrapping_mul(b)),
            // The upper half of 32-bit results is undefined by the architecture; the Cell leaves zero there for
            // divisions, and a copy of the high word for `mulhw`. Zero is used for all of them here.
            Mulhw => set!(rt, (a as i32 as i64 * b as i32 as i64) as u64 >> 32),
            Mulhwu => set!(rt, a as u32 as u64 * b as u32 as u64 >> 32),
            Mulhd => set!(rt, (a as i64 as i128 * b as i64 as i128 >> 64) as u64),
            Mulhdu => set!(rt, (a as u128 * b as u128 >> 64) as u64),
            // Division by zero and overflow give an undefined result; zero is used.
            Divw => set!(rt, (a as i32).checked_div(b as i32).unwrap_or(0) as u32 as u64),
            Divwu => set!(rt, (a as u32).checked_div(b as u32).unwrap_or(0) as u64),
            Divd => set!(rt, (a as i64).checked_div(b as i64).unwrap_or(0) as u64),
            Divdu => set!(rt, a.checked_div(b).unwrap_or(0)),

            // Compares
            Cmpi if i.l() => self.compare(i.crfd(), a as i64, i.si()),
            Cmpi => self.compare(i.crfd(), a as i32 as i64, i.si()),
            Cmpli if i.l() => self.compare(i.crfd(), a, i.ui()),
            Cmpli => self.compare(i.crfd(), a as u32 as u64, i.ui()),
            Cmp if i.l() => self.compare(i.crfd(), a as i64, b as i64),
            Cmp => self.compare(i.crfd(), a as i32, b as i32),
            Cmpl if i.l() => self.compare(i.crfd(), a, b),
            Cmpl => self.compare(i.crfd(), a as u32, b as u32),

            // Logic, shifts, rotates
            Ori => self.gpr[ra] = s | i.ui(),
            Oris => self.gpr[ra] = s | i.ui() << 16,
            Xori => self.gpr[ra] = s ^ i.ui(),
            Xoris => self.gpr[ra] = s ^ i.ui() << 16,
            Andi | Andis => {
                self.gpr[ra] = s & if op == Andi { i.ui() } else { i.ui() << 16 };
                self.compare(0, self.gpr[ra] as i64, 0);
            }
            And => set!(ra, s & b),
            Andc => set!(ra, s & !b),
            Or => set!(ra, s | b),
            Orc => set!(ra, s | !b),
            Xor => set!(ra, s ^ b),
            Nor => set!(ra, !(s | b)),
            Nand => set!(ra, !(s & b)),
            Eqv => set!(ra, !(s ^ b)),
            Extsb => set!(ra, s as i8 as u64),
            Extsh => set!(ra, s as i16 as u64),
            Extsw => set!(ra, s as i32 as u64),
            Cntlzw => set!(ra, (s as u32).leading_zeros() as u64),
            Cntlzd => set!(ra, s.leading_zeros() as u64),
            Slw => set!(ra, if b & 0x20 != 0 { 0 } else { ((s as u32) << (b & 31)) as u64 }),
            Srw => set!(ra, if b & 0x20 != 0 { 0 } else { (s as u32 >> (b & 31)) as u64 }),
            Sld => set!(ra, if b & 0x40 != 0 { 0 } else { s << (b & 63) }),
            Srd => set!(ra, if b & 0x40 != 0 { 0 } else { s >> (b & 63) }),
            Sraw | Srawi => {
                let n = if op == Srawi { i.sh() } else { (b & 63).min(32) as u32 };
                let v = s as i32 as i64;
                self.ca = (v < 0 && v & ((1i64 << n) - 1) != 0) as u8;
                set!(ra, (v >> n) as u64);
            }
            Srad | Sradi => {
                let n = if op == Sradi { i.sh6() } else { (b & 127) as u32 };
                let v = s as i64;
                let lost = if n >= 64 { v } else { v & ((1i128 << n) - 1) as i64 };
                self.ca = (v < 0 && lost != 0) as u8;
                set!(ra, (v >> n.min(63)) as u64);
            }
            Rlwinm | Rlwnm | Rlwimi => {
                let n = if op == Rlwnm { b as u32 & 31 } else { i.sh() };
                let w = (s as u32).rotate_left(n) as u64;
                let k = mask32(i.mb(), i.me());
                let r = (w | w << 32) & k;
                set!(ra, if op == Rlwimi { r | a & !k } else { r });
            }
            Rldicl => set!(ra, s.rotate_left(i.sh6()) & mask64(i.mb6(), 63)),
            Rldicr => set!(ra, s.rotate_left(i.sh6()) & mask64(0, i.mb6())),
            Rldic => set!(ra, s.rotate_left(i.sh6()) & mask64(i.mb6(), 63 - i.sh6())),
            Rldimi => {
                let k = mask64(i.mb6(), 63 - i.sh6());
                set!(ra, s.rotate_left(i.sh6()) & k | a & !k);
            }

            // Condition and special registers
            Cror => self.cr[rt] = self.cr[ra] | self.cr[rb],
            Mcrf => self.set_cr_field(i.crfd(), self.cr_field(i.crfs())),
            // `mfocrf` names one field and leaves the others undefined; zero is used for them.
            Mfcr => {
                let named = |f: usize| i.0 & 1 << 20 == 0 || i.crm() & 0x80 >> f != 0;
                self.gpr[rt] = (0..8).fold(0, |v, f| v << 4 | if named(f) { self.cr_field(f) } else { 0 }) as u64;
            }
            Mtcrf => {
                for f in (0..8).filter(|f| i.crm() & 0x80 >> f != 0) {
                    self.set_cr_field(f, s as u32 >> (28 - 4 * f) & 15);
                }
            }
            Mfspr => {
                self.gpr[rt] = match i.spr() {
                    1 => (self.so as u64) << 31 | (self.ov as u64) << 30 | (self.ca as u64) << 29,
                    8 => self.lr,
                    9 => self.ctr,
                    256 => self.vrsave as u64,
                    _ => return Err(Trap::Unimplemented(i.0)),
                }
            }
            Mtspr => match i.spr() {
                1 => (self.so, self.ov, self.ca) = ((s >> 31 & 1) as u8, (s >> 30 & 1) as u8, (s >> 29 & 1) as u8),
                8 => self.lr = s,
                9 => self.ctr = s,
                256 => self.vrsave = s as u32,
                _ => return Err(Trap::Unimplemented(i.0)),
            },

            // Ordering and cache hints: no effect on a single thread's view.
            Sync | Isync | Eieio | Dcbt | Dcbtst | Dcbst | Dcbf | Icbi | Dss | Dst | Dstst => {}
            Dcbz => m.write(x_ea & !127, &[0; 128]).ok_or(Trap::BadAddress(x_ea))?,

            // Integer loads and stores
            Lwz => self.gpr[rt] = load!(d_ea, u32) as u64,
            Lbz => self.gpr[rt] = load!(d_ea, u8) as u64,
            Lhz => self.gpr[rt] = load!(d_ea, u16) as u64,
            Lha => self.gpr[rt] = load!(d_ea, i16) as u64,
            Ld => self.gpr[rt] = load!(ds_ea, u64),
            Lwa => self.gpr[rt] = load!(ds_ea, i32) as u64,
            Lwzx => self.gpr[rt] = load!(x_ea, u32) as u64,
            Lbzx => self.gpr[rt] = load!(x_ea, u8) as u64,
            Lhzx => self.gpr[rt] = load!(x_ea, u16) as u64,
            Lhax => self.gpr[rt] = load!(x_ea, i16) as u64,
            Lwax => self.gpr[rt] = load!(x_ea, i32) as u64,
            Ldx => self.gpr[rt] = load!(x_ea, u64),
            Lwbrx => self.gpr[rt] = load!(x_ea, u32).swap_bytes() as u64,
            Lhbrx => self.gpr[rt] = load!(x_ea, u16).swap_bytes() as u64,
            Lwzu | Lbzu | Lhzu | Ldu => {
                let ea = if op == Ldu { ds_ea } else { d_ea };
                self.gpr[rt] = match op {
                    Lwzu => load!(ea, u32) as u64,
                    Lbzu => load!(ea, u8) as u64,
                    Lhzu => load!(ea, u16) as u64,
                    _ => load!(ea, u64),
                };
                self.gpr[ra] = a.wrapping_add(if op == Ldu { i.ds() } else { i.si() } as u64);
            }
            Stw => store!(d_ea, s as u32),
            Stb => store!(d_ea, s as u8),
            Sth => store!(d_ea, s as u16),
            Std => store!(ds_ea, s),
            Stwx => store!(x_ea, s as u32),
            Stbx => store!(x_ea, s as u8),
            Sthx => store!(x_ea, s as u16),
            Stdx => store!(x_ea, s),
            Stwu | Stbu | Sthu | Stdu | Stdux => {
                match op {
                    Stwu => store!(d_ea, s as u32),
                    Stbu => store!(d_ea, s as u8),
                    Sthu => store!(d_ea, s as u16),
                    Stdu => store!(ds_ea, s),
                    _ => store!(x_ea, s),
                }
                self.gpr[ra] = a.wrapping_add(match op {
                    Stdu => i.ds() as u64,
                    Stdux => b,
                    _ => i.si() as u64,
                });
            }
            Lwarx => {
                let v = load!(x_ea, u32) as u64;
                (self.has_reservation, self.reservation, self.reservation_value) = (1, x_ea, v);
                self.gpr[rt] = v;
            }
            Stwcx => {
                let ok = self.has_reservation != 0
                    && self.reservation == x_ea
                    && load!(x_ea, u32) as u64 == self.reservation_value;
                if ok {
                    store!(x_ea, s as u32);
                }
                self.has_reservation = 0;
                self.cr[..4].copy_from_slice(&[0, 0, ok as u8, self.so]);
            }

            // Floating-point loads and stores
            Lfs | Lfsx | Lfsu => {
                let ea = if op == Lfsx { x_ea } else { d_ea };
                self.fpr[rt] = single_to_double(load!(ea, u32));
                if op == Lfsu {
                    self.gpr[ra] = a.wrapping_add(i.si() as u64);
                }
            }
            Lfd => self.fpr[rt] = load!(d_ea, u64),
            Lfdx => self.fpr[rt] = load!(x_ea, u64),
            Stfs | Stfsx | Stfsu => {
                let ea = if op == Stfsx { x_ea } else { d_ea };
                store!(ea, double_to_single(self.fpr[rt]));
                if op == Stfsu {
                    self.gpr[ra] = a.wrapping_add(i.si() as u64);
                }
            }
            Stfd | Stfdu => {
                store!(d_ea, self.fpr[rt]);
                if op == Stfdu {
                    self.gpr[ra] = a.wrapping_add(i.si() as u64);
                }
            }
            Stfiwx => store!(x_ea, self.fpr[rt] as u32),

            // Floating-point arithmetic. Single-precision results are rounded once from the double result, which is
            // exact for +, -, *, / and square root of single operands; fused operations can differ in the last bit.
            Fadd => setf!(self.f(ra) + self.f(rb)),
            Fsub => setf!(self.f(ra) - self.f(rb)),
            Fmul => setf!(self.f(ra) * self.f(rc)),
            Fdiv => setf!(self.f(ra) / self.f(rb)),
            Fsqrt => setf!(self.f(rb).sqrt()),
            Fadds => setf!((self.f(ra) + self.f(rb)) as f32 as f64),
            Fsubs => setf!((self.f(ra) - self.f(rb)) as f32 as f64),
            Fmuls => setf!((self.f(ra) * self.f(rc)) as f32 as f64),
            Fdivs => setf!((self.f(ra) / self.f(rb)) as f32 as f64),
            Fsqrts => setf!(self.f(rb).sqrt() as f32 as f64),
            Fmadd => setf!(self.f(ra).mul_add(self.f(rc), self.f(rb))),
            Fmsub => setf!(self.f(ra).mul_add(self.f(rc), -self.f(rb))),
            Fmadds => setf!(self.f(ra).mul_add(self.f(rc), self.f(rb)) as f32 as f64),
            Fmsubs => setf!(self.f(ra).mul_add(self.f(rc), -self.f(rb)) as f32 as f64),
            Fnmadds => setf!(negate(self.f(ra).mul_add(self.f(rc), self.f(rb)) as f32 as f64)),
            Fnmsubs => setf!(negate(self.f(ra).mul_add(self.f(rc), -self.f(rb)) as f32 as f64)),
            Frsp => setf!(self.f(rb) as f32 as f64),
            Fmr => setf!(self.f(rb)),
            Fneg => setf!(f64::from_bits(self.fpr[rb] ^ 1 << 63)),
            Fabs => setf!(f64::from_bits(self.fpr[rb] & !(1 << 63))),
            Fsel => setf!(if self.f(ra) >= 0.0 { self.f(rc) } else { self.f(rb) }),
            Fcfid => setf!(self.fpr[rb] as i64 as f64),
            Fctidz => {
                let v = self.f(rb);
                self.fpr[rt] = if v.is_nan() { i64::MIN } else { v as i64 } as u64;
            }
            // The upper half is undefined by the architecture; zero here.
            Fctiwz => {
                let v = self.f(rb);
                self.fpr[rt] = if v.is_nan() { i32::MIN } else { v as i32 } as u32 as u64;
            }
            Fcmpu => {
                let (x, y) = (self.f(ra), self.f(rb));
                let f = i.crfd() * 4;
                let bits = [x < y, x > y, x == y, x.is_nan() || y.is_nan()];
                self.cr[f..f + 4].copy_from_slice(&bits.map(|b| b as u8));
            }
            Mffs => self.fpr[rt] = self.fpscr,
            Mtfsf => {
                let k = (0..8).filter(|n| i.0 >> 17 & 0x80 >> n != 0).fold(0u64, |k, n| k | 0xf000_0000 >> (4 * n));
                self.fpscr = self.fpscr & !k | self.fpr[rb] & k;
            }

            // Vector loads and stores
            Lvx => self.vr[rt] = load!(x_ea & !15, u128),
            Lvewx => {
                // Only the addressed word is defined; the whole quadword is a legal result.
                self.vr[rt] = load!(x_ea & !15, u128)
            }
            Lvlx => {
                let n = x_ea & 15;
                self.vr[rt] = load!(x_ea & !15, u128) << (8 * n);
            }
            Lvrx => {
                let n = x_ea & 15;
                self.vr[rt] = if n == 0 { 0 } else { load!(x_ea & !15, u128) >> (8 * (16 - n)) };
            }
            Stvx => store!(x_ea & !15, self.vr[rt]),
            Stvewx => store!(x_ea & !3, lanes4(self.vr[rt])[(x_ea >> 2 & 3) as usize]),
            Lvsl => self.vr[rt] = (0..16).fold(0, |v, n| v << 8 | (n + (x_ea & 15) as u128)),
            Lvsr => self.vr[rt] = (0..16).fold(0, |v, n| v << 8 | (16 - (x_ea & 15) as u128 + n)),

            // Vector arithmetic
            Vaddfp => self.vr[rt] = mapf(va, vb, 0, |a, b, _| a + b),
            Vsubfp => self.vr[rt] = mapf(va, vb, 0, |a, b, _| a - b),
            Vmaddfp => self.vr[rt] = mapf(va, vc, vb, |a, c, b| a.mul_add(c, b)),
            Vnmsubfp => {
                self.vr[rt] =
                    map2(mapf(va, vc, vb, |a, c, b| a.mul_add(c, -b)), 0, |v, _| std::hint::black_box(v) ^ 1 << 31)
            }
            Vmaxfp => self.vr[rt] = mapf(va, vb, 0, |a, b, _| vmx_max(a, b)),
            Vminfp => self.vr[rt] = mapf(va, vb, 0, |a, b, _| vmx_min(a, b)),
            Vrefp => self.vr[rt] = mapf(vb, 0, 0, |b, _, _| 1.0 / b),
            Vrsqrtefp => self.vr[rt] = mapf(vb, 0, 0, |b, _, _| 1.0 / b.sqrt()),
            Vrfin => self.vr[rt] = mapf(vb, 0, 0, |b, _, _| b.round_ties_even()),
            Vrfiz => self.vr[rt] = mapf(vb, 0, 0, |b, _, _| b.trunc()),
            Vrfim => self.vr[rt] = mapf(vb, 0, 0, |b, _, _| b.floor()),
            Vrfip => self.vr[rt] = mapf(vb, 0, 0, |b, _, _| b.ceil()),
            Vcfsx => {
                let k = 1.0 / (1u64 << ra) as f32;
                self.vr[rt] = map2(vb, 0, |b, _| (b as i32 as f32 * k).to_bits());
            }
            Vcfux => {
                let k = 1.0 / (1u64 << ra) as f32;
                self.vr[rt] = map2(vb, 0, |b, _| (b as f32 * k).to_bits());
            }
            Vctsxs => {
                let k = (1u64 << ra) as f64;
                self.vr[rt] = map2(vb, 0, |b, _| (f32::from_bits(b) as f64 * k) as i32 as u32);
            }
            Vctuxs => {
                let k = (1u64 << ra) as f64;
                self.vr[rt] = map2(vb, 0, |b, _| (f32::from_bits(b) as f64 * k) as u32);
            }
            Vadduwm => self.vr[rt] = map2(va, vb, u32::wrapping_add),
            Vsubuwm => self.vr[rt] = map2(va, vb, u32::wrapping_sub),
            Vsubsws => self.vr[rt] = map2(va, vb, |a, b| (a as i32).saturating_sub(b as i32) as u32),
            Vslw => self.vr[rt] = map2(va, vb, |a, b| a << (b & 31)),
            Vsrw => self.vr[rt] = map2(va, vb, |a, b| a >> (b & 31)),
            Vsraw => self.vr[rt] = map2(va, vb, |a, b| (a as i32 >> (b & 31)) as u32),
            Vrlw => self.vr[rt] = map2(va, vb, |a, b| a.rotate_left(b & 31)),
            Vand => self.vr[rt] = va & vb,
            Vandc => self.vr[rt] = va & !vb,
            Vor => self.vr[rt] = va | vb,
            Vnor => self.vr[rt] = !(va | vb),
            Vxor => self.vr[rt] = va ^ vb,
            Vsel => self.vr[rt] = va & !vc | vb & vc,

            // Vector permutes
            Vperm => {
                let src = [va.to_be_bytes(), vb.to_be_bytes()].concat();
                self.vr[rt] = u128::from_be_bytes(vc.to_be_bytes().map(|c| src[(c & 31) as usize]));
            }
            Vsldoi => {
                let src = [va.to_be_bytes(), vb.to_be_bytes()].concat();
                let n = rc & 15;
                self.vr[rt] = u128::from_be_bytes(src[n..n + 16].try_into().unwrap());
            }
            Vmrghw => {
                let (x, y) = (lanes4(va), lanes4(vb));
                self.vr[rt] = from4([x[0], y[0], x[1], y[1]]);
            }
            Vmrglw => {
                let (x, y) = (lanes4(va), lanes4(vb));
                self.vr[rt] = from4([x[2], y[2], x[3], y[3]]);
            }
            Vspltw => self.vr[rt] = from4([lanes4(vb)[ra & 3]; 4]),
            Vspltb => self.vr[rt] = u128::from_be_bytes([vb.to_be_bytes()[ra & 15]; 16]),
            Vspltisw => self.vr[rt] = from4([((ra as i32) << 27 >> 27) as u32; 4]),

            // Vector compares
            Vcmpequw => vcmp!(map2(va, vb, |a, b| if a == b { u32::MAX } else { 0 })),
            Vcmpeqfp | Vcmpgefp | Vcmpgtfp => vcmp!(map2(va, vb, |a, b| {
                let (a, b) = (f32::from_bits(a), f32::from_bits(b));
                let hit = match op {
                    Vcmpeqfp => a == b,
                    Vcmpgefp => a >= b,
                    _ => a > b,
                };
                if hit { u32::MAX } else { 0 }
            })),
            Vcmpbfp => {
                self.vr[rt] = map2(va, vb, |a, b| {
                    let (a, b) = (f32::from_bits(a), f32::from_bits(b));
                    (!(a <= b) as u32) << 31 | (!(a >= -b) as u32) << 30
                });
                if i.vrecord() {
                    self.cr[24..28].copy_from_slice(&[0, 0, (self.vr[rt] == 0) as u8, 0]);
                }
            }
            _ => return Err(Trap::Unimplemented(i.0)),
        }
        Ok(Next::Sequential)
    }
}

/// Widens without changing a NaN's payload or quieting it, as `lfs` does.
pub fn single_to_double(v: u32) -> u64 {
    if v & 0x7f80_0000 == 0x7f80_0000 {
        let sign = (v as u64 >> 31) << 63;
        return sign | 0x7ff << 52 | (v as u64 & 0x7f_ffff) << 29;
    }
    (f32::from_bits(v) as f64).to_bits()
}

/// `stfs`: a value that is not a single is truncated, not rounded.
pub fn double_to_single(v: u64) -> u32 {
    let exp = (v >> 52 & 0x7ff) as i32;
    let sign = (v >> 32) as u32 & 0x8000_0000;
    if exp > 896 || v << 1 == 0 {
        (v >> 32) as u32 & 0xc000_0000 | (v >> 29) as u32 & 0x3fff_ffff
    } else if exp >= 874 {
        let frac = 1u64 << 52 | v & ((1 << 52) - 1);
        sign | (frac >> (29 + 897 - exp)) as u32
    } else {
        sign
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram(Vec<u8>);
    impl Memory for Ram {
        fn read(&mut self, a: u32, out: &mut [u8]) -> Option<()> {
            out.copy_from_slice(self.0.get(a as usize..a as usize + out.len())?);
            Some(())
        }
        fn write(&mut self, a: u32, d: &[u8]) -> Option<()> {
            self.0.get_mut(a as usize..a as usize + d.len())?.copy_from_slice(d);
            Some(())
        }
    }
    fn run(cpu: &mut Cpu, words: &[u32]) -> Ram {
        let mut ram = Ram((0..=255).collect());
        for w in words {
            cpu.step(0, Insn(*w), &mut ram).unwrap();
        }
        ram
    }

    #[test]
    fn rotates_fill_both_halves() {
        let mut c = Cpu::default();
        c.gpr[4] = 0xffff_ffff_1234_5678;
        // rlwinm r3,r4,8,0,31 / rlwinm r5,r4,0,28,3 (wrapping mask)
        run(&mut c, &[0x5483_403e, 0x5485_0706]);
        assert_eq!(c.gpr[3], 0x3456_7812);
        assert_eq!(c.gpr[5], 0x1234_5678_1000_0008);
    }

    #[test]
    fn carry_chain_and_shifts() {
        let mut c = Cpu::default();
        (c.gpr[4], c.gpr[5]) = (5, 3);
        run(&mut c, &[0x7c65_2010]); // subfc r3,r5,r4
        assert_eq!((c.gpr[3], c.ca), (2, 1));
        c.gpr[4] = -5i64 as u64;
        run(&mut c, &[0x7c83_0e70]); // srawi r3,r4,1
        assert_eq!((c.gpr[3] as i64, c.ca), (-3, 1));
    }

    #[test]
    fn vectors_are_big_endian() {
        let mut c = Cpu::default();
        c.gpr[4] = 0x23;
        let mut ram = run(&mut c, &[0x7c20_20ce, 0x7c40_240e]); // lvx v1,0,r4 / lvlx v2,0,r4
        assert_eq!(c.vr[1], 0x2021_2223_2425_2627_2829_2a2b_2c2d_2e2f);
        assert_eq!(c.vr[2], 0x2324_2526_2728_292a_2b2c_2d2e_2f00_0000);
        c.vr[3] = 0x0f10_0000_0000_0000_0000_0000_0000_0001;
        c.step(0, Insn(0x1081_10eb), &mut ram).unwrap(); // vperm v4,v1,v2,v3
        assert_eq!(c.vr[4], 0x2f23_2020_2020_2020_2020_2020_2020_2021);
    }

    #[test]
    fn singles_keep_their_bits() {
        for v in [0u32, 1, 0x8000_0001, 0x007f_ffff, 0x0080_0000, 0x3f80_0000, 0x7f7f_ffff, 0x7f80_0000, 0x7fa0_0001] {
            assert_eq!(double_to_single(single_to_double(v)), v, "{v:#x}");
        }
    }

    #[test]
    fn unknown_instructions_are_errors() {
        let mut ram = Ram(vec![]);
        assert_eq!(Cpu::default().step(0, Insn(0), &mut ram), Err(Trap::Unimplemented(0)));
        assert_eq!(Cpu::default().step(0, Insn(0x4400_0002), &mut ram), Err(Trap::Syscall));
    }
}
