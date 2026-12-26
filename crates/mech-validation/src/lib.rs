//! Differential testing: real functions of the game run from the same random state in the reference interpreter and as
//! generated code, and afterwards every register and every byte of touched memory must be the same.
//!
//! A run counts only if the interpreter finishes it. Runs that leave mapped memory, reach the system, or take too long
//! are discarded and reported as such, so coverage is what the numbers say and no more.

pub mod instructions;

use anyhow::Result;
use mech_analysis::functions::Code;
use mech_analysis::{Analysis, Exit};
use mech_codegen::Image;
use mech_codegen::effects::{CA, CR, CTR, FPR, LR, OV, REGS, Set, VR};
use mech_codegen::needs::Needs;
use mech_codegen::run::{Callbacks, Loaded, Thread};
use mech_elf::{Elf, PT_LOAD};
use mech_memory::GuestMemory;
use mech_ppu::interp::{Cpu, Memory, Next, Trap};
use mech_ppu::{Insn, Op, decode};
use rayon::prelude::*;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Instant;

const SCRATCH: u32 = 0x4000_0000;
const SCRATCH_LEN: u32 = 0x1_0000;
const STACK: u32 = 0x5000_0000;
const STACK_LEN: u32 = 0x4_0000;
const TLS: u32 = 0x5100_0000;
const TLS_LEN: u32 = 0x1_0000;
/// Return address of the outermost call.
const END: u32 = 0xdead_0000;
const MAX_STEPS: usize = 50_000;

/// xorshift64*: small, fast and repeatable.
pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u32) -> u32 {
        ((self.next() >> 32) * n as u64 >> 32) as u32
    }
    fn single(&mut self) -> f32 {
        match self.below(8) {
            0 => 0.0,
            1 => 1.0,
            2 => -1.0,
            3 => self.below(1000) as f32,
            _ => (self.below(2_000_001) as f32 / 1000.0 - 1000.0) * 0.37,
        }
    }
}

/// Memory with a log of what was there before each write.
struct Logged<'a> {
    memory: &'a mut GuestMemory,
    log: Vec<(u32, u8, [u8; 16])>,
    read_only_below: u32,
}
impl Memory for Logged<'_> {
    fn read(&mut self, a: u32, out: &mut [u8]) -> Option<()> {
        out.copy_from_slice(self.memory.get(a, out.len())?);
        Some(())
    }
    fn write(&mut self, a: u32, data: &[u8]) -> Option<()> {
        if a < self.read_only_below {
            return None;
        }
        for (n, part) in data.chunks(16).enumerate() {
            let a = a + n as u32 * 16;
            let m = self.memory.get_mut(a, part.len())?;
            let mut old = [0; 16];
            old[..part.len()].copy_from_slice(m);
            self.log.push((a, part.len() as u8, old));
            m.copy_from_slice(part);
        }
        Some(())
    }
}

/// Unlogged access, for instructions that generated code leaves to the interpreter.
struct Raw(*mut u8);
impl Memory for Raw {
    fn read(&mut self, a: u32, out: &mut [u8]) -> Option<()> {
        // SAFETY: inside the reservation; an uncommitted page faults, which the crash handler reports.
        unsafe { std::ptr::copy_nonoverlapping(self.0.add(a as usize), out.as_mut_ptr(), out.len()) };
        Some(())
    }
    fn write(&mut self, a: u32, data: &[u8]) -> Option<()> {
        // SAFETY: as above.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), self.0.add(a as usize), data.len()) };
        Some(())
    }
}

thread_local! {
    /// The function this worker runs as native code right now, for the crash report.
    static RUNNING: Cell<u32> = const { Cell::new(0) };
}

