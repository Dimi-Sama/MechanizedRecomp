//! A panel over the picture, for what the console's own system draws over a program.

use crate::{Renderer, barrier};
use anyhow::Result;
use ash::vk;
use std::sync::{Arc, Mutex};

/// Pixels as blue, green, red and an unused byte in memory, row by row. It covers what is below it, in the middle and near
/// the lower edge.
pub struct Panel {
    pub size: [u32; 2],
    pub pixels: Vec<u32>,
    /// How many of its pixels are one line of a picture with 720 lines.
    pub scale: f32,
}

impl Panel {
    /// The same for a picture of another height, with pixels between those that there are.
    fn scaled(&self, by: f32) -> Panel {
        let [w, h] = self.size.map(|n| n as usize);
        let size = self.size.map(|n| ((n as f32 * by).round() as u32).max(1));
        // For each new row or column the old one before it, the one after it and how near that is, in 256 parts.
        let steps = |new: u32, old: usize| -> Vec<(usize, usize, u32)> {
            let at = |n: u32| ((n as f32 + 0.5) / by - 0.5).clamp(0.0, (old - 1) as f32);
            (0..new)
                .map(|n| (at(n) as usize, (at(n) as usize + 1).min(old - 1), (at(n).fract() * 256.0) as u32))
                .collect()
        };
        let mix = |a: u32, b: u32, k: u32| {
            [0, 8, 16, 24].iter().fold(0, |m, s| m | ((a >> s & 255) * (256 - k) + (b >> s & 255) * k) / 256 << s)
        };
        let columns = steps(size[0], w);
        let mut pixels = Vec::with_capacity((size[0] * size[1]) as usize);
        for (y, below, down) in steps(size[1], h) {
            pixels.extend(columns.iter().map(|&(x, next, k)| {
                let row = |y: usize| mix(self.pixels[y * w + x], self.pixels[y * w + next], k);
                mix(row(y), row(below), down)
            }));
        }
        Panel { size, pixels, scale: self.scale * by }
    }
}

static PANEL: Mutex<Option<Arc<Panel>>> = Mutex::new(None);
/// Shows this panel over all pictures from now on, or none any more.
pub fn show_panel(p: Option<Panel>) {
    if let Some(p) = &p {
        assert_eq!(p.pixels.len(), (p.size[0] * p.size[1]) as usize);
    }
    *PANEL.lock().unwrap() = p.map(Arc::new);
}

impl Renderer {
    /// The picture with the panel over it, if there is one. The program's own picture stays as it is, because the program
    /// may go on using it. Images come in and go out ready to be copied from.
    pub(crate) fn with_panel(&mut self, image: vk::Image, size: [u32; 2]) -> Result<vk::Image> {
        let Some(p) = PANEL.lock().unwrap().clone() else { return Ok(image) };
        let by = size[1] as f32 / 720.0 / p.scale;
        let p = if by == 1.0 { p } else { Arc::new(p.scaled(by)) };
        let [w, h] = p.size;
        if w > size[0] || h > size[1] {
            self.note(format!("a picture of {size:?} is too small for the panel over it"));
            return Ok(image);
        }
        // SAFETY: the pixels are plain numbers.
        let bytes = unsafe { std::slice::from_raw_parts(p.pixels.as_ptr().cast::<u8>(), p.pixels.len() * 4) };
        // Before anything is recorded, since it may start a new command buffer.
        let at = self.upload(bytes, 16)?;
        if self.composed.as_ref().is_none_or(|i| i.size[..2] != size) {
            let usage = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
            let format = vk::Format::B8G8R8A8_UNORM;
            let new = self.gpu.image(vk::ImageType::TYPE_2D, format, [size[0], size[1], 1], 1, false, usage)?;
            if let Some(old) = self.composed.replace(new) {
                self.now().images.push(old);
            }
        }
        let main = self.main()?;
        let ring = self.now().ring.buffer;
        let to = self.composed.as_mut().unwrap();
        let (from_l, to_l) = (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        let corners = [vk::Offset3D::default(), vk::Offset3D { x: size[0] as i32, y: size[1] as i32, z: 1 }];
        let whole = vk::ImageBlit::default()
            .src_subresource(layers)
            .src_offsets(corners)
            .dst_subresource(layers)
            .dst_offsets(corners);
        let place = vk::Offset3D { x: (size[0] - w) as i32 / 2, y: (size[1] - h) as i32 * 9 / 10, z: 0 };
        let part = vk::BufferImageCopy::default()
            .buffer_offset(at)
            .image_subresource(layers)
            .image_offset(place)
            .image_extent(vk::Extent3D { width: w, height: h, depth: 1 });
        barrier(&self.gpu, main, to.image, to.aspect, vk::ImageLayout::UNDEFINED, to_l);
        // SAFETY: both images are in the named layouts, the rectangles are inside them, and the buffer holds the pixels.
        unsafe {
            let d = &self.gpu.device;
            d.cmd_blit_image(main, image, from_l, to.image, to_l, &[whole], vk::Filter::NEAREST);
            barrier(&self.gpu, main, to.image, to.aspect, to_l, to_l);
            d.cmd_copy_buffer_to_image(main, ring, to.image, to_l, &[part]);
        }
        barrier(&self.gpu, main, to.image, to.aspect, to_l, from_l);
        to.layout = from_l;
        Ok(to.image)
    }
}

#[cfg(test)]
mod tests {
    use super::Panel;

    #[test]
    fn a_panel_grows_and_shrinks_with_the_picture() {
        let p = Panel { size: [2, 2], pixels: vec![0x00ff_0000, 0x0000_00ff, 0x00ff_0000, 0x0000_00ff], scale: 1.0 };
        assert_eq!(p.scaled(1.0).pixels, p.pixels);
        let big = p.scaled(3.0);
        assert_eq!((big.size, big.pixels.len()), ([6, 6], 36));
        assert_eq!((big.pixels[0], big.pixels[5]), (0x00ff_0000, 0x0000_00ff));
        assert_eq!(p.scaled(0.5).pixels, [0x007f_007f]);
    }
}
