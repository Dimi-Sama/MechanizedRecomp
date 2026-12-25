//! A reference interpreter for the SPU.
//!
//! Registers are 128-bit numbers whose most significant end is element 0, so byte 0 of a register is byte 0 in local
//! store. Channels and stop instructions go to an [`Environment`].
//!
//! Known deviations from the console:
//! - Single-precision results round to nearest; the SPU truncates. Denormals are flushed, as on the SPU.
//! - Values with the largest exponent are infinities and NaNs in arithmetic; on the SPU they are ordinary numbers.
//!   Comparisons treat them as the SPU does.
//! - `frest` and `frsqest` give the exact result and `fi` passes it on, instead of an estimate and its refinement.
//! - The floating-point status register reads as zero.

use crate::{Op, field::*, operation};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

pub const LS_SIZE: u32 = 0x4_0000;
const LS_MASK: u32 = LS_SIZE - 1;

/// Parameters of the copy commands, and the tag mask.
pub const SLOTS: [u32; 6] = [16, 17, 18, 19, 20, 22];
/// Channels 16 to 22, and after them what the answers of three other channels are made of.
pub type Slots = [u32; 11];
/// In [`Slots`]: tags of copy commands that are not finished.
pub const OPEN: usize = 7;
/// In [`Slots`]: the finished ones among the tags that were asked for (channel 24).
pub const TAGS: usize = 8;
/// In [`Slots`]: 1 while that answer waits to be read.
pub const ASKED: usize = 9;
/// In [`Slots`]: one more than the answer of the last atomic command (channel 27), and 0 without one.
pub const ATOMIC: usize = 10;

/// What is outside the instruction set.
pub trait Environment {
    /// Whether the entries of [`Slots`] after the first seven are kept as described there. Compiled code then handles
    /// channels 23, 24 and 27 itself.
    const ANSWERS: bool = false;
    /// May block. `None` ends the program.
    fn read_channel(&mut self, spu: &mut Registers, ls: &mut LocalStore, channel: u32) -> Option<u32>;
    fn write_channel(&mut self, spu: &mut Registers, ls: &mut LocalStore, channel: u32, value: u32) -> Option<()>;
    fn channel_count(&mut self, spu: &mut Registers, ls: &mut LocalStore, channel: u32) -> u32;
    /// Where channels 16 to 22 are kept, if writing to one of [`SLOTS`] does no more than keep the value. Compiled code
    /// then stores there itself. 16 is the local address of a copy command, and 19 its size.
    fn slots(&mut self) -> Option<&mut Slots> {
        None
    }
    /// A `stop` with its code. `None` ends the program.
    fn stop(&mut self, spu: &mut Registers, ls: &mut LocalStore, code: u32) -> Option<()>;
    /// Where [`take_over`](Self::take_over) may be asked. Compiled code goes there through the outside.
    const PLACES: &'static [crate::place::Place] = &[];
    /// Does what the program would do from the place with this number on, as far as it likes, and sets `pc` to where the
    /// program goes on. False if nothing was done.
    fn take_over(&mut self, _place: usize, _spu: &mut Registers, _ls: &mut LocalStore) -> bool {
        false
    }
    /// An instruction that cannot be executed, or a halt.
    fn fail(&mut self, spu: &Registers, word: u32, why: &str);
}

#[repr(C, align(16))]
#[derive(Clone, PartialEq, Debug)]
pub struct Registers {
    pub r: [u128; 128],
    pub pc: u32,
    pub srr0: u32,
}
impl Default for Registers {
    fn default() -> Self {
        Registers { r: [0; 128], pc: 0, srr0: 0 }
    }
}
impl Registers {
    /// The word that addresses, counts and conditions are read from.
    pub fn preferred(&self, n: usize) -> u32 {
        (self.r[n] >> 96) as u32
    }
    pub fn set_preferred(&mut self, n: usize, v: u32) {
        self.r[n] = (v as u128) << 96;
    }
}

