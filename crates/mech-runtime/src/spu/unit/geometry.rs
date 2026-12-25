//! The jobs that sort out triangles.
//!
//! They unpack the vertices of an object, move them with its bones and to the screen, and all of that only to hand on
//! the indices of those triangles that can be seen. The graphics chip of the console could not leave out the others fast
//! enough; today's can. What is left to do is to leave out objects that are outside of the picture as a whole, and to
//! unpack the indices once, not for every picture.
//!
//! Most jobs are over with that, so they are not even handed out: the program that makes them fills in the room for their
//! commands itself. See [`ahead`].
//!
//! With `MECH_SPU_PLACES=check`, every seventh job is done by the program, and its result compared with what would have
//! been done here, and all jobs are handed out and compared with what would have been filled in.

use super::commands::{CHECK, set_word};
use crate::hle::gcm::FLIPS;
use crate::mem;
use mech_spu::interp::{LS_SIZE, LocalStore, Registers};
use mech_spu::place::Place;
use mech_video::kept;
use mech_video::quick::Map;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

/// Before the vertices are unpacked. The areas are the job's main function, those that leave out triangles and unpack
/// indices, and two that write commands.
pub const START: Place = Place {
    start: [0x0400_2983, 0x3401_c0ca, 0x3f83_2504, 0x3303_bb80],
    areas: &[(-0x190, 0x710), (-0xbe0, 0xd8), (0x1450, 0x100), (-0x3f50, 0x23c), (-0x3bf8, 0x254)],
    hash: 0x82dd_a388_7ca9_07ca,
};
/// When the triangles to draw are known.
pub const KNOWN: Place = Place {
    start: [0x2000_0bd2, 0x0400_2904, 0x3fe0_2983, 0x4020_007f],
    areas: &[(-0x25c, 0x710), (-0xcac, 0xd8), (0x1384, 0x100), (-0x401c, 0x23c), (-0x3cc4, 0x254)],
    hash: START.hash,
};
/// In the graphics program: a job is about to go into the queue. The area is the part that makes the jobs of an object.
pub const HANDED_OUT: Place = Place {
    start: [0x330f_1e80, 0x7815_81dd, 0x3fe0_01d0, 0x4020_007f],
    areas: &[(-0x414, 0x4a0)],
    hash: 0xf666_8fb2_6790_6462,
};
// Distances from the first place.
const INDICES: u32 = 0x70;
const NOTHING: u32 = 0x128;
const WRITE: u32 = 0x1e0;
const BETWEEN: u32 = 0xcc;
/// The function that prepares the room for commands, seen from there.
const PREPARE: u32 = 0x3f50;

// What the main function keeps where: registers, and distances from the stack pointer.
const STORED: usize = 80;
const JOB: usize = 81;
const COUNT: usize = 82;
const CONTEXT: usize = 83;
const BONES: usize = 84;
const TO: usize = 85;
/// The value of `COUNT` for positions of 16 bits.
const POSITION: u32 = 0x30;
const PLACED: u32 = 0x20;
const ROOM: u32 = 0x30;
const LABELS: u32 = 0x50;
const INPUTS: u32 = 0x70;
/// In the context: where the unpacked indices are, and where the local store is free.
const LIST: u32 = 0x50;
const FREE: u32 = 0x58;

/// The indices of an object: where the packed ones are in the game's memory, their size, and what is added to each.
type Name = [u32; 3];
struct Known {
    /// The packed indices these are.
    packed: Box<[u8]>,
    offset: u32,
    count: u32,
    /// The last picture that needed them.
    used: AtomicU32,
    /// Only for comparisons.
    indices: Box<[u16]>,
}
static KNOWN_LISTS: RwLock<Option<Map<Name, Known>>> = RwLock::new(None);
/// Lists that are not used any more, and since which picture.
static OLD: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());
/// Pictures until the graphics chip is done with a list for certain.
const LATE: u32 = 8;
/// Pictures after which a list may go if there is no room.
const UNUSED: u32 = 300;

fn picture() -> u32 {
    FLIPS.load(Ordering::Relaxed) as u32
}

