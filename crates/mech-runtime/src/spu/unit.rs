//! One running SPU: its channels, its copy commands, and its requests to the kernel.

mod commands;
mod geometry;
mod inputs;
pub mod jobs;
pub mod kernel;
pub mod sound;
pub mod tasks;

use super::{EVENT_EXCEPTION, EVENT_USER, GROUP_WINDOW, Group, Spu, WINDOW_STEP};
use crate::lv2::{EBUSY, ENOTCONN};
use crate::{lv2, mem, stop, thread};
use mech_spu::interp::{self, ASKED, ATOMIC, Environment, LS_SIZE, LocalStore, OPEN, Registers, Slots, TAGS};
use mech_spu::place::Place;
use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const LINE_LOST: u32 = 0x400;
const SIGNAL_1: u32 = 0x200;
const SIGNAL_2: u32 = 0x100;
const DECREMENTER: u32 = 0x20;
const MAILBOX: u32 = 0x10;

/// Where the last copy command of the SPU on this host thread is found, for the report when it faults.
#[derive(Clone, Copy)]
struct Last {
    spu: u32,
    registers: *const Registers,
    slots: *const Slots,
    code: *const u32,
}
thread_local! {
    /// Set while [`run`] is active, which owns what this points at.
    static LAST: Cell<Option<Last>> = const { Cell::new(None) };
}
/// `MECH_SPU=number` lists the copy commands of one SPU thread, by its number in hexadecimal.
fn traced(id: u32) -> bool {
    static T: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let read = || std::env::var("MECH_SPU").ok().and_then(|v| u32::from_str_radix(&v, 16).ok()).unwrap_or(0);
    *T.get_or_init(read) == id
}
pub fn last_command() -> Option<String> {
    let l = LAST.get()?;
    // SAFETY: only this thread changes these, and `run` takes the pointers away before they end.
    let (s, [local, _, low, size, tag, ..], code) =
        unsafe { (&*l.registers, l.slots.read_volatile(), l.code.read_volatile()) };
    Some(format!(
        "spu {:#x} at {:#x}, called from {:#x}: copy command {code:#x}, local {local:#x}, address {low:#x}, size {size:#x}, tag {tag}",
        l.spu,
        s.pc,
        s.preferred(0)
    ))
}

struct Unit<'a> {
    me: &'a Spu,
    group: &'a Group,
    /// Channels 16 to 22. First the parameters of the next copy command: local address, high and low effective address,
    /// size, tag. Then the tag mask, and what [`Slots`] says.
    slots: Slots,
    /// The last copy command.
    code: u32,
    /// Events that the program has read but not acknowledged.
    told: u32,
    /// List commands that stopped at an element: tag, and the rest of the list.
    stalled: Vec<Stalled>,
    stall_status: u32,
    line: Option<u32>,
    /// What it held.
    seen: mem::Line,
    event_mask: u32,
    events: u32,
    /// Value written to the decrementer and the time base at that moment.
    decrementer: (u32, u64),
    pc: Cell<u32>,
    asked: Option<geometry::Asked>,
    work: kernel::Work,
    /// The job that runs, if it is from a queue.
    taken: jobs::Taken,
}
struct Stalled {
    tag: u32,
    code: u32,
    local: u32,
    list: u32,
    left: u32,
}

/// Address each unit last blocked at, by thread number.
static POSITIONS: std::sync::Mutex<Vec<(u32, u32, u32)>> = std::sync::Mutex::new(Vec::new());
pub fn position(t: &Spu) -> String {
    let Ok(p) = POSITIONS.try_lock() else { return "busy".into() };
    let last = p.iter().find(|p| p.0 == t.id);
    let last = last.map_or("never waited".into(), |p| format!("last waited at {:#x} on channel {}", p.1, p.2));
    format!("near {:#x}, {last}", t.pc.load(Ordering::Relaxed))
}

/// Programs compiled so far. `MECH_SPU_CHECK=1` compares all they do with the interpreter.
pub static LIBRARY: LazyLock<mech_codegen::spu::Library> =
    LazyLock::new(|| mech_codegen::spu::Library::new(std::env::var_os("MECH_SPU_CHECK").is_some()));