/// 256 KB. The thread that runs the program owns it, but other threads may copy in and out at any time, as they can on
/// the console, so it is only touched through raw pointers.
pub struct LocalStore(*mut u8);
/// Bytes that share a mark of [`LocalStore::mark`].
pub const NOTED: u32 = 512;
/// Where the marks start. Between them and the local store there may be a second view of the same memory.
pub const MARKS: u32 = 2 * LS_SIZE;
/// Size of a local store with its marks.
pub const LS_ROOM: u32 = MARKS + LS_SIZE / NOTED;
// SAFETY: a pointer to memory that lives as long as the owner promised in `new`; races on it are the guest's.
unsafe impl Send for LocalStore {}
impl LocalStore {
    /// # Safety
    /// `at` must be 128-byte aligned and valid for reads and writes of [`LS_ROOM`] bytes while this value exists.
    /// Compiled code moreover needs the same memory in the [`LS_SIZE`] bytes before and after the local store.
    pub unsafe fn new(at: *mut u8) -> LocalStore {
        LocalStore(at)
    }
    pub fn pointer(&self) -> *mut u8 {
        self.0
    }
    #[inline]
    pub fn quad(&self, addr: u32) -> u128 {
        // SAFETY: the masked address is aligned and inside the local store.
        u128::from_be(unsafe { self.0.add((addr & LS_MASK & !15) as usize).cast::<u128>().read() })
    }
    #[inline]
    pub fn set_quad(&mut self, addr: u32, v: u128) {
        // SAFETY: as above.
        unsafe { self.0.add((addr & LS_MASK & !15) as usize).cast::<u128>().write(v.to_be()) }
        self.note(addr & LS_MASK, 16);
    }
    #[inline]
    pub fn word(&self, addr: u32) -> u32 {
        // SAFETY: as above.
        u32::from_be(unsafe { self.0.add((addr & LS_MASK & !3) as usize).cast::<u32>().read() })
    }
    #[allow(clippy::mut_from_ref)]
    pub fn all(&self) -> &mut [u8] {
        self.bytes(0, LS_SIZE)
    }
    /// One mark for each [`NOTED`] bytes, set by everything that writes there. Whoever keeps code translated clears it.
    #[inline]
    pub fn mark(&self, part: u32) -> &AtomicU8 {
        assert!(part < LS_SIZE / NOTED);
        // SAFETY: the marks lie behind the local store, inside the room promised in `new`.
        unsafe { AtomicU8::from_ptr(self.0.add((MARKS + part) as usize)) }
    }
    /// Eight marks at once, from part `8 * n` on, the first in the lowest byte.
    #[inline]
    pub fn marks(&self, n: u32) -> u64 {
        assert!(n < LS_SIZE / NOTED / 8);
        // SAFETY: as above; the local store is aligned to 128 bytes. The processor loads aligned doublewords at once.
        u64::from_le(
            unsafe { AtomicU64::from_ptr(self.0.add((MARKS + n * 8) as usize).cast()) }.load(Ordering::Acquire),
        )
    }
    /// Has to follow every write through [`bytes`](Self::bytes).
    #[inline]
    pub fn note(&self, addr: u32, len: u32) {
        let at = addr & LS_MASK;
        for part in at / NOTED..(at + len).min(LS_SIZE).div_ceil(NOTED) {
            self.mark(part).store(1, Ordering::Release);
        }
    }
    /// A range as bytes, clipped to the end of the local store.
    #[allow(clippy::mut_from_ref)]
    pub fn bytes(&self, addr: u32, len: u32) -> &mut [u8] {
        let at = addr & LS_MASK;
        // SAFETY: inside the local store. Used for copies only; see the type's description for races.
        unsafe { std::slice::from_raw_parts_mut(self.0.add(at as usize), len.min(LS_SIZE - at) as usize) }
    }
}

