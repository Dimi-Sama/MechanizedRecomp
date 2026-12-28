//! Tasks: programs that share the SPUs, may wait for signals, and go on later on another SPU.
//!
//! The structures in main memory and what a task finds in the local store are those of the console, because the game's
//! programs and the libraries in them look at both. The [`kernel`] gives an SPU to a set of tasks.

use super::kernel::{REQUEST, TAG, go, set_ready, set_word, signal};
use super::*;
use mech_spu::interp::LS_SIZE;

/// A set of tasks in main memory: masks with a bit for each of 128 tasks, the first of which is the highest.
mod set {
    pub const RUNNING: usize = 0;
    /// Those that could run, and those that do.
    pub const READY: usize = 0x10;
    /// Made, but not seen yet by an SPU.
    pub const NEW: usize = 0x20;
    pub const EXISTING: usize = 0x30;
    pub const SIGNALLED: usize = 0x40;
    pub const WAITING: usize = 0x50;
    pub const ARGUMENT: usize = 0x68;
    pub const LAST: usize = 0x73;
    /// 48 bytes for each task: argument, program, where it is kept while it waits, and which parts of the store.
    pub const TASKS: u32 = 0x80;
}
/// What the console's kernel has in the local store begins here.
const KERNEL: u32 = 0x100;
/// What a task finds in the local store.
mod here {
    /// A copy of the set's first line, and the task's entry in the set.
    pub const SET: u32 = 0x2700;
    pub const TASK: u32 = 0x2780;
    pub const SET_AT: u32 = 0x27b8;
    pub const KERNEL: u32 = 0x27c0;
    pub const REQUEST: u32 = 0x27c4;
    pub const SPU: u32 = 0x27cc;
    pub const TAG: u32 = 0x27d0;
    pub const NUMBER: u32 = 0x27d4;
    /// The name of the module.
    pub const MODULE_NAME: u32 = 0x2840;
    /// Registers of a waiting task: where it goes on, its stack, and 80 to 127.
    pub const KEPT: u32 = 0x2c80;
    pub const KEPT_REGISTERS: u32 = 0x2ca0;
    pub const KEPT_EVENTS: u32 = 0x2fb4;
    pub const CONTEXT: u32 = 0x2fb8;
    pub const STACK: u32 = 0x2c30;
    /// Tasks have the store from here on.
    pub const PROGRAM: u32 = 0x3000;
}
/// Before the blocks of a waiting task lie its registers.
const KEPT_SIZE: u32 = here::PROGRAM - here::KEPT;
const KEPT_ROOM: u32 = 0x400;
const BLOCK: u32 = 0x800;

type Line = [u8; 128];
fn mask(l: &Line, at: usize) -> u128 {
    u128::from_be_bytes(l[at..at + 16].try_into().unwrap())
}
fn set_mask(l: &mut Line, at: usize, v: u128) {
    l[at..at + 16].copy_from_slice(&v.to_be_bytes());
}
const fn bit(task: u32) -> u128 {
    1 << (127 - task)
}

/// Makes new tasks ready, and those that waited and have their signal. Says how many.
fn wake(l: &mut Line) -> i32 {
    let ready = mask(l, set::READY);
    let (waiting, signalled) = (mask(l, set::WAITING), mask(l, set::SIGNALLED));
    let woken = waiting & signalled;
    let now = (ready | mask(l, set::NEW) | woken) & mask(l, set::EXISTING);
    set_mask(l, set::NEW, 0);
    set_mask(l, set::READY, now);
    set_mask(l, set::SIGNALLED, signalled & !woken);
    set_mask(l, set::WAITING, waiting & !woken);
    now.count_ones() as i32 - ready.count_ones() as i32
}
/// Takes the next task to run.
fn take(l: &mut Line) -> Option<u32> {
    let running = mask(l, set::RUNNING);
    let free = mask(l, set::READY) & !running;
    if free == 0 {
        return None;
    }
    // The first after the one that ran last.
    let last = l[set::LAST] as u32 & 127;
    let after = free & (bit(last) - 1);
    let task = if after != 0 { after } else { free }.leading_zeros();
    set_mask(l, set::RUNNING, running | bit(task));
    l[set::LAST] = task as u8;
    Some(task)
}

