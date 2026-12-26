//! SPU programs as native code.
//!
//! Programs arrive in local stores while the game runs, so they are compiled when they are first reached, one region at
//! a time: the code that can be reached from an address through direct branches. Registers live in host registers
//! inside a region and in memory between regions. The interpreter in `mech-spu` defines what every instruction does,
//! and runs the few that are not worth compiling.
//!
//! A register is held as the little-endian number that the big-endian register spells: its first word is lane 3.

mod code;
mod made;
mod native;
mod order;
mod queue;
pub mod sample;

use crate::program::target;
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use cranelift_codegen::binemit::Reloc;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types::*;
use cranelift_codegen::ir::{
    AbiParam, Block, ConstantData, Endianness, InstBuilder, MemFlagsData as MemFlags, Signature, Type, UserFuncName,
    Value,
};
use cranelift_codegen::isa::OwnedTargetIsa;
use cranelift_codegen::{Context, RelocTarget, ir};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use made::{CONSTANTS, COUNT, Description, INSERTION, Made, NATIVE, READ, WRITE, constant_place};
use mech_cache::Log;
use mech_spu::field::*;
use mech_spu::interp::{self, Counting, Environment, LS_ROOM, LS_SIZE, LocalStore, MARKS, NOTED, Registers, SLOTS};
use mech_spu::interp::{ASKED, ATOMIC, OPEN, TAGS};
use mech_spu::place::Place;
use mech_spu::{Op, operation};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

const LS_MASK: u32 = LS_SIZE - 1;
/// Longer regions take Cranelift longer than they gain.
const MOST: usize = 1200;
/// Functions that are called from more places return through the outside.
const MOST_RETURNS: usize = 24;

/// What compiled code returns besides the next address, in the low bits.
const INTERPRET: u32 = 1;
const ENDED: u32 = 2;
/// A constant in memory is not what it was when the region was compiled; go on in the interpreter.
const SURPRISE: u32 = 3;
/// Singles were not all numbers to the host, as the region had assumed. Nothing has happened yet since the address it
/// returns, and the interpreter does it.
const NO_NUMBER: u32 = 1 << 31 | SURPRISE;
/// Regions that were surprised this often are made again without trusting memory, or without trusting numbers.
const SURPRISES: u32 = 8;
/// So many versions of a region may assume whatever the registers held when they were made. Later ones only assume
/// what they have in common with those.
const VERSIONS: usize = 2;

/// Memory for a local store and its marks, as compiled code needs it.
pub fn store() -> Result<mech_memory::Mirror> {
    mech_memory::Mirror::new(LS_SIZE as usize, 1 << 16)
}

/// Whether loops are used that are written for the host.
pub fn native_loops() -> bool {
    native::able()
}

/// Marked parts of a local store.
const PARTS: usize = (LS_SIZE / NOTED) as usize;

/// This convention keeps no vector registers for the caller, so `run_regions` saves them once instead of every region.
type Entry = unsafe extern "sysv64" fn(*mut Registers, *mut u8, *mut c_void, *const AtomicBool) -> u32;

/// Host functions for channel instructions.
#[derive(Clone, Copy)]
struct Calls {
    read: usize,
    write: usize,
    count: usize,
    /// See [`Environment::ANSWERS`].
    answers: bool,
    places: &'static [Place],
}
impl Calls {
    fn new<E: Environment>() -> Calls {
        Calls {
            read: read::<E> as *const () as usize,
            write: write::<E> as *const () as usize,
            count: count::<E> as *const () as usize,
            answers: E::ANSWERS,
            places: E::PLACES,
        }
    }
}

pub struct Region {
    entry: Entry,
    code: code::Code,
    /// The instructions this was made from, in runs of addresses.
    source: Vec<(u32, Box<[u8]>)>,
    /// First and last marked part of each run in `source`.
    parts: Vec<(u32, u32)>,
    /// The same as one bit for each part.
    covers: [u64; PARTS / 64],
    /// The same for [`LocalStore::marks`]: which eight marks, and the bits of those that count.
    marks: Vec<(u32, u64)>,
    /// Registers that must hold these values at the start: how bytes are shuffled, which hardly ever changes.
    assumed: Vec<(usize, u128)>,
    /// How often they did not.
    surprises: AtomicU32,
    /// Whether singles were too often not what they took them for.
    no_numbers: AtomicBool,
    /// Which of [`Environment::PLACES`] this starts at.
    place: Option<u8>,
    /// Where the host's instructions for each guest instruction start. Nothing if the region came from a file.
    lines: Vec<(u32, u32)>,
}

impl Region {
    fn matches(&self, ls: &LocalStore) -> bool {
        self.source.iter().all(|(at, b)| *ls.bytes(*at, b.len() as u32) == **b)
    }
    fn trusted(&self) -> bool {
        self.surprises.load(Ordering::Relaxed) < SURPRISES && !self.no_numbers.load(Ordering::Relaxed)
    }
    fn assumes(&self, s: &Registers) -> bool {
        self.assumed.iter().all(|(n, v)| s.r[*n] == *v)
    }
    fn parts(&self) -> impl Iterator<Item = u32> {
        self.parts.iter().flat_map(|(a, b)| *a..=*b)
    }
}

/// When each part of a local store was last seen to have changed. Comparing a region with memory every time it is entered
/// would take longer than running it.
struct Changes {
    at: [u32; PARTS],
    /// The latest of each eight.
    eight: [u32; PARTS / 8],
    now: u32,
}
impl Changes {
    /// Whether memory still holds the region, which it did at `seen`.
    fn holds(&mut self, r: &Region, seen: &mut u32, ls: &LocalStore) -> bool {
        // Nearly always nothing changed anywhere near.
        if r.marks.iter().all(|(n, bits)| ls.marks(*n) & bits == 0 && self.eight[*n as usize] <= *seen) {
            return true;
        }
        let mut last = 0;
        for part in r.parts() {
            let mark = ls.mark(part);
            // The mark goes before the comparison: what is written after that sets it again.
            if mark.load(Ordering::Acquire) != 0 {
                mark.swap(0, Ordering::AcqRel);
                self.now += 1;
                self.at[part as usize] = self.now;
                self.eight[part as usize / 8] = self.now;
            }
            last = last.max(self.at[part as usize]);
        }
        // Either way what is known about the region is about now.
        let before = std::mem::replace(seen, self.now);
        last <= before || r.matches(ls)
    }
}

/// A region of a library. Counting who uses it would make all SPUs write to the same place each time one enters it.
#[derive(Clone, Copy)]
struct Kept(std::ptr::NonNull<Region>);
// SAFETY: only a shared reference to a region, which may be used from everywhere.
unsafe impl Send for Kept {}
impl Kept {
    /// # Safety
    /// The region must belong to a library that lives longer than the result. Libraries never let go of a region.
    unsafe fn new(r: &Arc<Region>) -> Kept {
        Kept(std::ptr::NonNull::from(&**r))
    }
}
impl std::ops::Deref for Kept {
    type Target = Region;
    #[inline]
    fn deref(&self) -> &Region {
        // SAFETY: promised in `new`.
        unsafe { self.0.as_ref() }
    }
}

/// How many eights of parts [`Recent`] has room for. Hardly any region touches more.
const EIGHTS: usize = 8;
const FIRST: usize = EIGHTS / 2;
/// A region that was entered lately, with all that is needed to see that nothing changed and to run it. For most regions
/// that is in the first of the four cache lines.
#[derive(Clone, Copy)]
#[repr(C, align(256))]
struct Recent {
    /// No address if this cannot be used.
    pc: u32,
    seen: u32,
    entry: Entry,
    region: Kept,
    /// See `Region::marks`, padded with repetitions.
    bits: [u64; FIRST],
    eights: [u8; FIRST],
    /// Whether the other line has more of them.
    more: bool,
    /// How many registers have to hold a value.
    assumes: u8,
    /// See [`Region`].
    place: Option<u8>,
    other_eights: [u8; FIRST],
    other_bits: [u64; FIRST],
    /// The registers and values, if there is room for them.
    registers: [u8; ASSUMED],
    values: [u128; ASSUMED],
}
/// Room for registers with a value in [`Recent`].
const ASSUMED: usize = 7;
impl Recent {
    fn new(pc: u32, region: Kept, seen: u32) -> Recent {
        let n = region.marks.len();
        let mark = |k: usize| region.marks.get(k.min(n.max(1) - 1)).copied().unwrap_or_default();
        let bits = |from: usize| std::array::from_fn(|k| mark(from + k).1);
        let eights = |from: usize| std::array::from_fn(|k| mark(from + k).0 as u8);
        let assumed = |k: usize| region.assumed.get(k).copied().unwrap_or_default();
        Recent {
            pc: if (1..=EIGHTS).contains(&n) { pc } else { u32::MAX },
            seen,
            entry: region.entry,
            region,
            bits: bits(0),
            eights: eights(0),
            more: n > FIRST,
            assumes: region.assumed.len().min(ASSUMED + 1) as u8,
            place: region.place,
            other_eights: eights(FIRST),
            other_bits: bits(FIRST),
            registers: std::array::from_fn(|k| assumed(k).0 as u8),
            values: std::array::from_fn(|k| assumed(k).1),
        }
    }
    #[inline]
    fn assumes(&self, s: &Registers) -> bool {
        match self.assumes as usize {
            0 => true,
            n @ 1..=ASSUMED => (0..n).all(|k| s.r[self.registers[k] as usize % 128] == self.values[k]),
            _ => self.region.assumes(s),
        }
    }
    /// Whether this is the region at an address, memory still holds it, and registers are as it assumes.
    #[inline]
    fn fits(&self, pc: u32, s: &Registers, ls: &LocalStore, changes: &Changes) -> bool {
        let same = |eights: &[u8; FIRST], bits: &[u64; FIRST]| {
            (0..FIRST).fold(true, |all, n| {
                let at = eights[n] as usize % (PARTS / 8);
                all & (ls.marks(at as u32) & bits[n] == 0) & (changes.eight[at] <= self.seen)
            })
        };
        self.pc == pc
            && same(&self.eights, &self.bits)
            && (!self.more || same(&self.other_eights, &self.other_bits))
            && self.assumes(s)
    }
}

/// Which regions a program entered lately. Some programs start hundreds of times per second, so the next one gets what the
/// last one leaves: most likely it is the same program.
struct Tables {
    /// The region each address led to last, and when it was compared with memory.
    recent: Vec<Option<(Kept, u32)>>,
    /// Only regions that were trusted when `Library::doubts` was `doubts`.
    latest: Vec<Option<Recent>>,
    doubts: u32,
    changes: Changes,
}
const LATEST: usize = 1024;
/// Tables count changes. Those that counted this many are not used again.
const WORN: u32 = 1 << 30;
impl Tables {
    fn new() -> Tables {
        Tables {
            recent: vec![None; LS_SIZE as usize / 4],
            latest: vec![None; LATEST],
            doubts: 0,
            changes: Changes { at: [0; PARTS], eight: [0; PARTS / 8], now: 0 },
        }
    }
    /// For another local store: all of it counts as changed just now, so every region is compared before it is used.
    fn begin(&mut self) {
        let c = &mut self.changes;
        c.now += 1;
        c.at.fill(c.now);
        c.eight.fill(c.now);
    }
}

/// What a new version of a region may take for granted.
struct Trust {
    /// Constants in memory.
    memory: bool,
    /// That singles are numbers to the host too.
    numbers: bool,
    /// Except in calculations that start at these addresses.
    not_here: BTreeSet<u32>,
    /// What the versions so far assume.
    versions: Vec<Vec<(usize, u128)>>,
    /// The only instructions that are there, in runs: address and length in bytes. Nothing if all of them are.
    only: Option<Vec<(u32, u32)>>,
}
impl Trust {
    fn register(&self, n: usize, v: u128) -> bool {
        self.versions.len() < VERSIONS || self.versions.iter().all(|a| a.contains(&(n, v)))
    }
}

/// All compiled regions, shared by all SPUs. None of them is ever removed; see [`Kept`].
#[derive(Default)]
pub struct Library {
    /// Runs every region a second time in the interpreter and stops with an error where the results differ.
    pub check: bool,
    /// Makes regions that take nothing for granted, to compare with.
    pub plain: bool,
    /// How many regions are not to be used any more.
    doubts: AtomicU32,
    /// How often calculations that start at an address met singles that are no numbers to the host.
    no_numbers: Mutex<BTreeMap<u32, u32>>,
    regions: RwLock<HashMap<u32, Vec<Arc<Region>>>>,
    /// Compilers that nobody uses at the moment.
    compilers: Mutex<Vec<Compiler>>,
    arena: Mutex<code::Arena>,
    /// Tables of programs that have ended.
    tables: Mutex<Vec<Tables>>,
    /// Where new regions are written down for the next start.
    log: OnceLock<(Mutex<Log>, [u8; 32])>,
    /// Regions that came from the file, and those that the program had to wait for.
    pub taken: AtomicU64,
    /// Set if regions are made in the background while the interpreter runs their code.
    queue: OnceLock<queue::Queue>,
    pub compiled: AtomicU64,
    pub nanoseconds: AtomicU64,
}
struct Compiler {
    isa: OwnedTargetIsa,
    ctx: Context,
    builder: FunctionBuilderContext,
}

impl Library {
    pub fn new(check: bool) -> Library {
        Library { check, ..Default::default() }
    }
    /// The region with this host address: where it starts, and its instructions in runs of addresses.
    pub fn at(&self, host: usize) -> Option<(u32, Vec<(u32, Box<[u8]>)>)> {
        let all = self.regions.read().unwrap();
        let mut each = all.iter().flat_map(|(pc, list)| list.iter().map(move |r| (*pc, r)));
        let (pc, r) = each.find(|(_, r)| r.code.range().contains(&host))?;
        Some((pc, r.source.clone()))
    }
    /// The host addresses of all regions, and where each starts.
    pub fn places(&self) -> Vec<(std::ops::Range<usize>, u32)> {
        let all = self.regions.read().unwrap();
        all.iter().flat_map(|(pc, list)| list.iter().map(|r| (r.code.range(), *pc))).collect()
    }
    /// The start of the region with this host address, and the guest instruction there.
    pub fn line(&self, host: usize) -> Option<(u32, u32)> {
        let all = self.regions.read().unwrap();
        let mut each = all.iter().flat_map(|(pc, list)| list.iter().map(move |r| (*pc, r)));
        let (start, r) = each.find(|(_, r)| r.code.range().contains(&host))?;
        let at = (host - r.code.range().start) as u32;
        Some((start, r.lines[..r.lines.partition_point(|l| l.0 <= at)].last().map_or(start, |l| l.1)))
    }
    /// Remembers that a calculation starting here met a single that is no number to the host. True if regions should not
    /// count on numbers there any more.
    fn no_number(&self, pc: u32) -> bool {
        let mut all = self.no_numbers.lock().unwrap();
        let n = all.entry(pc).or_insert(0);
        *n += 1;
        *n >= SURPRISES
    }
    fn not_here(&self) -> BTreeSet<u32> {
        self.no_numbers.lock().unwrap().iter().filter(|n| *n.1 >= SURPRISES).map(|n| *n.0).collect()
    }
    /// The version that assumes most.
    fn find(&self, pc: u32, s: &Registers, ls: &LocalStore) -> Option<Arc<Region>> {
        let all = self.regions.read().unwrap();
        let fits = |r: &&Arc<Region>| r.trusted() && r.assumes(s) && r.matches(ls);
        // Of several that assume as much, the first.
        all.get(&pc)?.iter().filter(fits).rev().max_by_key(|r| r.assumed.len()).cloned()
    }
    /// What the next version may assume.
    fn trust(&self, pc: u32, ls: &LocalStore) -> Trust {
        let mut trust =
            Trust { memory: true, numbers: true, not_here: self.not_here(), versions: Vec::new(), only: None };
        let all = self.regions.read().unwrap();
        for r in all.get(&pc).into_iter().flatten().filter(|r| r.matches(ls)) {
            if r.trusted() {
                trust.versions.push(r.assumed.clone());
            } else {
                trust.memory &= r.surprises.load(Ordering::Relaxed) < SURPRISES;
            }
        }
        trust
    }

    fn get(&self, pc: u32, s: &Registers, ls: &LocalStore, calls: &Calls) -> Result<Arc<Region>> {
        match self.find(pc, s, ls) {
            Some(r) => Ok(r),
            None => self.make(pc, s, ls, calls, &self.trust_now(pc, ls)),
        }
    }
    fn trust_now(&self, pc: u32, ls: &LocalStore) -> Trust {
        if self.plain {
            Trust {
                memory: false,
                numbers: false,
                not_here: BTreeSet::new(),
                versions: vec![Vec::new(); VERSIONS],
                only: None,
            }
        } else {
            self.trust(pc, ls)
        }
    }
    fn make(&self, pc: u32, s: &Registers, ls: &LocalStore, calls: &Calls, trust: &Trust) -> Result<Arc<Region>> {
        let start = std::time::Instant::now();
        let made = self.compile(pc, s, ls, calls, trust)?;
        let (r, new) = self.keep(pc, made.place(&self.arena, calls)?);
        if new {
            self.compiled.fetch_add(1, Ordering::Relaxed);
            self.nanoseconds.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
            if let Some(log) = self.log.get() {
                let record = made.write(&log.1);
                log.0.lock().unwrap().add(&record);
            }
        }
        Ok(r)
    }

    fn compile(&self, pc: u32, s: &Registers, ls: &LocalStore, calls: &Calls, trust: &Trust) -> Result<Made> {
        let free = self.compilers.lock().unwrap().pop();
        let mut c = match free {
            Some(c) => c,
            None => Compiler { isa: target(true)?, ctx: Context::new(), builder: FunctionBuilderContext::new() },
        };
        // Whoever compares regions with the interpreter wants them without anything it does not do.
        let r = c.compile(self.check, pc, s, ls, calls, trust);
        self.compilers.lock().unwrap().push(c);
        r
    }

    /// Adds a region, unless another thread was faster with the same one. Says whether it was added.
    fn keep(&self, pc: u32, r: Region) -> (Arc<Region>, bool) {
        let mut all = self.regions.write().unwrap();
        let list = all.entry(pc).or_default();
        if let Some(old) = list.iter().find(|o| o.trusted() && o.source == r.source && o.assumed == r.assumed) {
            return (old.clone(), false);
        }
        let r = Arc::new(r);
        list.push(r.clone());
        (r, true)
    }

