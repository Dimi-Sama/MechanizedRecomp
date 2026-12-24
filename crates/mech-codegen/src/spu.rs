//! SPU programs as native code.
//!
//! Programs arrive in local stores while the game runs, so they are compiled when they are first reached, one region at
//! a time: the code that can be reached from an address through direct branches. Registers live in host registers
//! inside a region and in memory between regions. The interpreter in `mech-spu` defines what every instruction does,
//! and runs the few that are not worth compiling.
//!
//! A register is held as the little-endian number that the big-endian register spells: its first word is lane 3.

pub mod sample;

use crate::program::target;
use anyhow::{Context as _, Result, anyhow, bail};
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types::*;
use cranelift_codegen::ir::{
    AbiParam, Block, ConstantData, Endianness, InstBuilder, MemFlagsData as MemFlags, Signature, Type, UserFuncName,
    Value,
};
use cranelift_codegen::isa::OwnedTargetIsa;
use cranelift_codegen::{Context, ir};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use mech_cache::{Log, Words};
use mech_spu::field::*;
use mech_spu::interp::{self, Environment, LS_ROOM, LS_SIZE, LocalStore, NOTED, Registers, SLOTS};
use mech_spu::{Op, operation};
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
/// Regions that were surprised this often are made again without trusting memory.
const SURPRISES: u32 = 8;
/// So many versions of a region may assume whatever the registers held when they were made. Later ones only assume
/// what they have in common with those.
const VERSIONS: usize = 2;

/// Marked parts of a local store.
const PARTS: usize = (LS_SIZE / NOTED) as usize;

type Entry = unsafe extern "C" fn(*mut Registers, *mut u8, *mut c_void, *const AtomicBool) -> u32;

/// Host functions for channel instructions.
struct Calls {
    read: usize,
    write: usize,
    count: usize,
}
impl Calls {
    fn new<E: Environment>() -> Calls {
        Calls {
            read: read::<E> as *const () as usize,
            write: write::<E> as *const () as usize,
            count: count::<E> as *const () as usize,
        }
    }
}

pub struct Region {
    entry: Entry,
    memory: region::Allocation,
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
    /// What constants in memory held. The code itself looks whether they still do.
    constants: Vec<(u32, u128)>,
    /// How often they did not.
    surprises: AtomicU32,
}
// SAFETY: the memory is written once before the region is shared, and only read and executed after that.
unsafe impl Send for Region {}
// SAFETY: as above.
unsafe impl Sync for Region {}