extern "C" fn on_step(t: *mut Thread, memory: *mut u8, pc: u32, insn: u32) {
    // SAFETY: generated code passes its own thread block, which nothing else uses during the call.
    let cpu = unsafe { &mut (*t).cpu };
    if let Err(e) = cpu.step(pc, Insn(insn), &mut Raw(memory)) {
        stop(&format!("{e:?} at {pc:#x}, which the interpreter did not reach"));
    }
}
extern "C" fn on_import(_: *mut Thread, _: *mut u8, n: u32) {
    stop(&format!("import {n}, which the interpreter did not reach"));
}
extern "C" fn on_missing(_: *mut Thread, _: *mut u8, target: u32) {
    stop(&format!("no compiled function at {target:#x}"));
}
fn stop(why: &str) -> ! {
    eprintln!("native code diverged near function {:#x}: {why}", RUNNING.get());
    std::process::exit(3)
}

#[derive(Debug, Default)]
pub struct Report {
    pub functions: usize,
    /// Functions with at least one compared run.
    pub covered: usize,
    pub runs_compared: usize,
    /// Different instruction addresses the compared runs executed.
    pub instructions_covered: usize,
    pub steps_compared: usize,
    /// Runs equal except for the bits of a NaN.
    pub nan_only: usize,
    pub discarded: BTreeMap<String, usize>,
    pub mismatches: Vec<(u32, String)>,
    pub opcodes: BTreeMap<&'static str, usize>,
}

fn is_return(code: &Code, pc: u32) -> bool {
    code.get(pc).and_then(decode) == Some(Op::Bclr)
}

fn nan32(a: u32, b: u32) -> bool {
    f32::from_bits(a).is_nan() && f32::from_bits(b).is_nan()
}
fn nan64(a: u64, b: u64) -> bool {
    f64::from_bits(a).is_nan() && f64::from_bits(b).is_nan()
}

/// `Ok(true)` if the states differ only in NaN bits.
fn compare_cpu(want: &Cpu, got: &Cpu) -> Result<bool, String> {
    let mut nan = false;
    for r in 0..32 {
        let (a, b) = (want.gpr[r], got.gpr[r]);
        if a != b {
            // NaN bits read back as an integer. With several NaN operands, x86 picks one by the encoding of the
            // instruction, so the two sides may carry different ones.
            if !(a >> 32 == b >> 32 && nan32(a as u32, b as u32)) {
                return Err(format!("r{r}: want {a:#x}, got {b:#x}"));
            }
            nan = true;
        }
        if want.fpr[r] != got.fpr[r] {
            if !nan64(want.fpr[r], got.fpr[r]) {
                return Err(format!("f{r}: want {:#x}, got {:#x}", want.fpr[r], got.fpr[r]));
            }
            nan = true;
        }
        if want.vr[r] != got.vr[r] {
            if (0..4).any(|l| {
                let (a, b) = ((want.vr[r] >> (32 * l)) as u32, (got.vr[r] >> (32 * l)) as u32);
                a != b && !nan32(a, b)
            }) {
                return Err(format!("v{r}: want {:#034x}, got {:#034x}", want.vr[r], got.vr[r]));
            }
            nan = true;
        }
    }
    let rest = |c: &Cpu| (c.lr, c.ctr, c.cr, c.ca, c.ov, c.so);
    if rest(want) != rest(got) {
        return Err(format!("(lr, ctr, cr, ca, ov, so): want {:x?}, got {:x?}", rest(want), rest(got)));
    }
    Ok(nan)
}

/// Leaves out what nothing reads any more after a function, by giving it the value it should have.
fn forgive(want: &Cpu, got: &mut Cpu, needed: Set) {
    for r in (0..REGS).filter(|r| !needed.has(*r)) {
        match r {
            0..FPR => got.gpr[r] = want.gpr[r],
            FPR..VR => got.fpr[r - FPR] = want.fpr[r - FPR],
            VR..CR => got.vr[r - VR] = want.vr[r - VR],
            CR..LR => got.cr[r - CR] = want.cr[r - CR],
            LR => got.lr = want.lr,
            CTR => got.ctr = want.ctr,
            CA => got.ca = want.ca,
            OV => got.ov = want.ov,
            _ => got.so = want.so,
        }
    }
}
/// The flags that functions preserve, in a saved condition register.
const PRESERVED: u32 = 0x00ff_f000;