/// Prepares the programs of earlier runs in the background.
/// `MECH_SPU_WAIT=1` lets programs wait for their code, to compare.
pub fn hurry() {
    if std::env::var_os("MECH_SPU_WAIT").is_none()
        && let Err(e) = LIBRARY.in_background((crate::processor::spare() * 2).clamp(2, 6))
    {
        eprintln!("note: SPU programs wait for their code: {e:#}");
    }
}
pub fn remember(file: &std::path::Path) {
    if let Err(e) = LIBRARY.remember::<Unit>(file, crate::processor::spare()) {
        eprintln!("note: nothing is remembered of the SPU programs: {e:#}");
    }
}
/// `MECH_SPU_INTERPRET=1` runs SPU programs without compiling them, to compare.
static INTERPRET: LazyLock<bool> = LazyLock::new(|| std::env::var_os("MECH_SPU_INTERPRET").is_some());

pub fn run(me: &Spu, group: &Group, entry: u32, args: [u64; 4]) {
    let mut s = Registers { pc: entry, ..Default::default() };
    s.r[1] = 0x3_fff0u128 << 96;
    for (n, a) in args.iter().enumerate() {
        s.r[3 + n] = (*a as u128) << 64;
    }
    let mut ls = me.store();
    let mut u = Unit {
        me,
        group,
        slots: [0; 11],
        code: 0,
        told: 0,
        stalled: Vec::new(),
        stall_status: 0,
        line: None,
        seen: mem::Line([0; 128]),
        event_mask: 0,
        events: 0,
        decrementer: (0, thread::timebase()),
        pc: Cell::new(entry),
        asked: None,
        work: kernel::Work::default(),
        taken: jobs::Taken::default(),
    };
    LAST.set(Some(Last { spu: me.id, registers: &raw const s, slots: &raw const u.slots, code: &raw const u.code }));
    if *INTERPRET {
        while interp::run(&mut s, &mut ls, &mut u, 1 << 16) {
            me.pc.store(s.pc, Ordering::Relaxed);
            if group.ending.load(Ordering::Relaxed) {
                break;
            }
        }
    } else if let Err(e) = mech_codegen::spu::run(&LIBRARY, &mut s, &mut ls, &mut u, &group.ending, &me.pc) {
        stop(&format!("{e:#}"));
    }
    LAST.set(None);
}

