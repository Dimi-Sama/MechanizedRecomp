//! The program looks at a picture that the graphics chip has drawn into its local memory, for example to save a photo.
//!
//! Here such pictures stay on the host's graphics chip. Copying every one of them into guest memory would cost far more
//! than drawing them, and programs hardly ever look: reading local memory is very slow on the console. So the copy is made
//! when the game's graphics library locks a texture, which it does before the program may touch the pixels. There is an
//! instruction without effect in that function, after the address of the pixels is known. It becomes a system call that
//! no other place in the program makes, and is recognised by its own address.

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
    if offset < rsx::LOCAL_SIZE && pitch > 0 {
        rsx::show(offset, pitch);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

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