fn words(v: u128) -> [u32; 4] {
    std::array::from_fn(|i| (v >> (96 - 32 * i)) as u32)
}
fn from_words(v: [u32; 4]) -> u128 {
    v.iter().fold(0, |a, x| a << 32 | *x as u128)
}
fn halves(v: u128) -> [u16; 8] {
    std::array::from_fn(|i| (v >> (112 - 16 * i)) as u16)
}
fn from_halves(v: [u16; 8]) -> u128 {
    v.iter().fold(0, |a, x| a << 16 | *x as u128)
}
fn w1(a: u128, f: impl Fn(u32) -> u32) -> u128 {
    from_words(words(a).map(f))
}
fn w2(a: u128, b: u128, f: impl Fn(u32, u32) -> u32) -> u128 {
    let (a, b) = (words(a), words(b));
    from_words(std::array::from_fn(|i| f(a[i], b[i])))
}
fn w3(a: u128, b: u128, c: u128, f: impl Fn(u32, u32, u32) -> u32) -> u128 {
    let (a, b, c) = (words(a), words(b), words(c));
    from_words(std::array::from_fn(|i| f(a[i], b[i], c[i])))
}
fn h1(a: u128, f: impl Fn(u16) -> u16) -> u128 {
    from_halves(halves(a).map(f))
}
fn h2(a: u128, b: u128, f: impl Fn(u16, u16) -> u16) -> u128 {
    let (a, b) = (halves(a), halves(b));
    from_halves(std::array::from_fn(|i| f(a[i], b[i])))
}
fn b2(a: u128, b: u128, f: impl Fn(u8, u8) -> u8) -> u128 {
    let (a, b) = (a.to_be_bytes(), b.to_be_bytes());
    u128::from_be_bytes(std::array::from_fn(|i| f(a[i], b[i])))
}
/// How the host counts with singles and doubles, until this value goes.
///
/// The SPU cuts off what does not fit into a single and takes denormals for zero. Doubles round to the nearest. The host
/// has one setting for both, so it stands for singles and changes for each instruction with doubles.
pub struct Counting(u32);
impl Counting {
    /// Towards zero.
    pub const SINGLES: u32 = 0xffc0;
    pub const DOUBLES: u32 = 0x9fc0;
    #[inline]
    pub fn new(mode: u32) -> Counting {
        let mut old = 0u32;
        // SAFETY: reads and writes the SSE control register through valid addresses; all exceptions stay masked.
        unsafe {
            std::arch::asm!("stmxcsr [{o}]", "ldmxcsr [{n}]", o = in(reg) &mut old, n = in(reg) &mode, options(nostack));
        }
        Counting(old)
    }
}
impl Drop for Counting {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: a value that `stmxcsr` gave.
        unsafe { std::arch::asm!("ldmxcsr [{o}]", o = in(reg) &self.0, options(nostack)) }
    }
}
/// Runs a calculation with doubles. The black boxes keep the compiler from moving it out of the changed setting.
fn doubles<A, R>(a: A, f: impl Fn(A) -> R) -> R {
    use std::hint::black_box;
    let mode = Counting::new(Counting::DOUBLES);
    let r = black_box(f(black_box(a)));
    drop(mode);
    r
}
fn d3(a: u128, b: u128, c: u128, f: impl Fn(f64, f64, f64) -> f64) -> u128 {
    let get = |v: u128, i: u32| f64::from_bits((v >> (64 - 64 * i)) as u64);
    let r = [0, 1].map(|i| doubles((get(a, i), get(b, i), get(c, i)), |(a, b, c)| f(a, b, c)).to_bits() as u128);
    r[0] << 64 | r[1]
}
fn mask32(c: bool) -> u32 {
    if c { u32::MAX } else { 0 }
}
fn mask16(c: bool) -> u16 {
    if c { u16::MAX } else { 0 }
}
fn mask8(c: bool) -> u8 {
    if c { u8::MAX } else { 0 }
}
/// Reads a single as the SPU does: a denormal is zero, and there is no infinity and nothing that is not a number. The
/// SPU goes on counting where the host has those, up to twice the host's largest number; here they are all that number.
fn single(v: u32) -> f32 {
    f32::from_bits(match v & 0x7fff_ffff {
        0..0x0080_0000 => v & 0x8000_0000,
        0x7f80_0000.. => v & 0x8000_0000 | 0x7f7f_ffff,
        _ => v,
    })
}
/// A result: no negative zero, and nothing above the largest number.
fn bits(v: f32) -> u32 {
    let b = v.clamp(f32::MIN, f32::MAX).to_bits();
    if b & 0x7f80_0000 == 0 { 0 } else { b }
}
/// Order of singles as the SPU compares them, where every exponent is an ordinary one.
fn rank(v: u32) -> i32 {
    let m = (v & 0x7fff_ffff) as i32;
    let m = if m < 0x0080_0000 { 0 } else { m };
    if v >> 31 != 0 { -m } else { m }
}
fn shift_right_bytes(v: u128, n: u32) -> u128 {
    if n >= 16 { 0 } else { v >> (8 * n) }
}
fn shift_left_bytes(v: u128, n: u32) -> u128 {
    if n >= 16 { 0 } else { v << (8 * n) }
}
/// Control word for `shufb` that inserts `size` bytes at a position.
fn insertion(at: u32, size: u32) -> u128 {
    const PASS: u128 = 0x1011_1213_1415_1617_1819_1a1b_1c1d_1e1f;
    let mut v = PASS.to_be_bytes();
    let at = (at & 15 & !(size - 1)) as usize;
    for i in 0..size as usize {
        // The preferred slot of the value: a byte is at 3, a halfword at 2, words and doublewords at 0.
        v[at + i] = (i + 4usize.saturating_sub(size as usize)) as u8;
    }
    u128::from_be_bytes(v)
}
pub fn shuffle(a: u128, b: u128, c: u128) -> u128 {
    let (a, b) = (a.to_be_bytes(), b.to_be_bytes());
    u128::from_be_bytes(c.to_be_bytes().map(|c| match c >> 5 {
        4 | 5 => 0,
        6 => 0xff,
        7 => 0x80,
        _ if c & 16 == 0 => a[(c & 15) as usize],
        _ => b[(c & 15) as usize],
    }))
}

/// Runs until the program ends or `limit` instructions have run. Returns whether it can go on.
pub fn run(s: &mut Registers, ls: &mut LocalStore, env: &mut impl Environment, limit: u64) -> bool {
    let _mode = Counting::new(Counting::SINGLES);
    for _ in 0..limit {
        if step(s, ls, env).is_none() {
            return false;
        }
    }
    true
}