impl Unit<'_> {
    /// Waits until `ready` gives something. `None` when the group ends.
    fn wait<T>(&self, channel: u32, mut ready: impl FnMut() -> Option<T>) -> Option<T> {
        if let Some(v) = ready() {
            return Some(v);
        }
        self.note_wait(channel);
        let mut g = self.me.gate.lock().unwrap();
        loop {
            if let Some(v) = ready() {
                return Some(v);
            }
            if self.group.ending.load(Ordering::SeqCst) {
                return None;
            }
            g = self.me.changed.wait_timeout(g, Duration::from_millis(100)).unwrap().0;
        }
    }
    fn note_wait(&self, channel: u32) {
        let mut p = POSITIONS.lock().unwrap();
        match p.iter_mut().find(|p| p.0 == self.me.id) {
            Some(x) => *x = (self.me.id, self.pc.get(), channel),
            None => p.push((self.me.id, self.pc.get(), channel)),
        }
    }

    fn decrementer_value(&self) -> u32 {
        self.decrementer.0.wrapping_sub((thread::timebase() - self.decrementer.1) as u32)
    }

    fn line_is_lost(&self) -> bool {
        self.line.is_some_and(|at| *mem::bytes(at, 128) != self.seen.0)
    }
    /// Brings the event flags up to date and returns those the program wants.
    fn poll_events(&mut self) -> u32 {
        if self.line_is_lost() {
            log(self.me.id, || {
                let (at, seen) = (self.line.unwrap(), &self.seen.0);
                let now = mem::bytes(at, 128);
                let n = (0..128).find(|n| now[*n] != seen[*n]);
                format!("lost line {at:x} reserved near {:x}, first change {n:x?}", self.pc.get())
            });
            self.events |= LINE_LOST;
            self.told &= !LINE_LOST;
            self.line = None;
        }
        let s = *self.me.signals.lock().unwrap();
        self.events |= if s[0].1 { SIGNAL_1 } else { 0 } | if s[1].1 { SIGNAL_2 } else { 0 };
        if self.event_mask & DECREMENTER != 0 && self.decrementer_value() as i32 <= -1 {
            self.events |= DECREMENTER;
        }
        if self.me.inbox.len() > 0 {
            self.events |= MAILBOX;
        }
        self.events & self.event_mask
    }
    fn wait_event(&mut self) -> Option<u32> {
        let start = thread::nanoseconds();
        let gone = || thread::nanoseconds() - start;
        loop {
            let e = self.poll_events();
            // Some programs never acknowledge the loss of a line, so that their wait returns at once and they look at
            // the line again and again. They get their event, but not before the line changes or some time is over.
            let again = e & !self.told == 0 && self.line.is_some() && self.event_mask & LINE_LOST != 0;
            if e != 0 && !(again && gone() < 1_000_000) {
                self.told |= e;
                if gone() > 1000 {
                    log(self.me.id, || format!("goes on with {e:#x} after {:.1} us", gone() as f64 / 1e3));
                }
                return Some(e);
            }
            if self.group.ending.load(Ordering::Relaxed) {
                return None;
            }
            if gone() < AWAKE {
                for _ in 0..16 {
                    std::hint::spin_loop();
                }
                continue;
            }
            self.note_wait(0);
            let mut limit = Duration::from_millis(1);
            if self.event_mask & DECREMENTER != 0 {
                let ticks = (self.decrementer_value() as i32).max(0) as u64;
                limit = limit.min(Duration::from_nanos(ticks * 1_000_000_000 / thread::TIMEBASE + 1));
            }
            match self.line {
                // Conditional stores wake us at once; plain stores are found when the time is over.
                Some(at) if self.event_mask & LINE_LOST != 0 => {
                    let (w, sleepers) = (mem::line_wait(at), mem::sleepers(at));
                    sleepers.fetch_add(1, Ordering::SeqCst);
                    let g = w.gate.lock().unwrap();
                    if !self.line_is_lost() {
                        drop(w.signal.wait_timeout(g, limit).unwrap());
                    }
                    sleepers.fetch_sub(1, Ordering::SeqCst);
                }
                _ => {
                    let g = self.me.gate.lock().unwrap();
                    drop(self.me.changed.wait_timeout(g, limit).unwrap());
                }
            }
        }
    }

    // Copy commands ---------------------------------------------------------------------------------------------------

    fn copy(&self, ls: &LocalStore, put: bool, local: u32, ea: u32, size: u32) {
        if size == 0 {
            return;
        }
        let here = ls.bytes(local, size);
        if here.len() as u32 != size {
            stop(&format!("SPU copy of {size:#x} bytes at local address {local:#x} runs past the end"));
        }
        if ea >= GROUP_WINDOW {
            self.copy_to_member(here, put, ea);
            if !put {
                ls.note(local, size);
            }
            return;
        }
        if put && *commands::CHECK {
            geometry::written(ea, here);
        }
        let there = mem::bytes(ea, size);
        // Other processors may be looking at words and doublewords, so these are single stores if they are aligned.
        if put && size == 4 && ea & 3 == 0 {
            mem::store32(ea, u32::from_be_bytes((*here).try_into().unwrap()));
        } else if put && size == 8 && ea & 7 == 0 {
            // Among others the entries of job queues, see `jobs::look_at`.
            let both = u64::from_ne_bytes((*here).try_into().unwrap());
            mem::atomic64(ea).store(both, Ordering::Release);
        } else if put && (ea | size) & 7 == 0 && crate::rsx::is_mapped(ea) {
            // Possibly commands that the graphics chip is waiting for.
            mem::write_lines(ea, here);
        } else if put {
            there.copy_from_slice(here);
        } else if size & 15 == 0 {
            // Programs often load the code again that is still there. It need not be looked at anew.
            if mem::update(here, there) {
                ls.note(local, size);
            }
        } else if here != there {
            here.copy_from_slice(there);
            ls.note(local, size);
        }
        if put && size <= 128 {
            mem::line_changed(ea);
        }
    }
    /// The local store and the signal registers of another thread of the group.
    fn copy_to_member(&self, here: &mut [u8], put: bool, ea: u32) {
        let (index, at) = ((ea - GROUP_WINDOW) / WINDOW_STEP, ea % WINDOW_STEP);
        let Some(t) = self.group.member(index) else { stop(&format!("SPU copy to {ea:#x}: no such thread")) };
        if at < LS_SIZE {
            let store = t.store();
            let there = store.bytes(at, here.len() as u32);
            if put {
                there.copy_from_slice(here);
                store.note(at, here.len() as u32);
            } else {
                here.copy_from_slice(there);
            }
        } else if put && matches!(at, 0x5_400c | 0x5_c00c) && here.len() == 4 {
            t.signal((at == 0x5_c00c) as usize, u32::from_be_bytes((*here).try_into().unwrap()));
        } else {
            stop(&format!("SPU copy to the control area of another thread at {ea:#x}"));
        }
    }

    /// Runs list elements until the end or an element that asks to stop.
    fn list(&mut self, ls: &LocalStore, mut l: Stalled) {
        while l.left > 0 {
            let (head, low) = (ls.word(l.list), ls.word(l.list + 4));
            let size = head & 0x7fff;
            self.copy(ls, l.code & 0x20 != 0, l.local, low, size);
            // Local addresses go on at the next quadword, with the low bits of the effective address.
            l.local = (l.local + size).next_multiple_of(16);
            l.list += 8;
            l.left -= 8;
            if head >> 31 != 0 {
                self.stall_status |= 1 << l.tag;
                self.stalled.push(l);
                self.count_open();
                return;
            }
            if l.left > 0 {
                l.local = l.local & !15 | ls.word(l.list + 4) & 15;
            }
        }
    }

    fn count_open(&mut self) {
        self.slots[OPEN] = self.stalled.iter().fold(0, |m, l| m | 1 << l.tag);
    }
    fn answer_atomic(&mut self, v: u32) {
        self.slots[ATOMIC] = v + 1;
    }

    fn command(&mut self, s: &Registers, ls: &mut LocalStore, code: u32) {
        // Programs just stored these one by one. Loading several at once would wait for those stores.
        // SAFETY: a field that is borrowed for the call.
        let [local, _, low, size, tag, ..] = self.slots.each_ref().map(|s| unsafe { std::ptr::read_volatile(s) });
        self.code = code;
        if traced(self.me.id) {
            eprintln!("{:9.4} {}", thread::since_boot().as_secs_f64(), last_command().unwrap());
        }
        match code & 0xff {
            // Put and get, with their fence, barrier and result forms: every command is finished before the next.
            0x20..=0x22 | 0x30..=0x32 | 0x40..=0x42 => self.copy(ls, code & 0x40 == 0, local, low, size),
            0x24..=0x26 | 0x34..=0x36 | 0x44..=0x46 => {
                let put = if code & 0x40 == 0 { 0x20 } else { 0 };
                let tag = tag & 31;
                let list = low & (LS_SIZE - 1) & !7;
                let local = local & !15 | ls.word(list + 4) & 15;
                self.list(ls, Stalled { tag, code: put, local, list, left: size });
            }
            // Get a line and reserve it.
            0xd0 => {
                let at = low & !127;
                mem::read_line(at, &mut self.seen);
                ls.bytes(local & !127, 128).copy_from_slice(&self.seen.0);
                ls.note(local & !127, 128);
                self.line = Some(at);
                self.answer_atomic(4);
            }
            // Put a line if the reservation still holds.
            0xb4 => {
                let at = low & !127;
                let (mut ok, mut same) = (false, false);
                if let Some(reserved) = self.line.take() {
                    let mut new = mem::Line([0; 128]);
                    new.0.copy_from_slice(ls.bytes(local & !127, 128));
                    same = new == self.seen;
                    if reserved != at {
                    } else if same {
                        // Only asks whether the line is still the same.
                        let mut now = mem::Line([0; 128]);
                        mem::read_line(at, &mut now);
                        ok = now == self.seen;
                    } else {
                        let (seen, new) = (self.seen.doublewords(), new.doublewords());
                        let _l = mem::lock_line(at);
                        ok = replace_line(at, &seen, &new, true);
                    }
                    if reserved == at && !ok {
                        self.told &= !LINE_LOST;
                        self.events |= LINE_LOST;
                    }
                }
                if ok {
                    if *LOGS {
                        let new = (*ls.bytes(local & !127, 128)).try_into().unwrap();
                        keep(self.me.id, What::Line { at, pc: s.pc, lines: Box::new([self.seen.0, new]) });
                    }
                    if !same {
                        mem::line_changed(at);
                    }
                }
                self.answer_atomic(!ok as u32);
            }
            // Put a line without a condition, at once or queued.
            0xb0 | 0xb8 => {
                let at = low & !127;
                {
                    let mut new = mem::Line([0; 128]);
                    new.0.copy_from_slice(ls.bytes(local & !127, 128));
                    let _l = mem::lock_line(at);
                    let seen = mem::line(at).each_ref().map(|d| d.load(Ordering::SeqCst));
                    replace_line(at, &seen, &new.doublewords(), false);
                }
                mem::line_changed(at);
                if code & 0xff == 0xb0 {
                    self.answer_atomic(2);
                }
            }
            // Send a signal: a copy of one word to a signal register.
            0xa0..=0xa2 => self.copy(ls, true, local, low, 4),
            0xc0 | 0xc8 | 0xcc => std::sync::atomic::fence(Ordering::SeqCst),
            // Cache hints.
            0x80 | 0x81 | 0x89 | 0x8d | 0x8f | 0xf0 => {}
            _ => stop(&format!("SPU copy command {code:#x} at {:#x} is not implemented", s.pc)),
        }
    }

    /// Channels that are written now and then.
    #[inline(never)]
    fn write_other(&mut self, s: &mut Registers, ls: &mut LocalStore, channel: u32, v: u32) -> Option<()> {
        let me = self.me;
        match channel {
            1 => self.event_mask = v,
            2 => (self.events, self.told) = (self.events & !v, self.told & !v),
            7 => self.decrementer = (v, thread::timebase()),
            14 => s.srr0 = v,
            16..=20 | 22 => self.slots[channel as usize - 16] = v,
            // Every command is finished, except lists that stopped.
            23 => {
                self.slots[TAGS] = self.slots[6] & !self.slots[OPEN];
                self.slots[ASKED] = 1;
            }
            26 => {
                if let Some(n) = self.stalled.iter().position(|l| l.tag == v & 31) {
                    let l = self.stalled.remove(n);
                    self.count_open();
                    self.list(ls, l);
                }
            }
            28 => {
                self.wait(channel, || (me.outbox.len() < me.outbox.room).then_some(()))?;
                me.outbox.list.lock().unwrap().push_back(v);
            }
            30 => self.interrupt(v),
            // Bookmarks and start and stop marks for a performance monitor, which only measures if one is attached.
            69..=71 => {}
            _ => stop(&format!("SPU writes {v:#x} to channel {channel} at {:#x}", s.pc)),
        }
        Some(())
    }

    // Kernel requests -------------------------------------------------------------------------------------------------

    fn answer(&self, values: &[u32]) {
        self.me.inbox.list.lock().unwrap().extend(values);
    }
    fn take_outbox(&self) -> u32 {
        self.me.outbox.list.lock().unwrap().pop_front().unwrap_or(0)
    }
    /// The interrupting mailbox carries events and event flags to PPU threads.
    fn interrupt(&mut self, value: u32) {
        let (code, low) = (value >> 24, value & 0xff_ffff);
        if code < 128 {
            let data = self.take_outbox();
            let port = code & 63;
            let r = match self.me.port(port) {
                Some(q) => q.send([EVENT_USER, self.me.id as u64, (port as u64) << 32 | low as u64, data as u64]),
                None => Err(ENOTCONN),
            };
            log(self.me.id, || format!("sends to port {port}: {r:x?}"));
            // Ports from 64 on are for senders that do not want to know.
            if code < 64 {
                self.answer(&[r.err().unwrap_or(0)]);
            }
        } else if code == 128 || code == 192 {
            let r = lv2::set_flag_bit(self.take_outbox(), low);
            if code == 128 {
                self.answer(&[r.err().unwrap_or(0)]);
            }
        } else {
            stop(&format!("SPU interrupt mailbox value {value:#x}"));
        }
    }
    fn receive_event(&mut self, wait: bool) -> Option<()> {
        let number = self.take_outbox();
        let queue = self.me.queues.lock().unwrap().iter().find(|q| q.0 == number).map(|q| q.1.clone());
        let Some(queue) = queue else {
            self.answer(&[lv2::EINVAL]);
            return Some(());
        };
        loop {
            match queue.receive(if wait { 100_000 } else { 0 }, wait) {
                Ok(e) => {
                    self.answer(&[0, e[1] as u32, e[2] as u32, e[3] as u32]);
                    return Some(());
                }
                Err(lv2::ETIMEDOUT) if wait => {
                    self.note_wait(0x110);
                    if self.group.ending.load(Ordering::SeqCst) {
                        return None;
                    }
                }
                Err(e) => {
                    self.answer(&[e]);
                    return Some(());
                }
            }
        }
    }
}