struct Worker<'a> {
    /// What each function has to keep up to date, if the program was compiled that way.
    needs: Option<&'a Needs>,
    memory: GuestMemory,
    loaded: &'a Loaded,
    image: &'a Image,
    data_start: u32,
    pristine: Vec<u8>,
}

impl<'a> Worker<'a> {
    fn new(elf: &Elf, image: &'a Image, loaded: &'a Loaded, needs: Option<&'a Needs>) -> Result<Worker<'a>> {
        let mut memory = GuestMemory::new()?;
        for s in elf.segments.iter().filter(|s| s.kind == PT_LOAD && s.mem_size > 0) {
            memory.commit(s.vaddr as u32, s.mem_size as u32)?;
            memory
                .get_mut(s.vaddr as u32, s.file_size as usize)
                .unwrap()
                .copy_from_slice(&elf.data[s.offset as usize..(s.offset + s.file_size) as usize]);
        }
        for (a, n) in [(SCRATCH, SCRATCH_LEN), (STACK, STACK_LEN), (TLS, TLS_LEN)] {
            memory.commit(a, n)?;
        }
        let data = elf.segments.iter().find(|s| s.kind == PT_LOAD && s.flags & 1 == 0 && s.mem_size > 0).unwrap();
        let (data_start, len) = (data.vaddr as u32, data.mem_size as usize);
        let pristine = memory.get(data_start, len).unwrap().to_vec();
        Ok(Worker { needs, memory, loaded, image, data_start, pristine })
    }

    fn randomize(&mut self, rng: &mut Rng, toc: u32, descriptors: &[u32]) -> Cpu {
        let word = |rng: &mut Rng| -> u32 {
            match rng.below(10) {
                0..=3 => SCRATCH + rng.below(SCRATCH_LEN / 2) & !15,
                4 => descriptors[rng.below(descriptors.len() as u32) as usize],
                5 | 6 => rng.below(16),
                7 => rng.single().to_bits(),
                8 => 0,
                _ => rng.next() as u32,
            }
        };
        for w in self.memory.get_mut(SCRATCH, SCRATCH_LEN as usize).unwrap().chunks_exact_mut(4) {
            w.copy_from_slice(&word(rng).to_be_bytes());
        }
        self.memory.get_mut(STACK, STACK_LEN as usize).unwrap().fill(0);
        let mut c = Cpu::default();
        for r in 0..32 {
            c.gpr[r] = word(rng) as u64;
            c.fpr[r] = (rng.single() as f64).to_bits();
            c.vr[r] = (0..4).fold(0, |v, _| v << 32 | rng.single().to_bits() as u128);
        }
        // Arguments are more often pointers than anything else.
        for r in &mut c.gpr[3..11] {
            if rng.below(3) != 0 {
                *r = (SCRATCH + rng.below(SCRATCH_LEN / 2) & !15) as u64;
            }
        }
        for b in &mut c.cr {
            *b = (rng.next() >> 63) as u8;
        }
        c.ca = (rng.next() >> 63) as u8;
        c.gpr[1] = (STACK + STACK_LEN - 0x1000) as u64;
        c.gpr[2] = toc as u64;
        c.gpr[13] = (TLS + 0x7030) as u64;
        c.lr = END as u64;
        c
    }

    /// Compares one run. `Err` holds the reason it was discarded.
    #[allow(clippy::type_complexity)]
    fn run(
        &mut self,
        start: u32,
        code: &Code,
        before: &Cpu,
        imports: &BTreeSet<u32>,
        known: &Known,
        trace: &mut Vec<u32>,
    ) -> Result<Result<bool, String>, String> {
        let mut cpu = before.clone();
        let mut m = Logged { memory: &mut self.memory, log: Vec::new(), read_only_below: self.data_start };
        trace.clear();
        let mut pc = start;
        let end = loop {
            if pc == END {
                break Ok(());
            }
            if trace.len() == MAX_STEPS {
                break Err("too long".to_string());
            }
            if imports.contains(&pc) {
                break Err("reaches an import".into());
            }
            let Some(i) = code.get(pc) else { break Err("jumps outside the code".into()) };
            trace.push(pc);
            pc = match cpu.step(pc, i, &mut m) {
                Ok(Next::Sequential) => pc + 4,
                Ok(Next::Jump(t) | Next::Call(t) | Next::Return(t)) => t,
                Err(Trap::BadAddress(_)) => break Err("leaves mapped memory".into()),
                Err(Trap::Syscall) => break Err("system call".into()),
                Err(Trap::TrapTaken) => break Err("trap instruction".into()),
                Err(Trap::Unimplemented(w)) => {
                    break Err(format!("needs {}", decode(Insn(w)).map_or("unknown", Op::mnemonic)));
                }
            };
        };
        // The program went somewhere the analysis does not know: the most useful thing a run can find.
        let end = end.and_then(|()| {
            let unknown =
                trace.windows(2).find(|w| w[1] != w[0] + 4 && !known.blocks.contains(&w[1]) && !is_return(code, w[0]));
            unknown.map_or(Ok(()), |w| {
                // Calls and jumps through pointers follow the random state and can land anywhere. Direct branches and
                // jump tables are the analysis's own business.
                let pointer = code.get(w[0]).and_then(decode) == Some(Op::Bcctr) && !known.tables.contains(&w[0]);
                Err(if pointer {
                    "follows a made-up code pointer".into()
                } else {
                    format!("missed code at {:#x}, reached from {:#x}", w[1], w[0])
                })
            })
        });
        let log = std::mem::take(&mut m.log);
        // What the interpreter left behind, then the memory as it was.
        let mut written: BTreeMap<u32, (u8, u8)> = BTreeMap::new();
        for (a, n, _) in &log {
            for a in *a..*a + *n as u32 {
                written.entry(a).or_insert_with(|| (self.memory.get(a, 1).unwrap()[0], 0));
            }
        }
        for (a, n, old) in log.iter().rev() {
            self.memory.get_mut(*a, *n as usize).unwrap().copy_from_slice(&old[..*n as usize]);
        }
        end?;

        let Some(offset) = self.offset(start) else { return Err("not compiled".into()) };
        let snapshot: Vec<Vec<u8>> = [(SCRATCH, SCRATCH_LEN), (STACK, STACK_LEN), (TLS, TLS_LEN)]
            .iter()
            .map(|r| self.memory.get(r.0, r.1 as usize).unwrap().to_vec())
            .collect();
        let mut thread =
            self.loaded.thread(self.image, Callbacks { step: on_step, import: on_import, missing: on_missing });
        thread.cpu = before.clone();
        RUNNING.set(start);
        // SAFETY: the interpreter finished the same run without leaving committed memory. If generated code strays from
        // it, an access can only fault inside the reservation, and the crash handler names the function.
        unsafe { self.loaded.call(&mut thread, self.memory.base(), offset) };

        for (a, v) in &mut written {
            v.1 = self.memory.get(*a, 1).unwrap()[0];
        }
        if let Some(n) = self.needs {
            forgive(&cpu, &mut thread.cpu, n.at_return(start));
            // Saved condition registers hold flags that nobody asks for, and so does the register they were read back to.
            // `setjmp` saves them too, in the caller's buffer.
            let next = |pc: &u32| code.get(pc + 4).filter(|i| decode(*i) == Some(Op::Std) && i.ra() == 3);
            let buffer = trace.iter().any(|pc| code.get(*pc).and_then(decode) == Some(Op::Mfcr) && next(pc).is_some());
            let saved = |a: &u32| {
                let word = |side: fn(&(u8, u8)) -> u8| {
                    (0..4).try_fold(0, |x, k| Some(x << 8 | side(written.get(&(a + k))?) as u32))
                };
                let place = a % 16 == 8 && a.wrapping_sub(STACK) < STACK_LEN || a % 8 == 4 && buffer;
                let (x, y) = word(|v| v.0).zip(word(|v| v.1)).filter(|_| place)?;
                (x != y && (x ^ y) & PRESERVED == 0).then_some((*a, x as u64, y as u64))
            };
            for (a, x, y) in written.keys().filter_map(saved).collect::<Vec<_>>() {
                (a..a + 4).for_each(|a| {
                    written.remove(&a);
                });
                for r in [0, 12] {
                    if (cpu.gpr[r], thread.cpu.gpr[r]) == (x, y) {
                        thread.cpu.gpr[r] = x;
                    }
                }
            }
        }
        let mut result = compare_cpu(&cpu, &thread.cpu);
        let mut nan_bytes = false;
        if let Some((a, v)) = written.iter().find(|(_, v)| v.0 != v.1) {
            let word = |base: u32, n: u32, side: fn(&(u8, u8)) -> u8| -> Option<u64> {
                (0..n).try_fold(0, |x, k| Some(x << 8 | side(written.get(&(base + k))?) as u64))
            };
            let all_nan = written.iter().filter(|(_, v)| v.0 != v.1).all(|(a, _)| {
                let four = (word(a & !3, 4, |v| v.0), word(a & !3, 4, |v| v.1));
                let eight = (word(a & !7, 8, |v| v.0), word(a & !7, 8, |v| v.1));
                matches!(four, (Some(x), Some(y)) if nan32(x as u32, y as u32))
                    || matches!(eight, (Some(x), Some(y)) if nan64(x, y))
            });
            if all_nan {
                nan_bytes = true;
            } else if result.is_ok() {
                result = Err(format!("memory at {a:#x}: want {:#04x}, got {:#04x}", v.0, v.1));
            }
        }
        // Undo the run, then look for writes the interpreter did not make.
        for (a, n, old) in log.iter().rev() {
            self.memory.get_mut(*a, *n as usize).unwrap().copy_from_slice(&old[..*n as usize]);
        }
        for (r, old) in [(SCRATCH, SCRATCH_LEN), (STACK, STACK_LEN), (TLS, TLS_LEN)].iter().zip(&snapshot) {
            let now = self.memory.get_mut(r.0, r.1 as usize).unwrap();
            if now != old {
                now.copy_from_slice(old);
                result = result.and(Err("writes memory the interpreter did not".into()));
            }
        }
        Ok(result.map(|n| n || nan_bytes))
    }

    /// Average times in nanoseconds of the interpreter and of native code for a run that `run` accepted: the same guest
    /// instructions from the same state, with caches warm.
    fn time(&mut self, start: u32, code: &Code, before: &Cpu) -> (usize, f64, f64) {
        let mut m = Logged { memory: &mut self.memory, log: Vec::new(), read_only_below: self.data_start };
        let (mut cpu, mut pc, mut steps) = (before.clone(), start, 0);
        while pc != END {
            pc = match cpu.step(pc, code.get(pc).unwrap(), &mut m).unwrap() {
                Next::Sequential => pc + 4,
                Next::Jump(t) | Next::Call(t) | Next::Return(t) => t,
            };
            steps += 1;
        }
        let log = std::mem::take(&mut m.log);
        let undo = |memory: &mut GuestMemory| {
            for (a, n, old) in log.iter().rev() {
                memory.get_mut(*a, *n as usize).unwrap().copy_from_slice(&old[..*n as usize]);
            }
        };
        undo(&mut self.memory);
        // The Windows clock advances in steps of 100 ns; only an average over many calls is finer than that.
        const REPEATS: u64 = 400;
        let (mut slow, mut fast) = (0, 0);
        for _ in 0..3 {
            let (mut cpu, mut pc, mut raw) = (before.clone(), start, Raw(self.memory.base()));
            let t = Instant::now();
            while pc != END {
                pc = match cpu.step(pc, code.get(pc).unwrap(), &mut raw).unwrap() {
                    Next::Sequential => pc + 4,
                    Next::Jump(t) | Next::Call(t) | Next::Return(t) => t,
                };
            }
            slow += t.elapsed().as_nanos() as u64;
            undo(&mut self.memory);
        }
        let offset = self.offset(start).unwrap();
        let mut thread =
            self.loaded.thread(self.image, Callbacks { step: on_step, import: on_import, missing: on_missing });
        RUNNING.set(start);
        for _ in 0..REPEATS {
            thread.cpu = before.clone();
            let t = Instant::now();
            // SAFETY: `run` compared this same run and found no access outside committed memory.
            unsafe { self.loaded.call(&mut thread, self.memory.base(), offset) };
            fast += t.elapsed().as_nanos() as u64;
            undo(&mut self.memory);
        }
        (steps, slow as f64 / 3.0, fast as f64 / REPEATS as f64)
    }

    fn offset(&self, start: u32) -> Option<u32> {
        let n = start.checked_sub(self.image.dispatch_base)? / 4;
        self.image.dispatch.get(n as usize).copied().filter(|o| *o != 0)
    }

    /// Whether the program's own data is as it was before all runs.
    fn data_intact(&self) -> bool {
        self.memory.get(self.data_start, self.pristine.len()).unwrap() == self.pristine
    }
}

/// One timed run: function, guest instructions, interpreter and native nanoseconds.
pub type Timing = (u32, usize, f64, f64);

/// Times the runs of `functions` that execute at least `min_steps` guest instructions, on this thread only.
pub fn benchmark(
    elf: &Elf,
    analysis: &Analysis,
    image: &Image,
    functions: &[u32],
    min_steps: usize,
    seed: u64,
) -> Result<Vec<Timing>> {
    crash::install();
    let (code, loaded, known) = (Code::new(elf), Loaded::new(image)?, known(analysis));
    let (imports, descriptors) = (import_stubs(analysis), descriptor_addresses(elf, analysis));
    // `mech_codegen::compile` made the image, with these.
    let needs = Needs::new(analysis, &code);
    let mut w = Worker::new(elf, image, &loaded, Some(&needs))?;
    let (mut out, mut trace) = (Vec::new(), Vec::new());
    for &start in functions {
        let mut rng = Rng::new(seed ^ (start as u64) << 20);
        let before = w.randomize(&mut rng, toc_of(analysis, start), &descriptors);
        let accepted = w.run(start, &code, &before, &imports, &known, &mut trace);
        if matches!(accepted, Ok(Ok(_))) && trace.len() >= min_steps {
            let (steps, slow, fast) = w.time(start, &code, &before);
            out.push((start, steps, slow, fast));
        }
    }
    Ok(out)
}

fn import_stubs(analysis: &Analysis) -> BTreeSet<u32> {
    let stub = |f: &&mech_analysis::Function| f.exits.iter().any(|e| matches!(e, Exit::Import(..)));
    analysis.functions.values().filter(stub).map(|f| f.start).collect()
}
/// What the analysis knows: where blocks start and which jumps go through a table.
struct Known {
    blocks: HashSet<u32>,
    tables: HashSet<u32>,
}
fn known(analysis: &Analysis) -> Known {
    let table = |e: &Exit| if let Exit::Table(at, ..) = e { Some(*at) } else { None };
    Known {
        blocks: analysis.functions.values().flat_map(|f| f.blocks.iter().copied()).collect(),
        tables: analysis.functions.values().flat_map(|f| f.exits.iter().filter_map(table)).collect(),
    }
}
/// Where function descriptors are pointed to, so that calls through random pointers sometimes find a real function.
fn descriptor_addresses(elf: &Elf, analysis: &Analysis) -> Vec<u32> {
    let mut descriptors = Vec::new();
    for s in elf.segments.iter().filter(|s| s.kind == PT_LOAD && s.flags & 1 == 0) {
        let d = &elf.data[s.offset as usize..(s.offset + s.file_size) as usize];
        for (n, w) in d.chunks_exact(4).enumerate() {
            if analysis.descriptors.contains_key(&u32::from_be_bytes(w.try_into().unwrap())) {
                descriptors.push(s.vaddr as u32 + n as u32 * 4);
            }
        }
    }
    descriptors
}
fn toc_of(analysis: &Analysis, start: u32) -> u32 {
    let toc = analysis.descriptors.range(..=start).next_back().or(analysis.descriptors.iter().next());
    toc.map_or(0, |t| *t.1)
}

/// Runs `functions` with `runs` random states each. `needs` are those the image was compiled with, if any.
pub fn differential(
    elf: &Elf,
    analysis: &Analysis,
    image: &Image,
    needs: Option<&Needs>,
    functions: &[u32],
    runs: usize,
    seed: u64,
) -> Result<Report> {
    crash::install();
    let code = Code::new(elf);
    let loaded = Loaded::new(image)?;
    let (imports, known, descriptors) = (import_stubs(analysis), known(analysis), descriptor_addresses(elf, analysis));
    let parts: Vec<Result<(Report, BTreeSet<u32>)>> = functions
        .par_chunks(functions.len().div_ceil(rayon::current_num_threads() * 2).max(1))
        .map(|part| {
            let mut w = Worker::new(elf, image, &loaded, needs)?;
            let (mut r, mut seen, mut trace) = (Report::default(), BTreeSet::new(), Vec::new());
            for &start in part {
                let toc = toc_of(analysis, start);
                let mut compared = 0;
                for n in 0..runs {
                    let mut rng = Rng::new(seed ^ (start as u64) << 20 ^ n as u64);
                    let before = w.randomize(&mut rng, toc, &descriptors);
                    match w.run(start, &code, &before, &imports, &known, &mut trace) {
                        Err(why) => *r.discarded.entry(why).or_default() += 1,
                        Ok(result) => {
                            compared += 1;
                            r.steps_compared += trace.len();
                            seen.extend(trace.iter().copied());
                            match result {
                                Ok(nan) => r.nan_only += nan as usize,
                                Err(e) => {
                                    r.mismatches.push((start, format!("run {n}: {e}")));
                                    break;
                                }
                            }
                        }
                    }
                }
                r.functions += 1;
                r.covered += (compared > 0) as usize;
                r.runs_compared += compared;
            }
            if !w.data_intact() {
                r.mismatches.push((part[0], "the program's data changed during this part".into()));
            }
            Ok((r, seen))
        })
        .collect();
    let mut total = Report::default();
    let mut seen = BTreeSet::new();
    for p in parts {
        let (r, s) = p?;
        total.functions += r.functions;
        total.covered += r.covered;
        total.runs_compared += r.runs_compared;
        total.steps_compared += r.steps_compared;
        total.nan_only += r.nan_only;
        total.mismatches.extend(r.mismatches);
        for (k, v) in r.discarded {
            *total.discarded.entry(k).or_default() += v;
        }
        seen.extend(s);
    }
    for pc in &seen {
        if let Some(op) = code.get(*pc).and_then(decode) {
            *total.opcodes.entry(op.mnemonic()).or_default() += 1;
        }
    }
    total.instructions_covered = seen.len();
    Ok(total)
}

/// Names the function that was running when generated code faults, instead of dying silently.
mod crash {
    #[cfg(windows)]
    pub fn install() {
        use windows_sys::Win32::Foundation::{
            EXCEPTION_ACCESS_VIOLATION, EXCEPTION_ILLEGAL_INSTRUCTION, EXCEPTION_INT_DIVIDE_BY_ZERO,
            EXCEPTION_INT_OVERFLOW, EXCEPTION_STACK_OVERFLOW,
        };
        use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};
        unsafe extern "system" fn handler(p: *mut EXCEPTION_POINTERS) -> i32 {
            // SAFETY: the system passes a valid record for the duration of the call.
            let code = unsafe { (*(*p).ExceptionRecord).ExceptionCode };
            if [
                EXCEPTION_ACCESS_VIOLATION,
                EXCEPTION_ILLEGAL_INSTRUCTION,
                EXCEPTION_INT_DIVIDE_BY_ZERO,
                EXCEPTION_INT_OVERFLOW,
                EXCEPTION_STACK_OVERFLOW,
            ]
            .contains(&code)
            {
                super::stop(&format!("host exception {code:#x}"));
            }
            0
        }
        static ONCE: std::sync::Once = std::sync::Once::new();
        // SAFETY: the handler only reads the record it is given and ends the process.
        ONCE.call_once(|| unsafe {
            AddVectoredExceptionHandler(1, Some(handler));
        });
    }
    #[cfg(not(windows))]
    pub fn install() {}
}
