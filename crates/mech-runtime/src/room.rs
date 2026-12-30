//! More memory for the program's sounds.
//!
//! The game keeps sounds in 10 MB of the graphics chip's local memory. Before and after a mission it asks for the next ones
//! while the last may still be there. Whether that fits depends on what they are and on how fast the disk is, and if it does
//! not, the game stops itself with a message of its sound library. The menus have up to 4 MB and a mission up to 9.
//! The sounds come last in local memory, so they get the 2 MB that the game leaves there, and 6 that no console has.

/// The game reads the size from its setting `Memory.ps3.SoundWaveSize`: the end of that function, without its call.
/// The disc's program and the updated one keep the name at different places.
const BEFORE: [[u32; 3]; 2] = [[0x9061_0070, 0x8082_b0fc, 0x3861_0070], [0x9061_0070, 0x8082_b1a0, 0x3861_0070]];
const AFTER: [u32; 5] = [0xe841_0028, 0xe801_0090, 0x7c63_07b4, 0x7c08_03a6, 0x3821_0080];
/// `extsw r3, r3`, of the result, counted from the start of `BEFORE`.
const RESULT: usize = 6;
/// `lis r3, 288`: 18 MB.
const SIZE: u32 = 0x3c60_0120;
/// They begin where the game's 237 MB for pictures end.
const _: () = assert!(crate::rsx::LOCAL_SIZE >= (237 << 20) + ((SIZE & 0xffff) << 16));

/// Changes the program in memory before it is compiled. The file stays as it is.
pub fn adjust(file: &mut [u8]) {
    let bytes = |w: &[u32]| w.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
    let (before, after) = (BEFORE.map(|b| bytes(&b)), bytes(&AFTER));
    let fits = |n: &usize| before.iter().any(|b| file[*n..].starts_with(b)) && file[*n + 16..].starts_with(&after);
    let found: Vec<usize> = (0..file.len().saturating_sub(16)).step_by(4).filter(fits).collect();
    let [at] = found[..] else {
        return eprintln!("note: this version of the game is not known well enough for more sound memory");
    };
    file[at + RESULT * 4..][..4].copy_from_slice(&SIZE.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_only_the_result_and_only_if_sure() {
        let call = 0x497b_50e9;
        let words = [&[1, 2], &BEFORE[1][..], &[call], &AFTER, &[3]].concat();
        let bytes = |w: &[u32]| w.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
        let mut file = bytes(&words);
        adjust(&mut file);
        let mut new = words.clone();
        assert_eq!(new[2 + RESULT], 0x7c63_07b4);
        new[2 + RESULT] = SIZE;
        assert_eq!(file, bytes(&new));
        // Twice in the program, or not whole: nothing changes.
        for other in [[&words[..], &words].concat(), words[..9].to_vec(), Vec::new()] {
            let mut file = bytes(&other);
            adjust(&mut file);
            assert_eq!(file, bytes(&other));
        }
    }
}
