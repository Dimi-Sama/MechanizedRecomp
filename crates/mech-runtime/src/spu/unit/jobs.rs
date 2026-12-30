//! Jobs: programs that find their data in the local store, run to their end, and never wait.
//!
//! A chain of jobs is a list of commands in main memory that several SPUs work through; a queue is a ring that programs
//! put jobs into. What a job finds in the local store and its registers is what it finds on the console, but always at the
//! same place: there the module puts jobs wherever it has room, and then the same program would have to be compiled for
//! each of those places.

use super::kernel::{self, go, set_ready};
use super::*;

/// The first line of a chain. From 0x40 on is free on the console's side, where ours keeps what the SPUs share.
mod chain {
    /// The next command.
    pub const NEXT: u32 = 0;
    /// Not 0 while an SPU looks at the commands.
    pub const LOCK: usize = 0x40;
    /// Jobs that run.
    pub const RUNNING: u32 = 0x44;
    /// What is left of a list of jobs: how many, how long each description is, where they are.
    pub const LIST: u32 = 0x50;
}
/// Where chains wait until somebody has notified them often enough.
pub mod guard {
    pub const LEFT: usize = 0;
    pub const AGAIN: usize = 4;
    pub const CHAIN: usize = 8;
    pub const SPUS: usize = 0x10;
    pub const RESETS: usize = 0x20;
    pub const WAITED_FOR: usize = 0x30;
}

/// The first line of a queue of jobs, which is a ring of entries. The game's own programs on the SPUs put jobs into it
/// too: they move [`WRITE`](queue::WRITE) on first, and then store the entry. The first word of an entry is a port. The
/// second is a description with [`TURN`](queue::TURN), which is the other way round each time the ring begins again, so
/// that an entry can be told from the one that was there before.
pub mod queue {
    pub const READ: usize = 0;
    pub const WRITE: usize = 2;
    pub const TURNS: usize = 7;
    pub const WRITE_TURN: u8 = 0x20;
    pub const READ_TURN: u8 = 0x40;
    pub const RING: usize = 0x10;
    pub const ENTRIES: usize = 0x14;
    /// Ours: how many jobs of the list at the front are taken, how many it has left then, and how many jobs run.
    pub const TAKEN: usize = 0x28;
    pub const LEFT: usize = 0x2a;
    pub const RUNNING: usize = 0x2c;
    /// The address of the instance, with the number of the workload in the low bits.
    pub const WORKLOAD: usize = 0x6c;
    /// Another line, all ours: the first free description of the queue. Each begins with the address of the next.
    pub const POOL: u32 = 0x680;

    /// In the port of an entry: it is a list of jobs.
    pub const LIST: u32 = 1;
    /// In the description of an entry.
    pub const TURN: u32 = 1;
    /// Ours: the description goes back to the queue afterwards.
    pub const FROM_POOL: u32 = 2;
}
/// Where somebody puts jobs in and waits for them. Counts how many ended and how many were put in.
pub mod port {
    pub const ENDED: usize = 0;
    pub const PUT_IN: usize = 0x10;
}

pub fn half(l: &[u8; 128], at: usize) -> u16 {
    u16::from_be_bytes([l[at], l[at + 1]])
}
pub fn set_half(l: &mut [u8; 128], at: usize, v: u16) {
    l[at..at + 2].copy_from_slice(&v.to_be_bytes());
}
pub fn word(l: &[u8; 128], at: usize) -> u32 {
    u32::from_be_bytes(l[at..at + 4].try_into().unwrap())
}
pub fn set_word(l: &mut [u8; 128], at: usize, v: u32) {
    l[at..at + 4].copy_from_slice(&v.to_be_bytes());
}
/// The index behind another one. Says whether the ring begins again.
pub fn behind(l: &[u8; 128], index: u16) -> (u16, bool) {
    if index + 1 == half(l, queue::ENTRIES) { (0, true) } else { (index + 1, false) }
}
/// How many entries wait.
pub fn waiting(l: &[u8; 128]) -> u32 {
    let (read, write) = (half(l, queue::READ) as u32, half(l, queue::WRITE) as u32);
    let turns = l[queue::TURNS];
    let same = (turns & queue::READ_TURN != 0) == (turns & queue::WRITE_TURN != 0);
    if same { write - read } else { write + half(l, queue::ENTRIES) as u32 - read }
}
/// Gives a description back to its queue.
pub fn free_description(queue: u32, at: u32) {
    mem::change(queue + queue::POOL, |l| {
        mem::w32(at, word(l, 0));
        set_word(l, 0, at);
    });
}