/// Runs the instruction at `pc`. `None` ends the program. The host has to count as [`Counting::SINGLES`] says.
#[inline]
pub fn step(s: &mut Registers, ls: &mut LocalStore, env: &mut impl Environment) -> Option<()> {
    use Op::*;
    let pc = s.pc & LS_MASK;
    let i = ls.word(pc);
    let Some(op) = operation(i) else {
        env.fail(s, i, "not an instruction");
        return None;
    };
    let (rt, ra, rb) = (rt(i), ra(i), rb(i));
    let (a, b, t) = (s.r[ra], s.r[rb], s.r[rt]);
    let mut next = pc.wrapping_add(4);
    let near = |n: i32| pc.wrapping_add((n as u32) << 2);
    let ten = i10(i);
    let link = (next & LS_MASK) as u128;
    // Counts and conditions come from the preferred word.
    let (a0, b0, t0) = ((a >> 96) as u32, (b >> 96) as u32, (t >> 96) as u32);

    macro_rules! set {
        ($v:expr) => {
            s.r[rt] = $v
        };
    }
    macro_rules! float {
        ($f:expr) => {
            w2(a, b, |x, y| bits($f(single(x), single(y))))
        };
    }
    match op {
        // Loads and stores
        Lqd => set!(ls.quad(a0.wrapping_add((ten << 4) as u32))),
        Lqx => set!(ls.quad(a0.wrapping_add(b0))),
        Lqa => set!(ls.quad((i16(i) as u32) << 2)),
        Lqr => set!(ls.quad(near(i16(i)))),
        Stqd => ls.set_quad(a0.wrapping_add((ten << 4) as u32), t),
        Stqx => ls.set_quad(a0.wrapping_add(b0), t),
        Stqa => ls.set_quad((i16(i) as u32) << 2, t),
        Stqr => ls.set_quad(near(i16(i)), t),
        Cbd => set!(insertion(a0.wrapping_add(i7(i)), 1)),
        Chd => set!(insertion(a0.wrapping_add(i7(i)), 2)),
        Cwd => set!(insertion(a0.wrapping_add(i7(i)), 4)),
        Cdd => set!(insertion(a0.wrapping_add(i7(i)), 8)),
        Cbx => set!(insertion(a0.wrapping_add(b0), 1)),
        Chx => set!(insertion(a0.wrapping_add(b0), 2)),
        Cwx => set!(insertion(a0.wrapping_add(b0), 4)),
        Cdx => set!(insertion(a0.wrapping_add(b0), 8)),

        // Constants
        Ilh => set!(from_halves([i16(i) as u16; 8])),
        Ilhu => set!(from_words([(i16(i) as u32) << 16; 4])),
        Il => set!(from_words([i16(i) as u32; 4])),
        Ila => set!(from_words([i18(i); 4])),
        Iohl => set!(t | from_words([i16(i) as u32 & 0xffff; 4])),
        Fsmbi => {
            let m = i16(i) as u16;
            set!(u128::from_be_bytes(std::array::from_fn(|n| mask8(m >> (15 - n) & 1 != 0))))
        }

        // Integer arithmetic
        Ah => set!(h2(a, b, |x, y| x.wrapping_add(y))),
        Ahi => set!(h1(a, |x| x.wrapping_add(ten as u16))),
        A => set!(w2(a, b, |x, y| x.wrapping_add(y))),
        Ai => set!(w1(a, |x| x.wrapping_add(ten as u32))),
        Sfh => set!(h2(a, b, |x, y| y.wrapping_sub(x))),
        Sfhi => set!(h1(a, |x| (ten as u16).wrapping_sub(x))),
        Sf => set!(w2(a, b, |x, y| y.wrapping_sub(x))),
        Sfi => set!(w1(a, |x| (ten as u32).wrapping_sub(x))),
        Addx => set!(w3(a, b, t, |x, y, c| x.wrapping_add(y).wrapping_add(c & 1))),
        Cg => set!(w2(a, b, |x, y| x.checked_add(y).is_none() as u32)),
        Cgx => set!(w3(a, b, t, |x, y, c| ((x as u64 + y as u64 + (c & 1) as u64) >> 32) as u32)),
        Sfx => set!(w3(a, b, t, |x, y, c| y.wrapping_add(!x).wrapping_add(c & 1))),
        Bg => set!(w2(a, b, |x, y| (y >= x) as u32)),
        Bgx => set!(w3(a, b, t, |x, y, c| ((!x as u64 + y as u64 + (c & 1) as u64) >> 32) as u32)),
        Mpy => set!(w2(a, b, |x, y| (x as i16 as i32 * y as i16 as i32) as u32)),
        Mpyu => set!(w2(a, b, |x, y| (x & 0xffff) * (y & 0xffff))),
        Mpyi => set!(w1(a, |x| (x as i16 as i32 * ten) as u32)),
        Mpyui => set!(w1(a, |x| (x & 0xffff) * (ten as u32 & 0xffff))),
        Mpya => {
            let c = s.r[rt];
            s.r[rt4(i)] = w3(a, b, c, |x, y, c| ((x as i16 as i32 * y as i16 as i32) as u32).wrapping_add(c))
        }
        Mpyh => set!(w2(a, b, |x, y| ((x >> 16) * (y & 0xffff)) << 16)),
        Mpys => set!(w2(a, b, |x, y| (x as i16 as i32 * y as i16 as i32 >> 16) as u32)),
        Mpyhh => set!(w2(a, b, |x, y| ((x as i32 >> 16) * (y as i32 >> 16)) as u32)),
        Mpyhha => set!(w3(a, b, t, |x, y, c| (((x as i32 >> 16) * (y as i32 >> 16)) as u32).wrapping_add(c))),
        Mpyhhu => set!(w2(a, b, |x, y| (x >> 16) * (y >> 16))),
        Mpyhhau => set!(w3(a, b, t, |x, y, c| ((x >> 16) * (y >> 16)).wrapping_add(c))),
        Clz => set!(w1(a, u32::leading_zeros)),
        Cntb => set!(b2(a, a, |x, _| x.count_ones() as u8)),
        Fsmb => set!(u128::from_be_bytes(std::array::from_fn(|n| mask8(a0 >> (15 - n) & 1 != 0)))),
        Fsmh => set!(from_halves(std::array::from_fn(|n| mask16(a0 >> (7 - n) & 1 != 0)))),
        Fsm => set!(from_words(std::array::from_fn(|n| mask32(a0 >> (3 - n) & 1 != 0)))),
        Gbb => s.set_preferred(rt, a.to_be_bytes().iter().fold(0, |r, x| r << 1 | (*x & 1) as u32)),
        Gbh => s.set_preferred(rt, halves(a).iter().fold(0, |r, x| r << 1 | (*x & 1) as u32)),
        Gb => s.set_preferred(rt, words(a).iter().fold(0, |r, x| r << 1 | (*x & 1))),
        Avgb => set!(b2(a, b, |x, y| ((x as u16 + y as u16 + 1) >> 1) as u8)),
        Absdb => set!(b2(a, b, u8::abs_diff)),
        Sumb => set!(w2(a, b, |x, y| {
            let sum = |v: u32| v.to_be_bytes().iter().map(|b| *b as u32).sum::<u32>();
            sum(y) << 16 | sum(x)
        })),
        Xsbh => set!(h1(a, |x| x as i8 as u16)),
        Xshw => set!(w1(a, |x| x as i16 as u32)),
        Xswd => set!({
            let x = |v: u64| v as i32 as i64 as u64 as u128;
            x((a >> 64) as u64) << 64 | x(a as u64)
        }),

        // Logic
        And => set!(a & b),
        Andc => set!(a & !b),
        Andbi => set!(b2(a, a, |x, _| x & ten as u8)),
        Andhi => set!(h1(a, |x| x & ten as u16)),
        Andi => set!(w1(a, |x| x & ten as u32)),
        Or => set!(a | b),
        Orc => set!(a | !b),
        Orbi => set!(b2(a, a, |x, _| x | ten as u8)),
        Orhi => set!(h1(a, |x| x | ten as u16)),
        Ori => set!(w1(a, |x| x | ten as u32)),
        Orx => s.set_preferred(rt, words(a).iter().fold(0, |r, x| r | x)),
        Xor => set!(a ^ b),
        Xorbi => set!(b2(a, a, |x, _| x ^ ten as u8)),
        Xorhi => set!(h1(a, |x| x ^ ten as u16)),
        Xori => set!(w1(a, |x| x ^ ten as u32)),
        Nand => set!(!(a & b)),
        Nor => set!(!(a | b)),
        Eqv => set!(!(a ^ b)),
        Selb => {
            let c = s.r[rt];
            s.r[rt4(i)] = a & !c | b & c
        }
        Shufb => {
            let c = s.r[rt];
            s.r[rt4(i)] = shuffle(a, b, c)
        }

        // Shifts and rotates of elements
        Shlh => set!(h2(a, b, |x, n| if n & 31 > 15 { 0 } else { x << (n & 31) })),
        Shlhi => set!(h1(a, |x| if i7(i) & 31 > 15 { 0 } else { x << (i7(i) & 31) })),
        Shl => set!(w2(a, b, |x, n| if n & 63 > 31 { 0 } else { x << (n & 63) })),
        Shli => set!(w1(a, |x| if i7(i) & 63 > 31 { 0 } else { x << (i7(i) & 63) })),
        Roth => set!(h2(a, b, |x, n| x.rotate_left(n as u32 & 15))),
        Rothi => set!(h1(a, |x| x.rotate_left(i7(i) & 15))),
        Rot => set!(w2(a, b, |x, n| x.rotate_left(n & 31))),
        Roti => set!(w1(a, |x| x.rotate_left(i7(i) & 31))),
        Rothm => set!(h2(a, b, |x, n| x.checked_shr((n as u32).wrapping_neg() & 31).unwrap_or(0))),
        Rothmi => set!(h1(a, |x| x.checked_shr(i7(i).wrapping_neg() & 31).unwrap_or(0))),
        Rotm => set!(w2(a, b, |x, n| x.checked_shr(n.wrapping_neg() & 63).unwrap_or(0))),
        Rotmi => set!(w1(a, |x| x.checked_shr(i7(i).wrapping_neg() & 63).unwrap_or(0))),
        Rotmah => set!(h2(a, b, |x, n| (x as i16 >> ((n as u32).wrapping_neg() & 31).min(15)) as u16)),
        Rotmahi => set!(h1(a, |x| (x as i16 >> (i7(i).wrapping_neg() & 31).min(15)) as u16)),
        Rotma => set!(w2(a, b, |x, n| (x as i32 >> (n.wrapping_neg() & 63).min(31)) as u32)),
        Rotmai => set!(w1(a, |x| (x as i32 >> (i7(i).wrapping_neg() & 63).min(31)) as u32)),

        // Shifts and rotates of the whole register
        Shlqbi => set!(a << (b0 & 7)),
        Shlqbii => set!(a << (i7(i) & 7)),
        Shlqby => set!(shift_left_bytes(a, b0 & 31)),
        Shlqbyi => set!(shift_left_bytes(a, i7(i) & 31)),
        Shlqbybi => set!(shift_left_bytes(a, b0 >> 3 & 31)),
        Rotqby => set!(a.rotate_left((b0 & 15) * 8)),
        Rotqbyi => set!(a.rotate_left((i7(i) & 15) * 8)),
        Rotqbybi => set!(a.rotate_left((b0 >> 3 & 15) * 8)),
        Rotqbi => set!(a.rotate_left(b0 & 7)),
        Rotqbii => set!(a.rotate_left(i7(i) & 7)),
        Rotqmby => set!(shift_right_bytes(a, b0.wrapping_neg() & 31)),
        Rotqmbyi => set!(shift_right_bytes(a, i7(i).wrapping_neg() & 31)),
        Rotqmbybi => set!(shift_right_bytes(a, (b0 >> 3).wrapping_neg() & 31)),
        Rotqmbi => set!(a >> (b0.wrapping_neg() & 7)),
        Rotqmbii => set!(a >> (i7(i).wrapping_neg() & 7)),

        // Comparisons
        Ceqb => set!(b2(a, b, |x, y| mask8(x == y))),
        Ceqbi => set!(b2(a, a, |x, _| mask8(x == ten as u8))),
        Ceqh => set!(h2(a, b, |x, y| mask16(x == y))),
        Ceqhi => set!(h1(a, |x| mask16(x == ten as u16))),
        Ceq => set!(w2(a, b, |x, y| mask32(x == y))),
        Ceqi => set!(w1(a, |x| mask32(x == ten as u32))),
        Cgtb => set!(b2(a, b, |x, y| mask8(x as i8 > y as i8))),
        Cgtbi => set!(b2(a, a, |x, _| mask8(x as i8 > ten as i8))),
        Cgth => set!(h2(a, b, |x, y| mask16(x as i16 > y as i16))),
        Cgthi => set!(h1(a, |x| mask16(x as i16 > ten as i16))),
        Cgt => set!(w2(a, b, |x, y| mask32(x as i32 > y as i32))),
        Cgti => set!(w1(a, |x| mask32(x as i32 > ten))),
        Clgtb => set!(b2(a, b, |x, y| mask8(x > y))),
        Clgtbi => set!(b2(a, a, |x, _| mask8(x > ten as u8))),
        Clgth => set!(h2(a, b, |x, y| mask16(x > y))),
        Clgthi => set!(h1(a, |x| mask16(x > ten as u16))),
        Clgt => set!(w2(a, b, |x, y| mask32(x > y))),
        Clgti => set!(w1(a, |x| mask32(x > ten as u32))),

        // Branches
        Br => next = near(i16(i)),
        Bra => next = (i16(i) as u32) << 2,
        Brsl => {
            set!(link << 96);
            next = near(i16(i));
        }
        Brasl => {
            set!(link << 96);
            next = (i16(i) as u32) << 2;
        }
        Brz if t0 == 0 => next = near(i16(i)),
        Brnz if t0 != 0 => next = near(i16(i)),
        Brhz if t0 & 0xffff == 0 => next = near(i16(i)),
        Brhnz if t0 & 0xffff != 0 => next = near(i16(i)),
        Bi => next = a0,
        Bisl => {
            set!(link << 96);
            next = a0;
        }
        Bisled => {
            set!(link << 96);
            if env.channel_count(s, ls, 0) != 0 {
                next = a0;
            }
        }
        Biz if t0 == 0 => next = a0,
        Binz if t0 != 0 => next = a0,
        Bihz if t0 & 0xffff == 0 => next = a0,
        Bihnz if t0 & 0xffff != 0 => next = a0,
        Iret => next = s.srr0,
        Brz | Brnz | Brhz | Brhnz | Biz | Binz | Bihz | Bihnz => {}

        // Halts
        Heq | Heqi | Hgt | Hgti | Hlgt | Hlgti => {
            let y = if matches!(op, Heq | Hgt | Hlgt) { b0 } else { ten as u32 };
            let halt = match op {
                Heq | Heqi => a0 == y,
                Hgt | Hgti => a0 as i32 > y as i32,
                _ => a0 > y,
            };
            if halt {
                env.fail(s, i, "the program halted itself");
                return None;
            }
        }

        // Hints and ordering: one instruction runs at a time, and copies are done when they are asked for.
        Hbr | Hbra | Hbrr | Nop | Lnop | Sync | Dsync => {}

        // Single precision
        Fa => set!(float!(|x: f32, y: f32| x + y)),
        Fs => set!(float!(|x: f32, y: f32| x - y)),
        Fm => set!(float!(|x: f32, y: f32| x * y)),
        Fma | Fms | Fnms => {
            let c = s.r[rt];
            s.r[rt4(i)] = w3(a, b, c, |x, y, z| {
                let (x, y, z) = (single(x), single(y), single(z));
                bits(match op {
                    Fma => x.mul_add(y, z),
                    Fms => x.mul_add(y, -z),
                    _ => (-x).mul_add(y, z),
                })
            })
        }
        Frest => set!(w1(a, |x| bits(1.0 / single(x)))),
        Frsqest => set!(w1(a, |x| bits(1.0 / single(x & 0x7fff_ffff).sqrt()))),
        Fi => set!(b),
        Fceq => set!(w2(a, b, |x, y| mask32(rank(x) == rank(y)))),
        Fcmeq => set!(w2(a, b, |x, y| mask32(rank(x).abs() == rank(y).abs()))),
        Fcgt => set!(w2(a, b, |x, y| mask32(rank(x) > rank(y)))),
        Fcmgt => set!(w2(a, b, |x, y| mask32(rank(x).abs() > rank(y).abs()))),
        Csflt => set!(w1(a, |x| bits((x as i32 as f64 * power(i8(i) as i32 - 155)) as f32))),
        Cuflt => set!(w1(a, |x| bits((x as f64 * power(i8(i) as i32 - 155)) as f32))),
        Cflts => set!(w1(a, |x| match x & 0x7f80_0000 {
            0x7f80_0000 =>
                if x >> 31 != 0 {
                    0x8000_0000
                } else {
                    0x7fff_ffff
                },
            _ => (single(x) as f64 * power(173 - i8(i) as i32)) as i32 as u32,
        })),
        Cfltu => set!(w1(a, |x| match x & 0x7f80_0000 {
            0x7f80_0000 =>
                if x >> 31 != 0 {
                    0
                } else {
                    u32::MAX
                },
            _ => (single(x) as f64 * power(173 - i8(i) as i32)) as u32,
        })),
        Fesd => set!({
            let v = |n: u32| (single((a >> (96 - 64 * n)) as u32) as f64).to_bits() as u128;
            v(0) << 64 | v(1)
        }),
        Frds => set!({
            let v = |n: u32| bits(doubles(f64::from_bits((a >> (64 - 64 * n)) as u64), |v| v as f32)) as u128;
            v(0) << 96 | v(1) << 32
        }),

        // Double precision
        Dfa => set!(d3(a, b, 0, |x, y, _| x + y)),
        Dfs => set!(d3(a, b, 0, |x, y, _| x - y)),
        Dfm => set!(d3(a, b, 0, |x, y, _| x * y)),
        Dfma => set!(d3(a, b, t, |x, y, z| x.mul_add(y, z))),
        Dfms => set!(d3(a, b, t, |x, y, z| x.mul_add(y, -z))),
        Dfnms => set!(d3(a, b, t, |x, y, z| -(x.mul_add(y, -z)))),
        Dfnma => set!(d3(a, b, t, |x, y, z| -(x.mul_add(y, z)))),
        Fscrrd => set!(0),
        Fscrwr => {}

        // Channels
        Rdch => {
            let v = env.read_channel(s, ls, ra as u32)?;
            s.set_preferred(rt, v);
        }
        Wrch => env.write_channel(s, ls, ra as u32, t0)?,
        Rchcnt => {
            let v = env.channel_count(s, ls, ra as u32);
            s.set_preferred(rt, v);
        }
        Stop => {
            // The environment sees the address of the next instruction and may change it.
            s.pc = next & LS_MASK;
            return env.stop(s, ls, i & 0x3fff);
        }
        Dfceq | Dfcgt | Dfcmeq | Dfcmgt | Dftsv | Stopd | Mfspr | Mtspr => {
            env.fail(s, i, "this instruction is not implemented");
            return None;
        }
    }
    s.pc = next & LS_MASK & !3;
    Some(())
}

