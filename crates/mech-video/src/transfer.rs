//! The 2D engines: copies between memory areas, which may stand for something that was drawn.

use crate::{Renderer, barrier, scale};
use anyhow::Result;
use ash::vk;

/// A rectangle of pixels in guest memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub main: bool,
    pub offset: u32,
    pub pitch: u32,
    pub width: u32,
    pub height: u32,
}
impl Area {
    fn place(&self) -> u32 {
        (self.main as u32) << 31 | self.offset
    }
}

pub struct Blit {
    pub from: Area,
    pub to: Area,
    /// Bytes per pixel.
    pub bytes: u32,
    pub linear: bool,
}

impl Renderer {
    /// Copies and scales. Drawn pixels are copied on the GPU, everything else in memory.
    pub fn blit(&mut self, b: &Blit) -> Result<()> {
        self.record(|| format!("copy {:x?} to {:x?}", b.from, b.to));
        let empty = |a: &Area| a.width == 0 || a.height == 0;
        if empty(&b.from) || empty(&b.to) {
            return Ok(());
        }
        if b.bytes == 4
            && let Some((place, x, y)) = self.surface_at(b.from.place(), b.from.pitch, 4)
        {
            return self.blit_drawn(b, place, [x, y]);
        }
        self.blit_memory(b);
        Ok(())
    }

    fn blit_memory(&mut self, b: &Blit) {
        let (bytes, f, t) = (b.bytes, &b.from, &b.to);
        let length = |a: &Area| a.pitch * (a.height - 1) + a.width * bytes;
        let Some(source) = (self.fetch)(f.main, f.offset, length(f)).map(<[u8]>::to_vec) else {
            return self.note(format!("copy from outside of memory: {f:x?}"));
        };
        if (self.fetch)(t.main, t.offset, length(t)).is_none() {
            return self.note(format!("copy to outside of memory: {t:x?}"));
        }
        if b.linear && (f.width, f.height) != (t.width, t.height) {
            self.note("scaled copies in memory take the nearest pixel".into());
        }
        let mut row = vec![0; (t.width * bytes) as usize];
        for y in 0..t.height {
            let line = &source[(y * f.height / t.height * f.pitch) as usize..];
            if f.width == t.width {
                let n = row.len();
                row.copy_from_slice(&line[..n]);
            } else {
                for x in 0..t.width {
                    let (o, i) = ((x * bytes) as usize, (x * f.width / t.width * bytes) as usize);
                    row[o..o + bytes as usize].copy_from_slice(&line[i..i + bytes as usize]);
                }
            }
            (self.store)(t.main, t.offset + y * t.pitch, &row);
        }
        if !t.main {
            self.mirror_again(t.offset, length(t));
        }
        self.forget_drawn(t.place(), length(t));
    }

