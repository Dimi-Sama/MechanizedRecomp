//! States of running SPU programs, kept to measure and check the compiler without the game.
//!
//! They hold parts of the game's memory, so they belong in ignored folders only.

use super::*;
use std::path::PathBuf;

/// While it is set, entries are counted and some states kept.
static ON: AtomicBool = AtomicBool::new(false);
#[derive(Default)]
struct Kept {
    folder: PathBuf,
    /// For each region, by the address it lies at: its number, and how often it was entered.
    regions: HashMap<usize, (usize, u32)>,
}
static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
/// States of one region, and entries between them.
const STATES: u32 = 5;
const STEP: u32 = 61;

/// Starts to keep states of every region that is entered, as files in a folder.
pub fn start(folder: PathBuf) -> std::io::Result<()> {
    std::fs::create_dir_all(&folder)?;
    *KEPT.lock().unwrap() = Some(Kept { folder, ..Default::default() });
    ON.store(true, Ordering::Relaxed);
    Ok(())
}
/// Stops, and writes `counts.txt`: the number of each region and how often it was entered.
pub fn stop() -> std::io::Result<()> {
    ON.store(false, Ordering::Relaxed);
    let Some(k) = KEPT.lock().unwrap().take() else { return Ok(()) };
    let mut all: Vec<_> = k.regions.values().collect();
    all.sort();
    let lines: String = all.iter().map(|(n, times)| format!("{n} {times}\n")).collect();
    std::fs::write(k.folder.join("counts.txt"), lines)
}

pub(super) fn entered(r: &Region, s: &Registers, ls: &LocalStore) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let mut kept = KEPT.lock().unwrap();
    let Some(k) = &mut *kept else { return };
    let next = k.regions.len();
    let (n, times) = k.regions.entry(r.entry as usize).or_insert((next, 0));
    *times += 1;
    if (*times - 1) % STEP != 0 || *times > STATES * STEP {
        return;
    }
    let file = k.folder.join(format!("{n:04}-{}.state", *times / STEP));
    drop(kept);
    let mut all: Vec<u8> = s.r.iter().flat_map(|r| r.to_le_bytes()).collect();
    all.extend(s.pc.to_le_bytes());
    all.extend_from_slice(ls.all());
    if let Err(e) = std::fs::write(&file, all) {
        eprintln!("note: {}: {e}", file.display());
    }
}

pub struct Sample {
    state: Registers,
    memory: Vec<u8>,
}
pub struct Measured {
    pub pc: u32,
    pub instructions: usize,
    /// Of the fastest round, in ticks of the time stamp counter.
    pub ticks: u64,
    /// The host's instructions.
    pub code: Vec<u8>,
    /// Where the results differ from the interpreter's.
    pub wrong: Option<String>,
    /// How often the region went back because a single was no number to the host. These rounds do not count.
    pub back: u32,
    /// Where the region left.
    pub end: u32,
}

impl Sample {
    pub fn read(file: &Path) -> Result<Sample> {
        let all = std::fs::read(file)?;
        let (r, rest) = all.split_at_checked(128 * 16).context("too short")?;
        let (pc, memory) = rest.split_at_checked(4).context("too short")?;
        if memory.len() != LS_SIZE as usize {
            bail!("{} bytes of local store", memory.len());
        }
        let mut state = Registers { pc: u32::from_le_bytes(pc.try_into()?), ..Default::default() };
        for (to, from) in state.r.iter_mut().zip(r.chunks_exact(16)) {
            *to = u128::from_le_bytes(from.try_into()?);
        }
        Ok(Sample { state, memory: memory.to_vec() })
    }

    /// How often each instruction runs until the program is at `end` or meets a channel.
    pub fn path(&self, end: u32) -> Result<std::collections::BTreeMap<u32, u64>> {
        let room = store()?;
        // SAFETY: made for this, and `room` outlives it.
        let mut ls = unsafe { LocalStore::new(room.middle()) };
        ls.all().copy_from_slice(&self.memory);
        let (mut s, mut counts) = (self.state.clone(), std::collections::BTreeMap::new());
        let _mode = Counting::new(Counting::SINGLES);
        for n in 0..50_000_000 {
            if n > 0 && s.pc == end {
                break;
            }
            *counts.entry(s.pc & LS_MASK).or_default() += 1;
            if interp::step(&mut s, &mut ls, &mut Nothing).is_none() {
                break;
            }
        }
        Ok(counts)
    }
    /// Runs the region this state is about to enter, up to the first channel that would do something.
    pub fn measure(&self, l: &Library, rounds: u32, check: bool) -> Result<Measured> {
        let room = [store()?, store()?];
        // SAFETY: made for this, and `room` outlives them.
        let [mut ls, mut other] = room.each_ref().map(|r| unsafe { LocalStore::new(r.middle()) });
        ls.all().copy_from_slice(&self.memory);
        let pc = self.state.pc & LS_MASK & !3;
        // Regions are made in this mode too when a program runs.
        let mode = Counting::new(Counting::SINGLES);
        let mut region = l.get(pc, &self.state, &ls, &Calls::new::<Nothing>())?;
        let ending = AtomicBool::new(false);
        let mut best = u64::MAX;
        let mut back = 0;
        let mut s = self.state.clone();
        let mut slots = [0, 0, 0, LS_MASK, 0, 0, 0, 0, 0, 0, 0];
        let mut round = 0;
        while round < rounds {
            ls.all().copy_from_slice(&self.memory);
            s.clone_from(&self.state);
            let store = ls.pointer();
            let env = &mut Nothing;
            let mut m =
                Machine { slots: slots.as_mut_ptr(), s: &mut s, ls: &mut ls, env, region: Arc::as_ptr(&region) };
            // SAFETY: as in `run_regions`. The time stamp counter exists on every x86-64 processor.
            let (r, time) = unsafe {
                let start = std::arch::x86_64::_rdtsc();
                std::arch::x86_64::_mm_lfence();
                let r = (region.entry)(m.s, store, (&raw mut m).cast(), &ending);
                std::arch::x86_64::_mm_lfence();
                (r, std::arch::x86_64::_rdtsc() - start)
            };
            s.pc = r & LS_MASK & !3;
            if r & !(LS_MASK & !3) == NO_NUMBER {
                // As often as it takes until the library stops counting on numbers there, as it would in the game.
                back += 1;
                best = u64::MAX;
                if l.no_number(s.pc) {
                    region.no_numbers.store(true, Ordering::Relaxed);
                }
                ls.all().copy_from_slice(&self.memory);
                region = l.get(pc, &self.state, &ls, &Calls::new::<Nothing>())?;
                continue;
            }
            round += 1;
            best = best.min(time);
        }
        other.all().copy_from_slice(&self.memory);
        // In the middle of a region some registers are only right if something reads them.
        let shape = Shape::new(pc, &other, false);
        let needed = shape.live_at(s.pc, &shape.live());
        let mut differs = |b: &mut Registers| compare(b, &mut other, &s, &mut ls, needed).err().map(|e| e.to_string());
        let wrong = if check { differs(&mut self.state.clone()) } else { None };
        drop(mode);
        let instructions = region.source.iter().map(|s| s.1.len() / 4).sum();
        // SAFETY: the region owns this memory, which nothing writes any more.
        let code = unsafe { std::slice::from_raw_parts(region.memory.as_ptr::<u8>(), region.memory.len()) }.to_vec();
        Ok(Measured { pc, instructions, ticks: best, code, wrong, back, end: s.pc })
    }
}