    /// Takes the regions that earlier runs made from the file, and writes down there what this one makes in addition.
    /// Those that another version of this program made are made again in the background.
    /// Regions are made for one kind of environment, so all runs with this library must use the same.
    pub fn remember<E: Environment>(&'static self, file: &Path, threads: usize) -> Result<()> {
        if self.check {
            // Regions to compare end at other places.
            return Ok(());
        }
        let start = std::time::Instant::now();
        let old = self.open(file, &Calls::new::<E>())?;
        let taken = self.taken.load(Ordering::Relaxed);
        eprintln!(
            "{taken} SPU regions taken from earlier starts, {} to compile again, {:.2?}",
            old.len(),
            start.elapsed()
        );
        if old.is_empty() {
            return Ok(());
        }
        let work = Arc::new((old, AtomicUsize::new(0)));
        for _ in 0..threads {
            let work = work.clone();
            std::thread::Builder::new().name("prepare spu".into()).spawn(move || {
                // Nothing is run here, so there is no need for the memory to come twice.
                let mut memory = vec![0u128; LS_ROOM as usize / 16 + 8];
                let at = memory.as_mut_ptr().cast::<u8>();
                // SAFETY: there is room for a local store after moving to the next multiple of 128, and the memory
                // outlives it.
                let ls = unsafe { LocalStore::new(at.add(at.align_offset(128))) };
                while let Some(what) = work.0.get(work.1.fetch_add(1, Ordering::Relaxed)) {
                    // What does not work out here is made when it is needed.
                    let _ = self.prepare(what, &ls, &Calls::new::<E>());
                }
            })?;
        }
        Ok(())
    }

    /// Gives back what is known of regions whose code is not usable.
    fn open(&self, file: &Path, calls: &Calls) -> Result<Vec<Description>> {
        let build = crate::stored::build()?;
        let (mut log, records) = Log::open(file, RECORDS)?;
        let read: Vec<_> = records.par_iter().map(|r| Made::read(r, &build)).collect();
        // Where a region was made twice, the first one was surprised too often.
        let mut last = HashMap::new();
        for (n, (what, _)) in read.iter().enumerate().filter_map(|(n, r)| Some((n, r.as_ref()?))) {
            last.insert((what.pc, &what.assumed, &what.source), n);
        }
        // Records that stay. Those of another build stay until their successors are there: the program may end before.
        let mut stay = Vec::new();
        let mut good = 0;
        let mut old = Vec::new();
        for (n, (what, made)) in read.iter().enumerate().filter_map(|(n, r)| Some((n, r.as_ref()?))) {
            if last[&(what.pc, &what.assumed, &what.source)] != n {
                continue;
            }
            stay.push(n);
            match made.as_ref().and_then(|m| m.place(&self.arena, calls).ok()) {
                Some(r) => {
                    self.keep(what.pc, r);
                    good += 1;
                }
                None => old.push(what.clone()),
            }
        }
        self.taken.store(good, Ordering::Relaxed);
        if stay.len() < records.len() {
            log.restart();
            stay.iter().for_each(|n| log.add(&records[*n]));
        }
        if self.log.set((Mutex::new(log), build)).is_err() {
            bail!("the library already has a file");
        }
        Ok(old)
    }

    fn prepare(&self, what: &Description, ls: &LocalStore, calls: &Calls) -> Option<()> {
        for (at, v) in &what.constants {
            ls.bytes(at & !15, 16).copy_from_slice(&v.to_be_bytes());
        }
        for (at, b) in &what.source {
            ls.bytes(*at, b.len() as u32).copy_from_slice(b);
        }
        let mut s = Registers::default();
        for (n, v) in &what.assumed {
            s.r[*n] = *v;
        }
        // Exactly the version that was used, so what this one assumes is what it may assume.
        let versions = vec![what.assumed.clone(); VERSIONS];
        // The rest of the memory is empty here. What the region ended at, like a place of the host's own, is not to be seen,
        // so it would go on into nothing.
        let source: Vec<_> = what.source.iter().map(|(a, b)| (*a, b.len() as u32)).collect();
        let only = Some(source.clone());
        let mut trust = Trust { memory: true, numbers: true, not_here: self.not_here(), versions, only };
        let mut made = self.compile(what.pc, &s, ls, calls, &trust).ok();
        if made.as_ref().is_some_and(|m| m.what.constants != what.constants) {
            // They had changed too often, or cannot be trusted now that they are not known.
            trust.memory = false;
            made = self.compile(what.pc, &s, ls, calls, &trust).ok();
        }
        for (at, len) in source.into_iter().chain(what.constants.iter().map(|c| (c.0 & !15, 16))) {
            ls.bytes(at, len).fill(0);
        }
        // Compared with memory before each use like all others; this only keeps out what can never be used.
        let mut made = made.filter(|m| m.what.assumed.len() == what.assumed.len())?;
        // The first one may have had instructions that nothing leads to, which are not found again. With them it takes the
        // place of the first one in the file.
        made.what.source.clone_from(&what.source);
        let (_, new) = self.keep(what.pc, made.place(&self.arena, calls).ok()?);
        if let Some(log) = self.log.get().filter(|_| new) {
            let record = made.write(&log.1);
            log.0.lock().unwrap().add(&record);
        }
        Some(())
    }
}
/// Layout of the records of [`Library::remember`].
const RECORDS: u32 = 0x5350_0005;

/// What the host functions get.
#[repr(C)]
struct Machine<'a, E> {
    /// See [`Environment::slots`]. Compiled code expects this first.
    slots: *mut u32,
    s: *mut Registers,
    ls: &'a mut LocalStore,
    env: &'a mut E,
    region: *const Region,
}

/// Channel of the copy commands, and the one that lets a stopped list go on.
const COMMAND: u32 = 21;
const LIST_GO_ON: u32 = 26;

extern "C" fn read<E: Environment>(m: *mut c_void, channel: u32, pc: u32) -> u64 {
    // SAFETY: `run` passes its own machine, and nothing else uses it during the call.
    let (m, s) = unsafe {
        let m = &mut *m.cast::<Machine<E>>();
        let s = m.s;
        (m, &mut *s)
    };
    s.pc = pc;
    m.env.read_channel(s, m.ls, channel).map_or(1 << 32, u64::from)
}
/// Returns 0 to go on, 1 if the program ended, 2 if the running code was replaced.
extern "C" fn write<E: Environment>(m: *mut c_void, channel: u32, value: u32, pc: u32) -> u32 {
    // SAFETY: as above.
    let (m, s) = unsafe {
        let m = &mut *m.cast::<Machine<E>>();
        let s = m.s;
        (m, &mut *s)
    };
    s.pc = pc;
    if m.env.write_channel(s, m.ls, channel, value).is_none() {
        return 1;
    }
    if channel != COMMAND && channel != LIST_GO_ON {
        return 0;
    }
    let loads = channel == LIST_GO_ON || channel == COMMAND && value & 0x40 != 0;
    // SAFETY: `run` keeps the region alive while its code runs.
    let region = unsafe { &*m.region };
    // Most loads bring data, away from the code that runs. Lists can go anywhere.
    // SAFETY: `run` pointed this at seven numbers, which outlive the call.
    let slot = |channel: usize| unsafe { *m.slots.add(channel - 16) } & LS_MASK;
    let (first, last) = match value & 0xff {
        0xd0 => (slot(16) & !127, slot(16) | 127),
        0x40..=0x42 => (slot(16), (slot(16) + slot(19)).max(1) - 1),
        _ => (0, LS_MASK),
    };
    let covered = |part: u32| region.covers[part as usize / 64] >> (part % 64) & 1 != 0;
    let near = || (first / NOTED..=last.min(LS_MASK) / NOTED).any(covered);
    let changed = |r: &Region| r.marks.iter().any(|(n, bits)| m.ls.marks(*n) & bits != 0) && !r.matches(m.ls);
    if loads && near() && changed(region) { 2 } else { 0 }
}
extern "C" fn count<E: Environment>(m: *mut c_void, channel: u32, pc: u32) -> u32 {
    // SAFETY: as above.
    let (m, s) = unsafe {
        let m = &mut *m.cast::<Machine<E>>();
        let s = m.s;
        (m, &mut *s)
    };
    s.pc = pc;
    m.env.channel_count(s, m.ls, channel)
}

/// Runs until the program ends or `ending` is set. `at` follows where it is, for reports.
pub fn run<E: Environment>(
    l: &Library,
    s: &mut Registers,
    ls: &mut LocalStore,
    env: &mut E,
    ending: &AtomicBool,
    at: &AtomicU32,
) -> Result<()> {
    let _mode = Counting::new(Counting::SINGLES);
    let free = l.tables.lock().unwrap().pop();
    let mut tables = free.filter(|t| t.changes.now < WORN).unwrap_or_else(Tables::new);
    tables.begin();
    let r = run_regions(l, &mut tables, s, ls, env, ending, at);
    l.tables.lock().unwrap().push(tables);
    r
}
fn run_regions<E: Environment>(
    l: &Library,
    tables: &mut Tables,
    s: &mut Registers,
    ls: &mut LocalStore,
    env: &mut E,
    ending: &AtomicBool,
    at: &AtomicU32,
) -> Result<()> {
    let calls = Calls::new::<E>();
    let Tables { recent, latest, doubts, changes } = tables;
    let mut copy = if l.check { vec![0u128; LS_ROOM as usize / 16 + 8] } else { Vec::new() };
    let copy = &mut copy[..];
    // An environment without slots knows no copy commands either: these stay empty and mean "the whole local store".
    let mut unused = [0, 0, 0, LS_MASK, 0, 0, 0, 0, 0, 0, 0];
    let slots = env.slots().unwrap_or(&mut unused).as_mut_ptr();
    let mut asked = None;
    while !ending.load(Ordering::Relaxed) {
        let pc = s.pc & LS_MASK & !3;
        at.store(pc, Ordering::Relaxed);
        let now = l.doubts.load(Ordering::Relaxed);
        if *doubts != now {
            *doubts = now;
            latest.fill(None);
        }
        let last = &mut latest[(pc >> 2 ^ pc >> 11) as usize % LATEST];
        let (entry, region, place) = match last {
            Some(r) if r.fits(pc, s, ls, changes) => (r.entry, r.region, r.place),
            _ => {
                let slot = &mut recent[pc as usize / 4];
                if !slot.as_mut().is_some_and(|(r, seen)| r.assumes(s) && r.trusted() && changes.holds(r, seen, ls)) {
                    // The look at it counts as done, whatever came out: it must not be there at the next one.
                    *slot = None;
                    let r = match l.queue.get().map(|q| (q, l.find(pc, s, ls))) {
                        None => l.get(pc, s, ls, &calls)?,
                        Some((_, Some(r))) => r,
                        Some((q, None)) => {
                            if asked.as_ref().is_none_or(queue::is_done) {
                                asked = q.ask(l, pc, s, ls, &calls)?;
                            }
                            let known = |pc: u32| recent[(pc & LS_MASK) as usize / 4].is_some();
                            let ready = || asked.as_ref().is_none_or(queue::is_done);
                            if queue::bridge(s, ls, env, ending, known, ready) {
                                continue;
                            }
                            break;
                        }
                    };
                    // Seen before all changes so far, so that the next time compares once more.
                    // SAFETY: the tables belong to the library that the region is from.
                    *slot = Some((unsafe { Kept::new(&r) }, 0));
                }
                let (r, seen) = slot.unwrap();
                match last {
                    // Something near it was written, but not the region.
                    Some(l) if l.pc == pc && l.region.0 == r.0 => l.seen = seen,
                    _ => *last = Some(Recent::new(pc, r, seen)),
                }
                (r.entry, r, r.place)
            }
        };
        if place.is_some_and(|n| env.take_over(n as usize, s, ls)) {
            continue;
        }
        sample::entered(&region, s, ls);
        let store = ls.pointer();
        let mut before = l.check.then(|| {
            let at = copy.as_mut_ptr().cast::<u8>();
            // SAFETY: the copy has room for the local store after moving to the next multiple of 128.
            let c = unsafe { LocalStore::new(at.add(at.align_offset(128))) };
            c.all().copy_from_slice(ls.all());
            (s.clone(), c)
        });
        let mut m = Machine { slots, s, ls, env, region: region.0.as_ptr() };
        // SAFETY: the code was made for these arguments. It reaches the registers, the local store, and through the
        // host functions the machine, all of which outlive the call and are used by nothing else on this thread.
        let r = unsafe { entry(m.s, store, (&raw mut m).cast(), ending) };
        let (ls, env) = (&mut *m.ls, &mut *m.env);
        // SAFETY: the pointer was made from `s` above, and the machine is not used again.
        let s = unsafe { &mut *m.s };
        s.pc = r & LS_MASK & !3;
        // Where a number was none, registers that nothing needs any more may be anything.
        if let Some((b, c)) = before.as_mut().filter(|_| r & !(LS_MASK & !3) != NO_NUMBER) {
            let entry = b.pc;
            // Where a region is left in the middle, only registers that something still reads have to be right.
            let shape = Shape::new(entry & LS_MASK & !3, c, true, &[], None);
            let needed = shape.live_at(s.pc, &shape.live());
            if let Err(e) = compare(b, c, s, ls, needed) {
                let code: Vec<_> = region
                    .source
                    .iter()
                    .flat_map(|(at, d)| {
                        let line = |(n, w): (usize, &[u8])| {
                            let w = u32::from_be_bytes(w.try_into().unwrap());
                            format!("{:5x} {w:08x} {}", at + n as u32 * 4, mech_spu::decode(w).unwrap_or("?"))
                        };
                        d.chunks_exact(4).enumerate().map(line).collect::<Vec<_>>()
                    })
                    .collect();
                return Err(anyhow!("region {entry:#x} left to {:#x}: {e}\n{}", s.pc, code.join("\n")));
            }
        }
        let how = r & 3;
        if r & !(LS_MASK & !3) == NO_NUMBER {
            if l.no_number(s.pc) {
                region.no_numbers.store(true, Ordering::Relaxed);
                l.doubts.fetch_add(1, Ordering::Relaxed);
            }
            // To the end of the block, or the next region would meet the same number.
            let mut goes_on = true;
            for _ in 0..MOST {
                let next = s.pc.wrapping_add(4) & LS_MASK;
                goes_on = interp::step(s, ls, env).is_some();
                if !goes_on || s.pc != next {
                    break;
                }
            }
            if goes_on {
                continue;
            }
            break;
        }
        if how == SURPRISE {
            // The last one that is needed to doubt it, and any after that.
            if region.surprises.fetch_add(1, Ordering::Relaxed) + 1 >= SURPRISES {
                l.doubts.fetch_add(1, Ordering::Relaxed);
            }
        }
        if how == ENDED || (how & INTERPRET != 0 && interp::step(s, ls, env).is_none()) {
            break;
        }
    }
    Ok(())
}