fn double(ls: &LocalStore, at: u32) -> u64 {
    (ls.word(at) as u64) << 32 | ls.word(at + 4) as u64
}
fn set_double(ls: &LocalStore, at: u32, v: u64) {
    ls.bytes(at, 8).copy_from_slice(&v.to_be_bytes());
}
impl Unit<'_> {
    /// Goes on with a task of the set that this SPU works for, or says that none can run.
    pub(super) fn next_task(&mut self, s: &mut Registers, ls: &mut LocalStore) -> bool {
        let kernel::Work { system, about: at, .. } = self.work;
        let mut line = [0; 128];
        let (next, more) = mem::change(at, |l| {
            let more = wake(l);
            let next = take(l);
            line = *l;
            (next, more)
        });
        if more != 0 {
            self.count_ready();
        }
        log(self.me.id, || format!("tasks of {at:x}: takes {next:?}, {more} more"));
        let Some(task) = next else { return false };

        // What tasks and their libraries look at.
        ls.bytes(here::SET, here::PROGRAM - here::SET).fill(0);
        ls.bytes(here::SET, 128).copy_from_slice(&line);
        let entry = at + set::TASKS + task * 48;
        ls.bytes(here::TASK, 48).copy_from_slice(mem::bytes(entry, 48));
        ls.bytes(here::MODULE_NAME, 16).copy_from_slice(b"SPURSTASK MODULE");
        set_double(ls, here::SET_AT, at as u64);
        for (at, v) in [
            (here::KERNEL, KERNEL),
            (here::REQUEST, REQUEST),
            (here::SPU, self.work.number),
            (here::TAG, TAG),
            (here::NUMBER, task),
            (here::CONTEXT, here::SET),
            (here::CONTEXT + 4, here::PROGRAM),
        ] {
            set_word(ls, at, v);
        }
        let program = double(ls, here::TASK + 0x10) as u32;
        let start = self.load(ls, program & !7);
        let kept = double(ls, here::TASK + 0x18) as u32;
        if ls.word(here::TASK + 0x18) != 0 {
            mem::w32(entry + 0x18, 0);
            set_word(ls, here::TASK + 0x18, 0);
            self.bring_back(s, ls, kept & !127);
            ls.note(here::SET, here::PROGRAM - here::SET);
            return true;
        }
        ls.note(here::SET, here::PROGRAM - here::SET);
        self.event_mask = LINE_LOST;
        s.r = [0; 128];
        s.set_preferred(0, start);
        s.r[1] = here::STACK as u128 * 0x1_0000_0001_0000_0001_0000_0001;
        s.r[3] = u128::from_be_bytes(ls.bytes(here::TASK, 16).try_into().unwrap());
        s.r[4] = (u64::from_be_bytes(line[set::ARGUMENT..set::ARGUMENT + 8].try_into().unwrap()) as u128) << 64
            | system as u128;
        s.set_preferred(2, start);
        true
    }

    fn count_ready(&self) {
        let kernel::Work { system, workload, about, .. } = self.work;
        set_ready(system, workload, || {
            mem::r64(about + set::READY as u32).count_ones() + mem::r64(about + set::READY as u32 + 8).count_ones()
        });
    }

    /// Puts a program into the local store and says where it starts.
    pub(super) fn load(&self, ls: &LocalStore, at: u32) -> u32 {
        if mem::r32(at) != 0x7f45_4c46 {
            stop(&format!("no SPU program at {at:x}"));
        }
        let (list, count) = (at + mem::r32(at + 28), mem::r16(at + 44) as u32);
        for h in (0..count).map(|n| list + n * 32).filter(|h| mem::r32(*h) == 1) {
            let [offset, to, _, size, room] = [4, 8, 12, 16, 20].map(|o| mem::r32(h + o));
            if to < here::PROGRAM || to as u64 + room.max(size) as u64 > LS_SIZE as u64 {
                stop(&format!("the SPU program at {at:x} does not fit"));
            }
            self.copy(ls, false, to, at + offset, size);
            if room > size {
                ls.bytes(to + size, room - size).fill(0);
                ls.note(to + size, room - size);
            }
        }
        mem::r32(at + 24)
    }

    /// Keeps the registers and the marked parts of the store in main memory.
    fn put_away(&self, s: &Registers, ls: &LocalStore, to: u32) {
        ls.bytes(here::KEPT, 16).copy_from_slice(&s.r[0].to_be_bytes());
        ls.bytes(here::KEPT + 16, 16).copy_from_slice(&s.r[1].to_be_bytes());
        for n in 80..128 {
            ls.bytes(here::KEPT_REGISTERS + (n - 80) * 16, 16).copy_from_slice(&s.r[n as usize].to_be_bytes());
        }
        set_word(ls, here::KEPT_EVENTS, self.event_mask);
        ls.note(here::KEPT, KEPT_SIZE);
        // The address has only 32 bits, so the word before it is free to say that the task is kept.
        let entry = double(ls, here::SET_AT) as u32 + set::TASKS + ls.word(here::NUMBER) * 48;
        mem::w32(entry + 0x18, 1);
        self.copy(ls, true, here::KEPT, to + KEPT_ROOM - KEPT_SIZE, KEPT_SIZE);
        for (n, local) in blocks(ls).enumerate() {
            self.copy(ls, true, local, to + KEPT_ROOM + n as u32 * BLOCK, BLOCK);
        }
    }
    fn bring_back(&mut self, s: &mut Registers, ls: &LocalStore, from: u32) {
        self.copy(ls, false, here::KEPT, from + KEPT_ROOM - KEPT_SIZE, KEPT_SIZE);
        for (n, local) in blocks(ls).enumerate() {
            self.copy(ls, false, local, from + KEPT_ROOM + n as u32 * BLOCK, BLOCK);
        }
        let quad = |at| u128::from_be_bytes(ls.bytes(at, 16).try_into().unwrap());
        s.r = [0; 128];
        (s.r[0], s.r[1]) = (quad(here::KEPT), quad(here::KEPT + 16));
        for n in 80..128 {
            s.r[n as usize] = quad(here::KEPT_REGISTERS + (n - 80) * 16);
        }
        self.event_mask = ls.word(here::KEPT_EVENTS);
        s.set_preferred(2, s.preferred(0));
    }

    /// A request of a task: 0 it is done, 1 others may run, 2 it waits for a signal, 3 whether others want to run.
    pub(super) fn asked_by_task(&mut self, s: &mut Registers, ls: &mut LocalStore) -> Option<()> {
        let kernel::Work { system, workload, about: at, .. } = self.work;
        let task = ls.word(here::NUMBER);
        let mine = bit(task);
        let back = s.preferred(0);
        let kept = double(ls, here::TASK + 0x18) as u32;
        log(self.me.id, || format!("task {task} of {at:x} asks for {} at {back:x}", s.preferred(3)));
        match s.preferred(3) {
            0 => {
                if double(ls, here::TASK + 0x10) & 1 != 0 {
                    // The game has none of the functions that ask for it.
                    eprintln!("note: the exit code of an SPU task is lost");
                }
                mem::change(at, |l| {
                    for m in [set::RUNNING, set::READY, set::NEW, set::EXISTING, set::SIGNALLED, set::WAITING] {
                        set_mask(l, m, mask(l, m) & !mine);
                    }
                });
                self.count_ready();
                self.leave_workload(s, ls)
            }
            1 | 2 if kept & !127 == 0 => {
                s.set_preferred(3, NOT_KEPT);
                go(s, back)
            }
            1 => {
                self.put_away(s, ls, kept & !127);
                mem::change(at, |l| set_mask(l, set::RUNNING, mask(l, set::RUNNING) & !mine));
                self.leave_workload(s, ls)
            }
            2 => {
                let got = mem::change(at, |l| {
                    let signalled = mask(l, set::SIGNALLED);
                    set_mask(l, set::SIGNALLED, signalled & !mine);
                    signalled & mine != 0
                });
                if got {
                    s.set_preferred(3, 0);
                    return go(s, back);
                }
                self.put_away(s, ls, kept & !127);
                // A signal since then counts: whoever looks next finds both marks.
                let ready = mem::change(at, |l| {
                    for m in [set::RUNNING, set::READY] {
                        set_mask(l, m, mask(l, m) & !mine);
                    }
                    set_mask(l, set::WAITING, mask(l, set::WAITING) | mine);
                    mask(l, set::SIGNALLED) & mine != 0
                });
                self.count_ready();
                if ready {
                    signal(system, workload);
                }
                self.leave_workload(s, ls)
            }
            3 => {
                let others = mem::change(at, |l| {
                    let more = wake(l);
                    (mask(l, set::READY) & !mask(l, set::RUNNING) != 0, more)
                });
                if others.1 != 0 {
                    self.count_ready();
                }
                s.set_preferred(3, others.0 as u32 | (self.other_work() as u32) << 1);
                go(s, back)
            }
            n => stop(&format!("an SPU task asks for {n}, which is not implemented")),
        }
    }
}