/// What the second place needs from the first.
pub enum Asked {
    /// The indices are to be kept. Unpacked ones overwrite the packed ones.
    Keep(Name, Box<[u8]>),
    /// The program does it all: to compare, whether the object would have been left out.
    Compare(Name, Box<[u8]>, bool),
}

/// A job at one of the two places.
struct Job {
    sp: u32,
    at: u32,
}
impl Job {
    /// `None` if something lies where no program would put it.
    fn new(s: &Registers, ls: &LocalStore) -> Option<Job> {
        let j = Job { sp: s.preferred(1), at: s.preferred(JOB) };
        let inside = |at: u32, len: u32| at.is_multiple_of(4) && at < LS_SIZE - len;
        let (packed, name) = (j.input(ls, 0), j.name(ls));
        (inside(j.sp, 0x200)
            && inside(j.at, 0x80)
            && inside(s.preferred(CONTEXT), 0x200)
            && inside(packed, name[1].min(LS_SIZE - 1))
            && [2, 3, 6].iter().all(|n| inside(j.input(ls, *n), 0x400)))
        .then_some(j)
    }
    fn input(&self, ls: &LocalStore, n: u32) -> u32 {
        ls.word(self.sp + INPUTS + n * 4)
    }
    fn name(&self, ls: &LocalStore) -> Name {
        let size = self.input(ls, 2).wrapping_sub(self.input(ls, 0));
        [ls.word(self.at + 0x34), size, ls.word(self.at + 0x7c)]
    }
    /// The kind of triangles to leave out. None of them is 0.
    fn kind(&self) -> u32 {
        self.at + 0x78
    }

    /// Whether all vertices are on the wrong side of one edge of the picture.
    fn outside(&self, s: &Registers, ls: &LocalStore) -> bool {
        let context = s.preferred(CONTEXT);
        let part = |n: u32, len: u32| -> &[u8] { ls.bytes(self.input(ls, n), len) };
        s.preferred(COUNT) == POSITION
            && s.preferred(BONES) <= 0x3000
            && outside(
                [ls.word(context), ls.word(context + 4)],
                part(2, s.preferred(BONES)),
                part(3, 0x20),
                part(6, 0x50),
            )
    }

    /// Lets commands be written over the inputs, where they are when all triangles are left out. After the inputs there
    /// may be no room: the program itself can lie there.
    fn forget_inputs(&self, s: &Registers, ls: &mut LocalStore) {
        set_word(ls, s.preferred(CONTEXT) + FREE, self.input(ls, 0));
    }

    /// Goes on where the program does when it has written the indices.
    fn write(&self, s: &mut Registers, ls: &mut LocalStore, first: u32, offset: u32, count: u32) {
        self.forget_inputs(s, ls);
        set_word(ls, self.sp + PLACED + 4, offset);
        set_word(ls, self.sp + PLACED + 8, 0);
        // No label: there is no room that anyone waits for.
        ls.set_quad(self.sp + LABELS, 0);
        ls.set_quad(self.sp + LABELS + 16, 0);
        let mut set = |r: usize, v: u32| s.r[r] = (v as u128) << 96;
        set(COUNT, count);
        set(STORED, self.sp + LABELS);
        set(JOB, self.sp + ROOM);
        set(0, first + WRITE);
        set(4, self.sp + ROOM);
        set(6, 0);
        set(7, 0);
        (s.r[3], s.r[5]) = (s.r[CONTEXT], s.r[TO]);
        s.pc = first - PREPARE;
    }
}