/// Every channel that does more than keep a value ends the program.
struct Nothing;
impl Environment for Nothing {
    fn read_channel(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> Option<u32> {
        None
    }
    fn write_channel(&mut self, _: &mut Registers, _: &mut LocalStore, channel: u32, _: u32) -> Option<()> {
        SLOTS.contains(&channel).then_some(())
    }
    fn channel_count(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> u32 {
        // Programs that wait for something go on.
        1
    }
    fn stop(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> Option<()> {
        None
    }
    fn fail(&mut self, _: &Registers, _: u32, _: &str) {}
}

/// Runs the interpreter from the state before a region until it is where the region left, and compares memory and the
/// registers that are `needed`.
fn compare(b: &mut Registers, c: &mut LocalStore, s: &Registers, ls: &mut LocalStore, needed: u128) -> Result<()> {
    // The time that came closest says most about what is wrong.
    let (mut wrong, mut least) = ("never got there".to_string(), usize::MAX);
    for n in 0..50_000_000 {
        if b.pc == s.pc && (n > 0 || b.r == s.r) {
            let differs = (0..128).filter(|r| needed >> r & 1 != 0 && b.r[*r] != s.r[*r]);
            let list: Vec<_> = differs.map(|r| format!("r{r} {:032x} is {:032x}", b.r[r], s.r[r])).collect();
            let place = c.all().iter().zip(ls.all().iter()).position(|(a, b)| a != b);
            if list.is_empty() && place.is_none() {
                return Ok(());
            }
            if list.len() < least {
                least = list.len();
                wrong = format!("after {n} instructions {}; memory differs from {place:x?}", list.join(", "));
            }
        }
        if interp::step(b, c, &mut Nothing).is_none() {
            break;
        }
    }
    Err(anyhow!("{wrong}"))
}

/// So many registers at most are handed on in a loop.
const CARRIED: usize = 12;
/// A loop, and what it does with registers.
struct Loop {
    start: u32,
    body: BTreeSet<u32>,
    written: u128,
    /// Registers that it reads and never writes.
    fixed: u128,
    /// Registers that one round hands to the next. These stay in host registers where ways meet inside the loop; all
    /// that is made from them would otherwise wait for memory in every round.
    carried: Vec<usize>,
}

/// How control leaves an instruction.
enum Flow {
    Next,
    /// Only this target.
    To(u32),
    /// This target or the next instruction.
    Either(u32),
    /// A function, which comes back to the next instruction if it does what functions do.
    Call(u32),
    /// Through a register: out of the region, or back to a call in it.
    Back,
    /// Leaves the region: what the interpreter does, and other computed branches.
    Out,
}
/// `pure` regions leave channels to the interpreter, so that nothing outside changes while they run.
fn flow(pc: u32, w: u32, pure: bool) -> Flow {
    use Op::*;
    let near = pc.wrapping_add((i16(w) as u32) << 2) & LS_MASK;
    match operation(w) {
        None => Flow::Out,
        Some(op) => match op {
            Br => Flow::To(near),
            Bra => Flow::To((i16(w) as u32) << 2 & LS_MASK),
            Brz | Brnz | Brhz | Brhnz => Flow::Either(near),
            Brsl => Flow::Call(near),
            Brasl => Flow::Call((i16(w) as u32) << 2 & LS_MASK),
            Bi => Flow::Back,
            Bisl | Bisled | Iret => Flow::Out,
            Stop | Stopd | Mfspr | Mtspr | Dfceq | Dfcgt | Dfcmeq | Dfcmgt | Dftsv => Flow::Out,
            Rdch | Wrch | Rchcnt if pure => Flow::Out,
            _ => Flow::Next,
        },
    }
}

/// Registers an instruction may read.
fn reads(w: u32) -> impl Iterator<Item = usize> {
    use Op::*;
    let op = operation(w);
    // A target that is also a source.
    let target = matches!(
        op,
        Some(
            Selb | Shufb
                | Mpya
                | Fnms
                | Fma
                | Fms
                | Dfma
                | Dfms
                | Dfnms
                | Dfnma
                | Addx
                | Sfx
                | Cgx
                | Bgx
                | Mpyhha
                | Mpyhhau
                | Iohl
                | Stqd
                | Stqx
                | Stqa
                | Stqr
                | Wrch
                | Mtspr
                | Brz
                | Brnz
                | Brhz
                | Brhnz
                | Biz
                | Binz
                | Bihz
                | Bihnz
        )
    );
    // Forms with an immediate where others have registers.
    let (a, b) = match op {
        Some(Il | Ilh | Ilhu | Ila | Iohl | Lqa | Lqr | Stqa | Stqr | Fsmbi | Br | Bra | Brsl | Brasl) => {
            (false, false)
        }
        Some(Brz | Brnz | Brhz | Brhnz | Hbr | Hbra | Hbrr | Nop | Lnop | Sync | Dsync) => (false, false),
        Some(Stop | Stopd | Rdch | Wrch | Rchcnt) => (false, false),
        Some(Ori | Orhi | Orbi | Sfi | Sfhi | Andi | Andhi | Andbi | Ai | Ahi | Stqd | Lqd | Xori | Xorhi | Xorbi) => {
            (true, false)
        }
        Some(Cgti | Cgthi | Cgtbi | Hgti | Clgti | Clgthi | Clgtbi | Hlgti | Mpyi | Mpyui | Ceqi | Ceqhi | Ceqbi) => {
            (true, false)
        }
        _ => (true, true),
    };
    [(a, ra(w)), (b, rb(w)), (target, rt(w))].into_iter().filter(|r| r.0).map(|r| r.1)
}
/// The power of two that a conversion to integers multiplies with. `None` if the host has no such number.
fn to_integer(w: u32) -> Option<i32> {
    Some(173 - i8(w) as i32).filter(|n| (-126..=127).contains(n))
}
/// Calculations with singles whose result is no number if an operand is none.
fn is_arithmetic(w: u32) -> bool {
    use Op::*;
    matches!(operation(w), Some(Fa | Fs | Fm | Fma | Fms | Fnms))
}
/// A power of two with an exponent from -126 to 127. `powi` may call a function of the system, which is not exact when
/// the host rounds towards zero, as it does while regions are made for a running program.
fn power(n: i32) -> f32 {
    assert!((-126..=127).contains(&n));
    f32::from_bits(((n + 127) as u32) << 23)
}
/// Whether a program may leave the region in the middle of a block here, for channels, computed branches and what the
/// interpreter does.
fn may_leave(w: u32) -> bool {
    use Op::*;
    match operation(w) {
        None => true,
        Some(Rdch | Rchcnt | Heq | Heqi | Hgt | Hgti | Hlgt | Hlgti | Biz | Binz | Bihz | Bihnz) => true,
        Some(Frds | Dfa | Dfs | Dfm | Dfma | Dfms | Dfnms | Dfnma) => true,
        Some(Cflts | Cfltu) => to_integer(w).is_none(),
        Some(Wrch) => !SLOTS.contains(&(ra(w) as u32)),
        _ => false,
    }
}
/// The register an instruction may write.
fn writes(w: u32) -> Option<usize> {
    use Op::*;
    match operation(w)? {
        Selb | Shufb | Mpya | Fnms | Fma | Fms => Some(rt4(w)),
        Stqd | Stqx | Stqa | Stqr | Brz | Brnz | Brhz | Brhnz | Br | Bra | Bi | Biz | Binz | Bihz | Bihnz | Iret => {
            None
        }
        Heq | Heqi | Hgt | Hgti | Hlgt | Hlgti | Hbr | Hbra | Hbrr | Nop | Lnop | Sync | Dsync | Wrch | Stop => None,
        Fscrwr | Mtspr | Stopd => None,
        _ => Some(rt(w)),
    }
}

/// Basic blocks: start, words, and where they go on.
struct Shape {
    pure: bool,
    blocks: BTreeMap<u32, Vec<u32>>,
    /// Where a function may go back to, by the address of its last instruction.
    returns: BTreeMap<u32, BTreeSet<u32>>,
    /// Instructions that have to be there although none of them is translated.
    others: BTreeMap<u32, u32>,
}
impl Shape {
    fn new(entry: u32, ls: &LocalStore, pure: bool, places: &[Place], only: Option<&[(u32, u32)]>) -> Shape {
        let bytes = |at: u32, len: u32| (at + len <= LS_SIZE).then(|| &*ls.bytes(at, len));
        let place = |pc: u32| places.iter().find(|p| !pure && p.is_at(pc, bytes));
        let areas = place(entry).into_iter().flat_map(|p| p.areas(entry).flatten());
        let others = areas.flat_map(|(at, len)| (at..at + len).step_by(4)).map(|at| (at, ls.word(at))).collect();
        let mut words: BTreeMap<u32, u32> = BTreeMap::new();
        let mut starts = BTreeSet::from([entry]);
        let mut todo = vec![entry];
        while let Some(mut pc) = todo.pop() {
            // Regions end before a place, so that whoever takes over there gets to see it.
            let there = |pc: u32| only.is_none_or(|o| o.iter().any(|(at, len)| (*at..at + len).contains(&pc)));
            let taken = |pc: u32| pc != entry && (place(pc).is_some() || !there(pc));
            while !taken(pc) && words.len() < MOST && !words.contains_key(&pc) {
                let w = ls.word(pc);
                words.insert(pc, w);
                let next = pc + 4 & LS_MASK;
                match flow(pc, w, pure) {
                    Flow::Next if next != 0 => {
                        // After a conditional exit through a register the next instruction is not a target.
                        pc = next;
                        continue;
                    }
                    Flow::To(t) => {
                        starts.insert(t);
                        todo.push(t);
                    }
                    Flow::Either(t) | Flow::Call(t) => {
                        starts.extend([t, next]);
                        // The near path first, so that the limit cuts far code.
                        todo.push(t);
                        todo.push(next);
                    }
                    _ => {}
                }
                break;
            }
        }
        let mut blocks = BTreeMap::new();
        for &s in starts.iter().filter(|s| words.contains_key(s)) {
            let mut block = Vec::new();
            let mut pc = s;
            while let Some(w) = words.get(&pc) {
                block.push(*w);
                pc += 4;
                if !matches!(flow(pc - 4, *w, pure), Flow::Next) || starts.contains(&pc) {
                    break;
                }
            }
            blocks.insert(s, block);
        }
        let mut shape = Shape { pure, blocks, returns: BTreeMap::new(), others };
        shape.returns = shape.returns();
        // What follows a call is only of use if the function comes back inside the region.
        let mut seen = BTreeSet::from([entry]);
        let mut todo = vec![entry];
        while let Some(k) = todo.pop() {
            todo.extend(shape.next(k).into_iter().filter(|n| seen.insert(*n)));
        }
        shape.blocks.retain(|k, _| seen.contains(k));
        shape
    }

    /// The last instruction of a block, with its address.
    fn last(&self, start: u32) -> (u32, u32) {
        let b = &self.blocks[&start];
        (start + (b.len() as u32 - 1) * 4, *b.last().unwrap())
    }
    /// Follows every function that is called, past the calls in it, to where it returns.
    fn returns(&self) -> BTreeMap<u32, BTreeSet<u32>> {
        let mut calls: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
        for start in self.blocks.keys() {
            let (pc, w) = self.last(*start);
            if let Flow::Call(t) = flow(pc, w, self.pure) {
                let back = pc + 4 & LS_MASK;
                if self.blocks.contains_key(&t) && self.blocks.contains_key(&back) {
                    calls.entry(t).or_default().insert(back);
                }
            }
        }
        let mut returns: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
        for (function, sites) in &calls {
            let mut seen = BTreeSet::from([*function]);
            let mut todo = vec![*function];
            while let Some(k) = todo.pop() {
                let (pc, w) = self.last(k);
                let next = pc + 4 & LS_MASK;
                let on = match flow(pc, w, self.pure) {
                    Flow::Next | Flow::Call(_) => vec![next],
                    Flow::To(t) => vec![t],
                    Flow::Either(t) => vec![t, next],
                    Flow::Back => {
                        returns.entry(pc).or_default().extend(sites);
                        vec![]
                    }
                    Flow::Out => vec![],
                };
                todo.extend(on.into_iter().filter(|t| self.blocks.contains_key(t) && seen.insert(*t)));
            }
        }
        returns.retain(|_, sites| sites.len() <= MOST_RETURNS);
        returns
    }

    /// Blocks of this region that a block goes to.
    fn next(&self, start: u32) -> Vec<u32> {
        let (last, w) = self.last(start);
        let mut v = match flow(last, w, self.pure) {
            Flow::Next => vec![last + 4],
            Flow::To(t) | Flow::Call(t) => vec![t],
            Flow::Back => self.returns.get(&last).into_iter().flatten().copied().collect(),
            Flow::Either(t) => vec![t, last + 4 & LS_MASK],
            Flow::Out => vec![],
        };
        v.retain(|t| self.blocks.contains_key(t));
        v
    }

    /// How many ways lead to each block.
    fn ways(&self, entry: u32) -> BTreeMap<u32, u32> {
        let mut n = BTreeMap::from([(entry, 1)]);
        for k in self.blocks.keys().flat_map(|k| self.next(*k)) {
            *n.entry(k).or_default() += 1;
        }
        n
    }

    /// Loops with a single way in, the smallest first.
    fn loops(&self, entry: u32, live: &BTreeMap<u32, u128>) -> Vec<Loop> {
        let mut before: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for k in self.blocks.keys() {
            for n in self.next(*k) {
                before.entry(n).or_default().push(*k);
            }
        }
        let mut loops = Vec::new();
        for (start, from) in &before {
            // What comes back to the start, without going through it.
            let mut body = BTreeSet::from([*start]);
            let mut todo: Vec<u32> = from.iter().copied().filter(|f| f >= start).collect();
            while let Some(k) = todo.pop() {
                if body.insert(k) {
                    todo.extend(before.get(&k).into_iter().flatten());
                }
            }
            let outside = from.iter().filter(|f| !body.contains(f)).count() + (*start == entry) as usize;
            if outside == from.len() + (*start == entry) as usize || outside != 1 {
                continue;
            }
            if *start != entry && body.contains(&entry) {
                continue;
            }
            let (mut written, mut uses) = (0u128, [0u32; 128]);
            for w in body.iter().flat_map(|k| &self.blocks[k]) {
                written |= writes(*w).map_or(0, |r| 1 << r);
                reads(*w).for_each(|r| uses[r] += 1);
            }
            let read = (0..128).filter(|r| uses[*r] > 0).fold(0u128, |m, r| m | 1 << r) & live[start];
            let mut carried: Vec<usize> = (0..128).filter(|r| read & written & 1 << r != 0).collect();
            carried.sort_by_key(|r| std::cmp::Reverse(uses[*r]));
            carried.truncate(CARRIED);
            // Loops around calls go another way each time, so most of what is prepared for them would be for nothing.
            let calls = |k: &u32| {
                let (pc, w) = self.last(*k);
                matches!(flow(pc, w, self.pure), Flow::Call(_) | Flow::Back | Flow::Out)
            };
            if body.iter().any(calls) {
                continue;
            }
            loops.push(Loop { start: *start, body, written, fixed: read & !written, carried });
        }
        loops.sort_by_key(|l| l.body.len());
        loops
    }

    /// Registers whose value matters when a block starts: something reads them, or the program may leave the region,
    /// before they are written.
    fn live(&self) -> BTreeMap<u32, u128> {
        let mut at: BTreeMap<u32, u128> = self.blocks.keys().map(|k| (*k, 0)).collect();
        loop {
            let mut changed = false;
            for k in self.blocks.keys().rev() {
                let m = self.live_at(*k, &at);
                changed |= at.insert(*k, m) != Some(m);
            }
            if !changed {
                return at;
            }
        }
    }
    /// The same for any address, from what [`Shape::live`] found. All registers for an address outside.
    fn live_at(&self, pc: u32, live: &BTreeMap<u32, u128>) -> u128 {
        let Some((k, b)) = self.blocks.range(..=pc).next_back().filter(|(k, b)| pc < *k + b.len() as u32 * 4) else {
            return !0;
        };
        let at = |t: u32| live.get(&t).copied().unwrap_or(!0);
        let (last, w) = self.last(*k);
        let next = last + 4 & LS_MASK;
        let after = match flow(last, w, self.pure) {
            Flow::Next => at(next),
            Flow::To(t) | Flow::Call(t) => at(t),
            Flow::Either(t) => at(t) | at(next),
            Flow::Back | Flow::Out => !0,
        };
        b[(pc - k) as usize / 4..].iter().rev().fold(after, |m, w| {
            let m = m & !writes(*w).map_or(0, |r| 1 << r);
            m | if may_leave(*w) { !0 } else { reads(*w).fold(0, |m, r| m | 1 << r) }
        })
    }

    /// Follows known values through the region. `at` gives what is known when a block starts, `constants` which loads
    /// were trusted, and `assumed` what has to be true for all this when the region starts.
    fn known(&self, entry: u32, s: &Registers, ls: &LocalStore, trust: &Trust) -> Known {
        let controls = |w: &u32| (operation(*w) == Some(Op::Shufb)).then(|| rt(*w));
        let mut wanted = self.blocks.values().flatten().filter_map(controls).fold(0u128, |m, r| m | 1 << r);
        // Programs make control bytes from other control bytes.
        let made_of = |w: u32, wanted: u128| {
            let from = if operation(w) == Some(Op::Shufb) { [Some(ra(w)), Some(rb(w))] } else { [copied(w), None] };
            from.into_iter().flatten().filter(move |_| writes(w).is_some_and(|t| wanted >> t & 1 != 0))
        };
        loop {
            let more = self.blocks.values().flatten().flat_map(|w| made_of(*w, wanted)).fold(wanted, |m, r| m | 1 << r);
            if more == wanted {
                break;
            }
            wanted = more;
        }
        // Registers that may still hold what they held at the start.
        let mut fresh: BTreeMap<u32, u128> = BTreeMap::from([(entry, !0)]);
        let mut assumed = BTreeMap::new();
        let mut todo = vec![entry];
        while let Some(k) = todo.pop() {
            let mut f = fresh[&k];
            for w in &self.blocks[&k] {
                if let Some(c) = controls(w).filter(|c| f >> c & 1 != 0 && trust.register(*c, s.r[*c])) {
                    assumed.insert(c, s.r[c]);
                }
                for r in made_of(*w, wanted) {
                    if f >> r & 1 != 0 && are_controls(s.r[r]) && trust.register(r, s.r[r]) {
                        assumed.insert(r, s.r[r]);
                    }
                }
                f &= !writes(*w).map_or(0, |r| 1 << r);
            }
            for n in self.next(k) {
                let old = fresh.get(&n).copied();
                let new = old.unwrap_or(0) | f;
                if old != Some(new) {
                    fresh.insert(n, new);
                    todo.push(n);
                }
            }
        }
        let mut known = Known {
            wanted,
            trust: trust.memory,
            assumed,
            at: BTreeMap::new(),
            constants: BTreeMap::new(),
            kept: BTreeMap::new(),
            saved: BTreeMap::new(),
            restored: BTreeMap::new(),
            following: trust.memory,
            restoring: false,
        };
        self.follow(entry, ls, &mut known);
        // Once more, now that it is known what functions bring back.
        if known.trust && known.saved.values().any(Option::is_some) {
            known.restoring = true;
            known.at.clear();
            self.follow(entry, ls, &mut known);
            known.restoring = false;
        }
        known.following = false;
        known
    }
    /// Registers that a function may write.
    fn written_by(&self, function: u32) -> u128 {
        let (mut written, mut seen, mut todo) = (0, BTreeSet::new(), vec![function]);
        while let Some(k) = todo.pop() {
            let Some(b) = self.blocks.get(&k).filter(|_| seen.insert(k)) else { continue };
            written |= b.iter().filter_map(|w| writes(*w)).fold(0, |m, r| m | 1u128 << r);
            let (pc, w) = self.last(k);
            let next = pc + 4 & LS_MASK;
            match flow(pc, w, self.pure) {
                Flow::Next => todo.push(next),
                Flow::To(t) => todo.push(t),
                Flow::Call(t) | Flow::Either(t) => todo.extend([t, next]),
                Flow::Back | Flow::Out => {}
            }
        }
        written
    }
    fn follow(&self, entry: u32, ls: &LocalStore, known: &mut Known) {
        known.at.insert(entry, known.assumed.clone());
        // What all ways to a block have in common, without `kept`.
        let mut common = BTreeMap::from([(entry, known.assumed.clone())]);
        known.kept.clear();
        let mut todo = vec![entry];
        while let Some(k) = todo.pop() {
            let mut state = known.at[&k].clone();
            for (n, w) in self.blocks[&k].iter().enumerate() {
                known.step(k + n as u32 * 4, *w, &mut state, ls);
            }
            let (last, w) = self.last(k);
            let flow = flow(last, w, self.pure);
            let mut reached = Vec::new();
            for n in self.next(k) {
                let old = common.get(&n);
                let mut new = old.unwrap_or(&state).clone();
                new.retain(|r, v| state.get(r) == Some(v));
                if old != Some(&new) {
                    common.insert(n, new);
                    reached.push(n);
                }
            }
            // A function that is called from several places mixes what is known at all of them. What it does not write
            // is after the call as it was before. That is not certain, so the code looks whether it is so.
            if let Flow::Call(t) = flow
                && known.trust
            {
                let written = self.written_by(t);
                state.retain(|r, _| written >> r & 1 == 0);
                let n = last + 4 & LS_MASK;
                if known.kept.get(&n) != Some(&state) {
                    known.kept.insert(n, state);
                    reached.extend(common.contains_key(&n).then_some(n));
                }
            }
            for n in reached {
                let mut all = common[&n].clone();
                all.extend(known.kept.get(&n).into_iter().flatten());
                known.at.insert(n, all);
                todo.push(n);
            }
        }
        for (n, kept) in &mut known.kept {
            kept.retain(|r, v| common.get(n).is_some_and(|c| c.get(r) != Some(v)));
        }
    }

    /// An instruction of the region.
    fn word(&self, pc: u32) -> Option<u32> {
        let (start, words) = self.blocks.range(..=pc).next_back()?;
        words.get(((pc - start) / 4) as usize).copied()
    }
    fn source(&self) -> Vec<(u32, Box<[u8]>)> {
        let mut words = self.others.clone();
        for (at, b) in &self.blocks {
            words.extend(b.iter().enumerate().map(|(n, w)| (at + n as u32 * 4, *w)));
        }
        let mut runs: Vec<(u32, Vec<u8>)> = Vec::new();
        for (at, w) in words {
            match runs.last_mut() {
                Some((s, r)) if *s + r.len() as u32 == at => r.extend(w.to_be_bytes()),
                _ => runs.push((at, w.to_be_bytes().into())),
            }
        }
        runs.into_iter().map(|(s, r)| (s, r.into())).collect()
    }
}

/// Whether these may be control bytes of a `shufb`.
fn are_controls(v: u128) -> bool {
    v.to_le_bytes().iter().all(|b| matches!(b, 0..0x20 | 0x80..))
}
/// The register that an instruction only copies.
fn copied(w: u32) -> Option<usize> {
    match operation(w)? {
        Op::Ori if i10(w) == 0 => Some(ra(w)),
        Op::Shlqbyi | Op::Rotqbyi if i7(w) & 31 == 0 => Some(ra(w)),
        _ => None,
    }
}

/// Values of registers that are known while compiling.
struct Known {
    /// Registers whose values help.
    wanted: u128,
    /// Whether to trust constants in memory.
    trust: bool,
    assumed: BTreeMap<usize, u128>,
    at: BTreeMap<u32, BTreeMap<usize, u128>>,
    /// By the address of the load: where it loads from, and what.
    constants: BTreeMap<u32, (u32, u128)>,
    /// By the address a function returns to: what it should have left as it was. The code looks whether it did.
    kept: BTreeMap<u32, BTreeMap<usize, u128>>,
    /// What functions put on the stack to bring it back when they return. `None` if it was not always the same.
    saved: BTreeMap<usize, Option<u128>>,
    /// By the address of the load: what they should bring back. The code looks whether they do.
    restored: BTreeMap<u32, u128>,
    /// Whether the region is still being followed, and whether that is to add to `restored`.
    following: bool,
    restoring: bool,
}
impl Known {
    /// Takes an instruction into account.
    fn step(&mut self, pc: u32, w: u32, state: &mut BTreeMap<usize, u128>, ls: &LocalStore) {
        use Op::*;
        const STACK: usize = 1;
        if operation(w) == Some(Stqd) && ra(w) == STACK && self.following && !self.restoring {
            let v = state.get(&rt(w)).copied();
            let old = self.saved.entry(rt(w)).or_insert(v);
            if *old != v {
                *old = None;
            }
        }
        let Some(to) = writes(w) else { return };
        let words = |v: u32| v as u128 * 0x1_0000_0001_0000_0001_0000_0001;
        let v = match operation(w) {
            _ if self.wanted >> to & 1 == 0 => None,
            Some(Il) => Some(words(i16(w) as u32)),
            Some(Ilhu) => Some(words((i16(w) as u32) << 16)),
            Some(Ilh) => Some(words((i16(w) as u32 & 0xffff) * 0x1_0001)),
            Some(Ila) => Some(words(i18(w))),
            Some(Iohl) => state.get(&to).map(|v| v | words(i16(w) as u32 & 0xffff)),
            Some(op @ (Lqr | Lqa)) if self.trust => {
                let from = if op == Lqa { 0 } else { pc };
                let from = from.wrapping_add((i16(w) as u32) << 2) & LS_MASK & !15;
                // The same register may hold other things at other times. This tells most of them from control bytes.
                let v = Some(ls.quad(from)).filter(|v| are_controls(*v));
                v.map(|v| self.constants.entry(pc).or_insert((from, v)).1)
            }
            Some(Shufb) => match [ra(w), rb(w), rt(w)].map(|r| state.get(&r)) {
                [Some(a), Some(b), Some(c)] => Some(interp::shuffle(*a, *b, *c)),
                _ => None,
            },
            Some(Lqd) if ra(w) == STACK => {
                // Until everything is known, as if it were so. It nearly always is.
                let v = self.saved.get(&to).copied().flatten().filter(|_| self.following);
                if let Some(v) = v.filter(|_| self.restoring) {
                    self.restored.insert(pc, v);
                }
                v.or_else(|| self.restored.get(&pc).copied())
            }
            _ => copied(w).and_then(|r| state.get(&r).copied()),
        };
        match v {
            Some(v) => state.insert(to, v),
            None => state.remove(&to),
        };
    }
}

/// `insertion` of the interpreter for every size and position, in host order.
static INSERTIONS: [[u128; 16]; 4] = {
    let mut t = [[0u128; 16]; 4];
    let mut size = 0;
    while size < 4 {
        let bytes = 1usize << size;
        let mut at = 0;
        while at < 16 {
            let mut v = 0x1011_1213_1415_1617_1819_1a1b_1c1d_1e1fu128;
            let place = at & !(bytes - 1);
            let mut i = 0;
            while i < bytes {
                let shift = 120 - 8 * (place + i);
                let slot = if bytes < 4 { i + 4 - bytes } else { i };
                v = v & !(0xff << shift) | (slot as u128) << shift;
                i += 1;
            }
            t[size][at] = v;
            at += 1;
        }
        size += 1;
    }
    t
};

impl Compiler {
    fn compile(
        &mut self,
        pure: bool,
        entry: u32,
        s: &Registers,
        ls: &LocalStore,
        calls: &Calls,
        trust: &Trust,
    ) -> Result<Made> {
        let shape = Shape::new(entry, ls, pure, calls.places, trust.only.as_deref());
        let known = shape.known(entry, s, ls, trust);
        let assumed = known.assumed.iter().map(|(n, v)| (*n, *v)).collect();
        let constants = known.constants.values().copied().collect::<BTreeSet<_>>().into_iter().collect();
        let what = Description { pc: entry, assumed, constants, source: shape.source() };
        let pointer = self.isa.pointer_type();
        self.ctx.clear();
        let mut sig = Signature::new(cranelift_codegen::isa::CallConv::SystemV);
        sig.params = vec![AbiParam::new(pointer); 4];
        sig.returns = vec![AbiParam::new(I32)];
        self.ctx.func = ir::Function::with_name_signature(UserFuncName::user(0, entry), sig);
        let mut b = FunctionBuilder::new(&mut self.ctx.func, &mut self.builder);
        let first = b.create_block();
        b.append_block_params_for_function_params(first);
        b.switch_to_block(first);
        let p = b.block_params(first).to_vec();
        let blocks: BTreeMap<u32, Block> = shape.blocks.keys().map(|k| (*k, b.create_block())).collect();
        let live = shape.live();
        let ways = shape.ways(entry);
        let loops = shape.loops(entry, &live);
        let mut meets = BTreeMap::new();
        for k in shape.blocks.keys().filter(|k| ways[k] > 1) {
            let inner = loops.iter().position(|l| l.body.contains(k));
            let carried = inner.map_or(&[][..], |l| &loops[l].carried);
            let carried: Vec<usize> = carried.iter().copied().filter(|r| live[k] >> r & 1 != 0).collect();
            for _ in &carried {
                b.append_block_param(blocks[k], I32X4);
            }
            meets.insert(*k, Meet { inner, carried, reached: false });
        }
        let mut t = Translate {
            conv: self.isa.default_call_conv(),
            pointer,
            b,
            p,
            blocks,
            live,
            meets,
            fixed: vec![State::default(); loops.len()],
            ways_in: vec![None; loops.len()],
            around: None,
            clock: 0,
            loops,
            now: State::default(),
            at: u32::MAX,
            starts: BTreeMap::new(),
            calls,
            pure,
            ls,
            state: BTreeMap::new(),
            known,
            numbers: trust.numbers,
            not_here: &trust.not_here,
            guesses: false,
            back: None,
            guessed: Vec::new(),
            open: BTreeSet::new(),
            returns: shape.returns.clone(),
            shape: &shape,
            names: BTreeMap::new(),
            uses: BTreeMap::new(),
        };
        t.enter(entry, None);
        while let Some((start, state)) = t.starts.pop_first() {
            t.b.switch_to_block(t.blocks[&start]);
            t.now = state;
            t.state = t.known.at.get(&start).cloned().unwrap_or_default();
            t.around = t.loops.iter().rposition(|l| l.body.contains(&start));
            t.block(start, &shape.blocks[&start]);
        }
        t.b.seal_all_blocks();
        let registers = t.p[0];
        let uses = std::mem::take(&mut t.uses).into_iter().collect();
        t.b.finalize(self.isa.frontend_config());
        order::arrange(&mut self.ctx.func, registers);
        self.ctx
            .compile(&*self.isa, &mut ControlPlane::default())
            .map_err(|e| anyhow!("SPU code at {entry:#x}: {:?}", e.inner))?;
        let code = self.ctx.compiled_code().unwrap();
        let mut links = Vec::new();
        for r in code.buffer.relocs() {
            let RelocTarget::ExternalName(ir::ExternalName::User(n)) = &r.target else {
                bail!("SPU code at {entry:#x} needs {:?}", r.target);
            };
            ensure!(r.kind == Reloc::Abs8 && r.addend == 0, "SPU code at {entry:#x}: relocation {:?}", r.kind);
            links.push((r.offset, self.ctx.func.params.user_named_funcs()[*n].index));
        }
        let lines = code.buffer.get_srclocs_sorted().iter().map(|l| (l.start, l.loc.as_abs().bits()));
        let lines = lines.filter(|l| l.1 < LS_SIZE).collect();
        Ok(Made { what, lines, links, uses, code: code.code_buffer().to_vec() })
    }
}

/// Where a number for an address comes from: a value and what is added to it, or only a number.
type Origin = (Option<Value>, i32);

/// What is known between two instructions.
///
/// Registers stay at their place in memory. A block loads what it reads and writes back what others need. A block with
/// only one way to it goes on with what the block before it knew.
///
/// An SPU has eight times as many registers as the host. A value that is held for long goes to the stack and comes back
/// from there, and if it is not in memory yet, every way out of the region needs code to bring it there. So a value goes
/// to memory as soon as it is certain that somebody needs it, and is not held if nothing near reads it. Only loops keep
/// all of it until paths meet, as most of what they write is written again in the next round.
#[derive(Clone)]
struct State {
    /// Registers that a host value holds.
    held: [Option<Value>; 128],
    /// The first word of registers.
    first: [Option<Origin>; 128],
    /// Registers with a float result that may be a negative zero, which the SPU does not have.
    loose: u128,
    /// Registers known to hold only what the host sees as ordinary numbers.
    finite: u128,
    /// Registers whose bytes are all below 32: controls that only choose bytes of the two sources.
    plain: u128,
    /// Registers that memory does not have yet.
    dirty: u128,
    /// Stores that are not marked yet: first and last address, from the same origin.
    marks: Vec<(Option<Value>, i32, i32)>,
    /// Host addresses of quadwords, by the origin of the address and an offset below 16.
    places: BTreeMap<(Value, i32), Value>,
    /// What [`Translate::f`] made of a value.
    singles: BTreeMap<Value, Value>,
    /// Sums of two words.
    sums: BTreeMap<(Value, Value), Value>,
    /// Constants that were loaded on the way into a loop.
    constants: BTreeMap<u128, Value>,
    /// When each register was last used, by [`Translate::clock`].
    used: [u32; 128],
}
impl Default for State {
    fn default() -> State {
        State {
            held: [None; 128],
            first: [None; 128],
            loose: 0,
            finite: 0,
            plain: 0,
            dirty: 0,
            marks: Vec::new(),
            places: BTreeMap::new(),
            sums: BTreeMap::new(),
            singles: BTreeMap::new(),
            constants: BTreeMap::new(),
            used: [0; 128],
        }
    }
}
impl State {
    /// What stays true after some registers are written, and all is in memory that has to be.
    fn without(&self, written: u128) -> State {
        let mut s = State {
            loose: self.loose & !written,
            finite: self.finite & !written,
            plain: self.plain & !written,
            places: self.places.clone(),
            sums: self.sums.clone(),
            singles: self.singles.clone(),
            ..Default::default()
        };
        for n in (0..128).filter(|n| written >> n & 1 == 0) {
            (s.held[n], s.first[n]) = (self.held[n], self.first[n]);
        }
        s
    }
}

/// A place where several ways meet.
struct Meet {
    /// The innermost loop around it.
    inner: Option<usize>,
    /// Registers that arrive in host registers, as parameters of the block.
    carried: Vec<usize>,
    reached: bool,
}

struct Translate<'a> {
    b: FunctionBuilder<'a>,
    conv: cranelift_codegen::isa::CallConv,
    pointer: Type,
    /// Registers, local store, machine, end flag.
    p: Vec<Value>,
    blocks: BTreeMap<u32, Block>,
    /// See [`Shape::live`].
    live: BTreeMap<u32, u128>,
    /// Blocks with several ways to them.
    meets: BTreeMap<u32, Meet>,
    loops: Vec<Loop>,
    /// For each loop, what is known all the time inside it.
    fixed: Vec<State>,
    /// The jump into each loop.
    ways_in: Vec<Option<ir::Inst>>,
    /// The outermost loop around the current block.
    around: Option<usize>,
    now: State,
    /// Instructions translated so far.
    clock: u32,
    /// The current instruction, or no address on the way into the region.
    at: u32,
    /// Blocks that are reached and not translated yet, with what is known there.
    starts: BTreeMap<u32, State>,
    calls: &'a Calls,
    pure: bool,
    ls: &'a LocalStore,
    known: Known,
    /// See [`Shape::returns`].
    returns: BTreeMap<u32, BTreeSet<u32>>,
    /// Registers whose value is known at this point.
    state: BTreeMap<usize, u128>,
    /// Whether to trust singles, in the whole region and in this block.
    numbers: bool,
    not_here: &'a BTreeSet<u32>,
    shape: &'a Shape,
    guesses: bool,
    /// Where to go back to if a guess was wrong, with the state there.
    back: Option<(u32, Box<State>)>,
    /// What was taken for numbers since then, and the results that show whether all of it was.
    guessed: Vec<Value>,
    open: BTreeSet<Value>,
    /// Host addresses that the code names, and constants that it counts on. See [`made`].
    names: BTreeMap<u32, ir::GlobalValue>,
    uses: BTreeMap<u32, u128>,
}

/// So many registers stay in the host's where ways part.
const KEPT: usize = 6;
/// Host registers only hold what one of so many next instructions reads.
const NEAR: usize = 16;
const LITTLE: MemFlags = MemFlags::new().with_endianness(Endianness::Little);

impl Translate<'_> {
    fn cast(&mut self, t: Type, v: Value) -> Value {
        if self.b.func.dfg.value_type(v) == t { v } else { self.b.ins().bitcast(t, LITTLE, v) }
    }
    /// Register as lanes of a type, for anything that looks at bits.
    fn r(&mut self, t: Type, n: usize) -> Value {
        let mut v = self.raw(n);
        if self.now.loose >> n & 1 != 0 {
            self.now.loose &= !(1 << n);
            let f = self.cast(F32X4, v);
            let zero = self.splat_f(0.0);
            v = self.b.ins().fadd(f, zero);
            v = self.cast(I32X4, v);
            self.now.held[n] = Some(v);
        }
        self.cast(t, v)
    }
    /// Register as words, where a zero may be negative.
    fn raw(&mut self, n: usize) -> Value {
        self.now.used[n] = self.clock;
        if let Some(v) = self.now.held[n] {
            return v;
        }
        let v = self.b.ins().load(I32X4, MemFlags::trusted(), self.p[0], n as i32 * 16);
        self.now.held[n] = Some(v);
        v
    }
    /// Register as singles, for arithmetic, where the sign of zero does not matter. What the host would take for an
    /// infinity or not a number becomes the largest number.
    fn f(&mut self, n: usize) -> Value {
        let mut v = self.raw(n);
        if self.now.finite >> n & 1 == 0 {
            if let Some(v) = self.now.singles.get(&v) {
                return *v;
            }
            let from = v;
            let (most, least) = (self.splat(I32X4, f32::MAX.to_bits()), self.splat(I32X4, f32::MIN.to_bits()));
            v = self.cast(I32X4, v);
            v = self.b.ins().smin(v, most);
            v = self.b.ins().umin(v, least);
            v = self.cast(F32X4, v);
            self.now.singles.insert(from, v);
        }
        self.cast(F32X4, v)
    }
    /// The same, but taking for granted that it is a number to the host as well. If it is not, neither is anything that
    /// is calculated from it, which [`Translate::settle`] sees.
    fn guess(&mut self, pc: u32, n: usize) -> Value {
        let v = self.raw(n);
        self.open.remove(&v);
        if self.now.finite >> n & 1 != 0 || !self.guesses || self.now.singles.contains_key(&v) {
            return self.f(n);
        }
        if self.back.is_none() {
            self.back = Some((pc, Box::new(self.now.clone())));
        }
        self.guessed.push(v);
        self.cast(F32X4, v)
    }
    /// The result of a calculation with such numbers.
    fn set_guess(&mut self, n: usize, v: Value) {
        self.set_finite(n, v);
        if self.back.is_some() {
            self.open.insert(self.now.held[n].unwrap());
        }
    }
    /// Makes sure that all guesses were right. Has to come before anything that cannot be undone.
    fn settle(&mut self) {
        let Some((pc, before)) = self.back.take() else { return };
        let mut open: Vec<Value> = std::mem::take(&mut self.open).into_iter().collect();
        for v in &mut open {
            *v = self.cast(F32X4, *v);
        }
        // Infinities and what is not a number stay that, whatever is added.
        while open.len() > 1 {
            open = open.chunks(2).map(|c| if let [a, b] = *c { self.b.ins().fadd(a, b) } else { c[0] }).collect();
        }
        if let Some(sum) = open.pop() {
            // Zero for every number.
            let v = self.b.ins().fsub(sum, sum);
            let v = self.cast(I32X4, v);
            let bad = self.b.ins().vany_true(v);
            let (yes, no) = (self.b.create_block(), self.b.create_block());
            self.b.set_cold_block(yes);
            self.b.ins().brif(bad, yes, &[], no, &[]);
            self.b.switch_to_block(yes);
            let now = std::mem::replace(&mut self.now, *before);
            self.leave_to(pc, NO_NUMBER);
            self.now = now;
            self.b.switch_to_block(no);
        }
        for v in std::mem::take(&mut self.guessed) {
            let single = self.cast(F32X4, v);
            self.now.singles.insert(v, single);
        }
    }
    fn set(&mut self, n: usize, v: Value) {
        let v = self.cast(I32X4, v);
        self.now.held[n] = Some(v);
        self.now.used[n] = self.clock;
        self.now.first[n] = None;
        self.now.loose &= !(1 << n);
        self.now.finite &= !(1 << n);
        self.now.plain &= !(1 << n);
        self.now.dirty |= 1 << n;
    }
    /// A result in singles of numbers that [`Translate::f`] gave. Rounding towards zero never leads to an infinity, and
    /// without one there is nothing that is not a number.
    fn set_finite(&mut self, n: usize, v: Value) {
        self.set(n, v);
        self.now.loose |= 1 << n;
        self.now.finite |= 1 << n;
    }
    /// The same for a division, where infinity becomes the largest number.
    fn set_f(&mut self, n: usize, v: Value) {
        let (most, least) = (self.splat_f(f32::MAX), self.splat_f(f32::MIN));
        let c = self.b.ins().fcmp(FloatCC::LessThan, v, most);
        let v = self.pick(c, v, most);
        let c = self.b.ins().fcmp(FloatCC::LessThan, least, v);
        let v = self.pick(c, v, least);
        self.set_finite(n, v);
    }
    /// Singles as unsigned words, 0 below and all ones above. Cranelift's own instruction only works if the host rounds to
    /// the nearest.
    fn unsigned(&mut self, v: Value) -> Value {
        let (half, zero) = (self.splat_f(power(31)), self.splat_f(0.0));
        let large = self.b.ins().fcmp(FloatCC::GreaterThanOrEqual, v, half);
        let large = self.cast(I32X4, large);
        let half = self.cast(I32X4, half);
        let less = self.b.ins().band(large, half);
        let less = self.cast(F32X4, less);
        let rest = self.b.ins().fsub(v, less);
        let rest = self.b.ins().fcvt_to_sint_sat(I32X4, rest);
        let top = self.splat(I32X4, 1 << 31);
        let top = self.b.ins().band(large, top);
        let all = self.b.ins().bxor(rest, top);
        let positive = self.b.ins().fcmp(FloatCC::GreaterThan, v, zero);
        let positive = self.cast(I32X4, positive);
        self.b.ins().band(all, positive)
    }
    /// Lanes of `x` where the mask is set, else of `y`.
    fn pick(&mut self, mask: Value, x: Value, y: Value) -> Value {
        let t = self.b.func.dfg.value_type(x);
        let mask = self.cast(t, mask);
        self.b.ins().bitselect(mask, x, y)
    }
    /// A constant. It is loaded where it is used, or on the way into a loop: Cranelift would make all of them at the
    /// start of the region and spill them, which takes longer than most regions run.
    fn number(&mut self, t: Type, v: u128) -> Value {
        if let Some(n) = constant_place(v) {
            self.uses.insert(n, v);
            let (base, at) = (self.name(CONSTANTS), n as i32 * 16);
            if let Some(l) = self.around {
                let known = self.fixed[l].constants.get(&v).copied();
                let v = known.unwrap_or_else(|| {
                    let mut way_in = FuncCursor::new(self.b.func).at_inst(self.ways_in[l].unwrap());
                    let base = way_in.ins().symbol_value(self.pointer, base);
                    let x = way_in.ins().load(I32X4, MemFlags::trusted(), base, at);
                    self.fixed[l].constants.insert(v, x);
                    x
                });
                return self.cast(t, v);
            }
            let base = self.b.ins().symbol_value(self.pointer, base);
            return self.b.ins().load(t, MemFlags::trusted(), base, at);
        }
        let c = self.b.func.dfg.constants.insert(ConstantData::from(&v.to_le_bytes()[..]));
        self.b.ins().vconst(t, c)
    }
    fn splat_f(&mut self, v: f32) -> Value {
        let w = v.to_bits() as u128;
        self.number(F32X4, w | w << 32 | w << 64 | w << 96)
    }
    fn splat(&mut self, t: Type, v: u32) -> Value {
        let v = match t.lane_type() {
            I8 => (v & 0xff) * 0x0101_0101,
            I16 => (v & 0xffff) * 0x0001_0001,
            _ => v,
        } as u128;
        self.number(t, v | v << 32 | v << 64 | v << 96)
    }
    /// The word that counts, addresses and conditions come from.
    fn first(&mut self, n: usize) -> Value {
        let from = self.origin(n);
        self.sum(from)
    }
    fn origin(&mut self, n: usize) -> Origin {
        if let Some(from) = self.now.first[n] {
            return from;
        }
        let v = self.r(I32X4, n);
        let from = (Some(self.b.ins().extractlane(v, 3)), 0);
        self.now.first[n] = Some(from);
        from
    }
    fn sum(&mut self, from: Origin) -> Value {
        match from {
            (Some(v), 0) => v,
            (Some(v), n) => self.b.ins().iadd_imm_u(v, n as u32 as i64),
            (None, n) => self.constant(n as u32),
        }
    }
    fn set_link(&mut self, n: usize, pc: u32) {
        let v = self.number(I32X4, (pc as u128) << 96);
        self.set(n, v);
        self.now.first[n] = Some((None, pc as i32));
    }
    fn set_first(&mut self, n: usize, v: Value) {
        let zero = self.number(I32X4, 0);
        let v = self.b.ins().insertlane(zero, v, 3);
        self.set(n, v);
    }

    /// Lanes of `a`, then of `b`, by number.
    fn shuffle(&mut self, a: Value, b: Value, lanes: [u8; 16]) -> Value {
        let lanes = self.b.func.dfg.immediates.push(ConstantData::from(&lanes[..]));
        self.b.ins().shuffle(a, b, lanes)
    }
    fn flip(&mut self, v: Value) -> Value {
        let v = self.cast(I8X16, v);
        let order = self.number(I8X16, 0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f);
        self.b.ins().x86_pshufb(v, order)
    }
    /// The quadword at an address: a host address and an offset.
    ///
    /// Only the address that others are near to is cut to the size of the local store. What passes its end from there
    /// finds the same memory again.
    fn place(&mut self, at: Origin) -> (Value, i32) {
        let Some(from) = at.0 else {
            return (self.p[1], at.1 & (LS_MASK & !15) as i32);
        };
        // The offset without its low bits, which may carry, and without the bits that do not count.
        let low = at.1 & 15;
        let unused = LS_MASK.leading_zeros();
        let offset = at.1 - low << unused >> unused;
        if let Some(p) = self.now.places.get(&(from, low)) {
            return (*p, offset);
        }
        let at = self.sum((Some(from), low));
        let at = self.b.ins().band_imm_u(at, (LS_MASK & !15) as i64);
        let at = self.b.ins().uextend(self.pointer, at);
        let p = self.b.ins().iadd(self.p[1], at);
        self.now.places.insert((from, low), p);
        (p, offset)
    }
    fn address(&mut self, w: u32, indexed: bool) -> Origin {
        let a = self.origin(ra(w));
        if !indexed {
            return (a.0, a.1.wrapping_add(i10(w) << 4));
        }
        let b = self.origin(rb(w));
        let v = match (a.0, b.0) {
            (Some(x), Some(y)) => {
                let known = self.now.sums.get(&(x.min(y), x.max(y))).copied();
                let v = known.unwrap_or_else(|| self.b.ins().iadd(x, y));
                self.now.sums.insert((x.min(y), x.max(y)), v);
                Some(v)
            }
            (x, y) => x.or(y),
        };
        (v, a.1.wrapping_add(b.1))
    }
    fn load(&mut self, w: u32, at: Origin) {
        let (p, n) = self.place(at);
        let v = self.b.ins().load(I8X16, MemFlags::trusted(), p, n);
        let v = self.flip(v);
        self.set(rt(w), v);
    }
    fn store(&mut self, w: u32, at: Origin) {
        self.settle();
        let v = self.r(I8X16, rt(w));
        let v = self.flip(v);
        let (p, n) = self.place(at);
        self.b.ins().store(MemFlags::trusted(), v, p, n);
        // One mark says the same for all stores to nearby addresses.
        let near = NOTED as i32;
        // Only these bits of an address count.
        let unused = LS_MASK.leading_zeros();
        let (from, n) = (at.0, at.1 << unused >> unused);
        for m in self.now.marks.iter_mut().filter(|m| m.0 == from) {
            if n.wrapping_sub(m.1).unsigned_abs() < near as u32 || n.wrapping_sub(m.2).unsigned_abs() < near as u32 {
                (m.1, m.2) = (m.1.min(n), m.2.max(n));
                return;
            }
        }
        self.now.marks.push((from, n, n));
    }
    /// Marks the stores so far; see `LocalStore::mark`. Has to come before anything looks at the marks.
    fn mark(&mut self) {
        for (from, low, high) in std::mem::take(&mut self.now.marks) {
            // Two addresses in one part have no other part between them.
            let all = (low..high).step_by(NOTED as usize).chain([high]);
            for n in all {
                let at = self.sum((from, n));
                let part = self.b.ins().band_imm_u(at, LS_MASK as i64);
                let part = self.b.ins().ushr_imm_u(part, NOTED.trailing_zeros() as i64);
                let part = self.b.ins().uextend(self.pointer, part);
                let mark = self.b.ins().iadd(self.p[1], part);
                let one = self.b.ins().iconst(ir::types::I8, 1);
                self.b.ins().store(MemFlags::trusted(), one, mark, MARKS as i32);
            }
        }
    }
    fn constant(&mut self, v: u32) -> Value {
        self.b.ins().iconst(I32, v as i64)
    }

    /// Brings some of the registers in memory up to date.
    fn save(&mut self, which: u128) {
        let these = self.now.dirty & which;
        for n in (0..128).filter(|n| these >> n & 1 != 0) {
            let v = self.r(I32X4, n);
            self.b.ins().store(MemFlags::trusted(), v, self.p[0], n as i32 * 16);
        }
        self.now.dirty &= !which;
    }
    fn leave(&mut self, to: Value, needed: u128) {
        self.settle();
        self.mark();
        self.save(needed);
        self.b.ins().return_(&[to]);
    }
    fn leave_to(&mut self, pc: u32, how: u32) {
        if how != 0 {
            let block = self.b.current_block().unwrap();
            self.b.set_cold_block(block);
        }
        let v = self.constant(pc & LS_MASK | how);
        // The program goes on there, and writes the others before anything reads them. To compare, all have to be right.
        let needed = if self.pure { !0 } else { self.shape.live_at(pc & LS_MASK, &self.live) };
        self.leave(v, needed);
    }
    /// Goes to an address, inside the region if it is there. `from` is where the branch is.
    fn go(&mut self, from: u32, to: u32) {
        if !self.blocks.contains_key(&to) {
            return self.leave_to(to, 0);
        }
        self.enter(to, (to <= from).then_some(to));
    }
    /// Goes to a block of the region. `ending` is where to go on from if the group is being ended, which every loop has
    /// to look at.
    fn enter(&mut self, to: u32, ending: Option<u32>) {
        self.settle();
        if let Some((all, f)) = native::find(to, |pc| self.shape.word(pc)).filter(|n| !n.0.contains(&self.at)) {
            // The way into a loop that is written for the host as well, which finds everything in memory.
            self.mark();
            self.save(if self.pure { !0 } else { self.live[&to] });
            let (registers, store, at) = (self.p[0], self.p[1], self.constant(all.start));
            self.call(NATIVE + f as u32, &[registers, store, at], I32);
            let written = all.step_by(4).filter_map(|pc| writes(self.shape.word(pc)?)).fold(0, |m, r| m | 1u128 << r);
            self.now = self.now.without(written);
        }
        let block = self.blocks[&to];
        let mut into = None;
        let mut hand: Vec<ir::BlockArg> = Vec::new();
        if let Some(meet) = self.meets.get_mut(&to) {
            let (inner, carried) = (meet.inner, meet.carried.clone());
            let first = !std::mem::replace(&mut meet.reached, true);
            if let Some(l) = inner.filter(|l| first && self.loops[*l].start == to) {
                // The way into a loop. What is loaded here need not be loaded, nor made into other things, in each round.
                let fixed = self.loops[l].fixed;
                for n in (0..128).filter(|n| fixed >> n & 1 != 0) {
                    self.raw(n);
                }
                into = Some(l);
                self.fixed[l] = self.now.without(self.loops[l].written);
            }
            self.mark();
            let these = carried.iter().fold(0u128, |m, r| m | 1 << r);
            hand.extend(carried.iter().map(|r| ir::BlockArg::Value(self.r(I32X4, *r))));
            // What is written again before anything looks at it need not go to memory.
            self.save(self.live[&to] & !these);
            if first {
                let mut on = inner.map_or_else(State::default, |l| self.fixed[l].clone());
                on.dirty = these;
                for (r, v) in carried.iter().zip(self.b.block_params(block)) {
                    on.held[*r] = Some(*v);
                }
                self.starts.insert(to, on);
            }
        } else {
            self.starts.insert(to, self.now.clone());
        }
        if let Some(to) = ending {
            // Every loop looks whether the group is being ended.
            let end = self.b.ins().load(I8, MemFlags::new().with_notrap(), self.p[3], 0);
            let out = self.b.create_block();
            self.b.set_cold_block(out);
            let jump = self.b.ins().brif(end, out, &[], block, &hand);
            if let Some(l) = into {
                self.ways_in[l] = Some(jump);
            }
            self.b.switch_to_block(out);
            self.leave_to(to, 0);
        } else {
            let jump = self.b.ins().jump(block, &hand);
            if let Some(l) = into {
                self.ways_in[l] = Some(jump);
            }
        }
    }
    /// Forgets the host values of registers that memory has too, but for some. What was made of a value stays with it.
    fn forget(&mut self, but: u128) {
        let State { held, singles, dirty, .. } = &mut self.now;
        for n in (0..128).filter(|n| (but | *dirty) >> n & 1 == 0) {
            held[n] = held[n].filter(|v| singles.contains_key(v));
        }
    }
    /// The registers that every way on from an instruction needs, if it is the last of a block.
    fn needed_after(&self, pc: u32, w: u32) -> u128 {
        let needed = |pc: u32| self.shape.live_at(pc & LS_MASK, &self.live);
        match flow(pc, w, self.pure) {
            _ if self.pure => !0,
            Flow::Next => needed(pc + 4),
            Flow::To(t) | Flow::Call(t) => needed(t),
            Flow::Either(t) => needed(t) & needed(pc + 4),
            Flow::Back | Flow::Out => !0,
        }
    }
    /// Before two ways part: what both of them need goes to memory, and only what was used last stays in host registers.
    fn part(&mut self, pc: u32, w: u32) {
        if self.around.is_some() {
            return;
        }
        self.settle();
        self.save(self.needed_after(pc, w));
        let held = |n: &usize| self.now.dirty >> n & 1 == 0 && self.now.held[*n].is_some();
        let mut held: Vec<usize> = (0..128).filter(held).collect();
        held.sort_by_key(|n| std::cmp::Reverse(self.now.used[*n]));
        self.forget(held.iter().take(KEPT).fold(0, |m, n| m | 1 << n));
    }
    /// Splits off a path that is taken if `c` is set, and goes on where it is not. Both start with the same state.
    fn branch(&mut self, c: Value, taken: impl FnOnce(&mut Self)) {
        self.settle();
        let (yes, no) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(c, yes, &[], no, &[]);
        self.b.switch_to_block(yes);
        let before = self.now.clone();
        taken(self);
        self.now = before;
        self.b.switch_to_block(no);
    }

    fn name(&mut self, which: u32) -> ir::GlobalValue {
        if let Some(n) = self.names.get(&which) {
            return *n;
        }
        let name = self.b.func.declare_imported_user_function(ir::UserExternalName::new(0, which));
        let name = ir::ExternalName::user(name);
        let n = self.b.create_global_value(ir::GlobalValueData::Symbol {
            name,
            offset: 0.into(),
            colocated: false,
            tls: false,
        });
        self.names.insert(which, n);
        n
    }
    /// Calls the host function with this name.
    fn call(&mut self, f: u32, params: &[Value], returns: Type) -> Value {
        self.settle();
        let mut sig = Signature::new(self.conv);
        sig.params = params.iter().map(|p| AbiParam::new(self.b.func.dfg.value_type(*p))).collect();
        sig.returns = vec![AbiParam::new(returns)];
        let sig = self.b.import_signature(sig);
        let f = self.name(f);
        let f = self.b.ins().symbol_value(self.pointer, f);
        let c = self.b.ins().call_indirect(sig, f, params);
        self.b.inst_results(c)[0]
    }

    fn block(&mut self, start: u32, words: &[u32]) {
        let mut pc = start;
        // One look at the results costs as much as making numbers of a few operands.
        let here = start..start + words.len() as u32 * 4;
        self.guesses = self.numbers && self.not_here.range(here).next().is_none();
        self.guesses &= words.iter().filter(|w| is_arithmetic(**w)).count() > 2;
        if let Some(kept) = self.known.kept.get(&start).filter(|k| !k.is_empty()).cloned() {
            let mut differs = self.number(I32X4, 0);
            for (n, v) in kept {
                let (got, there) = (self.r(I32X4, n), self.number(I32X4, v));
                let d = self.b.ins().bxor(got, there);
                differs = self.b.ins().bor(differs, d);
            }
            let differs = self.b.ins().vany_true(differs);
            self.branch(differs, |s| s.leave_to(start, SURPRISE));
        }
        // Where guesses may turn out wrong, or in loops, nothing goes to memory before the end.
        let early = !self.guesses && !self.pure && self.around.is_none();
        let needed = words.last().map_or(0, |w| self.needed_after(start + words.len() as u32 * 4 - 4, *w));
        // Registers that are written after each instruction, and those that one of the next few reads.
        let mut again = vec![0u128; words.len()];
        for n in (1..words.len()).rev() {
            again[n - 1] = again[n] | writes(words[n]).map_or(0, |r| 1 << r);
        }
        let near = |n: usize| words[n..].iter().take(NEAR).flat_map(|w| reads(*w)).fold(0, |m, r| m | 1u128 << r);
        for (n, w) in words.iter().enumerate() {
            if early {
                self.forget(near(n));
            }
            self.b.set_srcloc(ir::SourceLoc::new(pc));
            self.at = pc;
            self.clock += 1;
            if self.instruction(pc, *w) {
                return;
            }
            self.known.step(pc, *w, &mut self.state, self.ls);
            if early {
                self.save(writes(*w).map_or(0, |r| 1 << r) & needed & !again[n]);
            }
            pc += 4;
        }
        self.go(pc - 4, pc & LS_MASK);
    }

    fn each(&mut self, t: Type, a: Value, b: Value, f: impl Fn(&mut Self, Value, Value) -> Value) -> Value {
        let mut out = self.number(t, 0);
        for n in 0..t.lane_count() as u8 {
            let (x, y) = (self.b.ins().extractlane(a, n), self.b.ins().extractlane(b, n));
            let v = f(self, x, y);
            out = self.b.ins().insertlane(out, v, n);
        }
        out
    }

    /// Shifts elements by register amounts, `f(value, amount)` with an amount already cut to the element's range
    /// and the condition that everything is shifted out.
    fn shift(&mut self, w: u32, t: Type, negate: bool, arithmetic: bool, left: bool) {
        let (a, b) = (self.r(t, ra(w)), self.r(t, rb(w)));
        let bits = t.lane_bits();
        let v = self.each(t, a, b, |s, x, n| {
            let n = if negate { s.b.ins().ineg(n) } else { n };
            let n = s.b.ins().band_imm_u(n, 2 * bits as i64 - 1);
            let all = s.b.ins().icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, n, bits as i64);
            if arithmetic {
                let most = s.b.ins().iconst(t.lane_type(), bits as i64 - 1);
                let n = s.b.ins().select(all, most, n);
                return s.b.ins().sshr(x, n);
            }
            let v = if left { s.b.ins().ishl(x, n) } else { s.b.ins().ushr(x, n) };
            let zero = s.b.ins().iconst(t.lane_type(), 0);
            s.b.ins().select(all, zero, v)
        });
        self.set(rt(w), v);
    }
    fn shift_by(&mut self, w: u32, t: Type, negate: bool, arithmetic: bool, left: bool) {
        let a = self.r(t, ra(w));
        let bits = t.lane_bits();
        let n = if negate { i7(w).wrapping_neg() } else { i7(w) } & (2 * bits - 1);
        let v = if arithmetic {
            self.b.ins().sshr_imm_u(a, n.min(bits - 1) as i64)
        } else if n >= bits {
            self.number(t, 0)
        } else if left {
            self.b.ins().ishl_imm_u(a, n as i64)
        } else {
            self.b.ins().ushr_imm_u(a, n as i64)
        };
        self.set(rt(w), v);
    }
    fn rotate_by(&mut self, w: u32, t: Type) {
        let a = self.r(t, ra(w));
        let bits = t.lane_bits();
        let n = i7(w) & (bits - 1);
        if n == 0 {
            return self.set(rt(w), a);
        }
        let (x, y) = (self.b.ins().ishl_imm_u(a, n as i64), self.b.ins().ushr_imm_u(a, (bits - n) as i64));
        let v = self.b.ins().bor(x, y);
        self.set(rt(w), v);
    }

