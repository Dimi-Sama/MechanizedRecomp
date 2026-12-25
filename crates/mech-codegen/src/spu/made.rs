//! What the compiler makes of a region, in a form that can be kept in a file and used by a later process.
//!
//! Host addresses change from process to process. The code names them instead, and [`Made::place`] fills them in. Constants
//! lie in one table for all regions; the code holds their places in it, so a later process has to put them there again.

use super::{Calls, Entry, INSERTIONS, NOTED, PARTS, Region, code, native};
use anyhow::{Context, Result, ensure};
use mech_cache::Words;
use mech_spu::interp::LS_SIZE;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::{Mutex, OnceLock};

/// Names of host addresses.
pub const READ: u32 = 0;
pub const WRITE: u32 = 1;
pub const COUNT: u32 = 2;
pub const CONSTANTS: u32 = 3;
/// One table for each size.
pub const INSERTION: u32 = 4;
pub const NATIVE: u32 = 8;

fn address(name: u32, calls: &Calls) -> Result<usize> {
    Ok(match name {
        READ => calls.read,
        WRITE => calls.write,
        COUNT => calls.count,
        CONSTANTS => constants(),
        INSERTION..NATIVE => INSERTIONS[(name - INSERTION) as usize].as_ptr() as usize,
        _ => native::function((name - NATIVE) as usize).context("a native loop that does not exist")? as usize,
    })
}

/// Constants of all regions.
struct Constants {
    memory: &'static [std::cell::UnsafeCell<u128>],
    values: Vec<Option<u128>>,
    places: HashMap<u128, u32>,
}
// SAFETY: the memory is only written by whoever holds the lock around this, in places that nobody was told about yet.
unsafe impl Send for Constants {}

fn table() -> &'static Mutex<Constants> {
    const ROOM: usize = 1 << 16;
    static ALL: OnceLock<Mutex<Constants>> = OnceLock::new();
    ALL.get_or_init(|| {
        let memory = Box::leak((0..ROOM).map(|_| std::cell::UnsafeCell::new(0)).collect());
        Mutex::new(Constants { memory, values: Vec::new(), places: HashMap::new() })
    })
}
fn constants() -> usize {
    table().lock().unwrap().memory.as_ptr() as usize
}
impl Constants {
    /// Puts a constant at a place, if nothing else is there.
    fn put(&mut self, n: u32, v: u128) -> bool {
        let at = n as usize;
        let Some(cell) = self.memory.get(at) else { return false };
        if at >= self.values.len() {
            self.values.resize(at + 1, None);
        }
        match self.values[at] {
            Some(there) => there == v,
            None => {
                // SAFETY: the place was not given out before, and the lock is held.
                unsafe { *cell.get() = v };
                self.values[at] = Some(v);
                self.places.entry(v).or_insert(n);
                true
            }
        }
    }
}
/// The place of a constant in the table. `None` if there is no more room.
pub fn constant_place(v: u128) -> Option<u32> {
    let mut all = table().lock().unwrap();
    if let Some(n) = all.places.get(&v) {
        return Some(*n);
    }
    let n = all.values.len() as u32;
    all.put(n, v).then_some(n)
}

/// What a region was made for. The code holds only for this.
#[derive(Clone, Debug, PartialEq)]
pub struct Description {
    pub pc: u32,
    /// See [`Region`].
    pub assumed: Vec<(usize, u128)>,
    /// What constants in memory held. The code itself looks whether they still do.
    pub constants: Vec<(u32, u128)>,
    pub source: Vec<(u32, Box<[u8]>)>,
}
impl Description {
    /// Address; numbers of assumed registers and of constants, and each of them; address, length and instructions of
    /// each run.
    fn write(&self) -> Vec<u8> {
        let mut out = words([self.pc, self.assumed.len() as u32, self.constants.len() as u32]);
        let assumed = self.assumed.iter().map(|(n, v)| (*n as u32, v));
        for (n, v) in assumed.chain(self.constants.iter().map(|(a, v)| (*a, v))) {
            out.extend(n.to_le_bytes());
            out.extend(v.to_le_bytes());
        }
        for (at, b) in &self.source {
            out.extend(words([*at, b.len() as u32]));
            out.extend(b);
        }
        out
    }
    fn read(d: &[u8]) -> Option<Description> {
        let mut w = Words::new(d);
        let pc = w.word().filter(|pc| *pc < LS_SIZE && pc % 4 == 0)?;
        let (assumed, constants) = (w.word()?, w.word()?);
        let mut number = |limit: u32| {
            let n = w.word().filter(|n| *n < limit)?;
            Some((n, u128::from_le_bytes(w.bytes(16)?.try_into().ok()?)))
        };
        let assumed =
            (0..assumed.min(128)).map(|_| number(128).map(|(n, v)| (n as usize, v))).collect::<Option<_>>()?;
        let constants = (0..constants.min(1200)).map(|_| number(LS_SIZE)).collect::<Option<_>>()?;
        let mut source: Vec<(u32, Box<[u8]>)> = Vec::new();
        while !w.is_empty() {
            let (at, len) = (w.word()?, w.word()?);
            let fits = at % 4 == 0 && len % 4 == 0 && len > 0 && at < LS_SIZE && len <= LS_SIZE - at;
            source.push((at, w.bytes(len as usize).filter(|_| fits)?.into()));
        }
        Some(Description { pc, assumed, constants, source })
    }
}

#[derive(Debug, PartialEq)]
pub struct Made {
    pub what: Description,
    /// Where the host's instructions for each guest instruction start.
    pub lines: Vec<(u32, u32)>,
    /// Where eight bytes of the code are the address with this name.
    pub links: Vec<(u32, u32)>,
    /// Places of constants that the code counts on, and the constants.
    pub uses: Vec<(u32, u128)>,
    pub code: Vec<u8>,
}

