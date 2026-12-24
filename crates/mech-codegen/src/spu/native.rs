//! The loops that SPU programs spend most of their time in, written for the host.
//!
//! The translator knows such a loop by a fingerprint of its instructions. Before the loop starts it calls the function
//! here, which does all rounds but the last and leaves the registers as they are before that one. The translated loop
//! does the last round, so every register ends up as on the console, also those that only the loop itself uses.
//!
//! A function here does nothing at all if anything is not as it expects: the translated loop then does everything.
//! Results are the same to the last bit, which `spu_replay` and `MECH_SPU_CHECK` look at. For that the host has to count
//! as [`Counting::SINGLES`](mech_spu::interp::Counting) says, as it does while compiled code runs.
//!
//! A register is a host vector with the first word in the highest lane: x, y, z and w are in lanes 3, 2, 1 and 0.

use mech_spu::interp::{self, LS_SIZE, LocalStore, NOTED, Registers};
use std::arch::x86_64::*;
use std::sync::LazyLock;
use std::sync::atomic::Ordering;

/// Does rounds of a loop and says how many. The caller passes registers and a local store as compiled code gets them:
/// both valid, and used by nothing else on this thread during the call. The last parameter is where the loop lies.
pub type Native = unsafe extern "C" fn(*mut Registers, *mut u8, u32) -> u32;
/// The same for the functions here, with the address of the loop in `pc`. `None` if something is not as expected; nothing has changed then.
type Rounds = fn(&mut Registers, &LocalStore) -> Option<u32>;
const ROUNDS: [Rounds; 12] = [
    gather,
    unit,
    |s, ls| turn::<1>(s, ls, 8),
    |s, ls| turn::<2>(s, ls, 20),
    |s, ls| turn::<3>(s, ls, 62),
    project,
    cull,
    unpack,
    widen,
    number,
    connect,
    mix,
];
unsafe extern "C" fn native<const N: usize>(s: *mut Registers, ls: *mut u8, at: u32) -> u32 {
    // SAFETY: promised by the caller.
    let (s, ls) = unsafe { (&mut *s, LocalStore::new(ls)) };
    let pc = std::mem::replace(&mut s.pc, at);
    let done = ROUNDS[N](s, &ls);
    s.pc = pc;
    done.unwrap_or(0)
}

struct Known {
    /// Number of instructions, and their FNV-1a hash as bytes in memory.
    len: u32,
    hash: u64,
    /// The instruction at which the program comes into the loop, counted from the first.
    head: u32,
    native: Native,
}

const KNOWN: [Known; 12] = [
    Known { len: 55, hash: 0xf2c8_d7a8_33b0_92e6, head: 1, native: native::<0> },
    Known { len: 88, hash: 0x93c8_5bd0_8ad5_cdc9, head: 0, native: native::<1> },
    Known { len: 52, hash: 0x27d3_7364_4d8f_c7dc, head: 0, native: native::<2> },
    Known { len: 82, hash: 0x9dee_802d_13e1_a8f3, head: 0, native: native::<3> },
    Known { len: 115, hash: 0x1d38_bf91_c2ee_f7d1, head: 1, native: native::<4> },
    Known { len: 79, hash: 0x9495_1643_4c16_932f, head: 0, native: native::<5> },
    Known { len: 146, hash: 0x9a21_66b6_f1c2_b5a6, head: 2, native: native::<6> },
    Known { len: 65, hash: 0x9f84_6750_b982_c333, head: 0, native: native::<7> },
    Known { len: 43, hash: 0xb855_e771_9788_937d, head: 0, native: native::<8> },
    Known { len: 54, hash: 0xffd5_6a39_65a4_b1a4, head: 0, native: native::<9> },
    Known { len: 70, hash: 0xcdb7_0a2e_485e_8837, head: 0, native: native::<10> },
    Known { len: 38, hash: 0x8ae3_6477_a142_b8dd, head: 0, native: native::<11> },
];

/// Whether the host has what the functions here need, and nobody wants to do without them.
pub fn able() -> bool {
    static ABLE: LazyLock<bool> = LazyLock::new(|| {
        is_x86_feature_detected!("avx2")
            && is_x86_feature_detected!("fma")
            && std::env::var_os("MECH_SPU_TRANSLATE").is_none()
    });
    *ABLE
}
pub fn function(n: usize) -> Option<Native> {
    KNOWN.get(n).map(|k| k.native)
}