    /// Moves bytes of a whole register. `n` is a count of bytes; the way they go is `left`, and `turn` brings them back.
    fn bytes(&mut self, w: u32, n: Value, left: bool, turn: bool) {
        let a = self.r(I8X16, ra(w));
        let n = self.b.ins().ireduce(I8, n);
        let n = self.b.ins().splat(I8X16, n);
        let order = self.number(I8X16, 0x0f0e_0d0c_0b0a_0908_0706_0504_0302_0100);
        let v = if left {
            // Lanes below 0 have their top bit set, which makes them zero.
            let mut at = self.b.ins().isub(order, n);
            if turn {
                let low = self.splat(I8X16, 15);
                at = self.b.ins().band(at, low);
            }
            self.b.ins().x86_pshufb(a, at)
        } else {
            let at = self.b.ins().iadd(order, n);
            self.b.ins().swizzle(a, at)
        };
        self.set(rt(w), v);
    }
    /// The same with a known count.
    fn bytes_by(&mut self, w: u32, n: u32, left: bool, turn: bool) {
        let a = self.r(I8X16, ra(w));
        let zero = self.number(I8X16, 0);
        let lanes: [u8; 16] = std::array::from_fn(|i| {
            let from = if left { i as i32 - n as i32 } else { i as i32 + n as i32 };
            if turn {
                (from & 15) as u8
            } else if (0..16).contains(&from) {
                from as u8
            } else {
                16
            }
        });
        let v = self.shuffle(a, zero, lanes);
        self.set(rt(w), v);
    }
    /// Shifts a whole register by up to 7 bits.
    fn bits(&mut self, w: u32, n: Value, left: bool, turn: bool) {
        let a = self.r(I64X2, ra(w));
        let bytes = self.cast(I8X16, a);
        let zero = self.number(I8X16, 0);
        // The half that gives its bits to the other one.
        let lanes: [u8; 16] = std::array::from_fn(|i| match (i < 8, left) {
            (false, true) => i as u8 - 8,
            (true, false) => i as u8 + 8,
            (true, true) if turn => i as u8 + 8,
            _ => 16,
        });
        let other = self.shuffle(bytes, zero, lanes);
        let other = self.cast(I64X2, other);
        let seven = self.b.ins().iconst(I32, 63);
        let rest = self.b.ins().isub(seven, n);
        let v = if left {
            let v = self.b.ins().ishl(a, n);
            let o = self.b.ins().ushr_imm_u(other, 1);
            let o = self.b.ins().ushr(o, rest);
            self.b.ins().bor(v, o)
        } else {
            let v = self.b.ins().ushr(a, n);
            let o = self.b.ins().ishl_imm_u(other, 1);
            let o = self.b.ins().ishl(o, rest);
            self.b.ins().bor(v, o)
        };
        self.set(rt(w), v);
    }

