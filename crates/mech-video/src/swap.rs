//! Other pictures in place of some of the program's own textures, known by their contents.

use crate::Renderer;
use crate::texture::Level;
use anyhow::Result;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// A picture of any size, because programs look for places in a texture by parts of its width and height.
pub struct Swap {
    /// [`crate::texture::digest`] of the bytes that the program has.
    pub digest: u64,
    pub size: [u32; 2],
    /// Red, green, blue, and how solid it is, row by row.
    pub pixels: Vec<u8>,
}
static SWAP: Mutex<Option<Arc<Swap>>> = Mutex::new(None);
static CHANGES: AtomicU32 = AtomicU32::new(0);

/// Shows this one from the next picture on, or the program's own again.
pub fn swap_texture(s: Option<Arc<Swap>>) {
    if let Some(s) = &s {
        assert_eq!(s.pixels.len(), (s.size[0] * s.size[1] * 4) as usize);
    }
    *SWAP.lock().unwrap() = s;
    CHANGES.fetch_add(1, Relaxed);
}
/// What to show for these contents, if not themselves.
pub(crate) fn instead(digest: u64) -> Option<Level> {
    let s = SWAP.lock().unwrap().clone().filter(|s| s.digest == digest)?;
    Some(Level { face: 0, level: 0, size: [s.size[0], s.size[1], 1], data: s.pixels.clone() })
}

/// What the renderer remembers of this.
#[derive(Default)]
pub(crate) struct Swapped {
    changes: u32,
    /// The digests that were ever asked for, of which there are very few.
    known: Vec<u64>,
}
impl Renderer {
    /// Lets go of textures that look different now, so that they are made anew. Called between frames.
    pub(crate) fn follow_swaps(&mut self) -> Result<()> {
        let changes = CHANGES.load(Relaxed);
        if self.swapped.changes == changes {
            return Ok(());
        }
        self.swapped.changes = changes;
        if let Some(s) = &*SWAP.lock().unwrap()
            && !self.swapped.known.contains(&s.digest)
        {
            self.swapped.known.push(s.digest);
        }
        let known = &self.swapped.known;
        let old: Vec<_> = self.textures.iter().filter(|(_, c)| known.contains(&c.digest)).map(|(k, _)| *k).collect();
        if !old.is_empty() {
            self.ready()?;
        }
        for k in old {
            let c = self.textures.remove(&k).unwrap();
            self.retire(c);
        }
        Ok(())
    }
}