/// Whether all vertices are on the wrong side of one edge of the picture, from the job's inputs: the start of the
/// vertices' description, the bones, the start of the vertices, and the start of the view.
fn outside(kind: [u32; 2], bones: &[u8], vertices: &[u8], view: &[u8]) -> bool {
    /// One number for each edge, and some that nobody asks for.
    type Edges = [f32; 8];
    const EDGES: usize = 5;
    #[inline(always)]
    fn each(f: impl Fn(usize) -> f32) -> Edges {
        let mut all = [0.0; 8];
        for (n, v) in all.iter_mut().enumerate() {
            *v = f(n);
        }
        all
    }
    #[inline(always)]
    fn numbers<const N: usize>(b: &[u8]) -> [f32; N] {
        let mut all = [0.0; N];
        for (v, raw) in all.iter_mut().zip(b.as_chunks().0) {
            *v = f32::from_bits(u32::from_be_bytes(*raw));
        }
        all
    }
    // Positions are three numbers of 16 bits, with a factor and an offset for each: that gives the box they are in.
    let packed = kind[0] & 0xffff == 0xfeff && kind[1] == 0xffff_3500;
    if !packed || bones.is_empty() || !bones.len().is_multiple_of(0x30) {
        return false;
    }
    let place: [f32; 8] = numbers(&vertices[..32]);
    // The view's rows for x and y, and the one they are compared with.
    let (xy, w): ([f32; 8], [f32; 4]) = (numbers(&view[16..48]), numbers(&view[64..80]));
    // Right, left, top, bottom, and in front of the eye.
    let mut e = [[0.0; 8]; 4];
    for (k, e) in e.iter_mut().enumerate() {
        let (x, y, w) = (xy[k], xy[4 + k], w[k]);
        *e = [w + x, w - x, w + y, w - y, w, w, w, w];
    }
    // Every vertex is between where its bones take it.
    let mut out = (1u32 << EDGES) - 1;
    for bone in bones.as_chunks::<0x30>().0 {
        let r: [f32; 12] = numbers(bone);
        let along = |k: usize| each(|n| e[0][n] * r[k] + e[1][n] * r[4 + k] + e[2][n] * r[8 + k]);
        let last = along(3);
        let mut far = each(|n| last[n] + e[3][n]);
        let mut size = each(|n| e[3][n].abs());
        for k in 0..3 {
            let half = place[k] * 32767.5;
            let middle = place[4 + k] + half;
            let turned = along(k);
            far = each(|n| far[n] + (turned[n] * middle + (turned[n] * half).abs()));
            size = each(|n| {
                size[n] + ((e[k][n] * r[4 * k + 3]).abs() + (turned[n] * middle).abs() + (turned[n] * half).abs())
            });
        }
        // A little less than nothing, for what is lost in rounding. Not true if one is no number.
        out &= (0..EDGES).fold(0, |all, n| all | ((far[n] < size[n] * -1e-5) as u32) << n);
        if out == 0 {
            return false;
        }
    }
    true
}

/// The list of this name, if it is still made from the same.
fn find(name: &Name, packed: &[u8]) -> Option<(u32, u32)> {
    let all = KNOWN_LISTS.read().unwrap();
    let k = all.as_ref()?.get(name).filter(|k| *k.packed == *packed)?;
    k.used.store(picture(), Ordering::Relaxed);
    Some((k.offset, k.count))
}
fn keep(name: Name, packed: Box<[u8]>, indices: Vec<u16>) -> Option<(u32, u32)> {
    let mut all = KNOWN_LISTS.write().unwrap();
    let all = all.get_or_insert_default();
    let mut old = OLD.lock().unwrap();
    let now = picture();
    if let Some(k) = all.get(&name) {
        if k.packed == packed {
            // Another job was faster.
            return Some((k.offset, k.count));
        }
        old.push((k.offset, now));
        all.remove(&name);
    }
    let (count, copy) = (indices.len() as u32, if *CHECK { indices.clone().into() } else { Box::default() });
    let clear = |old: &mut Vec<(u32, u32)>| {
        old.retain(|(offset, since)| {
            let wait = now.wrapping_sub(*since) < LATE;
            if !wait {
                kept::release(*offset);
            }
            wait
        });
    };
    clear(&mut old);
    let mut offset = kept::keep(indices.clone());
    if offset.is_none() {
        all.retain(|_, k| {
            let used = k.used.load(Ordering::Relaxed);
            let stay = now.wrapping_sub(used) < UNUSED;
            if !stay {
                old.push((k.offset, used));
            }
            stay
        });
        clear(&mut old);
        offset = kept::keep(indices);
    }
    let offset = offset?;
    all.insert(name, Known { packed, offset, count, used: now.into(), indices: copy });
    Some((offset, count))
}

