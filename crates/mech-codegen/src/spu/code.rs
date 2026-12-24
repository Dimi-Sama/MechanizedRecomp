//! Memory for the code of regions.
//!
//! Regions lie one after the other. If each had pages of its own, all of them would start at the same place of a page, and
//! so compete for the same few places in the processor's instruction caches.

use anyhow::{Context, Result};
use std::sync::Arc;

const BLOCK: usize = 8 << 20;
/// Systems with large pages use them for memory that fills one.
const LARGE: usize = 2 << 20;
/// Size of a cache line, so that writing new code never touches a line that a processor runs.
const LINE: usize = 64;

struct Block {
    memory: region::Allocation,
}
// SAFETY: a part of it is only written before anybody knows its address, and only read and executed after that.
unsafe impl Send for Block {}
// SAFETY: as above.
unsafe impl Sync for Block {}

/// Finished code, which stays where it is as long as this exists.
pub struct Code {
    at: *const u8,
    len: usize,
    _block: Arc<Block>,
}
// SAFETY: nobody writes to it any more.
unsafe impl Send for Code {}
// SAFETY: as above.
unsafe impl Sync for Code {}
impl Code {
    pub fn start(&self) -> *const u8 {
        self.at
    }
    pub fn range(&self) -> std::ops::Range<usize> {
        self.at as usize..self.at as usize + self.len
    }
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: `Arena::place` has written these bytes, and the block is still there.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

/// Gives out room in blocks. Room is not used again.
#[derive(Default)]
pub struct Arena {
    block: Option<Arc<Block>>,
    /// Free addresses in it.
    free: std::ops::Range<usize>,
}
impl Arena {
    pub fn place(&mut self, code: &[u8]) -> Result<Code> {
        let need = code.len().next_multiple_of(LINE);
        let block = match &self.block {
            Some(b) if self.free.len() >= need => b.clone(),
            _ => {
                let size = need.max(BLOCK);
                // Other threads run what is there while more is written, so it has to allow both all the time.
                let mut memory =
                    region::alloc(size + LARGE, region::Protection::READ_WRITE_EXECUTE).context("code memory")?;
                let start = (memory.as_mut_ptr::<u8>() as usize).next_multiple_of(LARGE);
                self.free = start..start + size;
                self.block.insert(Arc::new(Block { memory })).clone()
            }
        };
        debug_assert!(block.memory.as_range().contains(&self.free.start));
        let at = self.free.start as *mut u8;
        self.free.start += need;
        // SAFETY: `need` bytes from here on were free, and are now ours alone.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at, code.len()) };
        Ok(Code { at, len: code.len(), _block: block })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_lies_side_by_side_and_runs() {
        // `mov eax, n; ret`
        let code = |n: u8| [0xb8, n, 0, 0, 0, 0xc3];
        let mut arena = Arena::default();
        let all: Vec<Code> = (0..100).map(|n| arena.place(&code(n)).unwrap()).collect();
        let large = arena.place(&vec![0xc3; BLOCK + 1]).unwrap();
        let after = arena.place(&code(7)).unwrap();
        drop(arena);
        assert_eq!(all[1].range().start - all[0].range().start, LINE);
        assert_eq!(large.bytes().len(), BLOCK + 1);
        for (n, c) in all.iter().enumerate().chain([(7, &after)]) {
            assert_eq!(c.bytes(), code(n as u8));
            // SAFETY: the instructions above are a function without parameters that returns a number.
            let f = unsafe { std::mem::transmute::<*const u8, extern "C" fn() -> u32>(c.start()) };
            assert_eq!(f(), n as u32);
        }
    }
}