/// How long the description of a job is that has a command of its own. Chains can be made with others, see there.
pub const JOB_SIZE: u32 = 0x100;

/// Where a job finds things.
const CONTEXT: u32 = 0x4940;
/// What the library in the jobs of queues expects from the module: a version and the address of a function. It only
/// looks whether that is there; no job of the game calls it.
const MODULE_TABLE: u32 = 0x4980;
const MODULE_VERSION: u32 = 0x1500;
const MODULE_CALL: u32 = 0x4990;
const PROGRAM: u32 = 0x4c00;
const DESCRIPTION: u32 = 0x3f700;
const END: u32 = 0x3f000;
/// The stack of jobs that do not say what they need.
const STACK: u32 = 0x2000;
/// How a job describes itself.
mod job {
    pub const PROGRAM: u32 = 4;
    /// In units of 16 bytes.
    pub const PROGRAM_SIZE: u32 = 8;
    pub const LIST_SIZE: u32 = 0xa;
    pub const IN_SIZE: u32 = 0x14;
    pub const OUT_SIZE: u32 = 0x18;
    pub const STACK: u32 = 0x1c;
    pub const SCRATCH: u32 = 0x1e;
    pub const CACHE_LIST_SIZE: u32 = 0x24;
    pub const LIST: u32 = 0x30;
}

#[derive(Clone, Copy)]
pub struct Job {
    pub at: u32,
    pub size: u32,
}

