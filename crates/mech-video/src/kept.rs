//! Indices that stay with the chip.
//!
//! The console's programs unpack the indices of an object anew for every picture, into a buffer that the graphics chip
//! reads once. Whoever knows that they are the same again puts them here instead, and names them in the command stream by
//! an offset that no memory of the console has.

use crate::Map;
use crate::gpu::{Buffer, Gpu};
use anyhow::Result;
use ash::vk;
use std::sync::{LazyLock, Mutex};

/// Offsets in local memory from here on are places in the kept indices.
pub const START: u32 = 0x1000_0000;
/// Lists begin at multiples of this, as programs expect it of a buffer.
const STEP: u32 = 128;
const SIZE: u32 = 64 << 20;

/// One list of triangles.
#[derive(Clone, Copy)]
pub(crate) struct List {
    pub at: u32,
    pub count: u32,
    /// The lowest and the highest index.
    pub reach: (u16, u16),
}
struct Part {
    list: List,
    /// Until they are in the chip's buffer.
    new: Option<Vec<u16>>,
}
struct Room {
    parts: Map<u32, Part>,
    /// Start and length, sorted, never touching each other.
    free: Vec<(u32, u32)>,
}
static ROOM: LazyLock<Mutex<Room>> =
    LazyLock::new(|| Mutex::new(Room { parts: Map::default(), free: vec![(0, SIZE)] }));

fn bytes(count: usize) -> u32 {
    (count as u32 * 2).next_multiple_of(STEP)
}

/// Takes a list of triangles, and gives its offset. `None` if there is no room, or if a list may not hold such an index.
pub fn keep(indices: Vec<u16>) -> Option<u32> {
    let reach = (*indices.iter().min()?, *indices.iter().max()?);
    // The highest number can mean that a strip starts anew.
    if reach.1 == u16::MAX || indices.len() > SIZE as usize / 2 {
        return None;
    }
    let len = bytes(indices.len());
    let mut r = ROOM.lock().unwrap();
    let n = r.free.iter().position(|f| f.1 >= len)?;
    let at = r.free[n].0;
    r.free[n] = (at + len, r.free[n].1 - len);
    if r.free[n].1 == 0 {
        r.free.remove(n);
    }
    let list = List { at, count: indices.len() as u32, reach };
    r.parts.insert(at, Part { list, new: Some(indices) });
    Some(START + at)
}

/// Gives the room of a list back. No command that names it may still come, and the chip must be done with it.
pub fn release(offset: u32) {
    let mut r = ROOM.lock().unwrap();
    let Some(p) = r.parts.remove(&(offset - START)) else { return };
    let (mut at, mut len) = (p.list.at, bytes(p.list.count as usize));
    let mut n = r.free.partition_point(|f| f.0 < at);
    if n < r.free.len() && r.free[n].0 == at + len {
        len += r.free.remove(n).1;
    }
    if n > 0 && r.free[n - 1].0 + r.free[n - 1].1 == at {
        n -= 1;
        let before = r.free.remove(n);
        (at, len) = (before.0, before.1 + len);
    }
    r.free.insert(n, (at, len));
}

/// How many lists there are, and the bytes they take.
pub fn size() -> (usize, u32) {
    let r = ROOM.lock().unwrap();
    (r.parts.len(), SIZE - r.free.iter().map(|f| f.1).sum::<u32>())
}

/// The chip's side.
#[derive(Default)]
pub(crate) struct Kept(Option<Buffer>);
impl Kept {
    /// The list at an offset, with the buffer it is in.
    pub fn find(&mut self, gpu: &Gpu, offset: u32) -> Result<Option<(vk::Buffer, List)>> {
        let mut r = ROOM.lock().unwrap();
        let Some(p) = r.parts.get_mut(&(offset - START)) else { return Ok(None) };
        if self.0.is_none() {
            self.0 = Some(gpu.buffer(SIZE as u64, vk::BufferUsageFlags::INDEX_BUFFER, false)?);
        }
        let b = self.0.as_ref().unwrap();
        if let Some(new) = p.new.take() {
            // SAFETY: `keep` gave this list a place inside of `SIZE` that no other list has, and the chip does not read
            // there before the draw this is for.
            unsafe { b.mapped.add(p.list.at as usize).cast::<u16>().copy_from_nonoverlapping(new.as_ptr(), new.len()) };
        }
        Ok(Some((b.buffer, p.list)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_is_used_again() {
        let before = size();
        let [a, b, c] = [100, 64, 65].map(|n| keep((0..n).collect()).unwrap());
        assert_eq!((b - a, c - b), (256, 128));
        assert_eq!(size(), (before.0 + 3, before.1 + 256 + 128 + 256));
        release(a);
        release(c);
        release(b);
        assert_eq!(size(), before);
        assert_eq!(keep((0..300).collect()), Some(a));
        release(a);
        assert_eq!(size(), before);
        // Nothing, and what a strip would take for its end.
        assert_eq!(keep(vec![]), None);
        assert_eq!(keep(vec![0, 1, u16::MAX]), None);
    }
}