/// Writes the doublewords that differ, so that a neighbour's plain store to another part of the line survives.
///
/// If `careful`, only as long as the line is what was seen. Programs mix conditional stores on one processor with plain
/// stores on another, which take no lock here. A plain store that is found when a later doubleword is written counts as
/// coming after this one, and stays.
fn replace_line(at: u32, seen: &[u64; 16], new: &[u64; 16], careful: bool) -> bool {
    let line = mem::line(at);
    if careful && (0..16).fold(0, |d, n| d | line[n].load(Ordering::SeqCst) ^ seen[n]) != 0 {
        return false;
    }
    let mut first = true;
    for n in (0..16).filter(|n| seen[*n] != new[*n]) {
        if !careful {
            line[n].store(new[n], Ordering::SeqCst);
        } else if line[n].compare_exchange(seen[n], new[n], Ordering::SeqCst, Ordering::SeqCst).is_err() && first {
            return false;
        }
        first = false;
    }
    true
}

/// How long a program that waits for an event keeps looking before its thread sleeps. On the console it goes on at once,
/// while waking a thread takes long enough for one processor to finish the short jobs meant for several. In nanoseconds:
/// on the Steam Deck longer waits cost more than they save, as they keep a core from threads that have something to do.
const AWAKE: u64 = 10_000;