    fn insertion(&mut self, w: u32, size: usize, indexed: bool) {
        let a = self.origin(ra(w));
        let at = if indexed {
            let (a, b) = (self.sum(a), self.first(rb(w)));
            self.b.ins().iadd(a, b)
        } else {
            self.sum((a.0, a.1.wrapping_add(i7(w) as i32)))
        };
        let at = self.b.ins().band_imm_u(at, 15);
        let at = self.b.ins().ishl_imm_u(at, 4);
        let at = self.b.ins().uextend(self.pointer, at);
        let table = self.name(INSERTION + size as u32);
        let table = self.b.ins().symbol_value(self.pointer, table);
        let p = self.b.ins().iadd(table, at);
        let v = self.b.ins().load(I32X4, MemFlags::trusted().with_readonly(true), p, 0);
        self.set(rt(w), v);
        self.now.plain |= 1 << rt(w);
    }

    /// Loads what the code after it relies on, or leaves before the load if something else is there.
    fn load_known(&mut self, pc: u32, n: usize, at: Origin, v: u128) {
        let (p, off) = self.place(at);
        let got = self.b.ins().load(I32X4, MemFlags::trusted(), p, off);
        let there = self.number(I32X4, v.swap_bytes());
        let differs = self.b.ins().bxor(got, there);
        let differs = self.b.ins().vany_true(differs);
        self.branch(differs, |s| s.leave_to(pc, SURPRISE));
        let v = self.number(I32X4, v);
        self.set(n, v);
    }

