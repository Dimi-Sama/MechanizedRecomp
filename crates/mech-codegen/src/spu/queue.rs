//! Regions that are made in the background, and what a program does until they are there.
//!
//! Making a region takes some ten milliseconds, and new parts of a game need dozens of them one after the other. The
//! interpreter is slow, but it goes on in the meantime, and nothing that waits for the program stands still.

use super::{Calls, Library, Trust};
use anyhow::Result;
use mech_spu::interp::{self, Environment, LS_ROOM, LS_SIZE, LocalStore, Registers};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// Between two looks whether a region is there, at least, and at most.
const LEAST: u32 = 64;
const MOST: u32 = 4000;
/// So many instructions more than needed are run in the hope to come to a place that has a region already, rather than to
/// make one that starts in the middle of another.
const HOPE: u32 = 600;

/// Whether a region was made, or could not be.
type Done = Arc<AtomicBool>;
pub fn is_done(d: &Done) -> bool {
    d.load(Ordering::Acquire)
}

struct Job {
    pc: u32,
    s: Registers,
    store: Vec<u128>,
    calls: Calls,
    trust: Trust,
    done: Done,
}
#[derive(Default)]
struct State {
    jobs: VecDeque<Job>,
    /// Addresses of jobs that are waiting or being done.
    open: HashMap<u32, Done>,
    /// Where something went wrong. Whoever comes there makes the region itself, and gets the error.
    failed: HashSet<u32>,
}
#[derive(Default)]
pub struct Queue {
    state: Mutex<State>,
    more: Condvar,
}

fn store() -> (Vec<u128>, LocalStore) {
    let mut memory = vec![0u128; LS_ROOM as usize / 16 + 8];
    let at = memory.as_mut_ptr().cast::<u8>();
    // SAFETY: there is room for a local store after moving to the next multiple of 128. The memory does not move with the
    // vector, which the callers keep as long as the local store. Nothing is run in it, so it need not come twice.
    let ls = unsafe { LocalStore::new(at.add(at.align_offset(128))) };
    (memory, ls)
}

impl Library {
    /// From now on, regions are made by so many threads while the interpreter goes on.
    pub fn in_background(&'static self, threads: usize) -> Result<()> {
        if self.check || self.queue.set(Queue::default()).is_err() {
            return Ok(());
        }
        for _ in 0..threads {
            std::thread::Builder::new().name("make spu".into()).spawn(|| self.queue.get().unwrap().work(self))?;
        }
        Ok(())
    }
}

impl Queue {
    /// Asks for the region that starts here. `None` if the caller has to look again: it was made just now.
    pub fn ask(&self, l: &Library, pc: u32, s: &Registers, ls: &LocalStore, calls: &Calls) -> Result<Option<Done>> {
        let mut state = self.state.lock().unwrap();
        if state.failed.contains(&pc) {
            drop(state);
            l.get(pc, s, ls, calls)?;
            return Ok(None);
        }
        if let Some(d) = state.open.get(&pc) {
            return Ok(Some(d.clone()));
        }
        let (memory, copy) = store();
        copy.all().copy_from_slice(ls.all());
        let done = Done::default();
        state.open.insert(pc, done.clone());
        let (trust, calls) = (l.trust_now(pc, ls), *calls);
        state.jobs.push_back(Job { pc, s: s.clone(), store: memory, calls, trust, done: done.clone() });
        self.more.notify_one();
        Ok(Some(done))
    }

    fn work(&self, l: &Library) {
        loop {
            let mut state = self.more.wait_while(self.state.lock().unwrap(), |s| s.jobs.is_empty()).unwrap();
            let Some(mut job) = state.jobs.pop_front() else { continue };
            drop(state);
            let at = job.store.as_mut_ptr().cast::<u8>();
            // SAFETY: as in `store`, with the same memory, which the job keeps.
            let ls = unsafe { LocalStore::new(at.add(at.align_offset(128))) };
            debug_assert_eq!(ls.all().len(), LS_SIZE as usize);
            let made = l.make(job.pc, &job.s, &ls, &job.calls, &job.trust);
            let mut state = self.state.lock().unwrap();
            state.open.remove(&job.pc);
            if made.is_err() {
                state.failed.insert(job.pc);
            }
            job.done.store(true, Ordering::Release);
        }
    }
}

/// Interprets until there may be a region to go on with: where a branch led, and either `known` says that one started
/// there before, or what was asked for is `ready`. Returns false if the program ended.
pub fn bridge<E: Environment>(
    s: &mut Registers,
    ls: &mut LocalStore,
    env: &mut E,
    ending: &AtomicBool,
    known: impl Fn(u32) -> bool,
    ready: impl Fn() -> bool,
) -> bool {
    let mut since = 0;
    for n in 0..MOST {
        let next = s.pc.wrapping_add(4) & (LS_SIZE - 1);
        if interp::step(s, ls, env).is_none() {
            return false;
        }
        if s.pc & (LS_SIZE - 1) == next || n < LEAST {
            continue;
        }
        if known(s.pc) || ending.load(Ordering::Relaxed) {
            return true;
        }
        if n % 16 == 0 || since > 0 {
            since += ready() as u32;
        }
        if since > 0 && (since > HOPE / 8 || n > MOST - HOPE) {
            return true;
        }
    }
    true
}