fn power(n: i32) -> f64 {
    f64::from_bits(((1023 + n) as u64) << 52)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nothing;
    impl Environment for Nothing {
        fn read_channel(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> Option<u32> {
            None
        }
        fn write_channel(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32, _: u32) -> Option<()> {
            None
        }
        fn channel_count(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> u32 {
            0
        }
        fn stop(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> Option<()> {
            None
        }
        fn fail(&mut self, _: &Registers, word: u32, why: &str) {
            panic!("{word:#x}: {why}");
        }
    }
    fn code(op: Op) -> u32 {
        let t = crate::TABLE.iter().find(|t| t.0 == op).unwrap();
        t.3 << (32 - t.2)
    }
    /// Runs one instruction with r1 = a, r2 = b, r3 = c and gives r4; `extra` holds immediates.
    fn one(op: Op, extra: u32, a: u128, b: u128, c: u128) -> u128 {
        let mut store = vec![0u128; LS_ROOM as usize / 16 + 8];
        let at = store.as_mut_ptr().align_offset(128);
        // SAFETY: the vector has room for the store behind the aligned start and outlives it.
        let mut ls = unsafe { LocalStore::new(store.as_mut_ptr().add(at).cast()) };
        let mut s = Registers::default();
        (s.r[1], s.r[2], s.r[3]) = (a, b, c);
        let four = crate::TABLE.iter().find(|t| t.0 == op).unwrap().2 == 4;
        let regs = if four { 4 << 21 | 2 << 14 | 1 << 7 | 3 } else { 1 << 7 | 4 };
        ls.bytes(0, 4).copy_from_slice(&(code(op) | regs | extra).to_be_bytes());
        let _mode = Counting::new(Counting::SINGLES);
        step(&mut s, &mut ls, &mut Nothing).unwrap();
        assert_eq!(s.pc, 4);
        s.r[4]
    }
    const B: u32 = 2 << 14;
    const V: u128 = 0x0011_2233_4455_6677_8899_aabb_ccdd_eeff;

    #[test]
    fn quadword_shifts() {
        let n = |v: u32| (v as u128) << 96;
        assert_eq!(one(Op::Shlqbyi, 3 << 14, V, 0, 0), V << 24);
        assert_eq!(one(Op::Shlqbyi, 16 << 14, V, 0, 0), 0);
        assert_eq!(one(Op::Rotqbyi, 5 << 14, V, 0, 0), V.rotate_left(40));
        // A right shift by n is asked for as -n.
        assert_eq!(one(Op::Rotqmby, B, V, n(-3i32 as u32), 0), V >> 24);
        assert_eq!(one(Op::Rotqmbi, B, V, n(-3i32 as u32), 0), V >> 3);
        assert_eq!(one(Op::Rotqmbybi, B, V, n(-24i32 as u32), 0), V >> 24);
        assert_eq!(one(Op::Rotqby, B, V, n(18), 0), V.rotate_left(16));
    }

    #[test]
    fn element_shifts() {
        assert_eq!(one(Op::Rotmi, (-4i32 as u32 & 127) << 14, V, 0, 0), w1(V, |x| x >> 4));
        assert_eq!(one(Op::Rotmai, (-31i32 as u32 & 127) << 14, V, 0, 0), w1(V, |x| (x as i32 >> 31) as u32));
        assert_eq!(one(Op::Rotmi, (-32i32 as u32 & 127) << 14, V, 0, 0), 0);
        assert_eq!(one(Op::Shli, 33 << 14, V, 0, 0), 0);
        assert_eq!(one(Op::Rothmi, (-16i32 as u32 & 127) << 14, V, 0, 0), 0);
        assert_eq!(one(Op::Rothmi, 0, V, 0, 0), V);
    }

    #[test]
    fn insertion_controls_store_one_element() {
        // Inserting the preferred word of `new` at offset 8 of `old`, as compiled code does for a word store.
        let new = 0xdead_beefu128 << 96;
        let c = one(Op::Cwd, 8 << 14, 0, 0, 0);
        assert_eq!(one(Op::Shufb, 0, new, V, c), 0x0011_2233_4455_6677_dead_beef_ccdd_eeff);
        let c = one(Op::Cbd, 1 << 14, 0, 0, 0);
        assert_eq!(one(Op::Shufb, 0, new, V, c) >> 112, 0x00ef);
        let c = one(Op::Chd, 2 << 14, 0, 0, 0);
        assert_eq!(one(Op::Shufb, 0, new, V, c) >> 96, 0x0011_beef);
        let c = one(Op::Cdd, 8 << 14, 0, 0, 0);
        assert_eq!(one(Op::Shufb, 0, V, 0, c), V >> 64);
        assert_eq!(shuffle(V, V, 0x80c0_e000u128 << 96) >> 96, 0x00ff_8000);
    }

    #[test]
    fn arithmetic() {
        let all = |v: u32| from_words([v; 4]);
        assert_eq!(one(Op::Sf, B, all(3), all(10), 0), all(7));
        assert_eq!(one(Op::Bg, B, all(3), all(3), 0), all(1));
        assert_eq!(one(Op::Bg, B, all(4), all(3), 0), 0);
        assert_eq!(one(Op::Cg, B, all(u32::MAX), all(1), 0), all(1));
        assert_eq!(one(Op::Mpyh, B, all(0x0003_0000), all(5), 0), all(0x000f_0000));
        assert_eq!(one(Op::Mpya, 0, all(0xffff), all(2), all(10)), all(8));
        assert_eq!(one(Op::Sumb, B, all(0x0102_0304), all(0x1010_1010), 0), all(0x0040_000a));
        assert_eq!(one(Op::Selb, 0, all(0xaaaa_aaaa), all(0x5555_5555), all(0xffff_0000)), all(0x5555_aaaa));
        assert_eq!(one(Op::Mpyui, 0x3ff << 14, all(2), 0, 0), all(0x1_fffe));
    }

    #[test]
    fn floating_point() {
        let all = |v: f32| from_words([v.to_bits(); 4]);
        assert_eq!(one(Op::Fnms, 0, all(2.0), all(3.0), all(10.0)), all(4.0));
        assert_eq!(one(Op::Fms, 0, all(2.0), all(3.0), all(10.0)), all(-4.0));
        // Scale fields: 173 means no scaling to integer, 155 none from integer.
        assert_eq!(one(Op::Cflts, 173 << 14, all(-7.9), 0, 0), from_words([-7i32 as u32; 4]));
        assert_eq!(one(Op::Csflt, 155 << 14, from_words([-7i32 as u32; 4]), 0, 0), all(-7.0));
        assert_eq!(one(Op::Cuflt, 156 << 14, from_words([3; 4]), 0, 0), all(6.0));
        // The largest exponent is an ordinary number to a comparison.
        assert_eq!(one(Op::Fcgt, B, from_words([0x7fff_ffff; 4]), all(f32::MAX), 0), u128::MAX);
        assert_eq!(one(Op::Fceq, B, from_words([1; 4]), all(0.0), 0), u128::MAX);
        assert_eq!(one(Op::Fesd, 0, all(1.5), 0, 0), (1.5f64.to_bits() as u128) << 64 | 1.5f64.to_bits() as u128);
    }

    /// Singles are cut off, doubles go to the nearest.
    #[test]
    fn rounds_as_the_spu_does() {
        let word = |v: u32| from_words([v; 4]);
        // One, and three quarters of its last place.
        let (whole, more) = (word(0x3f80_0000), word(0x33c0_0000));
        assert_eq!(one(Op::Fa, B, whole, more, 0), word(0x3f80_0000));
        assert_eq!(one(Op::Fs, B, word(0xbf80_0000), more, 0), word(0xbf80_0000));
        // What is too large becomes the largest number, never an infinity.
        assert_eq!(one(Op::Fm, B, word(0x7f00_0000), word(0x7f00_0000), 0), word(0x7f7f_ffff));
        let double = |v: f64| (v.to_bits() as u128) << 64 | v.to_bits() as u128;
        let sum = 1.0 + 1.5 * (f64::EPSILON / 2.0);
        assert!(sum > 1.0);
        assert_eq!(one(Op::Dfa, B, double(1.0), double(1.5 * (f64::EPSILON / 2.0)), 0), double(sum));
    }
}