    /// With known control bytes.
    fn shufb_by(&mut self, w: u32, control: u128) {
        let control = control.to_le_bytes();
        let from = |c: u8| (c < 0x80).then_some(c & 31);
        let (one, two) = (
            control.iter().any(|c| from(*c).is_some_and(|c| c < 16)),
            control.iter().any(|c| from(*c).is_some_and(|c| c > 15)),
        );
        // Whole words keep their number, and what is known about it.
        let moves = |c: &[u8]| c[3].is_multiple_of(4) && c[3] < 0x80 && (0..4).all(|n| c[n] == c[3] + 3 - n as u8);
        let zeros = |c: &[u8]| c.iter().all(|c| c >> 6 == 2);
        let words = control.chunks_exact(4).all(|c| moves(c) || zeros(c));
        let sources = [(ra(w), one), (rb(w), two)].into_iter().filter(|s| s.1).map(|s| s.0);
        let (mut finite, mut loose) = (words, false);
        for n in sources {
            finite &= self.now.finite >> n & 1 != 0;
            loose |= self.now.loose >> n & 1 != 0;
        }
        let get = |s: &mut Self, n: usize| {
            let v = if finite { s.raw(n) } else { s.r(I32X4, n) };
            s.cast(I8X16, v)
        };
        // A register that no byte comes from does not matter.
        let a = if one { get(self, ra(w)) } else { get(self, rb(w)) };
        let b = if two { get(self, rb(w)) } else { a };
        let v = if control.iter().all(|c| *c < 0x80) {
            let (one, two) = if one { (0, 16) } else { (16, 0) };
            let lane = |c: u8| 15 - (c & 15) + if c & 16 == 0 { one } else { two };
            self.shuffle(a, b, control.map(lane))
        } else {
            // The host's shuffle gives 0 for lane numbers with the highest bit set.
            let pick =
                |second: u8| control.map(|c| if c < 0x80 && c >> 4 & 1 == second { 15 - (c & 15) } else { 0x80 });
            let fixed = control.map(|c| match c {
                0..0xc0 => 0,
                0xc0..0xe0 => 0xff,
                _ => 0x80,
            });
            let mut parts = Vec::new();
            for (used, from, second) in [(one, a, 0), (two, b, 1)] {
                if used {
                    let lanes = self.number(I8X16, u128::from_le_bytes(pick(second)));
                    parts.push(self.b.ins().x86_pshufb(from, lanes));
                }
            }
            if parts.is_empty() || fixed != [0; 16] {
                parts.push(self.number(I8X16, u128::from_le_bytes(fixed)));
            }
            let first = parts[0];
            parts[1..].iter().fold(first, |v, p| self.b.ins().bor(v, *p))
        };
        self.set(rt4(w), v);
        if finite {
            self.now.finite |= 1 << rt4(w);
            if loose {
                self.now.loose |= 1 << rt4(w);
            }
        }
    }

    fn shufb(&mut self, w: u32) {
        if let Some(c) = self.state.get(&rt(w)).copied() {
            if let [Some(a), Some(b)] = [ra(w), rb(w)].map(|r| self.state.get(&r)) {
                let v = self.number(I32X4, interp::shuffle(*a, *b, c));
                return self.set(rt4(w), v);
            }
            return self.shufb_by(w, c);
        }
        let (a, b, c) = (self.r(I8X16, ra(w)), self.r(I8X16, rb(w)), self.r(I8X16, rt(w)));
        // Byte n of a register is lane 15 - n. The host's shuffle gives 0 for controls with the highest bit set.
        let low = self.splat(I8X16, 15);
        let at = self.b.ins().bxor(low, c);
        let (x, y) = (self.b.ins().x86_pshufb(a, at), self.b.ins().x86_pshufb(b, at));
        let halves = self.cast(I16X8, c);
        // Bit 4, which chooses the register, becomes the highest bit.
        let second = self.b.ins().ishl_imm_u(halves, 3);
        let second = self.cast(I8X16, second);
        let v = self.b.ins().blendv(second, y, x);
        if self.now.plain >> rt(w) & 1 != 0 {
            return self.set(rt4(w), v);
        }
        // Control bytes from 0x80 on stand for 0, 0xff or 0x80.
        let kind = self.b.ins().ushr_imm_u(halves, 4);
        let kind = self.cast(I8X16, kind);
        let kind = self.b.ins().band(kind, low);
        let table = self.number(I8X16, 0x8080_ffffu128 << 96);
        let fixed = self.b.ins().x86_pshufb(table, kind);
        let v = self.b.ins().bor(v, fixed);
        self.set(rt4(w), v);
    }

    fn compare(&mut self, w: u32, t: Type, cc: IntCC, by: bool) {
        let a = self.r(t, ra(w));
        let b = if by { self.splat(t, i10(w) as u32) } else { self.r(t, rb(w)) };
        let v = self.b.ins().icmp(cc, a, b);
        self.set(rt(w), v);
    }
    /// 1 where a mask is set.
    fn ones(&mut self, mask: Value) -> Value {
        let mask = self.cast(I32X4, mask);
        self.b.ins().ushr_imm_u(mask, 31)
    }
    /// Carry of a sum with the carry bits in the target.
    fn carry(&mut self, w: u32, a: Value, b: Value) {
        let c = self.r(I32X4, rt(w));
        let one = self.splat(I32X4, 1);
        let c = self.b.ins().band(c, one);
        let s = self.b.ins().iadd(a, b);
        let c1 = self.b.ins().icmp(IntCC::UnsignedLessThan, s, a);
        let s2 = self.b.ins().iadd(s, c);
        let c2 = self.b.ins().icmp(IntCC::UnsignedLessThan, s2, s);
        let c = self.b.ins().bor(c1, c2);
        let v = self.ones(c);
        self.set(rt(w), v);
    }
    /// The low or high halves of words as numbers.
    fn half(&mut self, n: usize, high: bool, signed: bool) -> Value {
        let mut v = self.r(I32X4, n);
        if !high && !signed {
            let m = self.splat(I32X4, 0xffff);
            return self.b.ins().band(v, m);
        }
        if !high {
            v = self.b.ins().ishl_imm_u(v, 16);
        }
        if signed { self.b.ins().sshr_imm_u(v, 16) } else { self.b.ins().ushr_imm_u(v, 16) }
    }
    fn mask_from_bits(&mut self, w: u32, t: Type) {
        let a = self.first(ra(w));
        let v = match t {
            I32X4 => self.b.ins().splat(t, a),
            I16X8 => {
                let a = self.b.ins().ireduce(I16, a);
                self.b.ins().splat(t, a)
            }
            _ => {
                let v = self.b.ins().splat(I32X4, a);
                let v = self.cast(I8X16, v);
                let order = self.number(I8X16, 0x0101_0101_0101_0101 << 64);
                self.b.ins().x86_pshufb(v, order)
            }
        };
        let bits = self.number(
            t,
            match t {
                I32X4 => 8 << 96 | 4 << 64 | 2 << 32 | 1,
                I16X8 => 0x0080_0040_0020_0010_0008_0004_0002_0001,
                _ => 0x8040_2010_0804_0201_8040_2010_0804_0201,
            },
        );
        let v = self.b.ins().band(v, bits);
        let v = self.b.ins().icmp(IntCC::Equal, v, bits);
        self.set(rt(w), v);
    }
    /// Integers in the order the SPU gives to singles, in which every exponent is an ordinary one.
    fn rank(&mut self, n: usize, size: bool) -> Value {
        let v = self.raw(n);
        let low = self.splat(I32X4, 0x7fff_ffff);
        let m = self.b.ins().band(v, low);
        let tiny = self.splat(I32X4, 0x007f_ffff);
        let normal = self.b.ins().icmp(IntCC::SignedGreaterThan, m, tiny);
        let m = self.b.ins().band(m, normal);
        if size {
            return m;
        }
        let sign = self.b.ins().sshr_imm_u(v, 31);
        let m = self.b.ins().bxor(m, sign);
        self.b.ins().isub(m, sign)
    }

