//! The loop in which the game's graphics program reads its commands.
//!
//! One SPU reads what the game wants drawn from a ring in main memory and makes jobs and commands for the graphics chip
//! of it. A command is a quadword, and most only keep some values for the next draw. For each of them the program looks
//! at the ring's end with a pair of atomic commands, copies a line, tells the game how far it is, and saves and restores
//! 27 registers around a look whether its output is full. Here a run of such commands is done at once: the end of the
//! ring is looked at when it was reached, and the game is told at the end of the run. That is what it would see from a
//! faster SPU.
//!
//! All other commands stay with the program, which goes on at their code as if it had just read them.

use super::{ASKED, ATOMIC, OPEN, TAGS, Unit};
use crate::mem;
use mech_spu::interp::{self, Environment, LS_SIZE, LocalStore, Registers};
use mech_spu::place::Place;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// After each command. The areas are the loop with all commands, the look at the output, and the copy function.
pub const PLACE: Place = Place {
    start: [0x143f_c285, 0x42b4_3003, 0x42b4_a804, 0x337c_1780],
    areas: &[(-0x450, 0xee0), (-0x1f38, 0x1e8), (0x5160, 0x170)],
    hash: 0x8ba8_2f66_8d39_e3df,
};

/// Where the program goes on: after a command, and before it looks for the next one.
const DONE: u32 = 0x56e8;
const NEXT: u32 = 0x5420;
/// Addresses of the code for each command, by its number less one.
const CODE: u32 = 0x554c;
const COMMANDS: u32 = 43;

// Variables of the program.
/// Where the output is: start, room, position.
const OUTPUT: u32 = 0x16950;
/// The same with the position first, in the object that looks after the output.
const POSITION: u32 = 0x16910;
/// Address of the values for the next draw, and of the marks which of them changed.
const VALUES: u32 = 0x16960;
const CHANGED: u32 = 0x16970;
/// How far the ring was read, and in the last word where the game wants to know.
const READ: u32 = 0x16980;
/// The line with the end of the ring, which also holds its own address.
const END: u32 = 0x16a00;
/// The current command, and the line it is from.
const COMMAND: u32 = 0x16af0;
const LINE: u32 = 0x16b00;
/// Whether the program is to end.
const LAST: u32 = 0x16b80;
/// Bits of the control bytes for the command that marks single values.
const BITS: u32 = 0x16180;
/// Behind all this and the code.
const FREE: u32 = 0x16c00;

/// The command after which the output goes out, whether it is full or not.
const FLUSH: u32 = 0x27;
/// So many commands at most, before others get to see how far this is.
const RUN: u32 = 256;
/// One in each word.
const ONES: u128 = 0x0000_0001_0000_0001_0000_0001_0000_0001;

fn words(v: u128) -> [u32; 4] {
    [96, 64, 32, 0].map(|n| (v >> n) as u32)
}
fn quad(w: [u32; 4]) -> u128 {
    w.iter().fold(0, |all, w| all << 32 | *w as u128)
}
pub(super) fn set_word(ls: &mut LocalStore, at: u32, v: u32) {
    let shift = 96 - (at & 12) * 8;
    let old = ls.quad(at) & !(0xffff_ffff << shift);
    ls.set_quad(at, old | (v as u128) << shift);
}
/// Whether the look at the output after a command finds nothing to do.
fn has_room(ls: &LocalStore, command: u32) -> bool {
    ls.word(OUTPUT + 4) > ls.word(OUTPUT + 8) && command & 0xff != FLUSH
}