impl Environment for Unit<'_> {
    const ANSWERS: bool = true;
    const PLACES: &'static [Place] =
        &[commands::PLACE, geometry::START, geometry::KNOWN, geometry::HANDED_OUT, inputs::PLACE];
    fn take_over(&mut self, place: usize, s: &mut Registers, ls: &mut LocalStore) -> bool {
        super::NATIVE.load(Ordering::Relaxed)
            && match place {
                0 => self.take_commands(s, ls),
                1 => geometry::start(s, ls, &mut self.asked),
                2 => geometry::known(s, ls, &mut self.asked),
                3 => geometry::ahead(s, ls),
                _ => inputs::take(s, ls),
            }
    }
    fn read_channel(&mut self, s: &mut Registers, _: &mut LocalStore, channel: u32) -> Option<u32> {
        self.pc.set(s.pc);
        let me = self.me;
        match channel {
            0 => self.wait_event(),
            3 | 4 => self.wait(channel, || {
                let mut r = me.signals.lock().unwrap();
                let r = &mut r[channel as usize - 3];
                std::mem::take(&mut r.1).then(|| std::mem::take(&mut r.0))
            }),
            8 => Some(self.decrementer_value()),
            11 => Some(self.event_mask),
            12 => Some(self.slots[6]),
            13 => Some(0),
            15 => Some(s.srr0),
            24 => Some(if std::mem::take(&mut self.slots[ASKED]) != 0 { self.slots[TAGS] } else { self.slots[6] }),
            25 => {
                if self.stall_status == 0 {
                    stop(&format!("SPU waits for a stalled list at {:#x}, but none is", s.pc));
                }
                Some(std::mem::take(&mut self.stall_status))
            }
            27 => match std::mem::take(&mut self.slots[ATOMIC]).checked_sub(1) {
                Some(v) => Some(v),
                None => stop(&format!("SPU waits for an atomic command at {:#x}, but there was none", s.pc)),
            },
            29 => self.wait(channel, || me.inbox.list.lock().unwrap().pop_front()),
            _ => stop(&format!("SPU reads channel {channel} at {:#x}", s.pc)),
        }
    }

    #[inline]
    fn write_channel(&mut self, s: &mut Registers, ls: &mut LocalStore, channel: u32, v: u32) -> Option<()> {
        self.pc.set(s.pc);
        if channel == 21 {
            self.command(s, ls, v);
            return Some(());
        }
        self.write_other(s, ls, channel, v)
    }

    fn slots(&mut self) -> Option<&mut Slots> {
        Some(&mut self.slots)
    }

    fn channel_count(&mut self, s: &mut Registers, _: &mut LocalStore, channel: u32) -> u32 {
        let me = self.me;
        match channel {
            0 => (self.poll_events() != 0) as u32,
            3 | 4 => me.signals.lock().unwrap()[channel as usize - 3].1 as u32,
            21 => 16,
            23 => 1,
            24 => self.slots[ASKED],
            25 => (self.stall_status != 0) as u32,
            27 => (self.slots[ATOMIC] != 0) as u32,
            28 => (me.outbox.room - me.outbox.len()) as u32,
            29 => me.inbox.len() as u32,
            30 => 1,
            7..=22 => 1,
            _ => stop(&format!("SPU asks for the count of channel {channel} at {:#x}", s.pc)),
        }
    }

    fn stop(&mut self, s: &mut Registers, ls: &mut LocalStore, code: u32) -> Option<()> {
        self.pc.set(s.pc);
        match code {
            0x100 => std::thread::yield_now(),
            0x101 => {
                let status = self.take_outbox();
                self.group.end(1, status);
                return None;
            }
            0x102 => {
                self.me.status.store(self.take_outbox(), Ordering::SeqCst);
                return None;
            }
            0x110 => return self.receive_event(true),
            0x111 => return self.receive_event(false),
            // Asks for a system module; there is none that the program has to wait for.
            0x120 => {}
            sound::DECODE => sound::decode(s, ls),
            kernel::START => return self.start_kernel(s, ls),
            kernel::TASK_ASKS => return self.asked_by_task(s, ls),
            kernel::JOB_ENDED => return self.job_ended(s, ls),
            kernel::JOB_CALLS => stop("an SPU job calls the module of its queue, which is not implemented"),
            _ => {
                let q = self.group.events.lock().unwrap()[1].clone();
                eprintln!("note: spu {:#x} stopped with code {code:#x} at {:#x}", self.me.id, s.pc);
                if let Some(q) = q
                    && q.send([EVENT_EXCEPTION, self.me.id as u64, 2 << 32 | code as u64, s.pc as u64]) != Err(EBUSY)
                {
                    return None;
                }
                stop(&format!("SPU stop code {code:#x} at {:#x}", s.pc));
            }
        }
        Some(())
    }

    fn fail(&mut self, s: &Registers, word: u32, why: &str) {
        let regs: Vec<_> = s.r[..12].iter().map(|r| format!("{r:032x}")).collect();
        stop(&format!(
            "spu {:#x} at {:#x}, instruction {word:#010x}: {why}\n  {}",
            self.me.id,
            s.pc,
            regs.join("\n  ")
        ));
    }
}