impl Unit<'_> {
    /// Puts a job and its data into the local store and starts it.
    fn start_job(&mut self, s: &mut Registers, ls: &mut LocalStore, j: Job) {
        let bad = |what: &str| -> ! { stop(&format!("the SPU job at {:x} {what}", j.at)) };
        if j.size < job::LIST || j.size > 0x400 {
            bad("has a size that is not implemented");
        }
        self.copy(ls, false, DESCRIPTION, j.at, j.size);
        let half = |at: u32| u16::from_be_bytes(ls.bytes(DESCRIPTION + at, 2).try_into().unwrap()) as u32;
        let word = |at: u32| ls.word(DESCRIPTION + at);
        let (list, program_size) = (half(job::LIST_SIZE), half(job::PROGRAM_SIZE) * 16);
        if half(job::CACHE_LIST_SIZE) != 0 {
            bad("wants data to stay for the next one, which is not implemented");
        }
        if word(0) != 0 || word(job::PROGRAM) & 15 != 0 || job::LIST + list > j.size {
            bad("is described in a way that is not implemented");
        }
        // The program, what it reads, what it writes, room for itself, its stack.
        let room = |n: u32| n.next_multiple_of(128);
        let input = PROGRAM + room(program_size);
        let output = input + room(word(job::IN_SIZE));
        let scratch = output + room(word(job::OUT_SIZE));
        let stack = scratch + half(job::SCRATCH) * 16;
        let stack_size = if half(job::STACK) == 0 { STACK } else { half(job::STACK) * 16 };
        let top = (stack + stack_size) & !15;
        if top > END {
            bad(&format!("needs the local store up to {top:x}"));
        }
        self.copy(ls, false, PROGRAM, word(job::PROGRAM), program_size);
        let entries = (0..list).step_by(8).map(|n| (word(job::LIST + n), word(job::LIST + n + 4)));
        let entries: Vec<(u32, u32)> = entries.collect();
        let mut to = input;
        for (size, from) in &entries {
            let size = size & 0x7fff;
            if size != 0 {
                to = to & !15 | from & 15;
                self.copy(ls, false, to, *from, size);
                to = (to + size).next_multiple_of(16);
            }
        }
        if to > output && word(job::IN_SIZE) != 0 || to > input && word(job::IN_SIZE) == 0 {
            bad("reads more than it has room for");
        }
        ls.bytes(CONTEXT, 0x80).fill(0);
        for (at, v) in [
            (MODULE_TABLE - CONTEXT, MODULE_VERSION),
            (MODULE_TABLE - CONTEXT + 4, MODULE_CALL),
            (MODULE_CALL - CONTEXT, kernel::JOB_CALLS),
            (0, input),
            (0x14, 0x2000_0000 | MODULE_TABLE),
            (0x18, (entries.len() as u32) << 16),
            (0x1c, output),
            (0x20, scratch),
            (0x2c, j.at),
            (0x34, j.size),
        ] {
            ls.bytes(CONTEXT + at, 4).copy_from_slice(&v.to_be_bytes());
        }
        ls.note(CONTEXT, 0x80);
        let stack = top - 0x30;
        ls.bytes(stack, 0x30).fill(0);
        ls.note(stack, 0x30);
        const EACH: u128 = 0x1_0000_0001_0000_0001_0000_0001;
        s.r = [0; 128];
        s.set_preferred(0, kernel::JOB_RETURN);
        s.r[1] = (stack as u128) << 96 | (stack_size as u128 - 0x30) << 64 | (stack_size as u128) << 32;
        s.r[3] = CONTEXT as u128 * EACH;
        s.r[4] = DESCRIPTION as u128 * EACH;
        s.set_preferred(2, PROGRAM);
    }

    /// A job has ended. Before the next one there may be something more urgent for this SPU.
    pub(super) fn job_ended(&mut self, s: &mut Registers, ls: &mut LocalStore) -> Option<()> {
        let queue = self.work.kind == kernel::QUEUE;
        if queue {
            self.tell_port();
        }
        let started = if self.other_work() {
            if queue {
                self.pause_queue()
            } else {
                self.pause_chain()
            }
            false
        } else if queue {
            self.next_of_queue(s, ls, true)
        } else {
            self.next_of_chain(s, ls, true)
        };
        if started { go(s, PROGRAM) } else { self.leave_workload(s, ls) }
    }

    fn pause_chain(&self) {
        let at = self.work.about;
        lock(at);
        let running = mem::r32(at + chain::RUNNING) - 1;
        mem::w32(at + chain::RUNNING, running);
        self.now_ready(running + 1);
        unlock(at);
    }
    /// How many SPUs could work on a chain, with those that do. Only for who holds its lock.
    fn now_ready(&self, n: u32) {
        set_ready(self.work.system, self.work.workload, || n);
    }

    /// Goes on with the commands until there is a job for this SPU.
    pub(super) fn next_of_chain(&mut self, s: &mut Registers, ls: &mut LocalStore, was_running: bool) -> bool {
        let at = self.work.about;
        lock(at);
        let mut running = mem::r32(at + chain::RUNNING) - was_running as u32;
        let found = loop {
            let [left, size, _, list] = [0, 4, 8, 12].map(|n| mem::r32(at + chain::LIST + n));
            if left > 0 {
                mem::w32(at + chain::LIST, left - 1);
                mem::w32(at + chain::LIST + 12, list + size);
                break Some((Job { at: list, size }, left - 1));
            }
            let next = mem::r64(at + chain::NEXT);
            let command = mem::r64(next as u32);
            let what = command as u32 & !127;
            let mut follow = next + 8;
            let mut job = None;
            match (command & 7, command & 127) {
                (0, _) if command == 0 => {}
                (0, _) => job = Some(Job { at: command as u32, size: JOB_SIZE }),
                // Waits for all jobs before.
                _ if command == 2 => {
                    if running != 0 {
                        break None;
                    }
                }
                (3, _) => follow = command & !7,
                (6, _) => {
                    let list = command as u32 & !7;
                    mem::w64(at + chain::LIST, mem::r64(list));
                    mem::w64(at + chain::LIST + 8, mem::r64(list + 8));
                }
                (_, 0xf) => {
                    let open = mem::change(what, |l| {
                        let word = |n: usize| -> [u8; 4] { l[n..n + 4].try_into().unwrap() };
                        let open = word(guard::LEFT) == [0; 4];
                        if open && word(guard::RESETS) != [0; 4] {
                            let again = word(guard::AGAIN);
                            l[guard::LEFT..guard::LEFT + 4].copy_from_slice(&again);
                        }
                        l[guard::WAITED_FOR..guard::WAITED_FOR + 4].copy_from_slice(&(!open as u32).to_be_bytes());
                        open
                    });
                    if !open {
                        break None;
                    }
                }
                _ => stop(&format!("the job chain at {at:x} has the command {command:x}, which is not implemented")),
            }
            mem::w64(at + chain::NEXT, follow);
            if let Some(job) = job {
                // Whoever comes next sees whether more can run at the same time.
                break Some((job, 1));
            }
        };
        running += found.is_some() as u32;
        mem::w32(at + chain::RUNNING, running);
        self.now_ready(running + found.map_or(0, |f| f.1));
        unlock(at);
        log(self.me.id, || format!("chain {at:x}: {:x?}, {running} run", found.map(|f| f.0.at)));
        if let Some((j, _)) = found {
            self.start_job(s, ls, j);
        }
        found.is_some()
    }
}