    fn blit_drawn(&mut self, b: &Blit, source: u32, [x, y]: [u32; 2]) -> Result<()> {
        let (f, t) = (&b.from, &b.to);
        // Into an existing target, or into a new one that stands for the destination.
        let (to, tx, ty) = match self.surface_at(t.place(), t.pitch, 4) {
            Some(s) => s,
            None => {
                let size = [t.pitch / 4, t.height];
                let scale = scale::of(&scale::quality(), size, false);
                self.surface(t.place(), vk::Format::B8G8R8A8_UNORM, size, t.pitch, scale)?;
                (t.place(), 0, 0)
            }
        };
        if to == source {
            self.note("a copy within one target".into());
            return Ok(());
        }
        self.end_pass();
        let main = self.main()?;
        let (from_l, to_l) = (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let mut find = |place: u32, layout| {
            let s = self.surfaces.colors.get_mut(&place).unwrap();
            barrier(&self.gpu, main, s.image.image, s.image.aspect, s.image.layout, layout);
            s.image.layout = layout;
            (s.image.image, s.image.size, s.scale)
        };
        let (a, a_size, a_scale) = find(source, from_l);
        let (c, c_size, c_scale) = find(to, to_l);
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        let corners = |r: [u32; 4], size: [u32; 3], scale| {
            let [x, y, w, h] = scale::rectangle(r, scale);
            let p = |x: u32, y: u32, z| vk::Offset3D { x: x.min(size[0]) as i32, y: y.min(size[1]) as i32, z };
            [p(x, y, 0), p(x + w, y + h, 1)]
        };
        let region = vk::ImageBlit::default()
            .src_subresource(layers)
            .src_offsets(corners([x, y, f.width, f.height], a_size, a_scale))
            .dst_subresource(layers)
            .dst_offsets(corners([tx, ty, t.width, t.height], c_size, c_scale));
        // A copy without a change of size would drop pixels between targets of different scales.
        let filter = if b.linear || a_scale != c_scale { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        // SAFETY: both images are in the named layouts, and the rectangles are cut to their sizes.
        unsafe { self.gpu.device.cmd_blit_image(main, a, from_l, c, to_l, &[region], filter) };
        self.mark_drawn(to);
        if t.main {
            self.write_back(t, c, [tx, ty])?;
        }
        Ok(())
    }

    /// Main memory is where programs look at pixels themselves, so what goes there has to arrive.
    pub(crate) fn write_back(&mut self, t: &Area, image: vk::Image, corner: [u32; 2]) -> Result<()> {
        self.write_all_back(&[(*t, image, corner)])
    }
    /// The same for several, which waits for the GPU only once.
    pub(crate) fn write_all_back(&mut self, all: &[(Area, vk::Image, [u32; 2])]) -> Result<()> {
        if all.is_empty() {
            return Ok(());
        }
        let start = std::time::Instant::now();
        let mut copies = Vec::new();
        for (t, image, corner) in all {
            copies.push(self.copy_back(t, *image, *corner)?);
        }
        self.submit(None)?;
        // SAFETY: the device lives, and only this thread gives it work.
        unsafe { self.gpu.device.device_wait_idle()? };
        let mut total = 0;
        for ((t, ..), (b, to)) in all.iter().zip(copies) {
            let size = (t.width * t.height * 4) as usize;
            // SAFETY: the buffer has this size, and the GPU is done with it.
            let pixels = unsafe { std::slice::from_raw_parts(b.mapped, size) }.to_vec();
            self.gpu.free_buffer(&b);
            for (n, row) in pixels.chunks_exact(t.width as usize * 4).enumerate() {
                let row: Vec<u8> = row.chunks_exact(4).flat_map(|p| [p[3], p[2], p[1], p[0]]).collect();
                (self.store)(t.main, t.offset + n as u32 * t.pitch, &row);
            }
            self.mark_drawn(to);
            self.is_written(to);
            total += size as u64;
        }
        crate::new_work(9, start, total);
        Ok(())
    }
    /// Lets the GPU copy a rectangle into a buffer: that, and the place of the target it is from.
    fn copy_back(&mut self, t: &Area, image: vk::Image, [x, y]: [u32; 2]) -> Result<(crate::gpu::Buffer, u32)> {
        let size = (t.width * t.height * 4) as u64;
        let b = self.gpu.buffer(size, vk::BufferUsageFlags::TRANSFER_DST, true)?;
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        let main = self.main()?;
        let from = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        let to = self.surface_at(t.place(), t.pitch, 4).unwrap().0;
        let s = self.surfaces.colors.get_mut(&to).unwrap();
        barrier(&self.gpu, main, image, s.image.aspect, s.image.layout, from);
        s.image.layout = from;
        let (aspect, all, scale) = (s.image.aspect, s.image.size, s.scale);
        let (mut image, mut corner) = (image, [x as i32, y as i32]);
        if scale != [1.0; 2] {
            // The program wants its own number of pixels.
            let usage = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
            let format = vk::Format::B8G8R8A8_UNORM;
            let small = self.gpu.image(vk::ImageType::TYPE_2D, format, [t.width, t.height, 1], 1, false, usage)?;
            let to = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
            let [x, y, w, h] = scale::rectangle([x, y, t.width, t.height], scale);
            let end = |x: u32, y: u32| vk::Offset3D { x: x.min(all[0]) as i32, y: y.min(all[1]) as i32, z: 1 };
            let region = vk::ImageBlit::default()
                .src_subresource(layers)
                .src_offsets([vk::Offset3D { z: 0, ..end(x, y) }, end(x + w, y + h)])
                .dst_subresource(layers)
                .dst_offsets([vk::Offset3D::default(), vk::Offset3D { x: t.width as i32, y: t.height as i32, z: 1 }]);
            barrier(&self.gpu, main, small.image, aspect, vk::ImageLayout::UNDEFINED, to);
            // SAFETY: both images are in these layouts, and the rectangles are inside them.
            unsafe {
                let linear = vk::Filter::LINEAR;
                self.gpu.device.cmd_blit_image(main, image, from, small.image, to, &[region], linear);
            }
            barrier(&self.gpu, main, small.image, aspect, to, from);
            (image, corner) = (small.image, [0, 0]);
            self.now().images.push(small);
        }
        let copy = vk::BufferImageCopy::default()
            .image_subresource(layers)
            .image_offset(vk::Offset3D { x: corner[0], y: corner[1], z: 0 })
            .image_extent(vk::Extent3D { width: t.width, height: t.height, depth: 1 });
        // SAFETY: the image is in this layout and holds the rectangle; the buffer is read after the GPU is done.
        unsafe { self.gpu.device.cmd_copy_image_to_buffer(main, image, from, b.buffer, &[copy]) };
        Ok((b, to))
    }
}