impl Region {
    fn matches(&self, ls: &LocalStore) -> bool {
        self.source.iter().all(|(at, b)| *ls.bytes(*at, b.len() as u32) == **b)
    }
    fn trusted(&self) -> bool {
        self.surprises.load(Ordering::Relaxed) < SURPRISES
    }
    fn assumes(&self, s: &Registers) -> bool {
        self.assumed.iter().all(|(n, v)| s.r[*n] == *v)
    }
    /// Address; numbers of assumed registers and of constants, and each of them; address, length and instructions of
    /// each run.
    fn record(&self, pc: u32) -> Vec<u8> {
        let mut out = pc.to_le_bytes().to_vec();
        out.extend([self.assumed.len() as u32, self.constants.len() as u32].iter().flat_map(|n| n.to_le_bytes()));
        for (n, v) in
            self.assumed.iter().map(|(n, v)| (*n as u32, v)).chain(self.constants.iter().map(|(a, v)| (*a, v)))
        {
            out.extend(n.to_le_bytes());
            out.extend(v.to_le_bytes());
        }
        for (at, b) in &self.source {
            out.extend([*at, b.len() as u32].iter().flat_map(|n| n.to_le_bytes()));
            out.extend(b);
        }
        out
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

/// What a new version of a region may take for granted.
struct Trust {
    /// Constants in memory.
    memory: bool,
    /// What the versions so far assume.
    versions: Vec<Vec<(usize, u128)>>,
}
impl Trust {
    fn register(&self, n: usize, v: u128) -> bool {
        self.versions.len() < VERSIONS || self.versions.iter().all(|a| a.contains(&(n, v)))
    }
}

/// All compiled regions, shared by all SPUs.
#[derive(Default)]
pub struct Library {
    /// Runs every region a second time in the interpreter and stops with an error where the results differ.
    pub check: bool,
    /// Makes regions that take nothing for granted, to compare with.
    pub plain: bool,
    regions: RwLock<HashMap<u32, Vec<Arc<Region>>>>,
    /// Compilers that nobody uses at the moment.
    compilers: Mutex<Vec<Compiler>>,
    /// Where new regions are written down for the next start.
    log: OnceLock<Mutex<Log>>,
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
        let (pc, r) = each.find(|(_, r)| r.memory.as_range().contains(&host))?;
        Some((pc, r.source.clone()))
    }
    /// The version that assumes most, and what the next one may assume.
    fn find(&self, pc: u32, s: &Registers, ls: &LocalStore) -> (Option<Arc<Region>>, Trust) {
        let mut trust = Trust { memory: true, versions: Vec::new() };
        let all = self.regions.read().unwrap();
        let mut best: Option<&Arc<Region>> = None;
        for r in all.get(&pc).into_iter().flatten().filter(|r| r.matches(ls)) {
            if !r.trusted() {
                trust.memory = false;
                continue;
            }
            trust.versions.push(r.assumed.clone());
            if r.assumes(s) && best.is_none_or(|b| b.assumed.len() < r.assumed.len()) {
                best = Some(r);
            }
        }
        (best.cloned(), trust)
    }

    fn get(&self, pc: u32, s: &Registers, ls: &LocalStore, calls: &Calls) -> Result<Arc<Region>> {
        let (found, trust) = self.find(pc, s, ls);
        if let Some(r) = found {
            return Ok(r);
        }
        let start = std::time::Instant::now();
        let trust = if self.plain { Trust { memory: false, versions: vec![Vec::new(); VERSIONS] } } else { trust };
        let r = self.compile(pc, s, ls, calls, &trust)?;
        let (r, new) = self.keep(pc, r);
        if new {
            self.compiled.fetch_add(1, Ordering::Relaxed);
            self.nanoseconds.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
            if let Some(log) = self.log.get() {
                log.lock().unwrap().add(&r.record(pc));
            }
        }
        Ok(r)
    }

    fn compile(&self, pc: u32, s: &Registers, ls: &LocalStore, calls: &Calls, trust: &Trust) -> Result<Region> {
        let free = self.compilers.lock().unwrap().pop();
        let mut c = match free {
            Some(c) => c,
            None => Compiler { isa: target(true)?, ctx: Context::new(), builder: FunctionBuilderContext::new() },
        };
        let r = c.compile(pc, s, ls, calls, self.check, trust);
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

    /// Compiles what earlier runs needed, in the background, and writes down what this one needs in addition.
    /// Regions are made for one kind of environment, so all runs with this library must use the same.
    pub fn remember<E: Environment>(&'static self, file: &Path, threads: usize) -> Result<()> {
        if self.check {
            // Regions to compare end at other places.
            return Ok(());
        }
        let (log, records) = Log::open(file, RECORDS)?;
        if self.log.set(Mutex::new(log)).is_err() {
            bail!("the library already has a file");
        }
        let work = Arc::new((records, AtomicUsize::new(0)));
        for _ in 0..threads {
            let work = work.clone();
            std::thread::Builder::new().name("prepare spu".into()).spawn(move || {
                let mut memory = vec![0u128; LS_ROOM as usize / 16 + 8];
                let at = memory.as_mut_ptr().cast::<u8>();
                // SAFETY: there is room for a local store after moving to the next multiple of 128, and the memory
                // outlives it.
                let ls = unsafe { LocalStore::new(at.add(at.align_offset(128))) };
                while let Some(r) = work.0.get(work.1.fetch_add(1, Ordering::Relaxed)) {
                    // What does not work out here is made when it is needed.
                    let _ = self.prepare(r, &ls, &Calls::new::<E>());
                }
            })?;
        }
        Ok(())
    }

    fn prepare(&self, record: &[u8], ls: &LocalStore, calls: &Calls) -> Option<()> {
        let mut w = Words::new(record);
        let pc = w.word().filter(|pc| *pc < LS_SIZE && pc % 4 == 0)?;
        let (assumed, constants) = (w.word()?, w.word()?);
        let mut number = |limit: u32| {
            let n = w.word().filter(|n| *n < limit)?;
            Some((n, u128::from_le_bytes(w.bytes(16)?.try_into().ok()?)))
        };
        let assumed: Vec<_> = (0..assumed.min(128)).map(|_| number(128)).collect::<Option<_>>()?;
        let constants: Vec<_> = (0..constants.min(1200)).map(|_| number(LS_SIZE)).collect::<Option<_>>()?;
        let mut source: Vec<(u32, Box<[u8]>)> = Vec::new();
        while !w.is_empty() {
            let (at, len) = (w.word()?, w.word()?);
            let fits = at % 4 == 0 && len % 4 == 0 && len > 0 && at < LS_SIZE && len <= LS_SIZE - at;
            source.push((at, w.bytes(len as usize).filter(|_| fits)?.into()));
        }
        for (at, v) in &constants {
            ls.bytes(at & !15, 16).copy_from_slice(&v.to_be_bytes());
        }
        for (at, b) in &source {
            ls.bytes(*at, b.len() as u32).copy_from_slice(b);
        }
        let mut s = Registers::default();
        for (n, v) in &assumed {
            s.r[*n as usize] = *v;
        }
        // Exactly the version that was used, so what this one assumes is what it may assume.
        let versions = vec![assumed.iter().map(|(n, v)| (*n as usize, *v)).collect(); VERSIONS];
        let r = self.compile(pc, &s, ls, calls, &Trust { memory: true, versions }).ok();
        for (at, len) in
            source.iter().map(|(a, b)| (*a, b.len() as u32)).chain(constants.iter().map(|c| (c.0 & !15, 16)))
        {
            ls.bytes(at, len).fill(0);
        }
        // Compared with memory before each use like all others; this only keeps out what can never be used.
        let r = r.filter(|r| r.source == source && r.assumed.len() == assumed.len())?;
        self.keep(pc, r);
        Some(())
    }
}
/// Layout of the records of [`Library::remember`].
const RECORDS: u32 = 0x5350_0002;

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

/// Denormals are zero, and results round to the nearest.
fn set_float_mode() -> u32 {
    let (mut old, new) = (0u32, 0x9fc0u32);
    // SAFETY: reads and writes the SSE control register through valid addresses; all exceptions stay masked.
    unsafe {
        std::arch::asm!("stmxcsr [{o}]", "ldmxcsr [{n}]", o = in(reg) &mut old, n = in(reg) &new, options(nostack));
    }
    old
}
fn restore_float_mode(old: u32) {
    // SAFETY: a value that `stmxcsr` gave.
    unsafe { std::arch::asm!("ldmxcsr [{o}]", o = in(reg) &old, options(nostack, readonly)) }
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
    let old = set_float_mode();
    let r = run_regions(l, s, ls, env, ending, at);
    restore_float_mode(old);
    r
}
fn run_regions<E: Environment>(
    l: &Library,
    s: &mut Registers,
    ls: &mut LocalStore,
    env: &mut E,
    ending: &AtomicBool,
    at: &AtomicU32,
) -> Result<()> {
    let calls = Calls::new::<E>();
    // The region each address led to last, and when it was compared with memory.
    let mut recent: Vec<Option<(Arc<Region>, u32)>> = vec![None; LS_SIZE as usize / 4];
    let mut changes = Changes { at: [0; PARTS], eight: [0; PARTS / 8], now: 0 };
    let mut copy = if l.check { vec![0u128; LS_ROOM as usize / 16 + 8] } else { Vec::new() };
    let copy = &mut copy[..];
    // An environment without slots knows no copy commands either: these stay empty and mean "the whole local store".
    let mut unused = [0, 0, 0, LS_MASK, 0, 0, 0];
    let slots = env.slots().unwrap_or(&mut unused).as_mut_ptr();
    while !ending.load(Ordering::Relaxed) {
        let pc = s.pc & LS_MASK & !3;
        at.store(pc, Ordering::Relaxed);
        let slot = &mut recent[pc as usize / 4];
        if !slot.as_mut().is_some_and(|(r, seen)| r.assumes(s) && r.trusted() && changes.holds(r, seen, ls)) {
            // Seen before all changes so far, so that the next time compares once more.
            *slot = Some((l.get(pc, s, ls, &calls)?, 0));
        }
        let region = &slot.as_ref().unwrap().0;
        sample::entered(region, s, ls);
        let store = ls.pointer();
        let mut before = l.check.then(|| {
            let at = copy.as_mut_ptr().cast::<u8>();
            // SAFETY: the copy has room for the local store after moving to the next multiple of 128.
            let c = unsafe { LocalStore::new(at.add(at.align_offset(128))) };
            c.all().copy_from_slice(ls.all());
            (s.clone(), c)
        });
        let mut m = Machine { slots, s, ls, env, region: Arc::as_ptr(region) };
        // SAFETY: the code was made for these arguments. It reaches the registers, the local store, and through the
        // host functions the machine, all of which outlive the call and are used by nothing else on this thread.
        let r = unsafe { (region.entry)(m.s, store, (&raw mut m).cast(), ending) };
        let (ls, env) = (&mut *m.ls, &mut *m.env);
        // SAFETY: the pointer was made from `s` above, and the machine is not used again.
        let s = unsafe { &mut *m.s };
        s.pc = r & !3;
        if let Some((b, c)) = &mut before {
            let entry = b.pc;
            if let Err(e) = compare(b, c, s, ls) {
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
        if how == SURPRISE {
            region.surprises.fetch_add(1, Ordering::Relaxed);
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

/// Runs the interpreter from the state before a region until it is where the region left, and compares.
fn compare(b: &mut Registers, c: &mut LocalStore, s: &Registers, ls: &mut LocalStore) -> Result<()> {
    let mut wrong = "never got there".to_string();
    for n in 0..50_000_000 {
        if b.pc == s.pc && (n > 0 || b.r == s.r) {
            let differs = (0..128).filter(|r| b.r[*r] != s.r[*r]);
            let list: Vec<_> = differs.map(|r| format!("r{r} {:032x} is {:032x}", b.r[r], s.r[r])).collect();
            let place = c.all().iter().zip(ls.all().iter()).position(|(a, b)| a != b);
            if list.is_empty() && place.is_none() {
                return Ok(());
            }
            wrong = format!("after {n} instructions {}; memory differs from {place:x?}", list.join(", "));
        }
        if interp::step(b, c, &mut Nothing).is_none() {
            break;
        }
    }
    Err(anyhow!("{wrong}"))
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

/// Registers an instruction reads, as far as it matters for loading them.
fn reads(w: u32) -> [usize; 3] {
    [ra(w), rb(w), rt(w)]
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
}
impl Shape {
    fn new(entry: u32, ls: &LocalStore, pure: bool) -> Shape {
        let mut words: BTreeMap<u32, u32> = BTreeMap::new();
        let mut starts = BTreeSet::from([entry]);
        let mut todo = vec![entry];
        while let Some(mut pc) = todo.pop() {
            while words.len() < MOST && !words.contains_key(&pc) {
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
        let mut shape = Shape { pure, blocks, returns: BTreeMap::new() };
        shape.returns = shape.returns();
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

    /// Registers that may have been written when a block starts.
    fn dirty(&self) -> BTreeMap<u32, u128> {
        let mut at: BTreeMap<u32, u128> = self.blocks.keys().map(|k| (*k, 0)).collect();
        let own: BTreeMap<u32, u128> = self
            .blocks
            .iter()
            .map(|(k, b)| (*k, b.iter().filter_map(|w| writes(*w)).fold(0, |m, r| m | 1 << r)))
            .collect();
        loop {
            let mut changed = false;
            for k in self.blocks.keys() {
                let out = at[k] | own[k];
                for n in self.next(*k) {
                    let m = at.get_mut(&n).unwrap();
                    changed |= *m | out != *m;
                    *m |= out;
                }
            }
            if !changed {
                return at;
            }
        }
    }

    /// Follows known values through the region. `at` gives what is known when a block starts, `constants` which loads
    /// were trusted, and `assumed` what has to be true for all this when the region starts.
    fn known(&self, entry: u32, s: &Registers, ls: &LocalStore, trust: &Trust) -> Known {
        let controls = |w: &u32| (operation(*w) == Some(Op::Shufb)).then(|| rt(*w));
        let wanted = self.blocks.values().flatten().filter_map(controls).fold(0u128, |m, r| m | 1 << r);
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
        let mut known = Known { wanted, trust: trust.memory, assumed, at: BTreeMap::new(), constants: BTreeMap::new() };
        known.at.insert(entry, known.assumed.clone());
        let mut todo = vec![entry];
        while let Some(k) = todo.pop() {
            let mut state = known.at[&k].clone();
            for (n, w) in self.blocks[&k].iter().enumerate() {
                known.step(k + n as u32 * 4, *w, &mut state, ls);
            }
            for n in self.next(k) {
                let old = known.at.get(&n);
                let mut new = old.unwrap_or(&state).clone();
                new.retain(|r, v| state.get(r) == Some(v));
                if old != Some(&new) {
                    known.at.insert(n, new);
                    todo.push(n);
                }
            }
        }
        known
    }

    fn source(&self) -> Vec<(u32, Box<[u8]>)> {
        let mut runs: Vec<(u32, Vec<u8>)> = Vec::new();
        for (at, b) in &self.blocks {
            let raw = b.iter().flat_map(|w| w.to_be_bytes());
            match runs.last_mut() {
                Some((s, r)) if *s + r.len() as u32 == *at => r.extend(raw),
                _ => runs.push((*at, raw.collect())),
            }
        }
        runs.into_iter().map(|(s, r)| (s, r.into())).collect()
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
}
impl Known {
    /// Takes an instruction into account.
    fn step(&mut self, pc: u32, w: u32, state: &mut BTreeMap<usize, u128>, ls: &LocalStore) {
        use Op::*;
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
                let v = Some(ls.quad(from)).filter(|v| v.to_le_bytes().iter().all(|b| matches!(b, 0..0x20 | 0x80..)));
                v.map(|v| self.constants.entry(pc).or_insert((from, v)).1)
            }
            _ => None,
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
        entry: u32,
        s: &Registers,
        ls: &LocalStore,
        calls: &Calls,
        pure: bool,
        trust: &Trust,
    ) -> Result<Region> {
        let shape = Shape::new(entry, ls, pure);
        let known = shape.known(entry, s, ls, trust);
        let assumed = known.assumed.iter().map(|(n, v)| (*n, *v)).collect();
        let constants: BTreeSet<_> = known.constants.values().copied().collect();
        let pointer = self.isa.pointer_type();
        self.ctx.clear();
        let mut sig = Signature::new(self.isa.default_call_conv());
        sig.params = vec![AbiParam::new(pointer); 4];
        sig.returns = vec![AbiParam::new(I32)];
        self.ctx.func = ir::Function::with_name_signature(UserFuncName::user(0, entry), sig);
        let mut b = FunctionBuilder::new(&mut self.ctx.func, &mut self.builder);
        let first = b.create_block();
        b.append_block_params_for_function_params(first);
        b.switch_to_block(first);
        let p = b.block_params(first).to_vec();
        let used: BTreeSet<usize> =
            shape.blocks.values().flatten().flat_map(|w| reads(*w).into_iter().chain(writes(*w))).collect();
        let vars: HashMap<usize, Variable> = used.iter().map(|r| (*r, b.declare_var(I32X4))).collect();
        for (r, v) in &vars {
            let x = b.ins().load(I32X4, MemFlags::trusted(), p[0], *r as i32 * 16);
            b.def_var(*v, x);
        }
        let blocks: BTreeMap<u32, Block> = shape.blocks.keys().map(|k| (*k, b.create_block())).collect();
        b.ins().jump(blocks[&entry], &[]);
        let dirty = shape.dirty();
        let mut t = Translate {
            conv: self.isa.default_call_conv(),
            pointer,
            b,
            p,
            vars,
            blocks,
            loose: BTreeSet::new(),
            finite: BTreeSet::new(),
            dirty: 0,
            calls,
            pure,
            ls,
            state: BTreeMap::new(),
            known,
            returns: shape.returns.clone(),
        };
        for (start, words) in &shape.blocks {
            t.b.switch_to_block(t.blocks[start]);
            t.dirty = dirty[start];
            t.state = t.known.at.get(start).cloned().unwrap_or_default();
            t.block(*start, words);
        }
        t.b.seal_all_blocks();
        t.b.finalize(self.isa.frontend_config());
        let code = self
            .ctx
            .compile(&*self.isa, &mut ControlPlane::default())
            .map_err(|e| anyhow!("SPU code at {entry:#x}: {:?}", e.inner))?;
        let code = code.code_buffer();
        let mut memory = region::alloc(code.len(), region::Protection::READ_WRITE).context("code memory")?;
        // SAFETY: the allocation holds the code and is not shared yet; the result has the signature given above.
        let entry = unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), memory.as_mut_ptr::<u8>(), code.len());
            region::protect(memory.as_ptr::<u8>(), code.len(), region::Protection::READ_EXECUTE)?;
            std::mem::transmute::<*const u8, Entry>(memory.as_ptr::<u8>())
        };
        let source = shape.source();
        let parts: Vec<_> = source.iter().map(|(at, b)| (at / NOTED, (at + b.len() as u32 - 1) / NOTED)).collect();
        let mut covers = [0; PARTS / 64];
        let mut marks = BTreeMap::new();
        for part in parts.iter().flat_map(|(a, b)| *a..=*b) {
            covers[part as usize / 64] |= 1 << (part % 64);
            *marks.entry(part / 8).or_insert(0) |= 0xff << (part % 8 * 8);
        }
        let marks = marks.into_iter().collect();
        let constants = constants.into_iter().collect();
        Ok(Region { entry, memory, source, parts, covers, marks, assumed, constants, surprises: AtomicU32::new(0) })
    }
}

struct Translate<'a> {
    b: FunctionBuilder<'a>,
    conv: cranelift_codegen::isa::CallConv,
    pointer: Type,
    /// Registers, local store, machine, end flag.
    p: Vec<Value>,
    vars: HashMap<usize, Variable>,
    blocks: BTreeMap<u32, Block>,
    /// Registers with a float result that may be a negative zero, which the SPU does not have.
    loose: BTreeSet<usize>,
    /// Registers known to hold only what the host sees as ordinary numbers.
    finite: BTreeSet<usize>,
    /// Registers that memory does not have yet.
    dirty: u128,
    calls: &'a Calls,
    pure: bool,
    ls: &'a LocalStore,
    known: Known,
    /// See [`Shape::returns`].
    returns: BTreeMap<u32, BTreeSet<u32>>,
    /// Registers whose value is known at this point.
    state: BTreeMap<usize, u128>,
}

const LITTLE: MemFlags = MemFlags::new().with_endianness(Endianness::Little);

impl Translate<'_> {
    fn cast(&mut self, t: Type, v: Value) -> Value {
        if self.b.func.dfg.value_type(v) == t { v } else { self.b.ins().bitcast(t, LITTLE, v) }
    }
    /// Register as lanes of a type, for anything that looks at bits.
    fn r(&mut self, t: Type, n: usize) -> Value {
        if self.loose.remove(&n) {
            let v = self.b.use_var(self.vars[&n]);
            let f = self.cast(F32X4, v);
            let zero = self.splat_f(0.0);
            let v = self.b.ins().fadd(f, zero);
            let v = self.cast(I32X4, v);
            self.b.def_var(self.vars[&n], v);
        }
        let v = self.b.use_var(self.vars[&n]);
        self.cast(t, v)
    }
    /// Register as singles, for arithmetic, where the sign of zero does not matter. What the host would take for an
    /// infinity or not a number becomes the largest number.
    fn f(&mut self, n: usize) -> Value {
        let mut v = self.b.use_var(self.vars[&n]);
        if !self.finite.contains(&n) {
            let (most, least) = (self.splat(I32X4, f32::MAX.to_bits()), self.splat(I32X4, f32::MIN.to_bits()));
            v = self.cast(I32X4, v);
            v = self.b.ins().smin(v, most);
            v = self.b.ins().umin(v, least);
        }
        self.cast(F32X4, v)
    }
    fn set(&mut self, n: usize, v: Value) {
        let v = self.cast(I32X4, v);
        self.b.def_var(self.vars[&n], v);
        self.loose.remove(&n);
        self.finite.remove(&n);
        self.dirty |= 1 << n;
    }
    /// A result in singles: nothing is larger than the largest number, and nothing is "not a number".
    fn set_f(&mut self, n: usize, v: Value) {
        let (most, least) = (self.splat_f(f32::MAX), self.splat_f(f32::MIN));
        let c = self.b.ins().fcmp(FloatCC::LessThan, v, most);
        let v = self.pick(c, v, most);
        let c = self.b.ins().fcmp(FloatCC::LessThan, least, v);
        let v = self.pick(c, v, least);
        self.set(n, v);
        self.loose.insert(n);
        self.finite.insert(n);
    }
    /// Lanes of `x` where the mask is set, else of `y`.
    fn pick(&mut self, mask: Value, x: Value, y: Value) -> Value {
        let t = self.b.func.dfg.value_type(x);
        let mask = self.cast(t, mask);
        self.b.ins().bitselect(mask, x, y)
    }
    fn number(&mut self, t: Type, v: u128) -> Value {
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
        let v = self.r(I32X4, n);
        self.b.ins().extractlane(v, 3)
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
    fn place(&mut self, at: Value) -> Value {
        let at = self.b.ins().band_imm_u(at, (LS_MASK & !15) as i64);
        let at = self.b.ins().uextend(self.pointer, at);
        self.b.ins().iadd(self.p[1], at)
    }
    fn address(&mut self, w: u32, indexed: bool) -> Value {
        let a = self.first(ra(w));
        if indexed {
            let b = self.first(rb(w));
            self.b.ins().iadd(a, b)
        } else {
            self.b.ins().iadd_imm_u(a, (i10(w) << 4) as u32 as i64)
        }
    }
    fn load(&mut self, w: u32, at: Value) {
        let p = self.place(at);
        let v = self.b.ins().load(I8X16, MemFlags::trusted(), p, 0);
        let v = self.flip(v);
        self.set(rt(w), v);
    }
    fn store(&mut self, w: u32, at: Value) {
        let v = self.r(I8X16, rt(w));
        let v = self.flip(v);
        let p = self.place(at);
        self.b.ins().store(MemFlags::trusted(), v, p, 0);
        // The mark of these bytes; see `LocalStore::mark`.
        let part = self.b.ins().band_imm_u(at, LS_MASK as i64);
        let part = self.b.ins().ushr_imm_u(part, NOTED.trailing_zeros() as i64);
        let part = self.b.ins().uextend(self.pointer, part);
        let mark = self.b.ins().iadd(self.p[1], part);
        let one = self.b.ins().iconst(ir::types::I8, 1);
        self.b.ins().store(MemFlags::trusted(), one, mark, LS_SIZE as i32);
    }
    fn constant(&mut self, v: u32) -> Value {
        self.b.ins().iconst(I32, v as i64)
    }

    /// Makes float results that are still loose what the SPU would hold.
    fn settle(&mut self) {
        for n in self.loose.clone() {
            self.r(I32X4, n);
        }
    }
    fn save(&mut self) {
        self.settle();
        for n in (0..128).filter(|n| self.dirty >> n & 1 != 0) {
            let v = self.b.use_var(self.vars[&n]);
            self.b.ins().store(MemFlags::trusted(), v, self.p[0], n as i32 * 16);
        }
    }
    fn leave(&mut self, to: Value) {
        self.save();
        self.b.ins().return_(&[to]);
    }
    fn leave_to(&mut self, pc: u32, how: u32) {
        let v = self.constant(pc & LS_MASK | how);
        self.leave(v);
    }
    /// Goes to an address, inside the region if it is there. `from` is where the branch is.
    fn go(&mut self, from: u32, to: u32) {
        let Some(&block) = self.blocks.get(&to) else { return self.leave_to(to, 0) };
        self.settle();
        if to <= from {
            // Every loop looks whether the group is being ended.
            let end = self.b.ins().load(I8, MemFlags::new().with_notrap(), self.p[3], 0);
            let out = self.b.create_block();
            self.b.set_cold_block(out);
            self.b.ins().brif(end, out, &[], block, &[]);
            self.b.switch_to_block(out);
            self.leave_to(to, 0);
        } else {
            self.b.ins().jump(block, &[]);
        }
    }
    /// Splits off a path that is taken if `c` is set, and goes on where it is not. Both start with the same state.
    fn branch(&mut self, c: Value, taken: impl FnOnce(&mut Self)) {
        self.settle();
        let (yes, no) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(c, yes, &[], no, &[]);
        self.b.switch_to_block(yes);
        let dirty = self.dirty;
        taken(self);
        self.dirty = dirty;
        self.b.switch_to_block(no);
    }

    fn call(&mut self, f: usize, params: &[Value], returns: Type) -> Value {
        let mut sig = Signature::new(self.conv);
        sig.params = params.iter().map(|p| AbiParam::new(self.b.func.dfg.value_type(*p))).collect();
        sig.returns = vec![AbiParam::new(returns)];
        let sig = self.b.import_signature(sig);
        let f = self.b.ins().iconst(self.pointer, f as i64);
        let c = self.b.ins().call_indirect(sig, f, params);
        self.b.inst_results(c)[0]
    }

    fn block(&mut self, start: u32, words: &[u32]) {
        self.loose.clear();
        self.finite.clear();
        let mut pc = start;
        for w in words {
            if self.instruction(pc, *w) {
                return;
            }
            self.known.step(pc, *w, &mut self.state, self.ls);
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
        let a = self.first(ra(w));
        let at = if indexed {
            let b = self.first(rb(w));
            self.b.ins().iadd(a, b)
        } else {
            self.b.ins().iadd_imm_u(a, i7(w) as i64)
        };
        let at = self.b.ins().band_imm_u(at, 15);
        let at = self.b.ins().ishl_imm_u(at, 4);
        let at = self.b.ins().uextend(self.pointer, at);
        let table = self.b.ins().iconst(self.pointer, INSERTIONS[size].as_ptr() as i64);
        let p = self.b.ins().iadd(table, at);
        let v = self.b.ins().load(I32X4, MemFlags::trusted().with_readonly(true), p, 0);
        self.set(rt(w), v);
    }

    /// Loads what the code after it relies on, or leaves before the load if something else is there.
    fn load_known(&mut self, pc: u32, n: usize, at: Value, v: u128) {
        let p = self.place(at);
        let got = self.b.ins().load(I32X4, MemFlags::trusted(), p, 0);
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
            finite &= self.finite.contains(&n);
            loose |= self.loose.contains(&n);
        }
        let get = |s: &mut Self, n: usize| {
            let v = if finite { s.b.use_var(s.vars[&n]) } else { s.r(I32X4, n) };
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
            self.finite.insert(rt4(w));
            if loose {
                self.loose.insert(rt4(w));
            }
        }
    }

    fn shufb(&mut self, w: u32) {
        if let Some(v) = self.state.get(&rt(w)) {
            return self.shufb_by(w, *v);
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
        let v = self.b.use_var(self.vars[&n]);
        let v = self.cast(I32X4, v);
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
    /// Doubles; the first one is lane 1.
    fn d(&mut self, n: usize) -> Value {
        self.r(F64X2, n)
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
                self.load(w, at)
            }
            Lqa | Lqr => {
                let at = self.constant(if op == Lqa { (i16(w) as u32) << 2 } else { near });
                match self.known.constants.get(&pc).copied() {
                    Some((_, v)) => self.load_known(pc, t, at, v),
                    None => self.load(w, at),
                }
            }
            Stqd | Stqx => {
                let at = self.address(w, op == Stqx);
                self.store(w, at)
            }
            Stqa | Stqr => {
                let at = self.constant(if op == Stqa { (i16(w) as u32) << 2 } else { near });
                self.store(w, at)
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
                let v = self.splat(I32X4, v);
                self.set(t, v)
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
            Ai => by!(I32X4, iadd),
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
                let link = self.constant(next);
                self.set_first(t, link);
                self.go(pc, if op == Brsl { near } else { (i16(w) as u32) << 2 & LS_MASK });
                return true;
            }
            Bi | Bisl => {
                let to = self.first(ra(w));
                if op == Bisl {
                    let link = self.constant(next);
                    self.set_first(t, link);
                }
                let to = self.b.ins().band_imm_u(to, (LS_MASK & !3) as i64);
                for site in self.returns.get(&pc).cloned().unwrap_or_default() {
                    let here = self.b.ins().icmp_imm_u(IntCC::Equal, to, site as i64);
                    self.branch(here, |s| s.go(pc, site));
                }
                self.leave(to);
                return true;
            }
            Brz | Brnz | Brhz | Brhnz | Biz | Binz | Bihz | Bihnz => {
                let mut c = self.first(t);
                if matches!(op, Brhz | Brhnz | Bihz | Bihnz) {
                    c = self.b.ins().band_imm_u(c, 0xffff);
                }
                let cc = if matches!(op, Brz | Brhz | Biz | Bihz) { IntCC::Equal } else { IntCC::NotEqual };
                let c = self.b.ins().icmp_imm_u(cc, c, 0);
                if matches!(op, Brz | Brnz | Brhz | Brhnz) {
                    self.branch(c, |s| s.go(pc, near));
                    self.go(pc, next);
                    return true;
                }
                let to = self.first(ra(w));
                self.branch(c, |s| {
                    let to = s.b.ins().band_imm_u(to, (LS_MASK & !3) as i64);
                    s.leave(to)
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
                let (a, b) = (self.f(ra(w)), self.f(rb(w)));
                let v = match op {
                    Fa => self.b.ins().fadd(a, b),
                    Fs => self.b.ins().fsub(a, b),
                    _ => self.b.ins().fmul(a, b),
                };
                self.set_f(t, v)
            }
            Fma | Fms | Fnms => {
                let (mut a, b, mut c) = (self.f(ra(w)), self.f(rb(w)), self.f(t));
                match op {
                    Fms => c = self.b.ins().fneg(c),
                    Fnms => a = self.b.ins().fneg(a),
                    _ => {}
                }
                let v = self.b.ins().fma(a, b, c);
                self.set_f(rt4(w), v)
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
                let v = if self.finite.contains(&ra(w)) && self.finite.contains(&rb(w)) {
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
                let k = self.splat_f(2f32.powi(i8(w) as i32 - 155));
                let v = self.b.ins().fmul(v, k);
                self.set_f(t, v)
            }
            Cflts | Cfltu => {
                let a = self.f(ra(w));
                let n = 173 - i8(w) as i32;
                if !(-126..=127).contains(&n) {
                    self.leave_to(pc, INTERPRET);
                    return true;
                }
                let k = self.splat_f(2f32.powi(n));
                let v = self.b.ins().fmul(a, k);
                let v = if op == Cflts {
                    self.b.ins().fcvt_to_sint_sat(I32X4, v)
                } else {
                    self.b.ins().fcvt_to_uint_sat(I32X4, v)
                };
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
            Frds => {
                let a = self.d(ra(w));
                let v = self.b.ins().fvdemote(a);
                let v = self.cast(I8X16, v);
                let zero = self.number(I8X16, 0);
                let v = self.shuffle(v, zero, [16, 16, 16, 16, 0, 1, 2, 3, 16, 16, 16, 16, 4, 5, 6, 7]);
                let v = self.cast(F32X4, v);
                self.set_f(t, v)
            }

            Dfa => two!(F64X2, fadd),
            Dfs => two!(F64X2, fsub),
            Dfm => two!(F64X2, fmul),
            Dfma | Dfms | Dfnms | Dfnma => {
                let (a, b, mut c) = (self.d(ra(w)), self.d(rb(w)), self.d(t));
                if matches!(op, Dfms | Dfnms) {
                    c = self.b.ins().fneg(c);
                }
                let mut v = self.b.ins().fma(a, b, c);
                if matches!(op, Dfnms | Dfnma) {
                    v = self.b.ins().fneg(v);
                }
                self.set(t, v)
            }
            Fscrrd => {
                let v = self.number(I32X4, 0);
                self.set(t, v)
            }

            Rdch | Wrch | Rchcnt if self.pure => {
                self.leave_to(pc, INTERPRET);
                return true;
            }
            Rdch => {
                let (c, at) = (self.constant(ra(w) as u32), self.constant(pc));
                let v = self.call(self.calls.read, &[self.p[2], c, at], I64);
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
                let (c, at) = (self.constant(ra(w) as u32), self.constant(pc));
                let r = self.call(self.calls.write, &[self.p[2], c, v, at], I32);
                if matches!(ra(w) as u32, COMMAND | LIST_GO_ON) {
                    let replaced = self.b.ins().icmp_imm_u(IntCC::Equal, r, 2);
                    self.branch(replaced, |s| s.leave_to(next, 0));
                }
                self.branch(r, |s| s.leave_to(pc, ENDED))
            }
            Rchcnt => {
                let (c, at) = (self.constant(ra(w) as u32), self.constant(pc));
                let v = self.call(self.calls.count, &[self.p[2], c, at], I32);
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

    #[repr(C, align(128))]
    struct Memory([u8; LS_SIZE as usize], [u8; (LS_ROOM - LS_SIZE) as usize]);
    impl Memory {
        fn pointer(&mut self) -> *mut u8 {
            (&raw mut *self).cast()
        }
    }
    fn memory() -> Box<Memory> {
        // SAFETY: all zeros is a valid array of bytes.
        unsafe { Box::new_zeroed().assume_init() }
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
                let (mut m1, mut m2) = (memory(), memory());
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
                m2.0.copy_from_slice(&m1.0);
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
                let (mut a, mut b) = unsafe { (LocalStore::new(m1.pointer()), LocalStore::new(m2.pointer())) };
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
            let (mut m1, mut m2) = (memory(), memory());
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
                m2.0.copy_from_slice(&m1.0);
                m2.0[0x100 + count * 4..0x104 + count * 4].fill(0);
                let (mut s1, mut s2) = (start.clone(), start.clone());
                // SAFETY: an aligned block of the right size that outlives the store. No instruction here writes to it.
                let mut ls = unsafe { LocalStore::new(m2.pointer()) };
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
        let mut m = memory();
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
        let mut ls = unsafe { LocalStore::new(m.pointer()) };
        run(&l, &mut s, &mut ls, &mut Nothing, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
        assert_eq!(s.preferred(4), 5 + 7 + 7);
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
            let mut ls = unsafe { LocalStore::new(m.pointer()) };
            run(&l, &mut s, &mut ls, &mut Nothing, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
            assert_eq!(s.preferred(4), sum);
        }
    }
}