impl Unit<'_> {
    pub(super) fn take_commands(&mut self, s: &mut Registers, ls: &mut LocalStore) -> bool {
        // Often enough to see everything, and seldom enough that the game goes on.
        static TURN: AtomicU32 = AtomicU32::new(0);
        if !*CHECK || !TURN.fetch_add(1, Ordering::Relaxed).is_multiple_of(7) {
            return self.commands(s, ls);
        }
        let mut before = Before::new(s, ls);
        let done = self.commands(s, ls);
        if done {
            before.compare(s, ls, &self.slots);
        }
        done
    }

    fn commands(&mut self, s: &mut Registers, ls: &mut LocalStore) -> bool {
        let end_at = ls.word(END + 12);
        // The program works with fixed addresses.
        if s.pc != DONE || !has_room(ls, ls.word(COMMAND)) || ls.word(LAST) != 0 || !end_at.is_multiple_of(128) {
            return false;
        }
        ls.set_quad(POSITION, ls.quad(OUTPUT).rotate_left(64));
        let mut read = ls.word(READ);
        // No newer than what the program saw when it looked last.
        let mut end = ls.word(END);
        let mut last = None;
        s.pc = DONE;
        for _ in 0..RUN {
            if read == end {
                let mut line = mem::Line([0; 128]);
                mem::read_line(end_at, &mut line);
                ls.bytes(END, 128).copy_from_slice(&line.0);
                ls.note(END, 128);
                end = ls.word(END);
            }
            if read == end || !read.is_multiple_of(16) {
                // The program waits.
                s.pc = NEXT;
                break;
            }
            let command = u128::from_be_bytes((*mem::bytes(read, 16)).try_into().unwrap());
            let number = (command >> 96) as u32 & 0xff;
            if !(1..=COMMANDS).contains(&number) {
                s.pc = NEXT;
                break;
            }
            last = Some((read, command));
            read += 16;
            let code = ls.word(CODE + (number - 1) * 4);
            if !self.command_is_simple(ls, code, command, &mut read) {
                s.pc = code;
                break;
            }
        }
        let Some((at, command)) = last else { return true };
        ls.bytes(LINE, 128).copy_from_slice(mem::bytes(at & !127, 128));
        ls.note(LINE, 128);
        ls.set_quad(COMMAND, command);
        set_word(ls, READ, read);
        s.r[5] = command;
        s.r[6] = command & ONES * 0xff;
        s.r[83] = s.r[85];
        // What the program's own commands would have left.
        let tell = ls.word(READ + 12);
        self.copy(ls, true, READ, tell, 16);
        self.code = 0x20;
        self.slots[..5].copy_from_slice(&[READ, 0, tell, 16, 9]);
        self.slots[6] = 0x200;
        self.slots[TAGS] = 0x200 & !self.slots[OPEN];
        self.slots[ASKED] = 0;
        self.slots[ATOMIC] = 0;
        self.line = None;
        self.event_mask = super::LINE_LOST;
        true
    }

    /// Does the command whose code is at an address, and moves `read` past what follows it in the ring. False if that is
    /// left to the program; nothing has changed then.
    #[inline]
    fn command_is_simple(&self, ls: &mut LocalStore, code: u32, command: u128, read: &mut u32) -> bool {
        let [head, a, b, c] = words(command);
        let (values, changed) = (ls.word(VALUES), ls.word(CHANGED));
        let get = |to: u32, from: u32, size: u32| {
            let fits = (16..0x4000).contains(&size) && (to | from | size) & 15 == 0;
            let fits = fits && (FREE..LS_SIZE).contains(&to) && size <= LS_SIZE - to;
            if fits {
                self.copy(ls, false, to, from, size);
            }
            fits
        };
        let long = head >> 8;
        // The program leaves the registers of the loop on its stack only.
        match code {
            0x57a8 if a > 1 => {}
            0x57a8 => {
                let at = values.wrapping_add(0x3134);
                set_word(ls, at, ls.word(at) | (a + 1));
            }
            0x57f8 => {
                let at = values.wrapping_add(0x3134);
                set_word(ls, at, ls.word(at) & !3);
            }
            0x5830 => {
                set_word(ls, values.wrapping_add(0x2850).wrapping_add(a << 2), b);
                let bits = ls.quad(BITS + (a & 0xf0));
                let marks = interp::shuffle(bits, bits, command.rotate_left(32) & ONES * 0xf);
                ls.set_quad(changed, ls.quad(changed) | marks);
            }
            0x5890 => {
                let n = a.wrapping_mul(24).wrapping_add(b);
                set_word(ls, values.wrapping_add(0x29b0).wrapping_add(n << 2), c);
                ls.set_quad(changed.wrapping_add(16).wrapping_add(a), ONES);
            }
            // Values that follow in the ring.
            0x58f4 => {
                if !get(values.wrapping_add(0x50), *read, 16) {
                    return false;
                }
                *read += 16;
                ls.set_quad(changed, ls.quad(changed) | ONES << 4);
            }
            0x5984 => {
                if !get(values.wrapping_add(0xf0).wrapping_add(a << 5), *read, long) {
                    return false;
                }
                *read += long;
                ls.set_quad(changed.wrapping_add(16).wrapping_add(a), ONES);
            }
            0x5a68 => {
                let to = values.wrapping_add(0x370).wrapping_add(a << 4);
                if !get(to, *read, 16) {
                    return false;
                }
                *read += 16;
                let (old, more) = (words(ls.quad(to)), [c << 8, b, b.wrapping_neg(), b]);
                ls.set_quad(to, quad(std::array::from_fn(|n| old[n].wrapping_add(more[n]))));
            }
            0x5b58 => {
                let to = values.wrapping_add(a << 4);
                if !get(to, *read, 16) {
                    return false;
                }
                *read += 16;
                let marks = if ls.word(to) >> 24 == 0xb { 0x11 } else { 0x10 };
                ls.set_quad(changed, ls.quad(changed) | ONES * marks);
            }
            0x5d18 => {
                if !get(values.wrapping_add(0x4d0).wrapping_add(a << 4), *read, long) {
                    return false;
                }
                *read += long;
                // The end of what is in use, counted in quadwords.
                let (at, start, size) = (changed.wrapping_add(0x40), words(command.rotate_left(32)), words(command));
                let old = words(ls.quad(at));
                let most = |n: usize| (old[n] as i32).max((size[n] >> 12).wrapping_add(start[n]) as i32) as u32;
                ls.set_quad(at, quad(std::array::from_fn(most)));
            }
            0x5db0 => {
                if !get(values.wrapping_add(0x14d0).wrapping_add(a << 4), *read, long) {
                    return false;
                }
                *read += long;
            }
            // Values that lie elsewhere.
            0x5a38 => return get(values.wrapping_add(0x27d0), a, 0x80),
            0x5b40 => return get(values.wrapping_add(0x470), a, 0x10),
            0x5c48 => return get(values.wrapping_add(0x480), a, 0x20),
            0x5c60 => return get(values.wrapping_add(0x4a0), a, 0x30),
            0x5c1c => {
                if !get(values.wrapping_add(0x40), a, 0x10) {
                    return false;
                }
                ls.set_quad(changed, ls.quad(changed) | ONES << 4);
            }
            // Four numbers of 16 bits each.
            0x5c78 => {
                for (n, v) in [a >> 16, a & 0xffff, b >> 16, b & 0xffff].into_iter().enumerate() {
                    set_word(ls, values.wrapping_add(0x60 + n as u32 * 4), v);
                }
                ls.set_quad(changed, ls.quad(changed) | ONES << 4);
            }
            0x5d80 => set_word(ls, values.wrapping_add(0x3130), a),
            _ => return false,
        }
        // Only the command that sends the output out does not get here, and nothing here writes any.
        true
    }
}

