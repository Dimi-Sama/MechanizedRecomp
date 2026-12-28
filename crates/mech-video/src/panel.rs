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

    pub(crate) fn bytes(&self) -> &[u8] {
        // SAFETY: the pixels are plain numbers, with four bytes each and no padding.
        unsafe { std::slice::from_raw_parts(self.pixels.as_ptr().cast::<u8>(), self.pixels.len() * 4) }
    }

    /// Bounds of the FPS panel in the visible game rectangle.
    fn corner(&self, picture: [u32; 2]) -> Option<([u32; 2], [u32; 2])> {
        let by = picture[1] as f32 / (720.0 * self.scale);
        let margin = (by * 12.0).round().max(1.0) as u32;
        let size = self.size.map(|n| (n as f32 * by).round().max(1.0) as u32);
        if size.into_iter().zip(picture).any(|(s, p)| s + 2 * margin > p) {
            return None;
        }
        Some(([margin, margin], size))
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
    /// Updates the frame-rate display independently of the console's modal panels.
    pub fn set_fps_panel(&mut self, panel: Option<Panel>) {
        self.fps_panel = panel;
        self.fps_changed = true;
    }

    /// Uploads only the small display, and only when its contents changed.
    pub(crate) fn prepare_fps_image(&mut self) -> Result<()> {
        if !self.fps_changed {
            return Ok(());
        }
        let Some(panel) = self.fps_panel.take() else {
            self.fps_changed = false;
            return Ok(());
        };
        let [w, h] = panel.size;
        let upload = self.upload(panel.bytes(), 16);
        self.fps_panel = Some(panel);
        let at = upload?;
        if self.fps_image.as_ref().is_none_or(|i| i.size[..2] != [w, h]) {
            let usage = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
            let image =
                self.gpu.image(vk::ImageType::TYPE_2D, vk::Format::B8G8R8A8_UNORM, [w, h, 1], 1, false, usage)?;
            if let Some(old) = self.fps_image.replace(image) {
                self.now().images.push(old);
            }
        }
        let cmd = self.main()?;
        let ring = self.now().ring.buffer;
        let image = self.fps_image.as_mut().unwrap();
        let dst = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
        let src = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        let region = vk::BufferImageCopy::default()
            .buffer_offset(at)
            .image_subresource(layers)
            .image_extent(vk::Extent3D { width: w, height: h, depth: 1 });
        barrier(&self.gpu, cmd, image.image, image.aspect, image.layout, dst);
        // SAFETY: both resources belong to this frame's commands and the aligned upload covers the image.
        unsafe { self.gpu.device.cmd_copy_buffer_to_image(cmd, ring, image.image, dst, &[region]) };
        barrier(&self.gpu, cmd, image.image, image.aspect, dst, src);
        image.layout = src;
        self.fps_changed = false;
        Ok(())
    }

    /// Draws over the swapchain after the game blit. The guest's image is left available for reuse.
    pub(crate) fn draw_fps_image(&self, cmd: vk::CommandBuffer, output: vk::Image, at: [i32; 2], size: [u32; 2]) {
        let (Some(panel), Some(image)) = (&self.fps_panel, &self.fps_image) else { return };
        let Some(([x, y], [w, h])) = panel.corner(size) else { return };
        let xy = [at[0] + x as i32, at[1] + y as i32];
        let offset = |[x, y]: [i32; 2], z| vk::Offset3D { x, y, z };
        let color = vk::ImageAspectFlags::COLOR;
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(color).layer_count(1);
        let region = vk::ImageBlit::default()
            .src_subresource(layers)
            .src_offsets([vk::Offset3D::default(), offset(panel.size.map(|n| n as i32), 1)])
            .dst_subresource(layers)
            .dst_offsets([offset(xy, 0), offset([xy[0] + w as i32, xy[1] + h as i32], 1)]);
        let src = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        let dst = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
        barrier(&self.gpu, cmd, output, color, dst, dst);
        // SAFETY: both rectangles fit and the images are in transfer layouts. The preceding barrier orders the writes.
        unsafe { self.gpu.device.cmd_blit_image(cmd, image.image, src, output, dst, &[region], vk::Filter::LINEAR) };
    }

    /// Adds the FPS display to a screenshot. There is no full-frame copy on ordinary presentation.
    pub(crate) fn paint_fps_picture(&self, pixels: &mut [u8], picture: [u32; 2]) {
        let Some(panel) = &self.fps_panel else { return };
        let Some(([x, y], _)) = panel.corner(picture) else { return };
        let by = picture[1] as f32 / (720.0 * panel.scale);
        let p = panel.scaled(by);
        let stride = picture[0] as usize * 4;
        let width = p.size[0] as usize * 4;
        for (row, source) in p.bytes().chunks_exact(width).enumerate() {
            let start = (y as usize + row) * stride + x as usize * 4;
            pixels[start..start + width].copy_from_slice(source);
        }
    }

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
        // Before anything is recorded, since it may start a new command buffer.
        let at = self.upload(p.bytes(), 16)?;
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

    #[test]
    fn fps_panel_has_the_same_proportions_at_720p_and_4k() {
        let p = Panel { size: [104, 32], pixels: Vec::new(), scale: 1.0 };
        assert_eq!(p.corner([1280, 720]), Some(([12, 12], [104, 32])));
        assert_eq!(p.corner([3840, 2160]), Some(([36, 36], [312, 96])));
        assert_eq!(p.corner([120, 720]), None);
    }
}