pub fn start(s: &mut Registers, ls: &mut LocalStore, asked: &mut Option<Asked>) -> bool {
    static TURN: AtomicU32 = AtomicU32::new(0);
    let Some(j) = Job::new(s, ls) else { return false };
    let outside = j.outside(s, ls);
    let name = j.name(ls);
    *asked = None;
    if *CHECK && TURN.fetch_add(1, Ordering::Relaxed).is_multiple_of(7) {
        *asked = Some(Asked::Compare(name, ls.bytes(j.input(ls, 0), name[1]).as_ref().into(), outside));
        // What it writes is less than what was expected.
        if let Some(e) = EXPECTED.lock().unwrap().as_mut() {
            e.remove(&ls.word(j.at + 0x74));
        }
        return false;
    }
    if outside {
        j.forget_inputs(s, ls);
        s.pc += NOTHING;
        return true;
    }
    let found = find(&name, ls.bytes(j.input(ls, 0), name[1]));
    if let Some((offset, count)) = found {
        let first = s.pc;
        j.write(s, ls, first, offset, count);
    } else {
        *asked = Some(Asked::Keep(name, ls.bytes(j.input(ls, 0), name[1]).as_ref().into()));
        set_word(ls, j.kind(), 0);
        s.pc += INDICES;
    }
    true
}

pub fn known(s: &mut Registers, ls: &mut LocalStore, asked: &mut Option<Asked>) -> bool {
    let Some(j) = Job::new(s, ls) else { return false };
    let (list, count) = (ls.word(s.preferred(CONTEXT) + LIST), s.preferred(COUNT));
    if count > LS_SIZE / 2 || list > LS_SIZE - count * 2 {
        return false;
    }
    let indices = |ls: &mut LocalStore| -> Vec<u16> {
        ls.bytes(list, count * 2).chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect()
    };
    let (name, packed) = match asked.take() {
        // The interpreter passes `start` by while code is being made. Then this was asked for an earlier job, and this
        // one has left out triangles.
        Some(Asked::Keep(name, packed)) if name == j.name(ls) && count != 0 && ls.word(j.kind()) == 0 => (name, packed),
        Some(Asked::Compare(name, packed, outside)) => {
            compare(&name, &packed, outside, &indices(ls));
            return false;
        }
        _ => return false,
    };
    let Some((offset, count)) = keep(name, packed, indices(ls)) else { return false };
    let first = s.pc - BETWEEN;
    j.write(s, ls, first, offset, count);
    true
}

/// Whether a program in main memory is the job with the two places.
fn is_geometry(at: u32, size: u32) -> bool {
    /// Programs that were looked at. They are a part of the game's own, and stay as they are.
    static LOOKED_AT: Mutex<Vec<(u32, u32, bool)>> = Mutex::new(Vec::new());
    let mut all = LOOKED_AT.lock().unwrap();
    if let Some(p) = all.iter().find(|p| (p.0, p.1) == (at, size)) {
        return p.2;
    }
    let program = mem::bytes(at, size);
    let part = |at: u32, len: u32| program.get(at as usize..(at + len) as usize);
    let found = (0..size).step_by(4).any(|at| START.is_at(at, part));
    all.push((at, size, found));
    found
}

/// Fills the room behind the commands that are used.
fn fill(commands: &mut [u32], used: usize) {
    if let Some((first, rest)) = commands[used..].split_first_mut() {
        // Arguments of this method mean nothing.
        *first = 0x4000_0100 | (rest.len() as u32) << 18;
        rest.fill(0);
    }
}