/// `MECH_SPU_PLACES=check` does all this once more in the interpreter and reports what comes out differently.
pub(super) static CHECK: LazyLock<bool> =
    LazyLock::new(|| std::env::var("MECH_SPU_PLACES").is_ok_and(|v| v == "check"));

/// The state before, to go on from in the interpreter.
pub(super) struct Before {
    s: Registers,
    /// Room for a local store, which starts at a multiple of 128.
    memory: Vec<u128>,
}
impl Before {
    pub(super) fn new(s: &Registers, ls: &LocalStore) -> Before {
        let mut b = Before { s: s.clone(), memory: vec![0; interp::LS_ROOM as usize / 16 + 8] };
        b.store().all().copy_from_slice(ls.all());
        b
    }
    fn store(&mut self) -> LocalStore {
        let at = self.memory.as_mut_ptr().cast::<u8>();
        // SAFETY: there is room for a local store after moving to the next multiple of 128, and only the interpreter uses
        // it, while this exists.
        unsafe { LocalStore::new(at.add(at.align_offset(128))) }
    }
    /// The local store when the program gets to an address, if it needs nobody else for that.
    pub(super) fn run_to(&mut self, pc: u32) -> Option<LocalStore> {
        let (mut ls, mut env) = (self.store(), Again { slots: [0; 7] });
        for _ in 0..100_000 {
            interp::step(&mut self.s, &mut ls, &mut env)?;
            if self.s.pc == pc {
                return Some(ls);
            }
        }
        None
    }
    fn compare(&mut self, s: &Registers, ls: &LocalStore, slots: &[u32]) {
        static TIMES: AtomicU32 = AtomicU32::new(0);
        static WRONG: AtomicU32 = AtomicU32::new(0);
        let mut other = self.store();
        let mut env = Again { slots: [0; 7] };
        let mut wrong = "never got there".to_string();
        for n in 0..10_000_000 {
            if n > 0 && self.s.pc == s.pc && other.word(READ) == ls.word(READ) {
                // The stack below its pointer, the return address of the last call, and two lines that the
                // game may have written to in between.
                let stack = s.preferred(1);
                let free = |at: u32| {
                    (stack - 0x400..stack + 32).contains(&at) && at != stack
                        || (END..END + 128).contains(&at)
                        || (LINE..LINE + 128).contains(&at)
                };
                let differ = (0..LS_SIZE).step_by(4).filter(|at| !free(*at) && ls.word(*at) != other.word(*at));
                let mut list: Vec<_> =
                    differ.map(|at| format!("{at:x}: {:x} is {:x}", other.word(at), ls.word(at))).collect();
                let registers = [1, 83, 84, 85, 86, 87].into_iter().filter(|r| s.pc != NEXT || *r != 83);
                list.extend(registers.filter(|r| self.s.r[*r] != s.r[*r]).map(|r| format!("r{r}")));
                // Before it looks for a command the program sets them all.
                let copied = !matches!(s.pc, NEXT | DONE);
                for n in [0, 2, 3, 4, 6].into_iter().filter(|n| copied && slots[*n] != env.slots[*n]) {
                    list.push(format!("slot {n}: {:x} is {:x}", env.slots[n], slots[n]));
                }
                wrong = list.join(", ");
                break;
            }
            if interp::step(&mut self.s, &mut other, &mut env).is_none() {
                break;
            }
        }
        let times = TIMES.fetch_add(1, Ordering::Relaxed) + 1;
        if !wrong.is_empty() && WRONG.fetch_add(1, Ordering::Relaxed) < 20 {
            wrong.truncate(600);
            eprintln!("note: commands of the graphics program up to {:#x} came out differently: {wrong}", s.pc);
        }
        if times.is_multiple_of(5000) {
            eprintln!("{times} runs of commands compared, {} wrong", WRONG.load(Ordering::Relaxed));
        }
    }
}
/// Reads main memory and leaves it as it is.
struct Again {
    slots: [u32; 7],
}
impl Environment for Again {
    fn read_channel(&mut self, _: &mut Registers, _: &mut LocalStore, channel: u32) -> Option<u32> {
        match channel {
            24 => Some(self.slots[6]),
            27 => Some(0),
            _ => None,
        }
    }
    fn write_channel(&mut self, _: &mut Registers, ls: &mut LocalStore, channel: u32, v: u32) -> Option<()> {
        match (channel, v) {
            (16..=22, _) if channel != 21 => self.slots[channel as usize - 16] = v,
            (21, 0x40 | 0xd0) => {
                let (at, size) = if v == 0x40 { (self.slots[0], self.slots[3]) } else { (self.slots[0] & !127, 128) };
                ls.bytes(at, size).copy_from_slice(mem::bytes(self.slots[2], size));
            }
            (1 | 23, _) | (21, 0x20 | 0xb4) => {}
            _ => return None,
        }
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
