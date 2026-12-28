//! Shares the SPUs of an instance among its workloads: sets of tasks, chains of jobs, queues of jobs.
//!
//! On the console a small kernel stays in each SPU's local store, chooses a workload, and loads the module that belongs to
//! it. Here all of that is on this side. The local store only has a few stops, which programs return to or call, and the
//! data of the kernel that programs look at.

use super::*;

/// The numbers of the stops. The console's system knows none like them.
pub const START: u32 = 0x2d40;
pub const TASK_ASKS: u32 = 0x2d41;
pub const JOB_ENDED: u32 = 0x2d42;
pub const JOB_CALLS: u32 = 0x2d43;

/// Where they are.
pub const ENTRY: u32 = 0x800;
pub const REQUEST: u32 = 0xa70;
pub const JOB_RETURN: u32 = 0xa80;
const CODE_END: u32 = 0xa90;

/// The program of the SPU threads, from [`ENTRY`] on: at each place a stop, and a jump to where this side wants to go on.
pub fn program() -> Vec<u8> {
    let mut m = vec![0; (CODE_END - ENTRY) as usize];
    for (at, stop) in [(ENTRY, START), (REQUEST, TASK_ASKS), (JOB_RETURN, JOB_ENDED)] {
        let at = (at - ENTRY) as usize;
        m[at..at + 4].copy_from_slice(&stop.to_be_bytes());
        // bi $2
        m[at + 4..at + 8].copy_from_slice(&0x3500_0100u32.to_be_bytes());
    }
    m
}

/// An instance in main memory. The game's programs on the SPUs set [`SIGNALS`](system::SIGNALS) themselves.
pub mod system {
    /// For each workload in the first line: how many SPUs it could use, how many it has, and how many it gets before
    /// others get more, and at most.
    pub const READY: usize = 0;
    pub const BUSY: usize = 0x20;
    pub const LEAST: usize = 0x40;
    pub const MOST: usize = 0x50;
    /// A bit for each workload: somebody should look at it whatever it says.
    pub const SIGNALS: usize = 0x70;
    /// In the second line: what becomes of each workload.
    pub const STATES: u32 = 0x80;
    pub const FREE: u8 = 0;
    pub const BEING_MADE: u8 = 1;
    pub const RUNS: u8 = 2;
    /// Ends when it has nothing more to do.
    pub const ENDS: u8 = 3;
    /// 32 bytes for each workload.
    pub const WORKLOADS: u32 = 0xb00;
    pub const KIND: u32 = 4;
    pub const ARGUMENT: u32 = 8;
    /// One for each SPU: the lowest goes first, but 0 is never.
    pub const PRIORITIES: u32 = 0x18;
    pub const GROUP: u32 = 0xd30;
}
/// As many workloads as an instance can have.
pub const MOST_WORKLOADS: u32 = 16;
/// The kinds of workloads.
pub const TASKS: u32 = 1;
pub const CHAIN: u32 = 2;
pub const QUEUE: u32 = 3;

/// What programs look at in the local store.
mod here {
    pub const SYSTEM: u32 = 0x1c0;
    pub const SPU: u32 = 0x1c8;
    pub const TAG: u32 = 0x1cc;
    pub const WORKLOAD: u32 = 0x1dc;
    /// What kind of module runs. Queues, for one, only let programs wait that run as a task.
    pub const MODULE: u32 = 0x1e8;
}
pub const TAG: u32 = 0x1f;

pub fn set_word(ls: &LocalStore, at: u32, v: u32) {
    ls.bytes(at, 4).copy_from_slice(&v.to_be_bytes());
    ls.note(at, 4);
}
/// Goes on at an address: the code behind each stop jumps to what register 2 has.
pub fn go(s: &mut Registers, at: u32) -> Option<()> {
    s.set_preferred(2, at);
    Some(())
}

/// What an SPU does for which instance.
#[derive(Clone, Copy, Default)]
pub struct Work {
    pub system: u32,
    pub number: u32,
    /// The workload, its kind, and what it is about.
    pub workload: u32,
    pub kind: u32,
    pub about: u32,
}