fn words<const N: usize>(all: [u32; N]) -> Vec<u8> {
    all.iter().flat_map(|w| w.to_le_bytes()).collect()
}
/// `build` stands for the program that made the code, so code of another one does not pass.
fn check(build: &[u8; 32], all: &[u8]) -> [u8; 32] {
    Sha256::new().chain_update(build).chain_update(all).finalize().into()
}

impl Made {
    pub fn place(&self, arena: &Mutex<code::Arena>, calls: &Calls) -> Result<Region> {
        let mut code = self.code.clone();
        for (at, name) in &self.links {
            let to = code.get_mut(*at as usize..*at as usize + 8).context("a link outside the code")?;
            to.copy_from_slice(&(address(*name, calls)? as u64).to_le_bytes());
        }
        {
            let mut all = table().lock().unwrap();
            ensure!(self.uses.iter().all(|(n, v)| all.put(*n, *v)), "another constant is in the way");
        }
        let code = arena.lock().unwrap().place(&code)?;
        // SAFETY: the compiler gave the code this signature, and the region keeps it.
        let entry = unsafe { std::mem::transmute::<*const u8, Entry>(code.start()) };
        let Description { assumed, source, .. } = self.what.clone();
        let parts: Vec<_> = source.iter().map(|(at, b)| (at / NOTED, (at + b.len() as u32 - 1) / NOTED)).collect();
        let mut covers = [0; PARTS / 64];
        let mut marks = BTreeMap::new();
        for part in parts.iter().flat_map(|(a, b)| *a..=*b) {
            covers[part as usize / 64] |= 1 << (part % 64);
            *marks.entry(part / 8).or_insert(0) |= 0xff << (part % 8 * 8);
        }
        let bytes = |at: u32, len: u32| {
            let run = source.iter().find(|(s, b)| *s <= at && at + len <= s + b.len() as u32)?;
            Some(&run.1[(at - run.0) as usize..][..len as usize])
        };
        let place = calls.places.iter().position(|p| p.is_at(self.what.pc, bytes)).map(|n| n as u8);
        Ok(Region {
            entry,
            code,
            source,
            parts,
            covers,
            marks: marks.into_iter().collect(),
            assumed,
            surprises: AtomicU32::new(0),
            no_numbers: AtomicBool::new(false),
            place,
            lines: self.lines.clone(),
        })
    }

    /// A hash, and packed: length of the description, the description, and the rest. Leaves out `lines`, which only the
    /// profiler looks at and which would take a third of the room.
    pub fn write(&self, build: &[u8; 32]) -> Vec<u8> {
        let what = self.what.write();
        let mut all = words([what.len() as u32]);
        all.extend(what);
        all.extend(words([self.links.len() as u32, self.uses.len() as u32]));
        for (at, name) in &self.links {
            all.extend(words([*at, *name]));
        }
        for (n, v) in &self.uses {
            all.extend(n.to_le_bytes());
            all.extend(v.to_le_bytes());
        }
        all.extend(&self.code);
        [&check(build, &all)[..], &miniz_oxide::deflate::compress_to_vec(&all, 6)].concat()
    }

    /// What is described, if that is readable at all, and the rest if this build made it and it is whole.
    pub fn read(d: &[u8], build: &[u8; 32]) -> Option<(Description, Option<Made>)> {
        let (sum, packed) = d.split_at_checked(32)?;
        let all = miniz_oxide::inflate::decompress_to_vec_with_limit(packed, 16 << 20).ok()?;
        let mut w = Words::new(&all);
        let len = w.word()?;
        let what = Description::read(w.bytes(len as usize)?)?;
        if check(build, &all) != *sum {
            return Some((what, None));
        }
        let (links, uses) = (w.word()?, w.word()?);
        let links = (0..links).map(|_| Some((w.word()?, w.word()?))).collect::<Option<_>>()?;
        let number = |_| Some((w.word()?, u128::from_le_bytes(w.bytes(16)?.try_into().ok()?)));
        let uses = (0..uses).map(number).collect::<Option<_>>()?;
        let code = w.rest().to_vec();
        Some((what.clone(), Some(Made { what, lines: Vec::new(), links, uses, code })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_records_of_this_build_have_code() {
        let what = Description {
            pc: 0x100,
            assumed: vec![(3, 7), (127, u128::MAX)],
            constants: vec![(0x3_fff0, 5)],
            source: vec![(0x100, [1, 2, 3, 4].into()), (0x200, [5; 8].into())],
        };
        let code: Vec<u8> = (0..500).map(|n| (n * n) as u8).collect();
        let made = Made { what, lines: Vec::new(), links: vec![(8, READ)], uses: vec![(9, 1)], code };
        let build = [1; 32];
        let d = made.write(&build);
        assert_eq!(Made::read(&d, &build).unwrap().1.unwrap(), made);
        // The description serves another build as well.
        assert_eq!(Made::read(&d, &[2; 32]), Some((made.what.clone(), None)));
        for n in 0..d.len() {
            let mut bad = d.clone();
            bad[n] ^= 0x10;
            assert!(Made::read(&bad, &build).is_none_or(|r| r.1.is_none()), "byte {n}");
        }
    }

    #[test]
    fn constants_keep_their_places() {
        let v = 0x1234_5678_9abc_def0_1122_3344_5566_7788;
        let n = constant_place(v).unwrap();
        assert_eq!(constant_place(v), Some(n));
        let mut all = table().lock().unwrap();
        assert!(all.put(n, v));
        assert!(!all.put(n, v + 1));
        assert!(!all.put(u32::MAX, v));
        // SAFETY: as in `put`.
        assert_eq!(unsafe { *all.memory[n as usize].get() }, v);
    }
}