/// The number of the function for the loop that a program comes into at `head`, with the addresses of the loop.
/// `word` gives the instructions of the region.
pub fn find(head: u32, word: impl Fn(u32) -> Option<u32>) -> Option<(std::ops::Range<u32>, usize)> {
    if !able() {
        return None;
    }
    KNOWN.iter().enumerate().find_map(|(n, k)| {
        let start = head.checked_sub(k.head * 4)?;
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for n in 0..k.len {
            for b in word(start + n * 4)?.to_be_bytes() {
                hash = (hash ^ b as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
        (hash == k.hash).then_some((start..start + k.len * 4, n))
    })
}

/// A part of the local store.
#[derive(Clone, Copy)]
struct Area {
    start: u32,
    len: u32,
}
impl Area {
    /// `None` if it is not aligned or passes the end.
    fn new(start: u32, len: u32) -> Option<Area> {
        (start.is_multiple_of(16) && start < LS_SIZE && len <= LS_SIZE - start).then_some(Area { start, len })
    }
    fn apart(self, other: Area) -> bool {
        self.start + self.len <= other.start || other.start + other.len <= self.start
    }
    /// Notes that all of it was written.
    fn mark(self, ls: &LocalStore) {
        if self.len > 0 {
            for part in self.start / NOTED..=(self.start + self.len - 1) / NOTED {
                ls.mark(part).store(1, Ordering::Relaxed);
            }
        }
    }
}

/// Adds to all words of a register.
fn add(s: &mut Registers, n: usize, v: u32) {
    let words: [u32; 4] = bytes_to_words(s.r[n]).map(|w| w.wrapping_add(v));
    s.r[n] = words.iter().fold(0, |all, w| all << 32 | *w as u128);
}
fn bytes_to_words(v: u128) -> [u32; 4] {
    [96, 64, 32, 0].map(|n| (v >> n) as u32)
}
/// Whether registers hold what lies in memory from an address on.
fn holds(s: &Registers, ls: &LocalStore, at: u32, registers: &[usize]) -> bool {
    registers.iter().enumerate().all(|(n, r)| s.r[*r] == ls.quad(at + n as u32 * 16))
}
fn fill(s: &mut Registers, ls: &LocalStore, at: u32, registers: &[usize]) {
    for (n, r) in registers.iter().enumerate() {
        s.r[*r] = ls.quad(at + n as u32 * 16);
    }
}

/// The words y, z, x, w and z, x, y, w of a vector, as control bytes and for the host.
const YZX: u128 = 0x0405_0607_0809_0a0b_0001_0203_0c0d_0e0f;
const ZXY: u128 = 0x0809_0a0b_0001_0203_0405_0607_0c0d_0e0f;
const TO_YZX: i32 = 0b10_01_11_00;
const TO_ZXY: i32 = 0b01_11_10_00;
fn yzx(v: u128) -> u128 {
    let [x, y, z, w] = bytes_to_words(v);
    [y, z, x, w].iter().fold(0, |all, w| all << 32 | *w as u128)
}
fn zxy(v: u128) -> u128 {
    yzx(yzx(v))
}

/// An array made of the values of a small number of things. Vectors must not go through `map`, `zip` and the like: those
/// are compiled without the features of the functions here, so nothing with a vector in it could be inlined.
macro_rules! each {
    ($x:pat in [$($v:expr),+] => $e:expr) => { [$({ let $x = $v; $e }),+] };
}

// The functions below take addresses in the local store that their callers have checked with `Area`.

/// Two quadwords that need not be neighbours, the first in the lower half.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn two(p: *const u8, q: *const u8) -> __m256i {
    // SAFETY: the caller gives addresses of quadwords.
    let v = unsafe { _mm256_loadu2_m128i(q.cast(), p.cast()) };
    _mm256_shuffle_epi8(v, order())
}
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn put_two(p: *mut u8, q: *mut u8, v: __m256i) {
    let v = _mm256_shuffle_epi8(v, order());
    // SAFETY: as above.
    unsafe { _mm256_storeu2_m128i(q.cast(), p.cast(), v) }
}
#[inline]
#[target_feature(enable = "avx2,fma")]
fn order() -> __m256i {
    _mm256_broadcastsi128_si256(_mm_set_epi8(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15))
}
/// What the host would not take for numbers becomes the largest one, as in translated code.
#[inline]
#[target_feature(enable = "avx2,fma")]
fn numbers(v: __m256i) -> __m256 {
    let v = _mm256_min_epi32(v, _mm256_set1_epi32(f32::MAX.to_bits() as i32));
    _mm256_castsi256_ps(_mm256_min_epu32(v, _mm256_set1_epi32(f32::MIN.to_bits() as i32)))
}
/// Results have no negative zero.
#[inline]
#[target_feature(enable = "avx2,fma")]
fn result(v: __m256) -> __m256i {
    _mm256_castps_si256(_mm256_add_ps(v, _mm256_setzero_ps()))
}

/// Two vectors times two matrices, each given as the three diagonals.
#[inline]
#[target_feature(enable = "avx2,fma")]
fn turned(v: __m256, m: [__m256; 3]) -> __m256 {
    let (yzx, zxy) = (_mm256_permute_ps::<TO_YZX>(v), _mm256_permute_ps::<TO_ZXY>(v));
    _mm256_fmadd_ps(zxy, m[2], _mm256_fmadd_ps(yzx, m[1], _mm256_mul_ps(v, m[0])))
}

/// Normals and the like, turned by one matrix for each vertex, in place. A round does four vertices.
fn turn<const STREAMS: usize>(s: &mut Registers, ls: &LocalStore, count: usize) -> Option<u32> {
    const MATRICES: [usize; 12] = [50, 49, 48, 47, 46, 45, 44, 43, 41, 40, 39, 38];
    const VECTORS: [usize; 4] = [37, 36, 35, 34];
    const AS_YZX: [usize; 4] = [61, 57, 60, 54];
    const AS_ZXY: [usize; 4] = [59, 55, 58, 56];
    let left = s.preferred(count);
    if !left.is_multiple_of(4) || !(8..1 << 16).contains(&left) || s.r[82] != YZX || s.r[81] != ZXY {
        return None;
    }
    let rounds = left / 4;
    // The loop is a round ahead with these.
    let matrices = Area::new(s.preferred(42).wrapping_sub(0xc0), rounds * 0xc0)?;
    let pointers = [64, 65, 70];
    let mut streams = [matrices; STREAMS];
    for (a, r) in streams.iter_mut().zip(pointers) {
        *a = Area::new(s.preferred(r), rounds * 0x40)?;
    }
    let apart = (0..STREAMS).all(|n| streams[n].apart(matrices) && streams[..n].iter().all(|a| a.apart(streams[n])));
    let first = streams[0].start;
    let same = s.r[33] == s.r[64] && holds(s, ls, matrices.start, &MATRICES) && holds(s, ls, first, &VECTORS);
    let turned =
        VECTORS.iter().zip(AS_YZX).zip(AS_ZXY).all(|((v, a), b)| s.r[a] == yzx(s.r[*v]) && s.r[b] == zxy(s.r[*v]));
    if !apart || !same || !turned {
        return None;
    }
    let done = rounds - 1;
    // SAFETY: `find` has looked for the processor's features, and all areas are inside the local store.
    unsafe { turn_rounds(ls.pointer(), matrices.start, streams.map(|a| a.start), done) };
    for (a, r) in streams.iter().zip(pointers) {
        Area { len: done * 0x40, ..*a }.mark(ls);
        add(s, r, done * 0x40);
    }
    s.r[33] = s.r[64];
    add(s, 42, done * 0xc0);
    add(s, count, (done * 4).wrapping_neg());
    fill(s, ls, matrices.start + done * 0xc0, &MATRICES);
    fill(s, ls, first + done * 0x40, &VECTORS);
    for n in 0..4 {
        let v = s.r[VECTORS[n]];
        (s.r[AS_YZX[n]], s.r[AS_ZXY[n]]) = (yzx(v), zxy(v));
    }
    Some(done)
}
#[target_feature(enable = "avx2,fma")]
unsafe fn turn_rounds<const STREAMS: usize>(ls: *mut u8, matrices: u32, streams: [u32; STREAMS], rounds: u32) {
    // Two vertices at a time.
    for n in 0..rounds as usize * 2 {
        // SAFETY: the caller's areas have room for this many.
        unsafe {
            let m = ls.add(matrices as usize + n * 0x60);
            let m = each!(row in [0, 0x10, 0x20] => numbers(two(m.add(row), m.add(row + 0x30))));
            for at in streams {
                let p = ls.add(at as usize + n * 0x20);
                put_two(p, p.add(0x10), result(turned(numbers(two(p, p.add(0x10))), m)));
            }
        }
    }
}

/// Positions moved by one bone each, whose matrix is kept for the normals. A round does two vertices.
fn gather(s: &mut Registers, ls: &LocalStore) -> Option<u32> {
    const INDICES: u128 = 0x8003_8013_8003_8013_8003_8013_8003_8013;
    const TO_LAST: [u128; 2] = [0x8080_8080_0c0d_0e0f_1c1d_1e1f_8080_8080, 0x1c1d_1e1f_0405_0607_0809_0a0b_8080_8080];
    const XYZ: u128 = !0xffff_ffff;
    let left = s.preferred(18);
    if !left.is_multiple_of(2) || !(4..1 << 14).contains(&left) {
        return None;
    }
    let ones = s.r[87] as u32 == 1f32.to_bits();
    if [s.r[82], s.r[81], s.r[26], s.r[67], s.r[66], s.r[83]] != [YZX, ZXY, INDICES, TO_LAST[0], TO_LAST[1], XYZ]
        || !ones
    {
        return None;
    }
    let rounds = left / 2;
    // The loop is a round ahead with the first two.
    let indices = Area::new(s.preferred(20).wrapping_sub(0x20), rounds * 0x20)?;
    let from = Area::new(s.preferred(21).wrapping_sub(0x20), rounds * 0x20)?;
    let to = Area::new(s.preferred(35), rounds * 0x20)?;
    let matrices = Area::new(s.preferred(19), rounds * 0x60)?;
    // Room for every number a byte can hold is nearly always free, and saves looking for the highest one.
    let table = s.preferred(53);
    let free = |a: &Area| a.apart(to) && a.apart(matrices);
    let bones = Area::new(table, 256 * 48).filter(free).or_else(|| {
        let highest = ls.bytes(indices.start, indices.len).iter().skip(3).step_by(16).fold(0, |m, n| m.max(*n));
        Area::new(table, (highest as u32 + 1) * 48)
    })?;
    let in_order = s.preferred(52) == bones.start + 0x10
        && s.preferred(51) == bones.start + 0x20
        && s.preferred(36) == to.start + 0x20;
    let reads = [indices, bones];
    let apart = reads.iter().all(|a| a.apart(to) && a.apart(matrices))
        && to.apart(matrices)
        && from.apart(matrices)
        && (from.start == to.start || from.apart(to));
    let ahead = gather_ahead(ls, indices.start, from.start);
    if !in_order || !apart || !ahead.iter().all(|(r, v)| s.r[*r] == *v) {
        return None;
    }
    let done = rounds - 1;
    // SAFETY: `find` has looked for the processor's features, and all areas are inside the local store.
    unsafe { gather_rounds(ls.pointer(), [indices, bones, from, to, matrices].map(|a| a.start), done) };
    Area { len: done * 0x20, ..to }.mark(ls);
    Area { len: done * 0x60, ..matrices }.mark(ls);
    for r in [20, 21, 35, 36] {
        add(s, r, done * 0x20);
    }
    add(s, 19, done * 0x60);
    add(s, 18, (done * 2).wrapping_neg());
    for (r, v) in gather_ahead(ls, indices.start + done * 0x20, from.start + done * 0x20) {
        s.r[r] = v;
    }
    Some(done)
}
/// What the loop loads before a round.
fn gather_ahead(ls: &LocalStore, indices: u32, from: u32) -> [(usize, u128); 8] {
    let bone = |at: u32| (ls.quad(at) >> 96) as u32 & 0xff;
    let both = (bone(indices) << 16 | bone(indices + 16)) * 48;
    let all = |w: u32| w as u128 * 0x1_0000_0001_0000_0001_0000_0001;
    let (a, b) = (ls.quad(from), ls.quad(from + 16));
    [
        (5, all(both)),
        (2, all(both.rotate_left(16))),
        (17, a),
        (16, b),
        (24, yzx(a)),
        (25, zxy(a)),
        (22, yzx(b)),
        (23, zxy(b)),
    ]
}
#[target_feature(enable = "avx2,fma")]
unsafe fn gather_rounds(ls: *mut u8, starts: [u32; 5], rounds: u32) {
    // SAFETY: the caller's areas have room for all that follows.
    unsafe {
        let [indices, bones, from, to, matrices] = starts.map(|a| ls.add(a as usize));
        let xyz = _mm256_set_epi32(-1, -1, -1, 0, -1, -1, -1, 0);
        let one = _mm256_castps_si256(_mm256_set_ps(0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0));
        for n in 0..rounds as usize {
            let bone = |k: usize| bones.add(*indices.add(n * 0x20 + k * 0x10 + 3) as usize * 48);
            let (p, q) = (bone(0), bone(1));
            let rows = each!(row in [0, 0x10, 0x20] => two(p.add(row), q.add(row)));
            // The last words of the rows are how far the bone moves.
            let singles = each!(r in [rows[0], rows[1], rows[2]] => _mm256_castsi256_ps(r));
            let low = _mm256_unpacklo_ps(_mm256_setzero_ps(), singles[2]);
            let high = _mm256_unpacklo_ps(singles[1], singles[0]);
            let moved = numbers(_mm256_castps_si256(_mm256_shuffle_ps::<0b01_00_01_00>(low, high)));
            let m = each!(r in [rows[0], rows[1], rows[2]] => _mm256_and_si256(r, xyz));
            let m = [_mm256_or_si256(m[0], one), m[1], m[2]];
            for (row, m) in m.iter().enumerate() {
                let p = matrices.add(n * 0x60 + row * 0x10);
                put_two(p, p.add(0x30), *m);
            }
            let m = each!(m in [m[0], m[1], m[2]] => numbers(m));
            let p = from.add(n * 0x20);
            let v = numbers(two(p, p.add(0x10)));
            let (yzx, zxy) = (_mm256_permute_ps::<TO_YZX>(v), _mm256_permute_ps::<TO_ZXY>(v));
            let v = _mm256_fmadd_ps(zxy, m[2], _mm256_fmadd_ps(yzx, m[1], _mm256_fmadd_ps(v, m[0], moved)));
            let p = to.add(n * 0x20);
            put_two(p, p.add(0x10), result(v));
        }
    }
}

/// Vectors made one long, in place. A round does eight of them.
fn unit(s: &mut Registers, ls: &LocalStore) -> Option<u32> {
    // The vectors of this round and the next two.
    const VECTORS: [usize; 24] =
        [16, 17, 38, 37, 39, 40, 42, 43, 52, 51, 50, 49, 48, 47, 46, 45, 32, 31, 30, 29, 28, 27, 26, 33];
    const CONTROLS: [(usize, u128); 10] = [
        (53, 0x0001_0203_1011_1213_0405_0607_1415_1617),
        (44, 0x0405_0607_1415_1617_0001_0203_1011_1213),
        (57, 0x1819_1a1b_1c1d_1e1f_0001_0203_0405_0607),
        (36, 0x0809_0a0b_1819_1a1b_0809_0a0b_1819_1a1b),
        (58, 0x0001_0203_0001_0203_0001_0203_1011_1213),
        (56, 0x0405_0607_0405_0607_0405_0607_1415_1617),
        (55, 0x0809_0a0b_0809_0a0b_0809_0a0b_1819_1a1b),
        (54, 0x0c0d_0e0f_0c0d_0e0f_0c0d_0e0f_1c1d_1e1f),
        (35, 0xffff_ffff_ffff_ffff),
        (24, 0x3f80_0000_3f80_0000_3f80_0000_3f80_0000),
    ];
    let left = s.preferred(34).wrapping_neg();
    if !left.is_multiple_of(0x80) || !(0x100..LS_SIZE).contains(&left) || s.r[34] != s.r[21] {
        return None;
    }
    let rounds = left / 0x80;
    let end = s.preferred(25);
    // The loop looks two rounds ahead, also at the end.
    let all = Area::new(end.wrapping_sub(left), left + 0x100)?;
    let offsets = [(73, 0x10), (72, 0x20), (71, 0x30), (70, 0x40), (69, 0x50), (68, 0x60), (67, 0x70)];
    let in_order = offsets.iter().all(|(r, n)| s.preferred(*r) == end.wrapping_add(*n));
    let controls = CONTROLS.iter().all(|(r, v)| s.r[*r] == *v);
    // SAFETY: `find` has looked for the processor's features, and the area is inside the local store.
    let ahead = |at: u32| unsafe { unit_ahead(ls.pointer().add(at as usize)) };
    if !in_order
        || !controls
        || !holds(s, ls, all.start, &VECTORS)
        || !ahead(all.start).iter().all(|(r, v)| s.r[*r] == *v)
    {
        return None;
    }
    let done = rounds - 1;
    // SAFETY: as above.
    unsafe { unit_rounds(ls.pointer().add(all.start as usize), done) };
    Area { len: done * 0x80, ..all }.mark(ls);
    add(s, 34, done * 0x80);
    s.r[21] = s.r[34];
    let next = all.start + done * 0x80;
    fill(s, ls, next, &VECTORS);
    for (r, v) in ahead(next) {
        s.r[r] = v;
    }
    Some(done)
}
/// x, y and z of eight vectors: the first four in the lower half, in the order of a register.
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn by_axis(p: *const u8) -> ([__m256i; 4], [__m256i; 3]) {
    // SAFETY: the caller gives the address of eight quadwords.
    let v = each!(n in [0, 0x10, 0x20, 0x30] => unsafe { two(p.add(n), p.add(n + 0x40)) });
    let (a, b) = (_mm256_unpackhi_epi32(v[1], v[0]), _mm256_unpackhi_epi32(v[3], v[2]));
    let (c, d) = (_mm256_unpacklo_epi32(v[1], v[0]), _mm256_unpacklo_epi32(v[3], v[2]));
    (v, [_mm256_unpackhi_epi64(b, a), _mm256_unpacklo_epi64(b, a), _mm256_unpackhi_epi64(d, c)])
}
#[inline]
#[target_feature(enable = "avx2,fma")]
fn over_length(squares: __m256, z: __m256) -> __m256 {
    let v = _mm256_div_ps(_mm256_set1_ps(1.0), _mm256_sqrt_ps(_mm256_fmadd_ps(z, z, squares)));
    _mm256_min_ps(v, _mm256_set1_ps(f32::MAX))
}
#[inline]
#[target_feature(enable = "avx2,fma")]
fn squares(x: __m256i, y: __m256i) -> __m256 {
    let (x, y) = (numbers(x), numbers(y));
    _mm256_fmadd_ps(y, y, _mm256_mul_ps(x, x))
}
#[target_feature(enable = "avx2,fma")]
unsafe fn unit_ahead(p: *const u8) -> [(usize, u128); 6] {
    let halves = |v: __m256i| {
        let mut to = [0u128; 2];
        // SAFETY: the array has the size of the vector.
        unsafe { _mm256_storeu_si256(to.as_mut_ptr().cast(), v) };
        to
    };
    // SAFETY: the caller gives the address of sixteen quadwords.
    let ((_, now), (_, next)) = unsafe { (by_axis(p), by_axis(p.add(0x80))) };
    let scale = halves(_mm256_castps_si256(over_length(squares(now[0], now[1]), numbers(now[2]))));
    let sums = halves(result(squares(next[0], next[1])));
    let z = halves(next[2]);
    [(22, scale[0]), (23, scale[1]), (41, sums[0]), (12, sums[1]), (15, z[0]), (7, z[1])]
}
#[target_feature(enable = "avx2,fma")]
unsafe fn unit_rounds(p: *mut u8, rounds: u32) {
    for n in 0..rounds as usize {
        // SAFETY: the caller's area has room for this many.
        unsafe {
            let p = p.add(n * 0x80);
            let (v, [x, y, z]) = by_axis(p);
            let scale = over_length(squares(x, y), numbers(z));
            let one = _mm256_set1_ps(1.0);
            // The last word stays as it is.
            let scales = [
                _mm256_permute_ps::<0b11_11_11_11>(scale),
                _mm256_permute_ps::<0b10_10_10_10>(scale),
                _mm256_permute_ps::<0b01_01_01_01>(scale),
                _mm256_permute_ps::<0b00_00_00_00>(scale),
            ];
            for k in 0..4 {
                let scale = _mm256_blend_ps::<0b0001_0001>(scales[k], one);
                let to = p.add(k * 0x10);
                put_two(to, to.add(0x40), result(_mm256_mul_ps(numbers(v[k]), scale)));
            }
        }
    }
}

/// Positions brought to the screen, each with bits for the edges of the view that it is beyond. A round loads four and
/// stores the four of two rounds before.
fn project(s: &mut Registers, ls: &LocalStore) -> Option<u32> {
    const CONTROLS: [(usize, u128); 14] = [
        (25, 0x0001_0203_0405_0607_1011_1213_1415_1617),
        (26, 0x0001_1011_0405_1415_0809_1819_0c0d_1c1d),
        (27, 0x0809_0a0b_0c0d_0e0f_1819_1a1b_1c1d_1e1f),
        (30, 0x0809_0a0b_0c0d_0e0f_1011_1213_1415_1617),
        (38, 0x0001_0203_1011_1213_0405_0607_1415_1617),
        (41, 0x0809_0a0b_1819_1a1b_0c0d_0e0f_1c1d_1e1f),
        (52, 0xffff_ffff_ffff_ffff),
        (68, 0x0001_0203_1011_8080_0405_0607_1415_8080),
        (69, 0x8080_8004_0506_0707_8080_8080_8080_8080),
        (71, 0x8000_0000_8000_0000_8000_0000_8000_0000),
        (74, 0x0809_0a0b_1819_8888_0c0d_0e0f_1c1d_8888),
        (77, 0x0405_0607_1415_1617_0001_0203_1011_1213),
        (79, 0x0809_0a0b_1819_1a1b_0809_0a0b_1819_1a1b),
        (80, 0x1819_1a1b_1c1d_1e1f_0001_0203_0405_0607),
    ];
    // How far the place to store moves in each round: not at all until something worth keeping arrives there.
    const STEPS: u128 = 0x0000_0000_0000_4040 << 64;
    let left = s.preferred(5).wrapping_neg();
    if !left.is_multiple_of(0x40) || !(5 * 0x40..LS_SIZE).contains(&left) || s.r[5] != s.r[24] {
        return None;
    }
    if s.r[22] != 0 || s.r[31] != STEPS || !CONTROLS.iter().all(|(r, v)| s.r[*r] == *v) {
        return None;
    }
    let done = left / 0x40 - 1;
    let from = s.preferred(39);
    let in_order = [(34, 0x10), (33, 0x20), (32, 0x30)].iter().all(|(r, n)| s.preferred(*r) == from.wrapping_add(*n));
    let from = Area::new(from.wrapping_sub(left), left)?;
    let to = Area::new(s.preferred(65), (done - 2) * 0x40)?;
    let in_order =
        in_order && [(37, 0x10), (36, 0x20), (35, 0x30)].iter().all(|(r, n)| s.preferred(*r) == to.start + n);
    if !in_order || !from.apart(to) {
        return None;
    }
    // SAFETY: `find` has looked for the processor's features, and both areas are inside the local store.
    unsafe { project_rounds(s, ls.pointer(), from.start, to.start, done) };
    to.mark(ls);
    add(s, 5, done * 0x40);
    s.r[24] = s.r[5];
    let second = 0x4040u32.wrapping_add(0x40_4040).wrapping_add(0x4040_4040u32.wrapping_mul(done - 2));
    s.r[22] = (((done - 3) * 0x40) as u128) << 96 | (second as u128) << 64;
    s.r[31] = 0x0000_0040_4040_4040 << 64;
    Some(done)
}
#[inline]
#[target_feature(enable = "avx2,fma")]
fn register(v: u128) -> __m256i {
    // SAFETY: both have 16 bytes, and any bits are valid.
    _mm256_broadcastsi128_si256(unsafe { std::mem::transmute::<u128, __m128i>(v) })
}
#[inline]
#[target_feature(enable = "avx2,fma")]
fn halves(v: __m256i) -> [u128; 2] {
    // SAFETY: as above, with 32 bytes.
    unsafe { std::mem::transmute(v) }
}
#[target_feature(enable = "avx2,fma")]
unsafe fn project_rounds(s: &mut Registers, ls: *mut u8, from: u32, to: u32, done: u32) {
    let c = |r: usize| numbers(register(s.r[r]));
    // Rows of the matrix: w, then what becomes x, y and z.
    let rows = each!(row in [[57, 56, 55, 58], [50, 47, 43, 54], [49, 45, 42, 53], [48, 44, 40, 51]] =>
        each!(r in [row[0], row[1], row[2], row[3]] => c(r)));
    let one = c(78);
    let (scale, middle) = (each!(r in [76, 73, 67] => c(r)), each!(r in [75, 72, 66] => c(r)));
    let (least, most) = (each!(r in [62, 61, 64] => c(r)), each!(r in [60, 59, 63] => c(r)));
    let positive = c(70);
    let sign = _mm256_set1_ps(-0.0);
    // SAFETY: the caller's area has room for eight positions from each `n` below.
    let moved = |n: u32| {
        let (_, v) = unsafe { by_axis(ls.add((from + n * 0x40) as usize)) };
        let [x, y, z] = each!(v in [v[0], v[1], v[2]] => numbers(v));
        each!([a, b, c, d] in [rows[0], rows[1], rows[2], rows[3]] =>
            _mm256_fmadd_ps(z, c, _mm256_fmadd_ps(y, b, _mm256_fmadd_ps(x, a, d))))
    };
    let most_of = |v: __m256| _mm256_max_ps(_mm256_min_ps(v, _mm256_set1_ps(f32::MAX)), _mm256_set1_ps(f32::MIN));
    // Zero has no sign on the SPU, so neither has what is divided by it.
    let inverse = |w: __m256| most_of(_mm256_div_ps(_mm256_set1_ps(1.0), _mm256_add_ps(w, _mm256_setzero_ps())));
    let on_screen = |[w, x, y, z]: [__m256; 4]| {
        let w = _mm256_add_ps(w, _mm256_setzero_ps());
        let i = inverse(w);
        let i = _mm256_fmadd_ps(_mm256_fnmadd_ps(i, w, one), i, i);
        let s = _mm256_and_ps(w, sign);
        let v = each!(v in [x, y, z] => _mm256_xor_ps(_mm256_mul_ps(v, i), s));
        let v = each!(n in [0, 1, 2] => _mm256_fmadd_ps(v[n], scale[n], middle[n]));
        (v, _mm256_cmp_ps::<_CMP_GT_OQ>(w, positive))
    };
    let mut n = 0;
    loop {
        let (v, front) = on_screen(moved(n));
        let mut flags = _mm256_and_si256(_mm256_castps_si256(front), _mm256_set1_epi32(2));
        for k in 0..3 {
            let (v, bit) = (v[k], 0x40 >> (2 * k));
            let below = _mm256_castps_si256(_mm256_cmp_ps::<_CMP_GT_OQ>(least[k], v));
            let above = _mm256_castps_si256(_mm256_cmp_ps::<_CMP_GT_OQ>(v, most[k]));
            flags = _mm256_or_si256(flags, _mm256_and_si256(below, _mm256_set1_epi32(bit)));
            flags = _mm256_or_si256(flags, _mm256_and_si256(above, _mm256_set1_epi32(bit * 2)));
        }
        let (x, y, zero) = (result(v[0]), result(v[1]), _mm256_setzero_si256());
        let (first, last) = (_mm256_unpackhi_epi32(y, x), _mm256_unpacklo_epi32(y, x));
        let (flags_first, flags_last) = (_mm256_unpackhi_epi32(zero, flags), _mm256_unpacklo_epi32(zero, flags));
        let out = [
            _mm256_unpackhi_epi64(flags_first, first),
            _mm256_unpacklo_epi64(flags_first, first),
            _mm256_unpackhi_epi64(flags_last, last),
            _mm256_unpacklo_epi64(flags_last, last),
        ];
        // SAFETY: the caller's area has room for `done - 2` times four of them, and `n + 2` is at most that.
        unsafe {
            let p = ls.add((to + n * 0x40) as usize);
            #[allow(clippy::needless_range_loop, reason = "see `each`")]
            for k in 0..4 {
                let p = p.add(k * 0x10);
                put_two(p, p.add(0x40), out[k]);
            }
        }
        if n + 4 == done {
            break;
        }
        // The last two may do some a second time.
        n = (n + 2).min(done - 4);
    }
    // What the loop has begun: the last four are moved, and the four before them are on the screen.
    let v = moved(done - 2);
    let ([x, y, z], front) = on_screen(v);
    for (r, v) in [(11, result(x)), (6, result(y)), (12, result(z)), (13, _mm256_castps_si256(front))] {
        s.r[r] = halves(v)[0];
    }
    for (r, v) in [23, 46, 28, 29].into_iter().zip(v) {
        s.r[r] = halves(result(v))[1];
    }
    s.r[7] = halves(result(inverse(v[0])))[1];
}

/// Which bytes of twelve indices remain when some of four triangles are left out, the first in bit 3.
/// The bytes come from the first sixteen and the last eight, the others are zero.
const fn remaining() -> [[u8; 32]; 16] {
    let mut all = [[0x80; 32]; 16];
    let mut out = 0;
    while out < 16 {
        let (mut from, mut to) = (0, 0);
        while from < 24 {
            if out >> (3 - from / 6) & 1 == 0 {
                all[out][to] = from as u8;
                to += 1;
            }
            from += 1;
        }
        out += 1;
    }
    all
}
static REMAINING: [[u8; 32]; 16] = remaining();
/// The same for the host, which chooses from one source at a time: the first sixteen bytes from the first and from the
/// second source, then the others.
static FOR_HOST: [[[u8; 16]; 3]; 16] = {
    let mut all = [[[0x80; 16]; 3]; 16];
    let mut n = 0;
    while n < 16 * 32 {
        let (out, to) = (n / 32, n % 32);
        let from = REMAINING[out][to];
        if from < 0x10 {
            // Never from here: at most all sixteen stay where they are.
            assert!(to < 16);
            all[out][0][to] = from;
        } else if from < 0x80 {
            all[out][1 + to / 16][to % 16] = from - 0x10;
        }
        n += 1;
    }
    all
};
/// How the program moves bytes up to where the last ones ended in a quadword.
static ENDS: [[u8; 16]; 16] = {
    let mut all = [[0; 16]; 16];
    let mut n = 0;
    while n < 256 {
        all[n / 16][n % 16] = (n % 16 + 16 - n / 16) as u8;
        n += 1;
    }
    all
};

/// Four triangles of a list of indices: the first sixteen bytes and the last eight, as they lie in memory, and the
/// second register as the program has it, with eight more bytes that do not matter.
type Four = (__m128i, __m128i);

/// Leaves out triangles that no pixel can come from, and moves the others together. A round looks at four triangles
/// and stores those that it looked at two rounds before.
fn cull(s: &mut Registers, ls: &LocalStore) -> Option<u32> {
    const MOST: u32 = 1024;
    const IDENTITY: u128 = 0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f;
    const CONTROLS: [(usize, u128); 10] = [
        (25, 0x0001_0203_0405_0607_1011_1213_1415_1617),
        (33, 0x0809_0a0b_0c0d_0e0f_1819_1a1b_1c1d_1e1f),
        (38, 0x0001_0203_0405_0607_1819_1a1b_1c1d_1e1f),
        (43, 0x0001_0203_1011_1213_0405_0607_1415_1617),
        (44, IDENTITY),
        (45, 0x0001_0203_0001_0203_0001_0203_0001_0203),
        (49, 0x8080_8080_8080_8080_0809_0a0b_1819_1a1b),
        (53, 0x0809_0a0b_1819_1a1b_8080_8080_8080_8080),
        (67, IDENTITY),
        (68, 0x0808_0808_0808_0808_1818_1818_1818_1818),
    ];
    let rounds = s.preferred(31);
    if !(8..=MOST).contains(&rounds) || !CONTROLS.iter().all(|(r, v)| s.r[*r] == *v) {
        return None;
    }
    // The first two rounds have nothing to store yet.
    let fresh = s.r[32] == 0x0000_000f_0000_000f << 64 && [6, 14, 15, 16, 46, 51].iter().all(|r| s.r[*r] == 0);
    let all = |w: u32| w as u128 * 0x1_0000_0001_0000_0001_0000_0001;
    let start = s.preferred(37);
    if !fresh || s.r[37] != all(start) || s.r[84] != !0 || (s.r[70] != 0 && s.r[70] != !0) {
        return None;
    }
    if s.r[50] != 0x0001_0203_0405_0607_1011_1213_1415_1617 || start >= LS_SIZE {
        return None;
    }
    let done = rounds - 1;
    let indices = Area::new(s.preferred(63), (rounds * 24).next_multiple_of(16) + 16)?;
    let tables = [61, 60, 59].map(|r| Area::new(s.preferred(r), 256));
    let [Some(first), Some(second), Some(ends)] = tables else { return None };
    let table = |a: Area| ls.bytes(a.start, 256).chunks_exact(16);
    let expected = table(first).zip(table(second)).zip(&REMAINING).all(|((a, b), r)| *a == r[..16] && *b == r[16..]);
    if !expected || s.preferred(62) != indices.start + 16 || !table(ends).zip(&ENDS).all(|(a, b)| a == b) {
        return None;
    }
    if !holds(s, ls, indices.start, &[54, 30]) {
        return None;
    }
    // Past one of two addresses, what follows the first quadword goes elsewhere.
    let limits = [96, 64].map(|n| (s.r[64] >> n) as i32);
    let away = [96, 64].map(|n| (s.r[58] >> n) as u32);
    let away_all = Area::new(away[0].checked_add(0x10)? & !15, 0x10)?;
    let away_last = Area::new(away[1].checked_add(0x20)? & !15, 0x10)?;
    let to = Area::new(start & !15, (start & 15) + (done - 2) * 24 + 0x30)?;
    // SAFETY: `find` has looked for the processor's features, and the indices are inside the local store.
    // The last two rounds only store, and what they look at are no indices any more.
    let highest = unsafe { highest(ls.pointer().add(indices.start as usize), done - 1) };
    let positions = Area::new(s.preferred(36), (highest + 1) * 16)?;
    let reads = [indices, first, second, ends, positions];
    let apart = [away_all, away_last].iter().all(|w| w.apart(to) && reads.iter().all(|r| r.apart(*w)))
        && reads[1..].iter().all(|r| r.apart(to))
        && (start <= indices.start || indices.apart(to));
    // One of them is looked at here as well, and has to be as it was.
    let behind = (0..12).all(|n| {
        let at = indices.start + (done - 1) * 24 + n * 2;
        let index = ls.quad(at) >> (112 - (at & 15) * 8) & 0xffff;
        let at = Area { start: positions.start + index as u32 * 16 & LS_SIZE - 1, len: 16 };
        [to, away_all, away_last].iter().all(|w| w.apart(at))
    });
    if !apart || !behind {
        return None;
    }
    let mut out = [0u8; MOST as usize / 2 + 1];
    let last = {
        // SAFETY: as above; `look` keeps to the local store whatever the indices are.
        unsafe { look(s, ls.pointer(), [indices.start, positions.start], done, &mut out) }
    };
    let bits = |n: u32| (out[n as usize / 2] >> (n % 2 * 4) & 15) as u32;
    // Before anything is moved over them.
    // SAFETY: the indices are inside the local store.
    let four = |n: u32| unsafe { four(ls.pointer().add(indices.start as usize), n) };
    let spelled = |(a, b): Four| {
        // SAFETY: all have 16 bytes, and any bits are valid.
        [a, b].map(|v| u128::from_be_bytes(unsafe { std::mem::transmute::<__m128i, [u8; 16]>(v) }))
    };
    let begun = [spelled(four(done - 2)), spelled(four(done - 1))];

    let mut at = start;
    let mut kept = 0;
    let mut next = four(0);
    for n in 0..done - 2 {
        // Four triangles can come to lie over the next four, not over those after them.
        let now = next;
        next = four(n + 1);
        let bits = bits(n);
        let ends_here = n == done - 3;
        if at as i32 <= limits[0].min(limits[1]) && !ends_here {
            // SAFETY: `find` has looked for the processor's features, and 32 bytes from here are inside `to`.
            unsafe { put_four(ls.pointer().add(at as usize), now, bits) };
        } else {
            // Exactly what the program stores, also behind the end.
            let [a, b] = spelled(now);
            let row = &REMAINING[bits as usize];
            let control = |v: &[u8]| u128::from_be_bytes(v.try_into().unwrap());
            let x = interp::shuffle(a, b, control(&row[..16]));
            let y = interp::shuffle(b, b, control(&row[16..]));
            let end = control(&ENDS[at as usize & 15]);
            let keep = !(!0u128 >> ((at & 15) * 8));
            let old = ls.quad(at);
            let put = |at: u32, v: u128| ls.bytes(at & !15, 16).copy_from_slice(&v.to_be_bytes());
            let beyond = |k: usize| if at as i32 > limits[k] { away[k] } else { at };
            put(at, old & keep | interp::shuffle(old, x, end) & !keep);
            put(beyond(0) + 0x10, interp::shuffle(x, y, end));
            put(beyond(1) + 0x20, interp::shuffle(y, y, end));
            away_all.mark(ls);
            away_last.mark(ls);
        }
        kept = 4 - bits.count_ones();
        s.r[52] = add_all(s.r[52], kept);
        if ends_here {
            break;
        }
        at += kept * 6;
    }
    Area { len: at - to.start + 0x30, ..to }.mark(ls);

    let offset = at - start & 15;
    s.r[37] = all(at);
    s.r[15] = all(kept * 6);
    s.r[46] = all(offset + kept * 6 & 15);
    s.r[16] = all((offset + kept * 6 & 15) << 4);
    s.r[14] = all((offset + kept * 6 & 15).wrapping_neg());
    s.r[32] = 0;
    add(s, 31, done.wrapping_neg());
    add(s, 51, done * 24);
    if done % 2 == 1 {
        s.r[44] ^= s.r[68];
    }
    let edge = bytes_to_words(s.r[31]).iter().fold(0, |m, w| m << 32 | if *w == 1 { 0xffff_ffff } else { 0 });
    s.r[6] = s.r[71] & edge | (bits(done - 2) as u128) << 96;
    [s.r[10], s.r[9]] = begun[0];
    [s.r[65], s.r[40]] = begun[1];
    [s.r[47], s.r[48]] = begun[1];
    s.r[54] = ls.quad(indices.start + done * 24);
    s.r[30] = ls.quad(indices.start + done * 24 + 16);
    for (r, v) in last {
        s.r[r] = v;
    }
    Some(done)
}
fn add_all(v: u128, n: u32) -> u128 {
    bytes_to_words(v).iter().fold(0, |all, w| all << 32 | w.wrapping_add(n) as u128)
}
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn four(indices: *const u8, n: u32) -> Four {
    // SAFETY: the caller's indices go on for this long.
    unsafe {
        let p = indices.add(n as usize * 24);
        let a = _mm_loadu_si128(p.cast());
        if n.is_multiple_of(2) {
            (a, _mm_loadu_si128(p.add(16).cast()))
        } else {
            (a, _mm_shuffle_epi32::<0b01_00_11_10>(_mm_loadu_si128(p.add(8).cast())))
        }
    }
}
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn put_four(to: *mut u8, (a, b): Four, out: u32) {
    let [x, y, z] = &FOR_HOST[out as usize & 15];
    // SAFETY: the arrays have 16 bytes, and the caller has room for 32.
    unsafe {
        let control = |v: &[u8; 16]| _mm_loadu_si128(v.as_ptr().cast());
        let first = _mm_or_si128(_mm_shuffle_epi8(a, control(x)), _mm_shuffle_epi8(b, control(y)));
        _mm_storeu_si128(to.cast(), first);
        _mm_storeu_si128(to.add(16).cast(), _mm_shuffle_epi8(b, control(z)));
    }
}
/// The highest of so many times twelve indices.
#[target_feature(enable = "avx2,fma")]
unsafe fn highest(indices: *const u8, rounds: u32) -> u32 {
    let order = _mm256_broadcastsi128_si256(_mm_set_epi8(14, 15, 12, 13, 10, 11, 8, 9, 6, 7, 4, 5, 2, 3, 0, 1));
    let mut most = _mm256_setzero_si256();
    let len = rounds as usize * 24;
    // SAFETY: all of them are inside the caller's memory; the last ones may be looked at twice.
    unsafe {
        for at in (0..len - 32).step_by(32).chain([len - 32]) {
            let v = _mm256_shuffle_epi8(_mm256_loadu_si256(indices.add(at).cast()), order);
            most = _mm256_max_epu16(most, v);
        }
        let mut words = [0u16; 16];
        _mm256_storeu_si256(words.as_mut_ptr().cast(), most);
        words.into_iter().max().unwrap_or(0) as u32
    }
}
/// Notes which triangles to leave out, four bits for each round, and gives the registers that the last round leaves.
#[target_feature(enable = "avx2,fma")]
unsafe fn look(s: &Registers, ls: *mut u8, starts: [u32; 2], done: u32, out: &mut [u8]) -> [(usize, u128); 13] {
    let (scale, half) = (numbers(register(s.r[35])), numbers(register(s.r[34])));
    let (side, least) = (register(s.r[66]), numbers(register(s.r[69])));
    let front = _mm256_castsi256_ps(register(s.r[70]));
    let zero = _mm256_setzero_si256();
    let bits = |v: i32| _mm256_set1_epi32(v);
    let order = _mm256_broadcastsi128_si256(_mm_set_epi8(12, 13, 14, 15, 8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3));
    let [indices, positions] = starts;
    // x, y and flags of the three corners of eight triangles.
    let corners = |n: u32| {
        // SAFETY: the indices are inside the caller's local store, and so are the addresses made of them.
        unsafe {
            let p = ls.add((indices + n * 24) as usize).cast::<u64>();
            let words = each!(k in [0, 1, 2, 3, 4, 5] => u64::from_be(p.add(k).read_unaligned()));
            let quad = |k: usize| {
                let i = words[k / 4] >> (48 - k % 4 * 16) & 0xffff;
                ls.add((positions + i as u32 * 16 & LS_SIZE - 1) as usize).cast::<__m128i>().cast_const()
            };
            each!(c in [0, 1, 2] => {
                let v = each!(t in [0, 3, 6, 9] => _mm256_loadu2_m128i(quad(12 + t + c), quad(t + c)));
                let (a, b) = (_mm256_unpacklo_epi32(v[3], v[2]), _mm256_unpacklo_epi32(v[1], v[0]));
                let flags = _mm256_unpacklo_epi64(_mm256_unpackhi_epi32(v[3], v[2]), _mm256_unpackhi_epi32(v[1], v[0]));
                each!(v in [_mm256_unpacklo_epi64(a, b), _mm256_unpackhi_epi64(a, b), flags] => _mm256_shuffle_epi8(v, order))
            })
        }
    };
    let minus = |a: __m256i, b: __m256i| result(_mm256_sub_ps(numbers(a), numbers(b)));
    // To the pixel, and at most the largest integer.
    let pixel = |v: __m256i| {
        let v = _mm256_fmadd_ps(numbers(v), scale, half);
        let large = _mm256_cmp_ps::<_CMP_GE_OQ>(v, _mm256_set1_ps(2147483648.0));
        _mm256_xor_si256(_mm256_cvttps_epi32(v), _mm256_castps_si256(large))
    };
    let same = |[a, b, c]: [__m256i; 3]| {
        let [a, b, c] = each!(v in [a, b, c] => pixel(v));
        _mm256_and_si256(_mm256_cmpeq_epi32(a, b), _mm256_and_si256(_mm256_cmpeq_epi32(b, c), _mm256_cmpeq_epi32(a, c)))
    };
    let any = |[a, b, c]: [__m256i; 3]| _mm256_or_si256(a, _mm256_or_si256(b, c));
    let both = |[a, b, c]: [__m256i; 3]| _mm256_and_si256(a, _mm256_and_si256(b, c));
    for (n, to) in out[..done as usize / 2].iter_mut().enumerate() {
        let [a, b, c] = corners(n as u32 * 2);
        let flags = [a[2], b[2], c[2]];
        let (seen, common) = (any(flags), both(flags));
        let whole = _mm256_and_si256(
            _mm256_cmpeq_epi32(_mm256_and_si256(seen, bits(4)), zero),
            _mm256_cmpgt_epi32(_mm256_and_si256(common, bits(2)), zero),
        );
        let beyond = _mm256_cmpeq_epi32(_mm256_and_si256(common, bits(0xfc)), zero);
        let across = _mm256_mul_ps(_mm256_castsi256_ps(minus(b[1], a[1])), _mm256_castsi256_ps(minus(c[0], a[0])));
        let ab = _mm256_castsi256_ps(minus(b[0], a[0]));
        let area = result(_mm256_fmsub_ps(ab, _mm256_castsi256_ps(minus(c[1], a[1])), across));
        let away = _mm256_cmp_ps::<_CMP_GT_OQ>(numbers(_mm256_xor_si256(side, area)), least);
        let away = _mm256_castps_si256(_mm256_and_ps(away, front));
        let thin = _mm256_or_si256(same([a[0], b[0], c[0]]), same([a[1], b[1], c[1]]));
        let leave = _mm256_and_si256(whole, _mm256_or_si256(thin, away));
        let leave = _mm256_or_si256(leave, _mm256_andnot_si256(beyond, bits(-1)));
        *to = _mm256_movemask_ps(_mm256_castsi256_ps(leave)) as u8;
    }
    let [a, b, c] = corners(done - 2);
    let flags = [a[2], b[2], c[2]];
    let (seen, common) = (any(flags), both(flags));
    [
        (24, a[0]),
        (23, a[1]),
        (26, b[0]),
        (42, b[1]),
        (39, c[0]),
        (41, c[1]),
        (18, minus(b[0], a[0])),
        (11, minus(c[0], a[0])),
        (17, minus(b[1], a[1])),
        (13, minus(c[1], a[1])),
        (56, _mm256_cmpeq_epi32(_mm256_and_si256(seen, bits(4)), zero)),
        (57, _mm256_and_si256(common, bits(0xfc))),
        (55, _mm256_and_si256(common, bits(2))),
    ]
    .map(|(r, v)| (r, halves(v)[1]))
}

/// Up to four numbers of a few bits for each vertex, out of a row of bits. A round does four vertices.
fn unpack(s: &mut Registers, ls: &LocalStore) -> Option<u32> {
    const CONTROLS: [(usize, u128); 8] = [
        (41, 0x8080_8000_8080_8010_8080_8080_8080_8080),
        (40, 0x8080_8080_8080_8080_8080_8000_8080_8010),
        (39, 0x8080_8004_8080_8014_8080_8080_8080_8080),
        (38, 0x8080_8080_8080_8080_8080_8004_8080_8014),
        (37, 0x8080_8008_8080_8018_8080_8080_8080_8080),
        (36, 0x8080_8080_8080_8080_8080_8008_8080_8018),
        (35, 0x8080_800c_8080_801c_8080_8080_8080_8080),
        (34, 0x8080_8080_8080_8080_8080_800c_8080_801c),
    ];
    let (width, step) = (s.preferred(17), s.preferred(23));
    let each = step / 4;
    if !(1..=8).contains(&width) || !step.is_multiple_of(4) || !(width..=4 * width).contains(&each) {
        return None;
    }
    let all = |w: u32| w as u128 * 0x1_0000_0001_0000_0001_0000_0001;
    let shifts = s.r[17] == all(width) && s.r[21] == all(2 * width) && s.r[18] == all(3 * width);
    let masks = bytes_to_words(s.r[19]).iter().all(|m| *m < 1 << width);
    // Where the program moves the first number of each of the four vertices: to the end of the first byte of a word.
    let moves = [(33, 29), (32, 28), (31, 27), (30, 26)].iter().zip(0u32..).all(|((bits, bytes), n)| {
        let by = (n * 32 + 8).wrapping_sub(n * each + width);
        by < 128 && s.preferred(*bits) == (by & 7).wrapping_neg() && s.preferred(*bytes) == (by >> 3).wrapping_neg()
    });
    if !shifts || !masks || !moves || !CONTROLS.iter().all(|(r, v)| s.r[*r] == *v) {
        return None;
    }
    let (at, end) = (s.preferred(16), s.preferred(24));
    let left = end.checked_sub(at)?;
    if end > LS_SIZE * 8 || s.preferred(22) != at + 0x80 || left <= 2 * step {
        return None;
    }
    let done = left.div_ceil(step) - 1;
    let from = Area::new(s.preferred(25), (at + done * step).div_ceil(8))?;
    let to = Area::new(s.preferred(20), done * 0x40)?;
    if !from.apart(to) {
        return None;
    }
    // SAFETY: `find` has looked for the processor's features, and both areas are inside the local store. Behind it is
    // more memory, so that the last numbers can be loaded with some bytes too many.
    unsafe {
        let p = ls.pointer();
        unpack_rounds(p.add(from.start as usize), p.add(to.start as usize), s.r[19], [width, each, at], done);
    }
    to.mark(ls);
    add(s, 20, done * 0x40);
    for r in [16, 22] {
        let steps = bytes_to_words(s.r[23]).map(|w| w.wrapping_mul(done));
        let sums = bytes_to_words(s.r[r]).into_iter().zip(steps).map(|(a, b)| a.wrapping_add(b));
        s.r[r] = sums.fold(0, |all, w| all << 32 | w as u128);
    }
    Some(done)
}
#[target_feature(enable = "avx2,fma")]
unsafe fn unpack_rounds(from: *const u8, to: *mut u8, masks: u128, [width, each, start]: [u32; 3], rounds: u32) {
    let w = width as i32;
    let shifts = _mm256_broadcastsi128_si256(_mm_set_epi32(32 - 4 * w, 32 - 3 * w, 32 - 2 * w, 32 - w));
    // As the words lie in memory: the number is in the last byte.
    let masks = register(masks.swap_bytes());
    // SAFETY: the caller has room for all of this.
    unsafe {
        let word = |n: u32| {
            let at = start + n * each;
            let v = u64::from_be(from.add((at >> 3) as usize).cast::<u64>().read_unaligned());
            _mm_set1_epi32(((v << (at & 7)) >> 32) as i32)
        };
        for n in 0..rounds * 2 {
            let v = _mm256_set_m128i(word(n * 2 + 1), word(n * 2));
            let v = _mm256_slli_epi32::<24>(_mm256_srlv_epi32(v, shifts));
            _mm256_storeu_si256(to.add(n as usize * 0x20).cast(), _mm256_and_si256(v, masks));
        }
    }
}

/// Positions given as three halfwords each, brought to their place and size. A round does eight of them.
fn widen(s: &mut Registers, ls: &LocalStore) -> Option<u32> {
    /// Which bytes become the words x, y and z of each position. The halfwords lie side by side.
    const CONTROLS: [(usize, u128); 8] = [
        (24, 0x8080_0001_8080_0203_8080_0405_8080_8080),
        (23, 0x8080_0607_8080_0809_8080_0a0b_8080_8080),
        (22, 0x8080_0c0d_8080_0e0f_8080_1011_8080_8080),
        (21, 0x8080_0203_8080_0405_8080_0607_8080_8080),
        (20, 0x8080_0809_8080_0a0b_8080_0c0d_8080_8080),
        (19, 0x8080_0e0f_8080_1011_8080_1213_8080_8080),
        (18, 0x8080_0405_8080_0607_8080_0809_8080_8080),
        (17, 0x8080_0a0b_8080_0c0d_8080_0e0f_8080_8080),
    ];
    let rounds = s.preferred(15);
    if !(2..=LS_SIZE / 0x80).contains(&rounds) || !CONTROLS.iter().all(|(r, v)| s.r[*r] == *v) {
        return None;
    }
    let (from, to) = (Area::new(s.preferred(14), rounds * 0x30)?, Area::new(s.preferred(16), rounds * 0x80)?);
    if !from.apart(to) {
        return None;
    }
    let done = rounds - 1;
    // SAFETY: `find` has looked for the processor's features, and both areas are inside the local store.
    unsafe { widen_rounds(ls.pointer(), from.start, to.start, [s.r[12], s.r[13]], done) };
    Area { len: done * 0x80, ..to }.mark(ls);
    add(s, 14, done * 0x30);
    add(s, 15, done.wrapping_neg());
    add(s, 16, done * 0x80);
    Some(done)
}
#[target_feature(enable = "avx2,fma")]
unsafe fn widen_rounds(ls: *mut u8, from: u32, to: u32, by: [u128; 2], rounds: u32) {
    // Here x is in the lowest lane, as in memory.
    let [size, place] = each!(v in [by[0], by[1]] => _mm256_permute_ps::<0b00_01_10_11>(numbers(register(v))));
    let words = _mm256_broadcastsi128_si256(_mm_set_epi8(-1, -1, -1, -1, -1, -1, 4, 5, -1, -1, 2, 3, -1, -1, 0, 1));
    let order = _mm256_broadcastsi128_si256(_mm_set_epi8(12, 13, 14, 15, 8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3));
    for n in 0..rounds as usize * 4 {
        // SAFETY: the caller's areas have room for this many pairs of positions. The loads reach up to 10 bytes further,
        // where there still is memory, also behind the end of the local store.
        unsafe {
            let p = ls.add(from as usize + n * 12);
            let v = _mm256_shuffle_epi8(_mm256_loadu2_m128i(p.add(6).cast(), p.cast()), words);
            let v = result(_mm256_fmadd_ps(_mm256_cvtepi32_ps(v), size, place));
            _mm256_storeu_si256(ls.add(to as usize + n * 32).cast(), _mm256_shuffle_epi8(v, order));
        }
    }
}

/// The same word four times.
const fn words(v: u32) -> u128 {
    v as u128 * 0x0000_0001_0000_0001_0000_0001_0000_0001
}
/// The same calculation for each word.
fn by_word(v: u128, f: impl Fn(u32) -> u32) -> u128 {
    bytes_to_words(v).iter().fold(0, |all, w| all << 32 | f(*w) as u128)
}
fn sum_by_word(v: u128, add: [u32; 4]) -> u128 {
    bytes_to_words(v).iter().zip(add).fold(0, |all, (w, n)| all << 32 | w.wrapping_add(n) as u128)
}
/// The quadword at an address, turned so that the byte `by` comes first.
fn turned_quad(ls: &LocalStore, at: u32, by: u32) -> u128 {
    ls.quad(at).rotate_left((by & 15) * 8)
}
/// Bytes of `a` where a control byte is below 16, of `b` where it is below 32. All in the order of memory.
#[inline]
#[target_feature(enable = "avx2,fma")]
fn from_both(a: __m128i, b: __m128i, control: __m128i) -> __m128i {
    // What belongs to the other one gets the top bit, which makes it zero.
    let of_a = _mm_shuffle_epi8(a, _mm_add_epi8(control, _mm_set1_epi8(0x70)));
    let of_b = _mm_shuffle_epi8(b, _mm_add_epi8(control, _mm_set1_epi8(0xf0u8 as i8)));
    _mm_or_si128(of_a, of_b)
}

/// For eight bits, the first one the highest: which halfwords to take, from a list where a bit is set, else from the
/// numbers that follow each other, which come behind the first eight of the list.
static CHOICES: [[u8; 16]; 256] = {
    let mut all = [[0; 16]; 256];
    let mut bits = 0;
    while bits < 256 {
        let (mut n, mut listed) = (0, 0);
        while n < 8 {
            let set = bits >> (7 - n) & 1 != 0;
            let from = if set { listed } else { 8 + n - listed };
            all[bits][n * 2] = from as u8 * 2;
            all[bits][n * 2 + 1] = from as u8 * 2 + 1;
            listed += set as usize;
            n += 1;
        }
        bits += 1;
    }
    all
};

/// Numbers of vertices, one for each bit: from a list, or the next one that was not used yet. A round reads sixteen bits
/// and stores what the bits of the round before stand for.
fn number(s: &mut Registers, ls: &LocalStore) -> Option<u32> {
    const EVEN: u128 = 0x0000_0202_0404_0606_0808_0a0a_0c0c_0e0e;
    const BEFORE: u128 = 0x0000_8080_c0c0_e0e0_f0f0_f8f8_fcfc_fefe;
    const COUNTED: u128 = 0x0000_0101_0202_0303_0404_0505_0606_0707;
    const CONTROLS: [(usize, u128); 11] = [
        (21, words(6)),
        (23, words(0x0203_0203)),
        (30, EVEN | words(0x0101_0101)),
        (32, COUNTED),
        (34, BEFORE),
        (35, words(0x0808_0808)),
        (36, EVEN),
        (37, 0x8080_8002_8080_8080_8080_8080_8080_8080),
        (38, 0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f),
        (39, 0x0008_0109_020a_030b_040c_050d_060e_070f),
        (44, words(0x0303_0303)),
    ];
    let rounds = s.preferred(18);
    if !(3..=LS_SIZE / 0x20).contains(&rounds)
        || !CONTROLS.iter().all(|(r, v)| s.r[*r] == *v)
        || [5, 9, 10, 13, 20, 26, 27, 31].iter().any(|r| s.r[*r] != 0)
        || s.r[22] != s.r[25]
        || s.preferred(28) % 16 != 2
    {
        return None;
    }
    // The first round stores nothing that stays, and the last one is left to the program.
    let (done, blocks) = (rounds - 1, rounds - 2);
    let head = Area::new(s.preferred(28) - 2, (8 + rounds * 2).next_multiple_of(16))?;
    let bits = head.start + 8;
    let listed: u32 = ls.bytes(bits, blocks * 2).iter().map(|b| b.count_ones()).sum();
    let first = s.preferred(25);
    let list = Area::new(first & !15, (listed * 2 + 48).next_multiple_of(16))?;
    let to = Area::new(s.preferred(17), blocks * 0x20)?;
    if !to.apart(head) || !to.apart(list) {
        return None;
    }
    // Other words of the registers that count what was used, for other bytes of the same quadwords.
    let mut also = [listed * 2, 0, 0, 0];
    let mut n = 0;
    while n < blocks {
        let q = ls.quad(bits + n * 2);
        if (bits + n * 2).is_multiple_of(16) && n + 8 <= blocks {
            let all = (q & words(0x00ff_00ff)).count_ones() * 2;
            (1..4).for_each(|k| also[k] += all);
            n += 8;
        } else {
            let q = q.rotate_left((6 + n * 2 & 15) * 8);
            (1..4).for_each(|k| also[k] += (q >> (96 - 32 * k) & 0xff).count_ones() * 2);
            n += 1;
        }
    }
    // SAFETY: `find` has looked for the processor's features, and all areas are inside the local store.
    s.r[19] = unsafe { number_rounds(ls.pointer(), bits, first, to.start, s.r[19], blocks) };
    to.mark(ls);
    let last = turned_quad(ls, s.preferred(28) + 4 + done * 2, 4 + done * 2);
    let ones = |v: u128| v.to_be_bytes().iter().fold(0, |all, b| all << 8 | b.count_ones() as u128);
    let counts = ones(last);
    let used = by_word(counts, |w| w & 15);
    s.r[5] = by_word(used, |w| 8 - w);
    s.r[13] = (counts >> 104 & 0xff) << 96;
    s.r[9] = by_word(s.r[13], |w| 8 - w);
    s.r[26] = by_word(used, |w| w * 2);
    let code = (last >> 96) as u32 & 0xffff;
    s.r[20] = ones(words(code << 16 | code) & BEFORE);
    s.r[10] = COUNTED - s.r[20] + words(0x0808_0808);
    let mask = |n: u32| if code >> (15 - n) & 1 != 0 { 0xff } else { 0 };
    s.r[27] = (0..8).fold(0, |all, n| all << 16 | mask(n) << 8 | mask(n + 8));
    s.r[25] = sum_by_word(s.r[25], also);
    s.r[22] = s.r[25];
    s.r[31] = words(0x20);
    add(s, 17, blocks * 0x20);
    add(s, 18, done.wrapping_neg());
    add(s, 21, done * 2);
    Some(done)
}
/// Gives the numbers to go on with.
#[target_feature(enable = "avx2,fma")]
unsafe fn number_rounds(ls: *mut u8, bits: u32, list: u32, to: u32, next: u128, blocks: u32) -> u128 {
    let order = _mm_set_epi8(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
    let (mut list, mut next) = (list as usize, _mm256_castsi256_si128(register(next)));
    for n in 0..blocks as usize * 2 {
        // SAFETY: the caller's areas have room for this many bits, as many numbers in the list as bits are set, and
        // sixteen bytes to store for each byte of bits.
        unsafe {
            let b = ls.add(bits as usize + n).read();
            let choice = _mm_loadu_si128(CHOICES[b as usize].as_ptr().cast());
            let v = from_both(_mm_loadu_si128(ls.add(list).cast()), _mm_shuffle_epi8(next, order), choice);
            _mm_storeu_si128(ls.add(to as usize + n * 16).cast(), v);
            let listed = b.count_ones();
            list += listed as usize * 2;
            // The program adds words here, not halfwords.
            next = _mm_add_epi32(next, _mm_set1_epi32(((8 - listed) * 0x1_0001) as i32));
        }
    }
    // SAFETY: both have 16 bytes, and any bits are valid.
    unsafe { std::mem::transmute(next) }
}

/// Triangles from two bits each: three numbers of the list, or two corners of the triangle before and one number. A round
/// reads the bits of eight triangles and stores those of the round before.
fn connect(s: &mut Registers, ls: &LocalStore) -> Option<u32> {
    const CONTROLS: [(usize, u128); 6] = [
        (26, words(-2i32 as u32)),
        (32, words(0xf00)),
        (34, words(0xf000)),
        (35, words(0xaaaa)),
        (38, 0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f),
        (44, words(0x0303_0303)),
    ];
    /// How four times twelve bytes become three quadwords, and which instructions load these controls.
    const PACK: [(u32, u128); 3] = [
        (0x21, 0x0001_0203_0405_0607_0809_0a0b_1011_1213),
        (0x27, 0x0405_0607_0809_0a0b_1011_1213_1415_1617),
        (0x29, 0x0809_0a0b_1011_1213_1415_1617_1819_1a1b),
    ];
    let rounds = s.preferred(19);
    if !(3..=LS_SIZE / 0x30).contains(&rounds)
        || !CONTROLS.iter().all(|(r, v)| s.r[*r] == *v)
        || [7, 8, 10, 11, 12, 16, 17, 18, 20, 22, 23, 27, 28, 30].iter().any(|r| s.r[*r] != 0)
        || s.r[29] != s.r[33]
        || s.preferred(31) % 16 != 2
    {
        return None;
    }
    // Each of these instructions names its quadword by the distance from itself.
    let loaded = |n: u32| {
        let at = s.pc + n * 4;
        ls.quad(at.wrapping_add(((ls.word(at) >> 7 & 0xffff) as i16 as i32 * 4) as u32))
    };
    if !PACK.iter().all(|(n, v)| loaded(*n) == *v) {
        return None;
    }
    // For two triangles each: which bytes to take, and how far the list moves on.
    let (corners, moves) = (Area::new(s.preferred(21), 256)?, Area::new(s.preferred(25), 256)?);
    let step = |n: u32| 4 + 4 * ((n & 3 == 3) as u32 + (n >> 2 == 3) as u32);
    let as_expected = (0..16).all(|n| {
        ls.quad(moves.start + n * 16) == 0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f + words(step(n) * 0x0101_0101)
    });
    if !as_expected || ls.bytes(corners.start, 256).iter().any(|c| *c >= 0x1c) {
        return None;
    }
    // The first round stores nothing that stays, and the last one is left to the program.
    let (done, blocks) = (rounds - 1, rounds - 2);
    let bits = Area::new(s.preferred(31) - 2, (rounds * 2).next_multiple_of(16))?;
    // A bit for each triangle with three numbers of its own.
    let whole = |v: u128| v & v << 1 & words(0xaaaa_aaaa);
    // In each word of the registers, for other halfwords of the same quadwords.
    let mut moved = [blocks * 16; 4];
    let mut n = 0;
    while n < blocks {
        let q = whole(ls.quad(bits.start + n * 2));
        if n % 8 == 0 && n + 8 <= blocks {
            moved.iter_mut().for_each(|m| *m += q.count_ones() * 4);
            n += 8;
        } else {
            (0..4).for_each(|k| moved[k] += (q >> (112 - 16 * ((n as usize + 2 * k) % 8)) & 0xffff).count_ones() * 4);
            n += 1;
        }
    }
    let first = s.preferred(24);
    let list = Area::new(first & !15, (moved[0] + 0x50).next_multiple_of(16))?;
    let to = Area::new(s.preferred(33), blocks * 0x30)?;
    if ![corners, moves, bits, list].iter().all(|a| a.apart(to)) {
        return None;
    }
    // SAFETY: `find` has looked for the processor's features, and all areas are inside the local store.
    s.r[20] = unsafe { connect_rounds(ls.pointer(), bits.start, first, corners.start, to.start, blocks) };
    to.mark(ls);
    let last = turned_quad(ls, bits.start + blocks * 2, (blocks * 2).wrapping_sub(2));
    s.r[7] = by_word(last, |w| (w & 0xf00) >> 4);
    s.r[8] = by_word(last, |w| w & 0xf0);
    s.r[10] = by_word(last, |w| (w & w << 1 & 0xaaaa).count_ones());
    s.r[12] = by_word(last, |w| (w & 15) << 4);
    s.r[16] = words(0x30);
    s.r[18] = by_word(s.r[10], |w| (8 - w) * 2);
    let next = (last >> 96) as u32 >> 8 & 0xf0;
    (s.r[17], s.r[27]) = (ls.quad(moves.start + next), ls.quad(corners.start + next));
    s.r[24] = sum_by_word(s.r[24], moved);
    let at = s.preferred(24);
    for (n, r) in [30, 23, 22, 28].into_iter().enumerate() {
        s.r[r] = ls.quad(at.wrapping_add(n as u32 * 16));
    }
    s.r[11] = s.r[38] + words((at & 15) * 0x0101_0101);
    add(s, 19, done.wrapping_neg());
    add(s, 26, done * 2);
    add(s, 29, blocks * 0x30);
    s.r[33] = s.r[29];
    Some(done)
}
/// Gives the last two triangles.
#[target_feature(enable = "avx2,fma")]
unsafe fn connect_rounds(ls: *mut u8, bits: u32, list: u32, corners: u32, to: u32, blocks: u32) -> u128 {
    let (mut list, mut two) = (list as usize, _mm_setzero_si128());
    for n in 0..blocks as usize {
        // SAFETY: the caller's areas have room for this many bits and triangles, and for all numbers that the bits ask for.
        unsafe {
            let code = u16::from_be_bytes(ls.add(bits as usize + n * 2).cast::<[u8; 2]>().read()) as usize;
            let mut next = |shift: usize| {
                let code = code >> shift & 15;
                let control = _mm_loadu_si128(ls.add(corners as usize + code * 16).cast());
                two = from_both(two, _mm_loadu_si128(ls.add(list).cast()), control);
                list += 4 + 4 * (code & code << 1 & 0b1010).count_ones() as usize;
                two
            };
            let to = ls.add(to as usize + n * 0x30);
            _mm_storeu_si128(to.cast(), next(12));
            _mm_storeu_si128(to.add(12).cast(), next(8));
            _mm_storeu_si128(to.add(24).cast(), next(4));
            let last = next(0);
            _mm_storel_epi64(to.add(36).cast(), last);
            to.add(44).cast::<i32>().write_unaligned(_mm_extract_epi32::<2>(last));
        }
    }
    // SAFETY: both have 16 bytes, and any bits are valid.
    u128::from_be(unsafe { std::mem::transmute::<__m128i, u128>(two) })
}

/// Sound: adds eight channels to eight others, each by its own share. A round does one sample of all.
fn mix(s: &mut Registers, ls: &LocalStore) -> Option<u32> {
    let rounds = s.preferred(86).wrapping_sub(s.preferred(14));
    let (first, step) = (s.preferred(83), s.preferred(7));
    if !(2..=LS_SIZE / 0x20).contains(&rounds) || !first.is_multiple_of(4) || step % 4 != 0 || step >= LS_SIZE {
        return None;
    }
    let from = Area::new(first & !15, ((first & 15) + (rounds - 1) * step + 0x20).next_multiple_of(16))?;
    let (shares, to) = (Area::new(s.preferred(80), 0x200)?, Area::new(s.preferred(84), rounds * 0x20)?);
    if !to.apart(from) || !to.apart(shares) {
        return None;
    }
    let done = rounds - 1;
    // SAFETY: `find` has looked for the processor's features, and all areas are inside the local store.
    unsafe { mix_rounds(ls.pointer(), [first, step, shares.start, to.start], done) };
    Area { len: done * 0x20, ..to }.mark(ls);
    add(s, 14, done);
    add(s, 84, done * 0x20);
    s.r[83] = sum_by_word(s.r[83], bytes_to_words(s.r[7]).map(|w| w.wrapping_mul(done)));
    Some(done)
}
#[target_feature(enable = "avx2,fma")]
unsafe fn mix_rounds(ls: *mut u8, [from, step, shares, to]: [u32; 4], rounds: u32) {
    let swap = _mm256_broadcastsi128_si256(_mm_set_epi8(12, 13, 14, 15, 8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3));
    // What each channel gives to all eight. In memory it is what each one gets, 0x40 bytes apart.
    let mut gives = [[0; 8]; 8];
    for (n, give) in gives.iter_mut().enumerate() {
        for (k, g) in give.iter_mut().enumerate() {
            // SAFETY: the caller's area has room for eight times 0x40 bytes.
            *g = u32::from_be_bytes(unsafe { ls.add(shares as usize + k * 0x40 + n * 4).cast::<[u8; 4]>().read() });
        }
    }
    // SAFETY: each has 32 bytes.
    let gives =
        each!(n in [0, 1, 2, 3, 4, 5, 6, 7] => numbers(unsafe { _mm256_loadu_si256(gives[n].as_ptr().cast()) }));
    for n in 0..rounds as usize {
        // SAFETY: the caller's areas have room for this many times eight words.
        unsafe {
            let v = _mm256_loadu_si256(ls.add(from as usize + n * step as usize).cast());
            let mut samples = [0f32; 8];
            _mm256_storeu_ps(samples.as_mut_ptr(), numbers(_mm256_shuffle_epi8(v, swap)));
            let mut sum = _mm256_setzero_ps();
            // In the order of the program, as each step cuts off what does not fit.
            for k in 0..8 {
                sum = _mm256_fmadd_ps(_mm256_set1_ps(samples[k]), gives[k], sum);
            }
            let to = ls.add(to as usize + n * 0x20).cast();
            let before = numbers(_mm256_shuffle_epi8(_mm256_loadu_si256(to), swap));
            _mm256_storeu_si256(to, _mm256_shuffle_epi8(result(_mm256_add_ps(before, sum)), swap));
        }
    }
}

/// The loops themselves are the game's, so whole functions are compared with the interpreter by `spu_replay`, with
/// states kept from a run. Here are the parts that need no game.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_code_stays_translated() {
        assert!(find(0x100, Some).is_none());
        assert!(find(0, |_| None).is_none());
    }

    #[test]
    fn remaining_triangles_keep_their_order() {
        let from: [u8; 32] = std::array::from_fn(|n| n as u8 + 1);
        for (out, row) in REMAINING.iter().enumerate() {
            let expected: Vec<u8> = (0..24).filter(|n| out >> (3 - n / 6) & 1 == 0).map(|n| from[n]).collect();
            let got: Vec<u8> = row.iter().map(|c| if *c < 0x80 { from[*c as usize] } else { 0 }).collect();
            assert_eq!(got[..expected.len()], expected);
            assert!(got[expected.len()..].iter().all(|b| *b == 0));
            if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
                let mut to = [0xffu8; 32];
                // SAFETY: the features are there, and both arrays have 32 bytes.
                unsafe {
                    let half = |n: usize| _mm_loadu_si128(from.as_ptr().add(n).cast());
                    put_four(to.as_mut_ptr(), (half(0), half(16)), out as u32);
                }
                assert_eq!(to[..], got);
            }
        }
    }

    #[test]
    fn numbers_of_a_few_bits() {
        if !is_x86_feature_detected!("avx2") || !is_x86_feature_detected!("fma") {
            return;
        }
        let from: Vec<u8> = (0..256u32).map(|n| (n * 167 + 13 ^ n >> 3) as u8).collect();
        let bit = |n: u32| (from[n as usize / 8] >> (7 - n % 8) & 1) as u32;
        for width in 1..=8u32 {
            for count in 1..=4u32 {
                let (each, start) = (width * count, 5);
                let mask = |w: u32| if w < count { (1u128 << width) - 1 } else { 0 };
                let masks = (0..4).fold(0, |all, w| all << 32 | mask(w));
                let mut to = [0u8; 0x40 * 6];
                // SAFETY: the features are there, 24 vertices take 101 bytes at most, and `to` has room for them.
                unsafe { unpack_rounds(from.as_ptr(), to.as_mut_ptr(), masks, [width, each, start], 6) };
                for (n, got) in to.chunks_exact(4).enumerate() {
                    let (vertex, w) = (n as u32 / 4, n as u32 % 4);
                    let first = start + vertex * each + w * width;
                    let expected = if w < count { (0..width).fold(0, |v, k| v << 1 | bit(first + k)) } else { 0 };
                    assert_eq!(u32::from_be_bytes(got.try_into().unwrap()), expected, "{width} {count} {n}");
                }
            }
        }
    }
}