/// The answer to a task that has no memory to be kept in.
const NOT_KEPT: u32 = 0x8041_090f;

/// The parts of the store that are kept with a task.
fn blocks(ls: &LocalStore) -> impl Iterator<Item = u32> + use<> {
    let marked = u128::from_be_bytes(ls.bytes(here::TASK + 0x20, 16).try_into().unwrap());
    (0..LS_SIZE / BLOCK).filter(move |n| marked & bit(*n) != 0).map(|n| n * BLOCK)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(all: &[(usize, u128)], last: u8) -> Line {
        let mut l = [0; 128];
        all.iter().for_each(|(at, v)| set_mask(&mut l, *at, *v));
        l[set::LAST] = last;
        l
    }

    #[test]
    fn takes_tasks_in_turns() {
        let three = bit(0) | bit(1) | bit(2);
        let mut l = set(&[(set::EXISTING, three), (set::NEW, three)], 0);
        assert_eq!((wake(&mut l), wake(&mut l)), (3, 0));
        assert_eq!([(); 4].map(|()| take(&mut l)), [Some(1), Some(2), Some(0), None]);
        assert_eq!((mask(&l, set::RUNNING), mask(&l, set::READY), mask(&l, set::NEW)), (three, three, 0));
    }

    #[test]
    fn a_signal_wakes_only_who_waits() {
        let both = bit(0) | bit(1);
        let mut l = set(&[(set::EXISTING, both), (set::WAITING, bit(0)), (set::SIGNALLED, both)], 5);
        assert_eq!((wake(&mut l), take(&mut l), take(&mut l)), (1, Some(0), None));
        assert_eq!((mask(&l, set::WAITING), mask(&l, set::SIGNALLED)), (0, bit(1)));
    }
}