/// What a job would write into its room among the commands, if that is known without it. `job` is its description.
fn result(job: &[u32; 32], commands: &mut [u32]) -> Option<()> {
    /// Where the list of inputs starts, a size and an address for each. The numbers are those of [`Job::input`].
    const LIST: usize = 12;
    let input = |n: usize| (job[LIST + n * 2], job[LIST + n * 2 + 1]);
    let sizes = (0..8).all(|n| input(n).0 < 0x4000 && input(n).0.is_multiple_of(16));
    // The program's size in quadwords, and the size of the list.
    let known = job[2] & 0xffff == 0x40 && is_geometry(job[1], (job[2] >> 16) * 16);
    if !known || !sizes || input(1).0 != 0 || input(3).0 < 0x20 || input(6).0 < 0x50 || input(7).0 < 8 {
        return None;
    }
    let bytes = |n: usize| -> &[u8] { mem::bytes(input(n).1, input(n).0) };
    let (size, at) = input(0);
    let kind = [0, 4].map(|n| mem::load32(input(7).1 + n));
    let mut used = 0;
    if !(kind[1] & 0xff == 0 && outside(kind, bytes(2), bytes(3), bytes(6))) {
        let (offset, count) = find(&[at, size, job[31]], bytes(0))?;
        // 256 indices for each argument, and 24 arguments for each command.
        let (arguments, draws) = (count.div_ceil(256), count.div_ceil(256 * 24));
        if (9 + arguments + draws) as usize > commands.len() {
            return None;
        }
        let mut put = |words: &[u32]| {
            commands[used..used + words.len()].copy_from_slice(words);
            used += words.len();
        };
        put(&[0x4_1714, 0, 0x8_181c, offset, 0x10, 0x4_1808, 5]);
        for first in (0..count).step_by(256 * 24) {
            let end = count.min(first + 256 * 24);
            put(&[0x4000_1824 | (end - first).div_ceil(256) << 18]);
            for n in (first..end).step_by(256) {
                put(&[((end - n).min(256) - 1) << 24 | n]);
            }
        }
        put(&[0x4_1808, 0]);
    }
    fill(commands, used);
    Some(())
}

/// A job is about to go into the queue. If its result is known, it goes to where it belongs instead: nobody else asks
/// for the job. All its inputs are there already.
pub fn ahead(s: &mut Registers, ls: &LocalStore) -> bool {
    /// Bytes for the commands of this job.
    const ROOM: usize = 124;
    let (at, room) = (s.preferred(4), s.preferred(ROOM));
    if at >= LS_SIZE - 0x100 || !at.is_multiple_of(16) || room == 0 || room > 0x1000 || !room.is_multiple_of(128) {
        return false;
    }
    let mut job = [0; 32];
    for (to, raw) in job.iter_mut().zip(ls.bytes(at, 128).as_chunks().0) {
        *to = u32::from_be_bytes(*raw);
    }
    let to = job[29];
    if !to.is_multiple_of(128) || !crate::rsx::is_mapped(to) {
        return false;
    }
    let mut commands = [0; 0x400];
    let commands = &mut commands[..room as usize / 4];
    if result(&job, commands).is_none() {
        return false;
    }
    if *CHECK {
        EXPECTED.lock().unwrap().get_or_insert_default().insert(to, commands.to_vec());
        return false;
    }
    mem::write_words(to, commands);
    // It returns that all went well.
    s.r[3] = 0;
    s.pc += 4;
    true
}

/// For comparisons: what jobs that were handed out should write, by its place.
static EXPECTED: Mutex<Option<HashMap<u32, Vec<u32>>>> = Mutex::new(None);
/// Something was written into main memory. If it is from a job, it has to be what was expected.
pub fn written(at: u32, data: &[u8]) {
    static COMPARED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let Some(e) = EXPECTED.lock().unwrap().as_mut().and_then(|e| e.remove(&at)) else { return };
    let words: Vec<u32> = data.chunks_exact(4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).collect();
    let [n, wrong] = COMPARED.each_ref();
    // Arguments behind the last command are whatever was there.
    let used = e.iter().rposition(|w| *w != 0).map_or(0, |n| n + 1);
    if words.len() != e.len() || words[..used] != e[..used] {
        wrong.fetch_add(1, Ordering::Relaxed);
        eprintln!("note: a job wrote {:x?} to {at:#x}, expected {:x?}", &words[..words.len().min(32)], &e[..used]);
    }
    if n.fetch_add(1, Ordering::Relaxed) % 20_000 == 19_999 {
        let [n, wrong] = COMPARED.each_ref().map(|c| c.load(Ordering::Relaxed));
        eprintln!("geometry: {n} jobs known ahead, {wrong} differ");
    }
}