/// A job that was taken from a queue.
#[derive(Clone, Copy, Default)]
pub struct Taken {
    port: u32,
    /// Its description, if that belongs to the queue.
    pool: u32,
}
enum Next {
    Job(Job, Taken),
    Nothing,
    /// The line has changed meanwhile, or an entry is not there yet.
    Again,
}
impl Unit<'_> {
    /// Tells whoever waits for the job that it has ended.
    fn tell_port(&self) {
        if self.taken.pool != 0 {
            free_description(self.work.about, self.taken.pool);
        }
        mem::change(self.taken.port, |l| {
            let ended = word(l, port::ENDED);
            set_word(l, port::ENDED, ended.wrapping_add(1));
        });
    }
    fn pause_queue(&self) {
        mem::change(self.work.about, |l| {
            let running = word(l, queue::RUNNING) - 1;
            set_word(l, queue::RUNNING, running);
        });
        self.count_queue();
    }
    /// Jobs that run, and those that wait. Of lists only the one at the front is known.
    fn count_queue(&self) {
        set_ready(self.work.system, self.work.workload, || {
            let mut l = [0; 128];
            l.copy_from_slice(mem::bytes(self.work.about, 128));
            word(&l, queue::RUNNING) + waiting(&l) + (half(&l, queue::LEFT) as u32).saturating_sub(1)
        });
    }
    pub(super) fn next_of_queue(&mut self, s: &mut Registers, ls: &mut LocalStore, was_running: bool) -> bool {
        let at = self.work.about;
        let mut tries = 0;
        let next = loop {
            match take(at, was_running) {
                Next::Again => {}
                next => break next,
            }
            // Between the two steps of who puts an entry in there are a few instructions, but the host may have stopped it.
            tries += 1;
            if tries % 1000 == 0 {
                std::thread::yield_now();
            }
            std::hint::spin_loop();
        };
        self.count_queue();
        let Next::Job(j, taken) = next else { return false };
        log(self.me.id, || format!("queue {at:x}: job {:x} of port {:x}", j.at, taken.port));
        self.taken = taken;
        self.start_job(s, ls, j);
        true
    }
}
/// The two words of an entry, both from the same moment: the second says whether the first is new.
fn look_at(entry: u32) -> (u32, u32) {
    let both = u64::from_be(mem::atomic64(entry).load(std::sync::atomic::Ordering::Acquire));
    ((both >> 32) as u32, both as u32)
}
/// Takes a job out of a queue, or finds that there is none. Either counts in what this SPU does now.
fn take(at: u32, was_running: bool) -> Next {
    let mut seen = [0; 128];
    seen.copy_from_slice(mem::bytes(at, 128));
    let running = |l: &mut [u8; 128], by: u32| {
        let v = word(l, queue::RUNNING) + by - was_running as u32;
        set_word(l, queue::RUNNING, v);
    };
    if waiting(&seen) == 0 {
        return mem::change(at, |l| {
            if waiting(l) != 0 {
                return Next::Again;
            }
            running(l, 0);
            Next::Nothing
        });
    }
    let read = half(&seen, queue::READ);
    let entry = word(&seen, queue::RING) + read as u32 * 8;
    let (owner, what) = look_at(entry);
    if (what & queue::TURN != 0) != (seen[queue::TURNS] & queue::READ_TURN != 0) {
        return Next::Again;
    }
    let taken = half(&seen, queue::TAKEN) as u32;
    let (job, left) = if owner & queue::LIST != 0 {
        let [count, size, _, list] = [0, 4, 8, 12].map(|n| mem::r32((what & !7) + n));
        if taken >= count {
            // An old one: whoever took the last job of it has moved on.
            return Next::Again;
        }
        if count > u16::MAX as u32 {
            stop(&format!("the list of SPU jobs at {:x} has {count}", what & !7));
        }
        (Job { at: list + taken * size, size }, count - taken - 1)
    } else {
        (Job { at: what & !127, size: JOB_SIZE }, 0)
    };
    let pool = if what & queue::FROM_POOL != 0 && owner & queue::LIST == 0 { job.at } else { 0 };
    mem::change(at, |l| {
        let same = |at: usize, n: usize| l[at..at + n] == seen[at..at + n];
        let turn = queue::READ_TURN;
        if !same(queue::READ, 2) || !same(queue::TAKEN, 2) || (l[queue::TURNS] ^ seen[queue::TURNS]) & turn != 0 {
            return Next::Again;
        }
        set_half(l, queue::LEFT, left as u16);
        if left > 0 {
            set_half(l, queue::TAKEN, taken as u16 + 1);
        } else {
            let (next, again) = behind(l, read);
            set_half(l, queue::TAKEN, 0);
            set_half(l, queue::READ, next);
            l[queue::TURNS] ^= if again { turn } else { 0 };
        }
        running(l, 1);
        Next::Job(job, Taken { port: owner & !127, pool })
    })
}
/// Held for a few memory accesses only.
fn lock(at: u32) {
    while mem::change(at, |l| std::mem::replace(&mut l[chain::LOCK], 1)) != 0 {
        std::hint::spin_loop();
    }
}
fn unlock(at: u32) {
    mem::change(at, |l| l[chain::LOCK] = 0);
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_counts_across_its_end() {
        let mut l = [0; 128];
        set_half(&mut l, queue::ENTRIES, 4);
        l[queue::TURNS] = queue::READ_TURN | queue::WRITE_TURN;
        assert_eq!(waiting(&l), 0);
        set_half(&mut l, queue::READ, 3);
        set_half(&mut l, queue::WRITE, 3);
        assert_eq!((waiting(&l), behind(&l, 2), behind(&l, 3)), (0, (3, false), (0, true)));
        // One put in at the end, then all places.
        set_half(&mut l, queue::WRITE, 0);
        l[queue::TURNS] ^= queue::WRITE_TURN;
        assert_eq!(waiting(&l), 1);
        set_half(&mut l, queue::WRITE, 3);
        assert_eq!(waiting(&l), 4);
    }

    /// An SPU looks at an entry while it is stored. It must see all of it or nothing: with the old port and the new
    /// description, a job would be reported to a port of the past, or to address 0.
    #[test]
    fn entries_are_seen_whole() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        const ENTRY: u32 = 0x10008;
        mem::init().unwrap();
        mem::commit(ENTRY & !0xfff, 0x1000).unwrap();
        let done = AtomicBool::new(false);
        let wrong = std::thread::scope(|s| {
            s.spawn(|| {
                let mut n = 0u32;
                while !done.load(Relaxed) {
                    n = n.wrapping_add(1);
                    mem::w64(ENTRY, (n as u64) << 32 | n as u64);
                }
            });
            while mem::load32(ENTRY) == 0 {
                std::hint::spin_loop();
            }
            let wrong = (0..20_000_000)
                .filter(|_| {
                    let (owner, what) = look_at(ENTRY);
                    owner != what
                })
                .count();
            done.store(true, Relaxed);
            wrong
        });
        assert_eq!(wrong, 0);
    }
}
