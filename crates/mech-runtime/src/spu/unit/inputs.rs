//! Where the vertices of the next draw come from.
//!
//! For each draw the graphics program goes through all sixteen inputs of the graphics chip's vertex programs, works out
//! format and address of each, and writes commands for those that are not as they were. That is the same few steps
//! sixteen times, but in the program it is a loop with eight ways through it, all taken often.

use super::commands::{Before, CHECK, set_word};
use mech_spu::interp::{LS_SIZE, LocalStore, Registers};
use mech_spu::place::Place;
use std::sync::atomic::{AtomicU32, Ordering};

/// Before the first input. The areas are the loop, and the parts of it that write commands.
pub const PLACE: Place = Place {
    start: [0x1826_7034, 0x3400_0989, 0x0400_090f, 0x3400_0910],
    areas: &[(0, LENGTH), (0x848, 0x290)],
    hash: 0x1185_1bee_243b_5c39,
};
/// The program goes on behind the loop.
const LENGTH: u32 = 0x1e0;

/// Registers the loop finds constants in: masks and patterns for shuffles.
const CONSTANTS: [(usize, u128); 7] = [
    (100, u128::MAX),
    (101, 0x8080_8080_8080_8002_8080_8080_8080_8080),
    (105, 0x0000_ff00_0000_0000_0000_ff00_0000_0000),
    (106, 0x0001_0203_1415_1617_1819_1a1b_1c1d_1e1f),
    (107, 0x1011_1213_1415_1617_0001_0203_1c1d_1e1f),
    (114, 0x8010_1102_0405_0607_8080_8080_8080_8080),
    (116, 0x0000_0000_ffff_ffff_0000_0000_0000_0000),
];
const INPUTS: u32 = 16;
/// In the values for the next draw: a quadword for each stream of vertices, with its place and the size of a vertex.
const STREAMS: u32 = 0x370;

pub fn take(s: &mut Registers, ls: &mut LocalStore) -> bool {
    static TURN: AtomicU32 = AtomicU32::new(0);
    if !*CHECK || !TURN.fetch_add(1, Ordering::Relaxed).is_multiple_of(7) {
        return inputs(s, ls);
    }
    let mut before = Before::new(s, ls);
    let done = inputs(s, ls);
    if done {
        compare(&mut before, s.pc, ls);
    }
    done
}

fn inputs(s: &mut Registers, ls: &mut LocalStore) -> bool {
    let [used, context, new, old, writer] = [96, 94, 19, 18, 82].map(|r| s.preferred(r));
    let [format, address, method] = [98, 99, 92].map(|r| s.preferred(r));
    // The number of the first vertex.
    let first = (s.r[17] >> 64) as u32;
    let writer = writer.wrapping_add(8);
    let start = ls.word(writer);
    let begins = s.preferred(22) == 0 && s.preferred(25) == 1 && s.preferred(24) == 2;
    let aligned = (context | new | old) & 15 == 0 && (writer | start) & 3 == 0;
    // Four words for each input at most.
    let fits = start < LS_SIZE - INPUTS * 16;
    if !begins || !aligned || !fits || CONSTANTS.iter().any(|(r, v)| s.r[*r] != *v) {
        return false;
    }
    let mut to = start;
    let mut put = |ls: &LocalStore, command: u32, value: u32| {
        ls.bytes(to, 4).copy_from_slice(&command.to_be_bytes());
        ls.bytes(to + 4, 4).copy_from_slice(&value.to_be_bytes());
        to += 8;
    };
    for pair in 0..INPUTS / 2 {
        // The program reads what it needs for two inputs before it writes anything.
        let wanted = ls.quad(new.wrapping_add(pair * 16));
        let both = [(wanted >> 64) as u64, wanted as u64].map(|w| {
            let n = (w >> 40) as u32 & 0xff;
            (w, ls.quad(context.wrapping_add(STREAMS + n * 16)))
        });
        let places = [0, 16].map(|n| old.wrapping_add(pair * 32 + n));
        let before = places.map(|at| ls.quad(at));
        for n in 0..2 {
            let input = pair * 2 + n;
            let (n, (w, stream)) = (n as usize, both[n as usize]);
            let (was, kind) = ((before[n] >> 64) as u64, (w >> 56) as u32);
            let [set_format, set_address] = [format, address].map(|c| (input << 2).wrapping_add(c) | method);
            let mut now = 0;
            if used >> input & 1 != 0 && kind != 0 {
                let (size, count) = ((stream >> 104) as u32 & 0xff, (w >> 48) as u32 & 0xff);
                let start = (stream >> 64) as u32;
                let at = first.wrapping_mul(size).wrapping_add(start).wrapping_add(w as u32);
                now = ((kind << 16 | count << 8 | size) as u64) << 32 | at as u64;
                if now >> 32 != was >> 32 {
                    put(ls, set_format, size << 8 | count << 4 | kind);
                }
                if now as u32 != was as u32 {
                    // The lowest bit says which memory it is in.
                    put(ls, set_address, at | ((stream >> 96) as u32) << 31);
                }
            } else if was >> 32 != 0 {
                put(ls, set_format, 2);
                put(ls, set_address, 0);
            }
            let now = (now as u128) << 64;
            if now != before[n] {
                ls.set_quad(places[n], now);
            }
        }
    }
    if to != start {
        ls.note(start, to - start);
        set_word(ls, writer, to);
    }
    s.pc += LENGTH;
    true
}

/// The program does the same once more. No register of the loop is read behind it, so only the local store counts.
fn compare(before: &mut Before, end: u32, ls: &LocalStore) {
    static COMPARED: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    let differ = match before.run_to(end) {
        None => "never got there".to_string(),
        Some(other) => {
            let differ = (0..LS_SIZE).step_by(4).filter(|at| ls.word(*at) != other.word(*at));
            differ.take(20).map(|at| format!("{at:x}: {:x} is {:x} ", other.word(at), ls.word(at))).collect()
        }
    };
    let times = COMPARED[0].fetch_add(1, Ordering::Relaxed) + 1;
    if !differ.is_empty() && COMPARED[1].fetch_add(1, Ordering::Relaxed) < 20 {
        eprintln!("note: inputs of a draw came out differently: {differ}");
    }
    if times.is_multiple_of(5000) {
        eprintln!("inputs of {times} draws compared, {} wrong", COMPARED[1].load(Ordering::Relaxed));
    }
}