impl Unit<'_> {
    /// The SPU thread starts, with the instance and its own number as arguments.
    pub(super) fn start_kernel(&mut self, s: &mut Registers, ls: &mut LocalStore) -> Option<()> {
        self.work = Work { system: (s.r[3] >> 64) as u32, number: (s.r[4] >> 64) as u32, ..Work::default() };
        for (at, v) in [(here::SYSTEM, 0), (here::SYSTEM + 4, self.work.system), (here::SPU, self.work.number)] {
            set_word(ls, at, v);
        }
        set_word(ls, here::TAG, TAG);
        self.next_workload(s, ls)
    }

    /// Gives the workload up and goes on with the next one.
    pub(super) fn leave_workload(&mut self, s: &mut Registers, ls: &mut LocalStore) -> Option<()> {
        self.give_up();
        self.next_workload(s, ls)
    }
    fn give_up(&self) {
        let at = system::BUSY + self.work.workload as usize;
        mem::change(self.work.system, |l| l[at] -= 1);
    }

    fn next_workload(&mut self, s: &mut Registers, ls: &mut LocalStore) -> Option<()> {
        loop {
            let w = self.wait_for_workload()?;
            let about = self.work.system + system::WORKLOADS + w * 32;
            self.work.workload = w;
            self.work.kind = mem::r32(about + system::KIND);
            self.work.about = mem::r64(about + system::ARGUMENT) as u32;
            set_word(ls, here::WORKLOAD, w);
            // The mark of a module, and how many SPUs there are.
            let mark = if self.work.kind == TASKS { u32::from_be_bytes(*b"TK\x01\0") } else { 0x100 };
            set_word(ls, here::MODULE, mark);
            self.line = None;
            self.events = 0;
            let started = match self.work.kind {
                TASKS => self.next_task(s, ls),
                CHAIN => self.next_of_chain(s, ls, false),
                QUEUE => self.next_of_queue(s, ls, false),
                n => stop(&format!("the SPU workload {w} has the kind {n}")),
            };
            if started {
                return Some(());
            }
            self.give_up();
        }
    }

    /// `None` when the group ends.
    fn wait_for_workload(&mut self) -> Option<u32> {
        let at = self.work.system;
        let begin = thread::nanoseconds();
        loop {
            let mut seen = [0; 128];
            seen.copy_from_slice(mem::bytes(at, 128));
            if let Some(w) = self.choose(None) {
                return Some(w);
            }
            if self.group.ending.load(Ordering::Relaxed) {
                return None;
            }
            if thread::nanoseconds() - begin < AWAKE {
                (0..16).for_each(|_| std::hint::spin_loop());
                continue;
            }
            self.note_wait(0);
            mem::wait_for_change(at, &seen, Duration::from_millis(20));
        }
    }
    /// Whether something else is more urgent than what this SPU does.
    pub(super) fn other_work(&self) -> bool {
        self.choose(Some(self.work.workload)).is_some_and(|w| w != self.work.workload)
    }

    /// The best workload for this SPU. Without one that it has already, it takes it.
    fn choose(&self, has: Option<u32>) -> Option<u32> {
        let (at, number) = (self.work.system, self.work.number);
        let last = self.work.workload;
        let look = |l: &[u8; 128]| {
            let signals = u16::from_be_bytes([l[system::SIGNALS], l[system::SIGNALS + 1]]);
            let best = |w: &u32| {
                let n = *w as usize;
                let mine = has == Some(*w);
                let busy = l[system::BUSY + n] - mine as u8;
                let wanted = l[system::READY + n] > busy || signals & 0x8000 >> n != 0;
                if !wanted || busy >= l[system::MOST + n] {
                    return None;
                }
                if !matches!(mem::r8(at + system::STATES + w), system::RUNS | system::ENDS) {
                    return None;
                }
                let priority = mem::r8(at + system::WORKLOADS + w * 32 + system::PRIORITIES + number);
                // Among equals it stays, then whoever has fewer SPUs goes first, then they take turns.
                let turn = w.wrapping_sub(last + 1) % MOST_WORKLOADS;
                (priority != 0).then_some((busy >= l[system::LEAST + n], priority, !mine, busy, turn))
            };
            (0..MOST_WORKLOADS).filter_map(|w| best(&w).map(|b| (b, w))).min().map(|(_, w)| w)
        };
        let mut line = [0; 128];
        line.copy_from_slice(mem::bytes(at, 128));
        let seen = look(&line);
        if has.is_some() || seen.is_none() {
            return seen;
        }
        mem::change(at, |l| {
            let w = look(l)?;
            let (n, bit) = (w as usize, 0x8000u16 >> w);
            l[system::BUSY + n] += 1;
            let signals = u16::from_be_bytes([l[system::SIGNALS], l[system::SIGNALS + 1]]) & !bit;
            l[system::SIGNALS..system::SIGNALS + 2].copy_from_slice(&signals.to_be_bytes());
            Some(w)
        })
    }
}

/// Says how many SPUs a workload could use. This is counted while nobody else can change it, so that whoever comes last
/// has seen everything that the others have done.
pub fn set_ready(system: u32, workload: u32, count: impl FnOnce() -> u32) {
    mem::change(system, |l| l[system::READY + workload as usize] = count().min(MOST_WORKLOADS) as u8);
}
/// Tells the SPUs that a workload has something to do.
pub fn signal(system: u32, workload: u32) {
    mem::change(system, |l| l[system::SIGNALS + workload as usize / 8] |= 0x80 >> (workload % 8));
}
