//! More pictures per second than on the console, if the user asks for it with `MECH_RATE=<most pictures per second>`.
//!
//! In its missions the game measures how long each picture took and moves everything by that much, so they run at the
//! same speed however many pictures there are. Menus move by one step per picture. The game asks for one picture per
//! vertical blank in menus and for one per two in missions. Here it asks for one per blank in missions, and in menus
//! for as many blanks as make 60 pictures per second. Without the variable nothing here does anything.
//!
//! Two more numbers that the game chose for the console's memory and processor hold it back. Both are arguments of
//! library functions that accept other values:
//!
//! - The queue in which one SPU leaves drawing jobs to the others gets a buffer of 32 KB, room for 43 jobs. Whenever it is
//!   full, that SPU waits until all of them are done, about forty times per picture.
//! - The game shares four SPUs among its jobs. A processor with more cores can offer six, as many as the console lets
//!   a program have.
use std::sync::LazyLock;

/// The most pictures per second, or `None` for the console's way: flips wait for a vertical blank.
pub static LIMIT: LazyLock<Option<u32>> = LazyLock::new(|| {
    let Ok(text) = std::env::var("MECH_RATE") else { return crate::options().rate };
    let rate = text.parse().ok().filter(|r| (30..=1000).contains(r));
    if rate.is_none() {
        eprintln!("note: MECH_RATE={text} is not a number from 30 to 1000; pictures come as on the console");
    }
    rate
});

/// Vertical blanks per picture in menus. The console has 59.94 blanks per second, and here there are this many times more.
pub fn blanks() -> u32 {
    LIMIT.map_or(1, |r| r.div_ceil(60))
}

/// Instructions to replace, found by themselves and their neighbours, because the regional versions differ in addresses.
struct Change {
    what: &'static str,
    code: &'static [u32],
    /// Which of them, and what they become.
    new: Vec<(usize, u32)>,
}

/// With six SPUs, the sound's, the graphics chip and the game's own threads there are more busy threads than this, but most
/// of them wait for each other part of the time. On a Steam Deck, which has eight, six were better than five and five
/// better than four. Nobody has tried it with fewer.
const ENOUGH: usize = 8;

fn changes(blanks: u32, processors: usize) -> Vec<Change> {
    let mut all = vec![
        Change {
            what: "a longer queue for drawing jobs",
            code: &[0x80b8_0030, 0x88d8_0034, 0x80f8_0038, 0x8118_003c, 0x8138_0040, 0x8158_0044, 0x807f_0a90],
            // `lwz r8, 0x3c(r24)`, between the loads of the other arguments, becomes `lis r8, 16`: 1 MB.
            new: vec![(3, 0x3d00_0010)],
        },
        Change {
            what: "a picture for every vertical blank",
            code: &[0x4bff_ffa0, 0x3920_0004, 0x4bff_ffe8, 0x3920_0002, 0x4bff_ffe0],
            // `li r9, 2` becomes `li r9, 1`.
            new: vec![(3, 0x3920_0001)],
        },
        Change {
            what: "menus at their own speed",
            code: &[0x812b_001c, 0x3800_0001, 0x3929_0001, 0x900b_0014, 0x912b_0018, 0x3860_0002],
            // `li r0, 1` and `addi r9, r9, 1`: blanks per picture, and the blank to wait for next.
            new: vec![(1, 0x3800_0000 | blanks), (2, 0x3929_0000 | blanks)],
        },
        Change {
            what: "the first pictures at their own speed",
            code: &[0xfbc1_0080, 0xf801_00a0, 0x83c2_3a50, 0x3ba0_0001, 0x881f_0028, 0x3860_0002, 0x3920_0000],
            // `li r29, 1`: blanks per picture until somebody chooses.
            new: vec![(3, 0x3ba0_0000 | blanks)],
        },
    ];
    if processors >= ENOUGH {
        all.push(Change {
            what: "six SPUs for jobs",
            code: &[0x80fc_0008, 0x8101_0070, 0x3880_0002, 0x781f_0020, 0x80dc_0004, 0x7ce7_07b4, 0x7d08_07b4],
            // `lwz r6, 4(r28)`, before the call of `_cellSpursAttributeInitialize`, becomes `li r6, 6`.
            new: vec![(4, 0x38c0_0006)],
        });
    }
    all
}

/// Where these instructions lie in the file, if they are there exactly once. Loads that count from `r2`, where the program
/// keeps the addresses of its data, may have any distance: an update of the game moves its data.
fn find(code: &[u32], file: &[u8]) -> Option<usize> {
    let of_data = |w: u32| w >> 26 == 32 && w >> 16 & 31 == 2;
    let same = |w: &[u8], c: &u32| {
        let w = u32::from_be_bytes(w.try_into().unwrap());
        w == *c || of_data(*c) && w >> 16 == c >> 16
    };
    let fits = |n: &usize| {
        let here = &file[*n..];
        here.len() >= code.len() * 4 && here.chunks_exact(4).zip(code).all(|(w, c)| same(w, c))
    };
    let mut found = (0..file.len()).step_by(4).filter(fits);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// Changes the program in memory before it is compiled. The file stays as it is.
pub fn adjust(file: &mut [u8]) {
    if LIMIT.is_none() {
        return;
    }
    let processors = std::thread::available_parallelism().map_or(1, |n| n.get());
    for c in changes(blanks(), processors) {
        let Some(at) = find(c.code, file) else {
            eprintln!("note: this version of the game is not known well enough for {}", c.what);
            continue;
        };
        for (n, new) in c.new {
            file[at + n * 4..][..4].copy_from_slice(&new.to_be_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_what_is_there_once() {
        let words = [0x1234_5678u32, 0x9abc_def0];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
        let mut file = vec![0; 64];
        assert_eq!(find(&words, &file), None);
        file[8..16].copy_from_slice(&code);
        assert_eq!(find(&words, &file), Some(8));
        file.extend(&code);
        assert_eq!(find(&words, &file), None);
        assert_eq!(find(&words, &code[..4]), None);
        // `lwz r30, 0x3a50(r2)` finds the one with another distance, but not from another register.
        let file = [0x83c2_3a80u32, 7].map(u32::to_be_bytes).concat();
        assert_eq!((find(&[0x83c2_3a50, 7], &file), find(&[0x83c3_3a50, 7], &file)), (Some(0), None));
    }

    #[test]
    fn replaces_instructions_by_the_same_kind() {
        for c in changes(4, 16) {
            for (n, new) in c.new {
                // Loads of an argument from memory become constants; everything else only changes its number.
                let old = c.code[n];
                assert!(old >> 16 == new >> 16 || old >> 26 == 32, "{old:#x} {new:#x}");
                assert_eq!(old >> 21 & 31, new >> 21 & 31, "the same register");
            }
        }
    }
}
