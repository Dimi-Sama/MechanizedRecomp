//! The chip's own copy of the guest's local memory, for vertices.
//!
//! Games put what does not change there: the start of a mission draws 23 MB of vertices from it for every picture, more
//! than half of them several times, and nearly all of them the same as for the picture before. Copying them anew for
//! each draw took the drawing thread more time than anything else. Here only blocks with written pages are copied.
//!
//! As with textures, a block is looked at once in each frame, when a draw first needs it.

use crate::texture::digest;
use crate::{Renderer, new_work};
use anyhow::Result;
use ash::vk;

const BLOCK: u32 = 0x1_0000;
/// The most that the console's graphics chip has.
const SIZE: u32 = 256 << 20;

pub(crate) struct Mirror {
    pub buffer: vk::Buffer,
    /// What [`crate::Version`] said when a block was copied.
    versions: Vec<Option<u32>>,
    /// The block's content when it was copied, if nobody could say then whether it changes.
    digests: Vec<Option<u64>>,
    /// The frame in which a block was last looked at, plus one.
    checked: Vec<u64>,
}

impl Renderer {
    /// Makes the copy of a range of local memory current. `None` if there is none.
    /// This may start a new frame, so it comes before anything else that a draw uploads.
    pub(crate) fn mirrored(&mut self, start: u32, len: u32) -> Result<Option<vk::Buffer>> {
        let Some(last) = start.checked_add(len.max(1) - 1).filter(|l| *l < SIZE) else { return Ok(None) };
        if self.mirror.is_none() {
            let made = self.gpu.plain_buffer(SIZE as u64);
            if let Err(e) = &made {
                self.note(format!("vertices are copied for every draw: {e:#}"));
            }
            let blocks = (SIZE / BLOCK) as usize;
            let new = |buffer| Mirror {
                buffer,
                versions: vec![None; blocks],
                digests: vec![None; blocks],
                checked: vec![0; blocks],
            };
            self.mirror = Some(made.ok().map(new));
        }
        for n in start / BLOCK..=last / BLOCK {
            let Some(Some(m)) = &self.mirror else { return Ok(None) };
            if m.checked[n as usize] != self.frame + 1 && !self.refresh(n)? {
                return Ok(None);
            }
        }
        Ok(self.mirror.as_ref().and_then(|m| m.as_ref()).map(|m| m.buffer))
    }

    fn refresh(&mut self, n: u32) -> Result<bool> {
        let at = n * BLOCK;
        let start = std::time::Instant::now();
        // Asked before reading, so that a write during the reading counts as a later one.
        let version = (self.version)(false, at, BLOCK);
        let Some(Some(m)) = &mut self.mirror else { return Ok(false) };
        if version.is_some() && m.versions[n as usize] == version {
            m.checked[n as usize] = self.frame + 1;
            return Ok(true);
        }
        let Some(data) = (self.fetch)(false, at, BLOCK) else { return Ok(false) };
        // Of blocks that are written all the time nobody may know more than what is in them.
        let seen = version.is_none().then(|| digest(data));
        if seen.is_some() && m.digests[n as usize] == seen {
            m.checked[n as usize] = self.frame + 1;
            return Ok(true);
        }
        let from = self.upload(data, 16)?;
        let frame = self.frame + 1;
        let (before, ring) = (self.now().before, self.now().ring.buffer);
        let Some(Some(m)) = &mut self.mirror else { return Ok(false) };
        (m.versions[n as usize], m.digests[n as usize], m.checked[n as usize]) = (version, seen, frame);
        let sync = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)];
        let copy = [vk::BufferCopy::default().src_offset(from).dst_offset(at as u64).size(BLOCK as u64)];
        // SAFETY: `before` is recording, outside of a pass, and both ranges are inside their buffers. The barrier waits
        // for draws of the frame before, which may still read the block. `submit` makes the copy visible to later draws.
        unsafe {
            let d = &self.gpu.device;
            d.cmd_pipeline_barrier2(before, &vk::DependencyInfo::default().memory_barriers(&sync));
            d.cmd_copy_buffer(before, ring, m.buffer, &copy);
        }
        new_work(6, start, BLOCK as u64);
        Ok(true)
    }

    /// The chip itself has written to local memory, which draws after this may read in the same frame.
    pub(crate) fn mirror_again(&mut self, start: u32, len: u32) {
        if let Some(Some(m)) = &mut self.mirror {
            let (first, last) = (start / BLOCK, start.saturating_add(len.max(1) - 1) / BLOCK);
            for n in first..=last.min(SIZE / BLOCK - 1) {
                m.checked[n as usize] = 0;
            }
        }
    }
}