/// The program's result has to be a part of what would have been drawn.
fn compare(name: &Name, packed: &[u8], outside: bool, indices: &[u16]) {
    static COMPARED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    let all = KNOWN_LISTS.read().unwrap();
    let known = all.as_ref().and_then(|k| k.get(name)).filter(|k| *k.packed == *packed);
    let of = |i: &[u16]| -> std::collections::HashSet<[u16; 3]> { i.as_chunks().0.iter().copied().collect() };
    let more = known.map_or(0, |k| {
        let ours = of(&k.indices);
        of(indices).iter().filter(|t| !ours.contains(*t)).count()
    });
    let n = COMPARED[0].fetch_add(1, Ordering::Relaxed);
    COMPARED[1].fetch_add(known.is_some() as u64, Ordering::Relaxed);
    let wrong = outside && !indices.is_empty() || more != 0;
    COMPARED[2].fetch_add(wrong as u64, Ordering::Relaxed);
    COMPARED[3].fetch_add(outside as u64, Ordering::Relaxed);
    COMPARED[4].fetch_add(indices.is_empty() as u64, Ordering::Relaxed);
    if wrong {
        eprintln!("note: geometry {:x?}: {} indices, outside {}, {more} unknown", name, indices.len(), outside);
    }
    if n % 5_000 == 4_999 {
        let [n, known, wrong, outside, empty] = COMPARED.each_ref().map(|c| c.load(Ordering::Relaxed));
        eprintln!(
            "geometry: {n} jobs compared, {known} with a list, {wrong} differ; {outside} outside, {empty} without triangles"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One edge and one bone after the other.
    fn plain(bones: &[u8], vertices: &[u8], view: &[u8]) -> bool {
        let four = |b: &[u8], at: usize| -> [f32; 4] {
            [0, 4, 8, 12].map(|n| f32::from_be_bytes(b[at + n..at + n + 4].try_into().unwrap()))
        };
        let (factor, offset) = (four(vertices, 0), four(vertices, 16));
        let [x, y, w] = [16, 32, 64].map(|n| four(view, n));
        let add = |a: [f32; 4], f: f32| [0, 1, 2, 3].map(|k| w[k] + a[k] * f);
        [add(x, 1.0), add(x, -1.0), add(y, 1.0), add(y, -1.0), w].iter().any(|e| {
            bones.chunks_exact(0x30).all(|bone| {
                let rows = [0, 16, 32].map(|r| four(bone, r));
                let along = |k: usize| e[0] * rows[0][k] + e[1] * rows[1][k] + e[2] * rows[2][k];
                let (mut far, mut size) = (along(3) + e[3], e[3].abs());
                for k in 0..3 {
                    let half = factor[k] * 32767.5;
                    let (n, middle) = (along(k), offset[k] + half);
                    far += n * middle + (n * half).abs();
                    size += (e[k] * rows[k][3]).abs() + (n * middle).abs() + (n * half).abs();
                }
                far < size * -1e-5
            })
        })
    }

    #[test]
    fn all_edges_at_once_give_the_same() {
        let mut seed = 1u32;
        let mut next = |size: f32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / (1 << 23) as f32 - 1.0) * size
        };
        let mut raw = |n: usize, size: f32| -> Vec<u8> { (0..n).flat_map(|_| next(size).to_be_bytes()).collect() };
        let mut found = [0; 2];
        for n in 0..20_000 {
            let mut vertices = raw(4, 1e-4);
            vertices.extend(raw(4, 3.0));
            let (mut bones, view) = (raw(12 * (n % 4 + 1), 2.0), raw(20, 1.0));
            if n % 100 == 0 {
                bones[4..8].copy_from_slice(&f32::NAN.to_be_bytes());
            }
            let is = outside([0xfeff, 0xffff_3500], &bones, &vertices, &view);
            assert_eq!(is, plain(&bones, &vertices, &view), "{n}");
            found[is as usize] += 1;
        }
        assert!(found[0] > 1000 && found[1] > 1000, "{found:?}");
    }
}
