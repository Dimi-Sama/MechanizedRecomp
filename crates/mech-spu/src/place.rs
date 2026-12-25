//! Parts of programs that an environment takes over.
//!
//! A program that is known to the last instruction can be left at some address, done by other means, and entered again
//! somewhere else. Who does that has to leave registers and local store as the program would, as far as it still looks.

/// Such an address, known by the instructions around it. Programs may lie anywhere in the local store.
pub struct Place {
    /// The first instructions from the address on, to rule out all others soon.
    pub start: [u32; 4],
    /// All that has to be there: where it starts, seen from the address, and its length in bytes.
    pub areas: &'static [(i32, u32)],
    /// FNV-1a over the bytes of all areas.
    pub hash: u64,
}
impl Place {
    /// The areas for an address, if none leaves the local store.
    pub fn areas(&self, at: u32) -> impl Iterator<Item = Option<(u32, u32)>> {
        self.areas.iter().map(move |(from, len)| {
            let start = at.checked_add_signed(*from)?;
            (start + len <= crate::interp::LS_SIZE).then_some((start, *len))
        })
    }
    /// Whether an address is this place. `bytes` gives a part of the program, if it can.
    pub fn is_at<'a>(&self, at: u32, bytes: impl Fn(u32, u32) -> Option<&'a [u8]>) -> bool {
        if !bytes(at, 16).is_some_and(|b| b.chunks_exact(4).zip(self.start).all(|(b, w)| *b == w.to_be_bytes())) {
            return false;
        }
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for area in self.areas(at) {
            let Some(b) = area.and_then(|(at, len)| bytes(at, len)) else { return false };
            hash = b.iter().fold(hash, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3));
        }
        hash == self.hash
    }
}
