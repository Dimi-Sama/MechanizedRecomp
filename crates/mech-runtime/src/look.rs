//! The program looks at a picture that the graphics chip has drawn into its local memory, for example to save a photo.
//!
//! Here such pictures stay on the host's graphics chip. Copying every one of them into guest memory would cost far more
//! than drawing them, and programs hardly ever look: reading local memory is very slow on the console. So the copy is made
//! when the game's graphics library locks a texture, which it does before the program may touch the pixels. There is an
//! instruction without effect in that function, after the address of the pixels is known. It becomes a system call that
//! no other place in the program makes, and is recognised by its own address.
//!
//! The library also locks a texture when it only wants to know where it is, to have the chip copy from there. The game does
//! that for a whole picture every time it draws a fight, so this caller is told apart from the others.

use crate::{mem, rsx};
use mech_elf::{Elf, PT_LOAD};
use mech_ppu::interp::Cpu;
use std::sync::OnceLock;

/// The end of the function: the address goes to the caller, the `nop`, and one more lock is counted.
const CODE: [u32; 7] = [0x7c16_3214, 0x9014_0004, 0x6000_0000, 0xa139_0010, 0x3860_0001, 0x3929_0001, 0xb139_0010];
const NOP: usize = 2;
const SC: u32 = 0x4400_0002;
/// The way out after a lock of the whole texture ends with a jump, this many bytes after the `nop`, to just behind it. The
/// jump then goes to the `nop`'s place instead.
const JUMP: usize = 0xa0;
const BEHIND: u32 = 0x4bff_ff64;
const THERE: u32 = 0x4bff_ff60;
/// Where that function keeps its return address, counted from the stack pointer.
const BACK: u32 = 0xe0;
/// What the caller that wants no pixels does after a lock: nothing, then a branch to [`DESCRIBE`] if it worked.
const WORKED: [u32; 3] = [0x6000_0000, 0x5463_063e, 0x2f83_0000];
/// `bne cr7`, without the distance.
const BRANCH: u32 = 0x409e_0000;
/// It puts the address into a description of a texture for the chip.
const DESCRIBE: [u32; 6] = [0x8121_0074, 0x2f89_0000, 0x419e_0110, 0x815b_0038, 0x3800_0000, 0x2b8a_0084];
/// Guest addresses of the system calls. The USA version has the function twice.
static AT: OnceLock<Vec<u32>> = OnceLock::new();

/// Changes the program in memory before it is compiled, and returns where in the file.
pub fn adjust(file: &mut [u8]) -> Vec<usize> {
    let code: Vec<u8> = CODE.iter().flat_map(|w| w.to_be_bytes()).collect();
    let found = (0..file.len()).step_by(4).filter(|n| file[*n..].starts_with(&code));
    let jumps = |at: &usize| file.get(at + JUMP..at + JUMP + 4).is_some_and(|w| w == BEHIND.to_be_bytes());
    let all: Vec<usize> = found.map(|n| n + NOP * 4).filter(jumps).collect();
    if all.is_empty() {
        eprintln!("note: this version of the game is not known well enough for photos: they will be black");
    }
    for at in &all {
        file[*at..at + 4].copy_from_slice(&SC.to_be_bytes());
        file[at + JUMP..at + JUMP + 4].copy_from_slice(&THERE.to_be_bytes());
    }
    all
}
/// Takes note of where the changed instructions lie in memory.
pub fn expect(elf: &Elf, all: &[usize]) {
    let address = |at: &usize| {
        let at = *at as u64;
        let s = elf.segments.iter().find(|s| s.kind == PT_LOAD && at.wrapping_sub(s.offset) < s.file_size)?;
        Some((s.vaddr + at - s.offset) as u32)
    };
    let _ = AT.set(all.iter().filter_map(address).collect());
}

/// Whether the system call at `pc` is one from here. All registers stay as they are.
pub fn locked(c: &Cpu, pc: u32) -> bool {
    if !AT.get().is_some_and(|a| a.contains(&pc)) {
        return false;
    }
    // What the caller is about to get: bytes from row to row, and where the pixels are.
    let out = c.gpr[20] as u32;
    let (pitch, pixels) = (mem::r32(out), mem::r32(out + 4));
    let offset = pixels.wrapping_sub(rsx::LOCAL);
    if offset < rsx::LOCAL_SIZE && pitch > 0 && !only_for_the_chip(mem::r64(c.gpr[1] as u32 + BACK) as u32, mem::r32) {
        rsx::show(offset, pitch);
    }
    true
}

/// Whether the caller to which a lock returns at `back` only hands the address to the graphics chip.
fn only_for_the_chip(back: u32, word: impl Fn(u32) -> u32) -> bool {
    let is = |at: u32, code: &[u32]| (at..).step_by(4).zip(code).all(|(a, w)| word(a) == *w);
    let branch = back + 4 * WORKED.len() as u32;
    is(back, &WORKED) && word(branch) & 0xffff_0003 == BRANCH && {
        let distance = (word(branch) & 0xfffc) as i16;
        is(branch.wrapping_add_signed(distance as i32), &DESCRIBE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_caller_wants_no_pixels() {
        // The branch goes back, as in the game, over one other word.
        let words = [&DESCRIBE[..], &[7], &WORKED, &[BRANCH | (-40i16 as u16 as u32)], &[8]].concat();
        let ask = |words: &[u32]| only_for_the_chip(28, |a| words.get(a as usize / 4).copied().unwrap_or(0));
        assert!(ask(&words));
        for n in (0..words.len()).filter(|n| ![6, 11].contains(n)) {
            let mut other = words.clone();
            other[n] ^= 0x10;
            assert!(!ask(&other), "word {n}");
        }
    }

    #[test]
    fn both_ways_out_pass_the_system_call() {
        let mut words = vec![1, 2];
        words.extend(CODE);
        words.resize(4 + JUMP / 4, 7);
        words.extend([BEHIND, 8]);
        let bytes = |w: &[u32]| w.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
        let (old, mut file) = (bytes(&words), bytes(&words));
        assert_eq!(adjust(&mut file), [16]);
        (words[4], words[4 + JUMP / 4]) = (SC, THERE);
        assert_eq!(file, bytes(&words));
        // Without the first instruction of the pattern or without the jump nothing changes.
        for n in [2, 4 + JUMP / 4] {
            let mut other = old.clone();
            other[n * 4] ^= 1;
            let before = other.clone();
            assert!(adjust(&mut other).is_empty());
            assert_eq!(other, before);
        }
    }
}