/// With `MECH_SPU_LOG=file`: when programs slept and woke and which lines they replaced, written with the reports.
static LOGGED: LazyLock<Option<String>> = LazyLock::new(|| std::env::var("MECH_SPU_LOG").ok());
static LOGS: LazyLock<bool> = LazyLock::new(|| LOGGED.is_some());
/// Each SPU has a list of its own, and text is made at the end, so that keeping takes little time.
static LOG: [Mutex<Kept>; 16] = [const { Mutex::new(Kept::new()) }; 16];
type Kept = std::collections::VecDeque<(Duration, u32, What)>;
enum What {
    Text(String),
    /// A line, before and after.
    Line {
        at: u32,
        pc: u32,
        lines: Box<[[u8; 128]; 2]>,
    },
}
impl std::fmt::Display for What {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            What::Text(t) => f.write_str(t),
            What::Line { at, pc, lines } => {
                write!(f, "line {at:x} from {pc:x}")?;
                let [seen, new] =
                    lines.each_ref().map(|l| l.chunks_exact(4).map(|b| u32::from_be_bytes(b.try_into().unwrap())));
                for (n, (a, b)) in seen.zip(new).enumerate().filter(|(_, (a, b))| a != b) {
                    write!(f, " {:x}:{a:08x}>{b:08x}", n * 4)?;
                }
                Ok(())
            }
        }
    }
}
fn keep(id: u32, what: What) {
    let mut l = LOG[id as usize % 16].lock().unwrap();
    if l.len() >= 200_000 {
        l.pop_front();
    }
    l.push_back((thread::since_boot(), id, what));
}
pub fn log(id: u32, what: impl FnOnce() -> String) {
    if LOGGED.is_some() {
        keep(id, What::Text(what()));
    }
}
pub fn write_log() {
    if let Some(file) = &*LOGGED {
        let mut all: Vec<_> = LOG.iter().flat_map(|l| std::mem::take(&mut *l.lock().unwrap())).collect();
        all.sort_by_key(|e| e.0);
        let line = |(t, id, what): &(Duration, u32, What)| format!("{:.2} {id:x} {what}\n", t.as_nanos() as f64 / 1e3);
        if let Err(e) = std::fs::write(file, all.iter().map(line).collect::<String>()) {
            eprintln!("note: cannot write {file}: {e}");
        }
    }
}