    /// Translates one instruction. True if it ends the block.
    fn instruction(&mut self, pc: u32, w: u32) -> bool {
        use Op::*;
        let Some(op) = operation(w) else {
            self.leave_to(pc, INTERPRET);
            return true;
        };
        let (t, ten) = (rt(w), i10(w) as u32);
        let near = pc.wrapping_add((i16(w) as u32) << 2) & LS_MASK;
        let next = pc + 4 & LS_MASK;

        macro_rules! two {
            ($ty:expr, $f:ident) => {{
                let (a, b) = (self.r($ty, ra(w)), self.r($ty, rb(w)));
                let v = self.b.ins().$f(a, b);
                self.set(t, v)
            }};
        }
        macro_rules! by {
            ($ty:expr, $f:ident) => {{
                let (a, b) = (self.r($ty, ra(w)), self.splat($ty, ten));
                let v = self.b.ins().$f(a, b);
                self.set(t, v)
            }};
        }
        macro_rules! product {
            ($high:expr, $signed:expr, $add:expr) => {{
                let (a, b) = (self.half(ra(w), $high, $signed), self.half(rb(w), $high, $signed));
                let mut v = self.b.ins().imul(a, b);
                if $add {
                    let c = self.r(I32X4, t);
                    v = self.b.ins().iadd(v, c);
                }
                v
            }};
        }

        match op {
            Lqd | Lqx => {
                let at = self.address(w, op == Lqx);
                match self.known.restored.get(&pc).copied() {
                    Some(v) => self.load_known(pc, t, at, v),
                    None => self.load(w, at),
                }
            }
            Lqa | Lqr => {
                let at = if op == Lqa { (i16(w) as u32) << 2 } else { near };
                match self.known.constants.get(&pc).copied() {
                    Some((_, v)) => self.load_known(pc, t, (None, at as i32), v),
                    None => self.load(w, (None, at as i32)),
                }
            }
            Stqd | Stqx => {
                let at = self.address(w, op == Stqx);
                self.store(w, at)
            }
            Stqa | Stqr => {
                let at = if op == Stqa { (i16(w) as u32) << 2 } else { near };
                self.store(w, (None, at as i32))
            }
            Cbd => self.insertion(w, 0, false),
            Chd => self.insertion(w, 1, false),
            Cwd => self.insertion(w, 2, false),
            Cdd => self.insertion(w, 3, false),
            Cbx => self.insertion(w, 0, true),
            Chx => self.insertion(w, 1, true),
            Cwx => self.insertion(w, 2, true),
            Cdx => self.insertion(w, 3, true),

            Ilh => {
                let v = self.splat(I16X8, i16(w) as u32);
                self.set(t, v)
            }
            Ilhu | Il | Ila => {
                let v = match op {
                    Ilhu => (i16(w) as u32) << 16,
                    Il => i16(w) as u32,
                    _ => i18(w),
                };
                let words = self.splat(I32X4, v);
                self.set(t, words);
                self.now.first[t] = Some((None, v as i32))
            }
            Iohl => {
                let (a, b) = (self.r(I32X4, t), self.splat(I32X4, i16(w) as u32 & 0xffff));
                let v = self.b.ins().bor(a, b);
                self.set(t, v)
            }
            Fsmbi => {
                let m = i16(w) as u32;
                let v = (0..16).fold(0u128, |v, n| v | if m >> n & 1 != 0 { 0xff << (8 * n) } else { 0 });
                let v = self.number(I8X16, v);
                self.set(t, v)
            }

            Ah => two!(I16X8, iadd),
            Ahi => by!(I16X8, iadd),
            A => two!(I32X4, iadd),
            Ai => {
                // Addresses are mostly made this way, and need not go through a vector.
                let from = self.now.first[ra(w)].map(|(v, n)| (v, n.wrapping_add(ten as i32)));
                by!(I32X4, iadd);
                self.now.first[t] = from
            }
            Sfh | Sf => {
                let ty = if op == Sf { I32X4 } else { I16X8 };
                let (a, b) = (self.r(ty, ra(w)), self.r(ty, rb(w)));
                let v = self.b.ins().isub(b, a);
                self.set(t, v)
            }
            Sfhi | Sfi => {
                let ty = if op == Sfi { I32X4 } else { I16X8 };
                let (a, b) = (self.r(ty, ra(w)), self.splat(ty, ten));
                let v = self.b.ins().isub(b, a);
                self.set(t, v)
            }
            Addx | Sfx => {
                let (mut a, b, c) = (self.r(I32X4, ra(w)), self.r(I32X4, rb(w)), self.r(I32X4, t));
                if op == Sfx {
                    a = self.b.ins().bnot(a);
                }
                let one = self.splat(I32X4, 1);
                let c = self.b.ins().band(c, one);
                let v = self.b.ins().iadd(a, b);
                let v = self.b.ins().iadd(v, c);
                self.set(t, v)
            }
            Cg => {
                let (a, b) = (self.r(I32X4, ra(w)), self.r(I32X4, rb(w)));
                let v = self.b.ins().iadd(a, b);
                let c = self.b.ins().icmp(IntCC::UnsignedLessThan, v, a);
                let v = self.ones(c);
                self.set(t, v)
            }
            Bg => {
                let (a, b) = (self.r(I32X4, ra(w)), self.r(I32X4, rb(w)));
                let c = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, b, a);
                let v = self.ones(c);
                self.set(t, v)
            }
            Cgx | Bgx => {
                let (mut a, b) = (self.r(I32X4, ra(w)), self.r(I32X4, rb(w)));
                if op == Bgx {
                    a = self.b.ins().bnot(a);
                }
                self.carry(w, a, b)
            }
            Mpy => {
                let v = product!(false, true, false);
                self.set(t, v)
            }
            Mpyu => {
                let v = product!(false, false, false);
                self.set(t, v)
            }
            Mpyi | Mpyui => {
                let a = self.half(ra(w), false, op == Mpyi);
                let n = if op == Mpyi { ten } else { ten & 0xffff };
                let b = self.splat(I32X4, n);
                let v = self.b.ins().imul(a, b);
                self.set(t, v)
            }
            Mpya => {
                let v = product!(false, true, true);
                self.set(rt4(w), v)
            }
            Mpyh => {
                let a = self.half(ra(w), true, false);
                let b = self.r(I32X4, rb(w));
                let v = self.b.ins().imul(a, b);
                let v = self.b.ins().ishl_imm_u(v, 16);
                self.set(t, v)
            }
            Mpys => {
                let v = product!(false, true, false);
                let v = self.b.ins().sshr_imm_u(v, 16);
                self.set(t, v)
            }
            Mpyhh | Mpyhha => {
                let v = product!(true, true, op == Mpyhha);
                self.set(t, v)
            }
            Mpyhhu | Mpyhhau => {
                let v = product!(true, false, op == Mpyhhau);
                self.set(t, v)
            }
            Clz => {
                let a = self.r(I32X4, ra(w));
                let v = self.each(I32X4, a, a, |s, x, _| s.b.ins().clz(x));
                self.set(t, v)
            }
            Cntb => {
                let a = self.r(I8X16, ra(w));
                let v = self.b.ins().popcnt(a);
                self.set(t, v)
            }
            Fsmb => self.mask_from_bits(w, I8X16),
            Fsmh => self.mask_from_bits(w, I16X8),
            Fsm => self.mask_from_bits(w, I32X4),
            Gbb | Gbh | Gb => {
                // The lowest bit of each element moves to its top, where the host can gather it.
                let (shifted, gathered, n) = match op {
                    Gbb => (I16X8, I8X16, 7),
                    Gbh => (I16X8, I16X8, 15),
                    _ => (I32X4, I32X4, 31),
                };
                let a = self.r(shifted, ra(w));
                let v = self.b.ins().ishl_imm_u(a, n);
                let v = self.cast(gathered, v);
                let v = self.b.ins().vhigh_bits(I32, v);
                self.set_first(t, v)
            }
            Avgb => two!(I8X16, avg_round),
            Absdb => {
                let (a, b) = (self.r(I8X16, ra(w)), self.r(I8X16, rb(w)));
                let (x, y) = (self.b.ins().umax(a, b), self.b.ins().umin(a, b));
                let v = self.b.ins().isub(x, y);
                self.set(t, v)
            }
            Sumb => {
                let sum = |s: &mut Self, n: usize| {
                    let v = s.r(I32X4, n);
                    let m = s.splat(I32X4, 0x00ff_00ff);
                    let low = s.b.ins().band(v, m);
                    let high = s.b.ins().ushr_imm_u(v, 8);
                    let high = s.b.ins().band(high, m);
                    let v = s.b.ins().iadd(low, high);
                    let high = s.b.ins().ushr_imm_u(v, 16);
                    let v = s.b.ins().iadd(v, high);
                    let m = s.splat(I32X4, 0xffff);
                    s.b.ins().band(v, m)
                };
                let (a, b) = (sum(self, ra(w)), sum(self, rb(w)));
                let b = self.b.ins().ishl_imm_u(b, 16);
                let v = self.b.ins().bor(a, b);
                self.set(t, v)
            }
            Xsbh | Xshw => {
                let (ty, n) = if op == Xsbh { (I16X8, 8) } else { (I32X4, 16) };
                let a = self.r(ty, ra(w));
                let v = self.b.ins().ishl_imm_u(a, n);
                let v = self.b.ins().sshr_imm_u(v, n);
                self.set(t, v)
            }
            Xswd => {
                let a = self.r(I32X4, ra(w));
                let sign = self.b.ins().sshr_imm_u(a, 31);
                let (a, sign) = (self.cast(I8X16, a), self.cast(I8X16, sign));
                let lanes = [0, 1, 2, 3, 16, 17, 18, 19, 8, 9, 10, 11, 24, 25, 26, 27];
                let v = self.shuffle(a, sign, lanes);
                self.set(t, v)
            }

            And => two!(I32X4, band),
            Andc => two!(I32X4, band_not),
            Andbi => by!(I8X16, band),
            Andhi => by!(I16X8, band),
            Andi => by!(I32X4, band),
            Or => two!(I32X4, bor),
            Orc => {
                let (a, b) = (self.r(I32X4, ra(w)), self.r(I32X4, rb(w)));
                let b = self.b.ins().bnot(b);
                let v = self.b.ins().bor(a, b);
                self.set(t, v)
            }
            Orbi => by!(I8X16, bor),
            Orhi => by!(I16X8, bor),
            // A copy.
            Ori if ten == 0 => {
                let (v, from) = (self.r(I32X4, ra(w)), self.now.first[ra(w)]);
                let finite = self.now.finite >> ra(w) & 1;
                self.set(t, v);
                self.now.finite |= finite << t;
                self.now.first[t] = from
            }
            Ori => by!(I32X4, bor),
            Orx => {
                let a = self.r(I64X2, ra(w));
                let (x, y) = (self.b.ins().extractlane(a, 0), self.b.ins().extractlane(a, 1));
                let v = self.b.ins().bor(x, y);
                let high = self.b.ins().ushr_imm_u(v, 32);
                let v = self.b.ins().bor(v, high);
                let v = self.b.ins().ireduce(I32, v);
                self.set_first(t, v)
            }
            Xor => two!(I32X4, bxor),
            Xorbi => by!(I8X16, bxor),
            Xorhi => by!(I16X8, bxor),
            Xori => by!(I32X4, bxor),
            Nand | Nor | Eqv => {
                let (a, b) = (self.r(I32X4, ra(w)), self.r(I32X4, rb(w)));
                let v = match op {
                    Nand => self.b.ins().band(a, b),
                    Nor => self.b.ins().bor(a, b),
                    _ => self.b.ins().bxor(a, b),
                };
                let v = self.b.ins().bnot(v);
                self.set(t, v)
            }
            Selb => {
                let (a, b, c) = (self.r(I32X4, ra(w)), self.r(I32X4, rb(w)), self.r(I32X4, t));
                let v = self.b.ins().bitselect(c, b, a);
                self.set(rt4(w), v)
            }
            Shufb => self.shufb(w),

            Shlh => self.shift(w, I16X8, false, false, true),
            Shl => self.shift(w, I32X4, false, false, true),
            Rothm => self.shift(w, I16X8, true, false, false),
            Rotm => self.shift(w, I32X4, true, false, false),
            Rotmah => self.shift(w, I16X8, true, true, false),
            Rotma => self.shift(w, I32X4, true, true, false),
            Shlhi => self.shift_by(w, I16X8, false, false, true),
            Shli => self.shift_by(w, I32X4, false, false, true),
            Rothmi => self.shift_by(w, I16X8, true, false, false),
            Rotmi => self.shift_by(w, I32X4, true, false, false),
            Rotmahi => self.shift_by(w, I16X8, true, true, false),
            Rotmai => self.shift_by(w, I32X4, true, true, false),
            Roth | Rot => {
                let ty = if op == Rot { I32X4 } else { I16X8 };
                let (a, b) = (self.r(ty, ra(w)), self.r(ty, rb(w)));
                let v = self.each(ty, a, b, |s, x, n| s.b.ins().rotl(x, n));
                self.set(t, v)
            }
            Rothi => self.rotate_by(w, I16X8),
            Roti => self.rotate_by(w, I32X4),

            Shlqby | Rotqby | Rotqmby if let Some((None, n)) = self.now.first[rb(w)] => {
                let n = if op == Rotqmby { n.wrapping_neg() } else { n } as u32;
                self.bytes_by(w, if op == Rotqby { n & 15 } else { n & 31 }, op != Rotqmby, op == Rotqby)
            }
            Shlqby | Shlqbybi | Rotqby | Rotqbybi | Rotqmby | Rotqmbybi => {
                let mut n = self.first(rb(w));
                if matches!(op, Shlqbybi | Rotqbybi | Rotqmbybi) {
                    n = self.b.ins().ushr_imm_u(n, 3);
                }
                let right = matches!(op, Rotqmby | Rotqmbybi);
                if right {
                    n = self.b.ins().ineg(n);
                }
                let turn = matches!(op, Rotqby | Rotqbybi);
                let n = self.b.ins().band_imm_u(n, 31);
                self.bytes(w, n, !right, turn)
            }
            Shlqbyi => self.bytes_by(w, i7(w) & 31, true, false),
            Rotqbyi => self.bytes_by(w, i7(w) & 15, true, true),
            Rotqmbyi => self.bytes_by(w, i7(w).wrapping_neg() & 31, false, false),
            Shlqbi | Rotqbi | Rotqmbi => {
                let mut n = self.first(rb(w));
                if op == Rotqmbi {
                    n = self.b.ins().ineg(n);
                }
                let n = self.b.ins().band_imm_u(n, 7);
                self.bits(w, n, op != Rotqmbi, op == Rotqbi)
            }
            Shlqbii | Rotqbii | Rotqmbii => {
                let n = if op == Rotqmbii { i7(w).wrapping_neg() } else { i7(w) };
                let n = self.constant(n & 7);
                self.bits(w, n, op != Rotqmbii, op == Rotqbii)
            }

            Ceqb => self.compare(w, I8X16, IntCC::Equal, false),
            Ceqbi => self.compare(w, I8X16, IntCC::Equal, true),
            Ceqh => self.compare(w, I16X8, IntCC::Equal, false),
            Ceqhi => self.compare(w, I16X8, IntCC::Equal, true),
            Ceq => self.compare(w, I32X4, IntCC::Equal, false),
            Ceqi => self.compare(w, I32X4, IntCC::Equal, true),
            Cgtb => self.compare(w, I8X16, IntCC::SignedGreaterThan, false),
            Cgtbi => self.compare(w, I8X16, IntCC::SignedGreaterThan, true),
            Cgth => self.compare(w, I16X8, IntCC::SignedGreaterThan, false),
            Cgthi => self.compare(w, I16X8, IntCC::SignedGreaterThan, true),
            Cgt => self.compare(w, I32X4, IntCC::SignedGreaterThan, false),
            Cgti => self.compare(w, I32X4, IntCC::SignedGreaterThan, true),
            Clgtb => self.compare(w, I8X16, IntCC::UnsignedGreaterThan, false),
            Clgtbi => self.compare(w, I8X16, IntCC::UnsignedGreaterThan, true),
            Clgth => self.compare(w, I16X8, IntCC::UnsignedGreaterThan, false),
            Clgthi => self.compare(w, I16X8, IntCC::UnsignedGreaterThan, true),
            Clgt => self.compare(w, I32X4, IntCC::UnsignedGreaterThan, false),
            Clgti => self.compare(w, I32X4, IntCC::UnsignedGreaterThan, true),

            Br | Bra => {
                let to = if op == Br { near } else { (i16(w) as u32) << 2 & LS_MASK };
                self.go(pc, to);
                return true;
            }
            Brsl | Brasl => {
                self.set_link(t, next);
                self.go(pc, if op == Brsl { near } else { (i16(w) as u32) << 2 & LS_MASK });
                return true;
            }
            Bi | Bisl => {
                let to = self.first(ra(w));
                if op == Bisl {
                    self.set_link(t, next);
                }
                let to = self.b.ins().band_imm_u(to, (LS_MASK & !3) as i64);
                for site in self.returns.get(&pc).cloned().unwrap_or_default() {
                    let here = self.b.ins().icmp_imm_u(IntCC::Equal, to, site as i64);
                    self.branch(here, |s| s.go(pc, site));
                }
                self.leave(to, !0);
                return true;
            }
            Brz | Brnz | Brhz | Brhnz | Biz | Binz | Bihz | Bihnz => {
                let mut c = self.first(t);
                if matches!(op, Brhz | Brhnz | Bihz | Bihnz) {
                    c = self.b.ins().band_imm_u(c, 0xffff);
                }
                let cc = if matches!(op, Brz | Brhz | Biz | Bihz) { IntCC::Equal } else { IntCC::NotEqual };
                let c = self.b.ins().icmp_imm_u(cc, c, 0);
                let direct = matches!(op, Brz | Brnz | Brhz | Brhnz);
                self.part(pc, w);
                if direct {
                    self.branch(c, |s| s.go(pc, near));
                    self.go(pc, next);
                    return true;
                }
                let to = self.first(ra(w));
                self.branch(c, |s| {
                    let to = s.b.ins().band_imm_u(to, (LS_MASK & !3) as i64);
                    s.leave(to, !0)
                })
            }

            Heq | Heqi | Hgt | Hgti | Hlgt | Hlgti => {
                let a = self.first(ra(w));
                let b = if matches!(op, Heq | Hgt | Hlgt) { self.first(rb(w)) } else { self.constant(ten) };
                let cc = match op {
                    Heq | Heqi => IntCC::Equal,
                    Hgt | Hgti => IntCC::SignedGreaterThan,
                    _ => IntCC::UnsignedGreaterThan,
                };
                let c = self.b.ins().icmp(cc, a, b);
                self.branch(c, |s| s.leave_to(pc, INTERPRET))
            }
            Hbr | Hbra | Hbrr | Nop | Lnop | Sync | Dsync | Fscrwr => {}

            Fa | Fs | Fm => {
                let (a, b) = (self.guess(pc, ra(w)), self.guess(pc, rb(w)));
                let v = match op {
                    Fa => self.b.ins().fadd(a, b),
                    Fs => self.b.ins().fsub(a, b),
                    _ => self.b.ins().fmul(a, b),
                };
                self.set_guess(t, v)
            }
            Fma | Fms | Fnms => {
                let (mut a, b, mut c) = (self.guess(pc, ra(w)), self.guess(pc, rb(w)), self.guess(pc, t));
                match op {
                    Fms => c = self.b.ins().fneg(c),
                    Fnms => a = self.b.ins().fneg(a),
                    _ => {}
                }
                let v = self.b.ins().fma(a, b, c);
                self.set_guess(rt4(w), v)
            }
            Frest | Frsqest => {
                // The only arithmetic that tells the two zeros apart.
                self.r(I32X4, ra(w));
                let mut a = self.f(ra(w));
                if op == Frsqest {
                    a = self.b.ins().fabs(a);
                    a = self.b.ins().sqrt(a);
                }
                let one = self.splat_f(1.0);
                let v = self.b.ins().fdiv(one, a);
                self.set_f(t, v)
            }
            Fi => {
                let b = self.r(I32X4, rb(w));
                self.set(t, b)
            }
            Fceq | Fcgt | Fcmeq | Fcmgt => {
                let size = matches!(op, Fcmeq | Fcmgt);
                let equal = matches!(op, Fceq | Fcmeq);
                let v = if self.now.finite >> ra(w) & self.now.finite >> rb(w) & 1 != 0 {
                    let (mut a, mut b) = (self.f(ra(w)), self.f(rb(w)));
                    if size {
                        (a, b) = (self.b.ins().fabs(a), self.b.ins().fabs(b));
                    }
                    self.b.ins().fcmp(if equal { FloatCC::Equal } else { FloatCC::GreaterThan }, a, b)
                } else {
                    let (a, b) = (self.rank(ra(w), size), self.rank(rb(w), size));
                    self.b.ins().icmp(if equal { IntCC::Equal } else { IntCC::SignedGreaterThan }, a, b)
                };
                self.set(t, v)
            }
            Csflt | Cuflt => {
                let a = self.r(I32X4, ra(w));
                let v = if op == Csflt {
                    self.b.ins().fcvt_from_sint(F32X4, a)
                } else {
                    self.b.ins().fcvt_from_uint(F32X4, a)
                };
                let n = i8(w) as i32 - 155;
                // Some are too small for one single, though the results are not.
                let first = n.max(-126);
                let k = self.splat_f(power(first));
                let mut v = self.b.ins().fmul(v, k);
                if n < first {
                    let k = self.splat_f(power(n - first));
                    v = self.b.ins().fmul(v, k);
                }
                self.set_finite(t, v)
            }
            Cflts | Cfltu => {
                let a = self.f(ra(w));
                let Some(n) = to_integer(w) else {
                    self.leave_to(pc, INTERPRET);
                    return true;
                };
                let k = self.splat_f(power(n));
                let v = self.b.ins().fmul(a, k);
                let v = if op == Cflts { self.b.ins().fcvt_to_sint_sat(I32X4, v) } else { self.unsigned(v) };
                self.set(t, v)
            }
            Fesd => {
                self.r(I32X4, ra(w));
                let a = self.f(ra(w));
                let a = self.cast(I8X16, a);
                let v = self.shuffle(a, a, [4, 5, 6, 7, 12, 13, 14, 15, 0, 1, 2, 3, 0, 1, 2, 3]);
                let v = self.cast(F32X4, v);
                let v = self.b.ins().fvpromote_low(v);
                self.set(t, v)
            }
            // They round otherwise than singles, and the game hardly uses them.
            Frds | Dfa | Dfs | Dfm | Dfma | Dfms | Dfnms | Dfnma => {
                self.leave_to(pc, INTERPRET);
                return true;
            }
            Fscrrd => {
                let v = self.number(I32X4, 0);
                self.set(t, v)
            }

            Rdch | Wrch | Rchcnt if self.pure => {
                self.leave_to(pc, INTERPRET);
                return true;
            }
            Rdch if self.calls.answers && ra(w) == 24 => {
                let slots = self.b.ins().load(self.pointer, MemFlags::trusted(), self.p[2], 0);
                let zero = self.constant(0);
                // Without a request the answer is the mask.
                let get = |s: &mut Self, n: usize| s.b.ins().load(I32, MemFlags::trusted(), slots, n as i32 * 4);
                let (asked, tags, mask) = (get(self, ASKED), get(self, TAGS), get(self, 6));
                let v = self.b.ins().select(asked, tags, mask);
                self.b.ins().store(MemFlags::trusted(), zero, slots, ASKED as i32 * 4);
                self.set_first(t, v)
            }
            Rdch if self.calls.answers && ra(w) == 27 => {
                let slots = self.b.ins().load(self.pointer, MemFlags::trusted(), self.p[2], 0);
                let v = self.b.ins().load(I32, MemFlags::trusted(), slots, ATOMIC as i32 * 4);
                let none = self.b.ins().icmp_imm_u(IntCC::Equal, v, 0);
                self.branch(none, |s| s.leave_to(pc, INTERPRET));
                let zero = self.constant(0);
                self.b.ins().store(MemFlags::trusted(), zero, slots, ATOMIC as i32 * 4);
                let v = self.b.ins().iadd_imm_u(v, u32::MAX as i64);
                self.set_first(t, v)
            }
            Wrch if self.calls.answers && ra(w) == 23 => {
                let slots = self.b.ins().load(self.pointer, MemFlags::trusted(), self.p[2], 0);
                let mask = self.b.ins().load(I32, MemFlags::trusted(), slots, 6 * 4);
                let open = self.b.ins().load(I32, MemFlags::trusted(), slots, OPEN as i32 * 4);
                let v = self.b.ins().band_not(mask, open);
                let one = self.constant(1);
                self.b.ins().store(MemFlags::trusted(), v, slots, TAGS as i32 * 4);
                self.b.ins().store(MemFlags::trusted(), one, slots, ASKED as i32 * 4);
            }
            Rdch => {
                let (c, at) = (self.constant(ra(w) as u32), self.constant(pc));
                let v = self.call(READ, &[self.p[2], c, at], I64);
                let end = self.b.ins().ushr_imm_u(v, 32);
                self.branch(end, |s| s.leave_to(pc, ENDED));
                let v = self.b.ins().ireduce(I32, v);
                self.set_first(t, v)
            }
            Wrch if SLOTS.contains(&(ra(w) as u32)) => {
                let v = self.first(t);
                let slots = self.b.ins().load(self.pointer, MemFlags::trusted(), self.p[2], 0);
                self.b.ins().store(MemFlags::trusted(), v, slots, (ra(w) as i32 - 16) * 4);
            }
            Wrch => {
                let v = self.first(t);
                if matches!(ra(w) as u32, COMMAND | LIST_GO_ON) {
                    self.mark();
                }
                let (c, at) = (self.constant(ra(w) as u32), self.constant(pc));
                let r = self.call(WRITE, &[self.p[2], c, v, at], I32);
                if matches!(ra(w) as u32, COMMAND | LIST_GO_ON) {
                    let replaced = self.b.ins().icmp_imm_u(IntCC::Equal, r, 2);
                    self.branch(replaced, |s| s.leave_to(next, 0));
                }
                self.branch(r, |s| s.leave_to(pc, ENDED))
            }
            Rchcnt => {
                let (c, at) = (self.constant(ra(w) as u32), self.constant(pc));
                let v = self.call(COUNT, &[self.p[2], c, at], I32);
                self.set_first(t, v)
            }
            Stop | Stopd | Bisled | Iret | Mfspr | Mtspr | Dfceq | Dfcgt | Dfcmeq | Dfcmgt | Dftsv => {
                self.leave_to(pc, INTERPRET);
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mech_spu::TABLE;

    struct Nothing;
    impl Environment for Nothing {
        fn read_channel(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> Option<u32> {
            Some(0x1234_5678)
        }
        fn write_channel(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32, _: u32) -> Option<()> {
            Some(())
        }
        fn channel_count(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> u32 {
            1
        }
        fn stop(&mut self, _: &mut Registers, _: &mut LocalStore, _: u32) -> Option<()> {
            None
        }
        fn fail(&mut self, _: &Registers, _: u32, _: &str) {}
    }

    /// A local store, and the mapping it lies in.
    struct Memory(&'static mut [u8], mech_memory::Mirror);
    impl Memory {
        fn middle(&self) -> *mut u8 {
            self.1.middle()
        }
    }
    fn memory() -> Memory {
        let m = store().unwrap();
        // SAFETY: the mapping has room for this, and both are dropped together.
        Memory(unsafe { std::slice::from_raw_parts_mut(m.middle(), LS_SIZE as usize) }, m)
    }

    struct Random(u64);
    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        fn word(&mut self, float: bool) -> u32 {
            let v = (self.next() >> 32) as u32;
            if float {
                // Exponents whose products stay in range.
                return v & 0x807f_ffff | (100 + (self.next() >> 40) as u32 % 50) << 23;
            }
            match self.next() >> 61 {
                0 => 0,
                1 => u32::MAX,
                2 => v & 0x3f,
                3 => v & 0x00ff_00ff,
                4 => 0x8000_0000 | v & 1,
                _ => v,
            }
        }
        fn quad(&mut self, float: bool) -> u128 {
            (0..4).fold(0, |a, _| a << 32 | self.word(float) as u128)
        }
    }

    fn is_float(op: Op) -> bool {
        use Op::*;
        matches!(
            op,
            Fa | Fs | Fm | Fma | Fms | Fnms | Frest | Frsqest | Fceq | Fcgt | Fcmeq | Fcmgt | Cflts | Cfltu | Fesd
        )
    }
    fn is_double(op: Op) -> bool {
        use Op::*;
        matches!(op, Dfa | Dfs | Dfm | Dfma | Dfms | Dfnms | Dfnma | Frds)
    }

    /// Every instruction gives what the interpreter gives.
    #[test]
    fn agrees_with_the_interpreter() {
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let mut wrong = BTreeMap::new();
        for &(op, name, bits, code) in TABLE {
            for round in 0..40 {
                let l = Library::default();
                let (m1, m2) = (memory(), memory());
                for b in m1.0[0x1000..].chunks_mut(8) {
                    b.copy_from_slice(&random.next().to_le_bytes());
                }
                let mut w = code << (32 - bits) | (random.next() as u32 & ((1 << (32 - bits)) - 1));
                if matches!(op, Op::Csflt | Op::Cuflt) {
                    w = w & !(0xff << 14) | (120 + random.next() as u32 % 36) << 14;
                }
                if matches!(op, Op::Cflts | Op::Cfltu) {
                    w = w & !(0xff << 14) | (140 + random.next() as u32 % 34) << 14;
                }
                if matches!(op, Op::Stqa | Op::Stqr) {
                    // Not over the program.
                    w |= 0x2000 << 7;
                }
                // The instruction, then a stop. Everything else in reach is zero, which is a stop too.
                m1.0[0x100..0x104].copy_from_slice(&w.to_be_bytes());
                m2.0.copy_from_slice(m1.0);
                let mut s1 = Registers { pc: 0x100, ..Default::default() };
                for r in s1.r.iter_mut() {
                    *r = if is_double(op) {
                        (0..2).fold(0u128, |a, _| {
                            let v = random.next();
                            a << 64 | (v & 0x800f_ffff_ffff_ffff | (1000 + v % 40) << 52) as u128
                        })
                    } else {
                        random.quad(is_float(op))
                    };
                }
                if matches!(op, Op::Stqd | Op::Stqx) {
                    // Keeps stores away from the program: only the upper half of the local store.
                    s1.r[ra(w)] = s1.r[ra(w)] & !(0x3ffff << 96) | 0x2_0000 << 96;
                    if op == Op::Stqx {
                        s1.r[rb(w)] = s1.r[rb(w)] & !(0x3ffff << 96) | 0x40 << 96;
                    }
                }
                let mut s2 = s1.clone();
                // SAFETY: aligned blocks of the right size that outlive the stores.
                let (mut a, mut b) = unsafe { (LocalStore::new(m1.middle()), LocalStore::new(m2.middle())) };
                interp::run(&mut s1, &mut a, &mut Nothing, 1000);
                run(&l, &mut s2, &mut b, &mut Nothing, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
                if s1.r != s2.r || m1.0 != m2.0 {
                    let n = (0..128).find(|n| s1.r[*n] != s2.r[*n]).unwrap_or(0);
                    wrong.entry(name).or_insert_with(|| {
                        format!("round {round} {w:08x} r{n}: {:032x} but compiled {:032x}", s1.r[n], s2.r[n])
                    });
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The same for programs of many instructions that work on each other's results.
    #[test]
    fn agrees_over_many_instructions() {
        let mut random = Random(0x1234_5678_9abc_def1);
        // Without doubles: most random doubles are not numbers, and which of those comes out is not defined.
        let plain: Vec<_> = TABLE
            .iter()
            .filter(|t| !is_double(t.0))
            .filter(|t| matches!(flow(0, t.3 << (32 - t.2), true), Flow::Next) && writes(t.3 << (32 - t.2)).is_some())
            .collect();
        let floats: Vec<_> =
            plain.iter().filter(|t| is_float(t.0) || matches!(t.0, Op::Csflt | Op::Cuflt | Op::Fi)).collect();
        for round in 0..400 {
            let (m1, m2) = (memory(), memory());
            let mut listing = String::new();
            for n in 0..60 {
                let k = random.next() as usize;
                let (op, name, bits, code) =
                    if k & 3 != 0 { **floats[(k >> 8) % floats.len()] } else { *plain[(k >> 8) % plain.len()] };
                // All operands from the first eight registers.
                let mut w = code << (32 - bits) | (random.next() as u32 & ((1 << (32 - bits)) - 1));
                w &= if bits == 4 { !0x0f0e_1c78 & !(0x78 << 21) } else { !0x0000_0078 };
                if bits == 11 && !name.ends_with('i') || bits == 4 {
                    w &= !(0x78 << 14 | 0x78 << 7);
                }
                if matches!(op, Op::Csflt | Op::Cuflt | Op::Cflts | Op::Cfltu) {
                    w = w & !(0xff << 14) | (145 + random.next() as u32 % 20) << 14;
                }
                m1.0[0x100 + n * 4..0x104 + n * 4].copy_from_slice(&w.to_be_bytes());
                listing += &format!("{w:08x} {name}\n");
            }
            let mut start = Registers { pc: 0x100, ..Default::default() };
            for r in start.r.iter_mut() {
                let float = random.next() & 1 != 0;
                *r = random.quad(float);
            }
            let mut last = start.clone();
            // All of it, and if that differs, shorter ones to find the instruction.
            let mut differs = |count: usize| {
                let l = Library::default();
                m2.0.copy_from_slice(m1.0);
                m2.0[0x100 + count * 4..0x104 + count * 4].fill(0);
                let (mut s1, mut s2) = (start.clone(), start.clone());
                // SAFETY: an aligned block of the right size that outlives the store. No instruction here writes to it.
                let mut ls = unsafe { LocalStore::new(m2.middle()) };
                interp::run(&mut s1, &mut ls, &mut Nothing, 1000);
                run(&l, &mut s2, &mut ls, &mut Nothing, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
                let wrong = (0..128).find(|n| s1.r[*n] != s2.r[*n]);
                let before = std::mem::replace(&mut last, s1.clone());
                wrong.map(|n| {
                    format!("r{n}: {:032x} but compiled {:032x}\nbefore {:032x?}", s1.r[n], s2.r[n], &before.r[..8])
                })
            };
            if differs(60).is_some() {
                let (n, what) = (0..=60).find_map(|n| differs(n).map(|w| (n, w))).unwrap();
                panic!(
                    "round {round} after {n} instructions, {what}\n{}",
                    listing.lines().take(n).collect::<Vec<_>>().join("\n")
                );
            }
        }
    }

    /// A program that replaces a function of its own with a plain store, after having called it.
    #[test]
    fn a_program_can_change_itself() {
        let l = Library::default();
        let m = memory();
        let field = |op: Op| TABLE.iter().find(|t| t.0 == op).map(|t| t.3 << (32 - t.2)).unwrap();
        let ai = |t: u32, a: u32, v: i32| field(Op::Ai) | (v as u32 & 0x3ff) << 14 | a << 7 | t;
        let bi = |a: u32| field(Op::Bi) | a << 7;
        let mut put = |at: usize, w: &[u32]| {
            for (i, w) in w.iter().enumerate() {
                m.0[at + 4 * i..at + 4 * i + 4].copy_from_slice(&w.to_be_bytes());
            }
        };
        put(0, &[bi(5)]);
        put(0x200, &[ai(4, 4, 5), bi(6)]);
        put(0x400, &[field(Op::Stqd) | 5 << 7 | 7, ai(3, 3, -1), field(Op::Brnz) | 6 << 7 | 3, 0]);
        put(0x420, &[bi(5)]);
        let mut s = Registers::default();
        s.r[3] = 3 << 96;
        s.r[5] = 0x200 << 96;
        s.r[6] = 0x400 << 96;
        s.r[7] = (ai(4, 4, 7) as u128) << 96 | (bi(6) as u128) << 64;
        // SAFETY: as above.
        let mut ls = unsafe { LocalStore::new(m.middle()) };
        run(&l, &mut s, &mut ls, &mut Nothing, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
        assert_eq!(s.preferred(4), 5 + 7 + 7);
    }

    /// A second library takes from the file what the first one made, and has nothing left to compile.
    #[test]
    fn regions_come_back_from_a_file() {
        let path = std::env::temp_dir().join(format!("mech-regions-{}", std::process::id()));
        let calls = Calls::new::<Nothing>();
        let field = |op: Op| TABLE.iter().find(|t| t.0 == op).map(|t| t.3 << (32 - t.2)).unwrap();
        let program = [
            // A channel, a constant, and a table: all kinds of names.
            field(Op::Rdch) | 29 << 7 | 3,
            field(Op::Cwd) | 4 << 14 | 1 << 7 | 5,
            field(Op::Shufb) | 6 << 21 | 3 << 14 | 3 << 7 | 5,
            field(Op::Fsmbi) | 0x1234 << 7 | 7,
            field(Op::Rchcnt) | 29 << 7 | 8,
            field(Op::Wrch) | 28 << 7 | 3,
            0,
        ];
        let go = |l: &Library| {
            let m = memory();
            for (i, w) in program.iter().enumerate() {
                m.0[4 * i..4 * i + 4].copy_from_slice(&w.to_be_bytes());
            }
            let mut s = Registers::default();
            // SAFETY: as above.
            let mut ls = unsafe { LocalStore::new(m.middle()) };
            run(l, &mut s, &mut ls, &mut Nothing, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
            (s.r, l.compiled.load(Ordering::Relaxed), l.taken.load(Ordering::Relaxed))
        };
        let first = Library::default();
        assert!(first.open(&path, &calls).unwrap().is_empty());
        let (r, compiled, taken) = go(&first);
        assert!(compiled > 0 && taken == 0);
        assert_eq!(r[3] >> 96, 0x1234_5678);
        drop(first);
        let second = Library::default();
        assert!(second.open(&path, &calls).unwrap().is_empty());
        assert_eq!(go(&second), (r, 0, compiled));
        drop(second);
        // Another build only finds the descriptions, and makes the same of them.
        let (mut log, records) = Log::open(&path, RECORDS).unwrap();
        log.restart();
        let other = |d: &Vec<u8>| Made::read(d, &crate::stored::build().unwrap()).unwrap().1.unwrap().write(&[9; 32]);
        records.iter().for_each(|d| log.add(&other(d)));
        drop(log);
        // One that ends before anything is made again leaves everything to the next.
        assert_eq!(Library::default().open(&path, &calls).unwrap().len() as u64, compiled);
        let third = Library::default();
        let old = third.open(&path, &calls).unwrap();
        assert_eq!(old.len() as u64, compiled);
        let m = memory();
        // SAFETY: as above.
        let ls = unsafe { LocalStore::new(m.middle()) };
        old.iter().for_each(|what| third.prepare(what, &ls, &calls).unwrap());
        assert_eq!(go(&third), (r, 0, 0));
        drop(third);
        assert!(Library::default().open(&path, &calls).unwrap().is_empty());
        std::fs::remove_file(&path).unwrap();
    }

    /// A region that is made again ends where it did, although the memory around it is empty now, and does not take that
    /// for constants.
    #[test]
    fn regions_made_again_end_where_they_did() {
        let calls = Calls::new::<Nothing>();
        let field = |op: Op| TABLE.iter().find(|t| t.0 == op).map(|t| t.3 << (32 - t.2)).unwrap();
        // A table from memory, and on to code that did not belong to the region.
        let program = [
            field(Op::Lqa) | (0x200 >> 2) << 7 | 5,
            field(Op::Shufb) | 6 << 21 | 3 << 14 | 3 << 7 | 5,
            field(Op::Bra) | (0x100 >> 2) << 7,
        ];
        let bytes: Box<[u8]> = program.iter().flat_map(|w| w.to_be_bytes()).collect();
        let what = Description { pc: 0, assumed: vec![], constants: vec![], source: vec![(0, bytes)] };
        let m = memory();
        // SAFETY: as above.
        let ls = unsafe { LocalStore::new(m.middle()) };
        let l = Library::default();
        l.prepare(&what, &ls, &calls).unwrap();
        assert!(l.regions.read().unwrap()[&0][0].source == what.source);
    }

    /// The same results while regions are made in the background, before and after they are there.
    #[test]
    fn the_interpreter_bridges_the_wait() {
        let l: &'static Library = Box::leak(Box::default());
        l.in_background(2).unwrap();
        let m = memory();
        let field = |op: Op| TABLE.iter().find(|t| t.0 == op).map(|t| t.3 << (32 - t.2)).unwrap();
        let ai = |t: u32, a: u32, v: i32| field(Op::Ai) | (v as u32 & 0x3ff) << 14 | a << 7 | t;
        // A loop that calls a function each time.
        let program = [
            (0, field(Op::Il) | 1000 << 7 | 3),
            (4, field(Op::Brasl) | (0x100 >> 2) << 7 | 6),
            (8, ai(3, 3, -1)),
            (12, field(Op::Brnz) | (-2i32 as u32 & 0xffff) << 7 | 3),
            (16, 0),
            (0x100, ai(4, 4, 5)),
            (0x104, field(Op::Bi) | 6 << 7),
        ];
        for (at, w) in program {
            m.0[at..at + 4].copy_from_slice(&u32::to_be_bytes(w));
        }
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut after = 0;
        while after < 20 {
            assert!(std::time::Instant::now() < end, "nothing was compiled");
            after += (l.compiled.load(Ordering::Relaxed) > 0) as u32;
            let mut s = Registers::default();
            // SAFETY: as above.
            let mut ls = unsafe { LocalStore::new(m.middle()) };
            run(l, &mut s, &mut ls, &mut Nothing, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
            assert_eq!((s.preferred(4), s.preferred(3)), (5000, 0));
        }
    }

    /// Code that was replaced is not run again while its successor is being made.
    #[test]
    fn replaced_code_is_forgotten_during_the_wait() {
        let l: &'static Library = Box::leak(Box::default());
        l.in_background(1).unwrap();
        let m = memory();
        let field = |op: Op| TABLE.iter().find(|t| t.0 == op).map(|t| t.3 << (32 - t.2)).unwrap();
        let ten = |op: Op, t: u32, a: u32, v: i32| field(op) | (v as u32 & 0x3ff) << 14 | a << 7 | t;
        let near = |op: Op, t: u32, v: i32| field(op) | (v as u32 & 0xffff) << 7 | t;
        // Calls a function 1000 times through a register, and puts another one in its place half way.
        let program = [
            (0, near(Op::Il, 3, 1000)),
            (4, field(Op::Bisl) | 7 << 7 | 6),
            (8, ten(Op::Ceqi, 5, 3, 500)),
            (12, near(Op::Brz, 5, 2)),
            (16, ten(Op::Stqd, 8, 7, 0)),
            (20, ten(Op::Ai, 3, 3, -1)),
            (24, near(Op::Brnz, 3, -5)),
            (28, 0),
        ];
        let function = |v: i32| [ten(Op::Ai, 4, 4, v), field(Op::Bi) | 6 << 7, 0, 0];
        for (at, w) in program {
            m.0[at..at + 4].copy_from_slice(&u32::to_be_bytes(w));
        }
        for round in 0..60 {
            // The first function is known after some rounds, the second is always new.
            for (n, w) in function(1).into_iter().enumerate() {
                m.0[0x1000 + n * 4..][..4].copy_from_slice(&w.to_be_bytes());
            }
            let mut s = Registers::default();
            s.set_preferred(7, 0x1000);
            s.r[8] = function(round + 2).into_iter().fold(0, |all, w| all << 32 | w as u128);
            // SAFETY: as above.
            let mut ls = unsafe { LocalStore::new(m.middle()) };
            run(l, &mut s, &mut ls, &mut Nothing, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
            assert_eq!(s.preferred(4), 501 + 499 * (round as u32 + 2), "round {round}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// 10 passes of a loop, a register that changes in it, and a new program in the same place.
    #[test]
    fn loops_and_new_code() {
        let l = Library::default();
        let mut m = memory();
        let put = |m: &mut Memory, at: usize, w: &[u32]| {
            for (i, w) in w.iter().enumerate() {
                m.0[at + 4 * i..at + 4 * i + 4].copy_from_slice(&w.to_be_bytes());
            }
        };
        let field = |op: Op| TABLE.iter().find(|t| t.0 == op).map(|t| t.3 << (32 - t.2)).unwrap();
        let il = |r: u32, v: u32| field(Op::Il) | v << 7 | r;
        let ai = |t: u32, a: u32, v: i32| field(Op::Ai) | (v as u32 & 0x3ff) << 14 | a << 7 | t;
        let back = field(Op::Brnz) | (-2i32 as u32 & 0xffff) << 7 | 3;
        put(&mut m, 0, &[il(3, 10), il(4, 0), ai(4, 4, 5), ai(3, 3, -1), back, 0]);
        // The branch goes to the `ai` that counts down, two back; fix it to reach the sum as well.
        for (step, sum) in [(5, 50), (7, 70)] {
            let back = field(Op::Brnz) | (-2i32 as u32 & 0xffff) << 7 | 3;
            put(&mut m, 8, &[ai(4, 4, step), ai(3, 3, -1), back]);
            let mut s = Registers::default();
            // SAFETY: as above.
            let mut ls = unsafe { LocalStore::new(m.middle()) };
            run(&l, &mut s, &mut ls, &mut Nothing, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
            assert_eq!(s.preferred(4), sum);
        }
    }
}
