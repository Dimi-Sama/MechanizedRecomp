//! A panel over the picture, for what the console's own system draws over a program.

use crate::{Renderer, barrier};
use anyhow::Result;
use ash::vk;
use std::sync::{Arc, Mutex};

/// Pixels as blue, green, red and an unused byte in memory, row by row. It covers what is below it, one pixel for one of
/// the program's picture, in the middle and near the lower edge.
pub struct Panel {
    pub size: [u32; 2],
    pub pixels: Vec<u32>,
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
