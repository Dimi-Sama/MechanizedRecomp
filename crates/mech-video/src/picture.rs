//! Pictures of the screen, for looking at what is drawn without a window.

use crate::Renderer;
use anyhow::Result;
use ash::vk;
use std::path::PathBuf;
use std::sync::Mutex;

static ASKED: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Writes the next picture that is shown to this file.
pub fn ask_picture(file: PathBuf) {
    *ASKED.lock().unwrap() = Some(file);
}

/// Everything the next frame does, for finding out why it looks wrong.
pub(crate) struct Record {
    pub folder: PathBuf,
    text: String,
    passes: usize,
    /// Vertex and fragment programs whose first draw was written out.
    pub programs: std::collections::HashSet<(u32, u32)>,
}
static RECORD: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Lists the commands of the next frame in `frame.txt` in this folder, with a picture of each target after each pass.
pub fn ask_record(folder: PathBuf) {
    *RECORD.lock().unwrap() = Some(folder);
}

impl Renderer {
    /// Adds a line to the record, if there is one.
    pub(crate) fn record(&mut self, line: impl FnOnce() -> String) {
        if let Some(r) = &mut self.recorded {
            r.text += &line();
            r.text.push('\n');
        }
    }
    /// Ends the record of the last frame and starts one if somebody asked.
    pub(crate) fn turn_record(&mut self) -> Result<()> {
        if let Some(r) = self.recorded.take() {
            std::fs::write(r.folder.join("frame.txt"), r.text)?;
        }
        if let Some(folder) = RECORD.lock().unwrap().take() {
            std::fs::create_dir_all(&folder)?;
            let deep = self.surfaces.depths.iter().map(|(p, s)| (*p, true, s));
            let mut all: Vec<_> = self.surfaces.colors.iter().map(|(p, s)| (*p, false, s)).chain(deep).collect();
            all.sort_by_key(|(p, deep, _)| (*p, *deep));
            let text = all.iter().map(|(p, _, s)| {
                let i = &s.image;
                format!("surface {p:x}: {:?}, {:x?}, pitch {:x}, drawn at {}\n", i.format, i.size, s.pitch, s.version())
            });
            let text = text.collect();
            // Also what earlier frames drew and this one only looks at, such as reflections.
            let old = all.iter().filter(|(_, deep, s)| !deep && !s.is_new());
            let old: Vec<_> = old.map(|(p, _, s)| (*p, s.image.format)).collect();
            self.recorded = Some(Record { folder, text, passes: 0, programs: Default::default() });
            for c in old {
                let t = crate::target::Targets { colors: [c].into_iter().collect(), ..Default::default() };
                self.record_targets(&t)?;
            }
            self.recorded.as_mut().unwrap().passes = 0;
        }
        Ok(())
    }
    /// Pictures of a pass's targets. Must be called outside of a pass.
    pub(crate) fn record_targets(&mut self, t: &crate::target::Targets) -> Result<()> {
        let Some(r) = &mut self.recorded else { return Ok(()) };
        r.passes += 1;
        let (n, folder) = (r.passes, r.folder.clone());
        // A pass has a size.
        let earlier = t.size == [0; 2];
        if !earlier {
            self.record(|| format!("-- end of pass {n}"));
        }
        let colors = t.colors.iter().map(|c| (c.0, false));
        for (place, deep) in colors.chain(t.depth.map(|d| (d, true))) {
            let map = if deep { &self.surfaces.depths } else { &self.surfaces.colors };
            let s = &map[&place];
            let (image, format, layout, size, all) =
                (s.image.image, s.image.format, s.image.layout, s.image.size, s.image.aspect);
            let aspect = if deep { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::COLOR };
            use vk::Format as F;
            let bytes = match format {
                F::R8_UNORM => 1,
                F::A1R5G5B5_UNORM_PACK16 | F::R5G6B5_UNORM_PACK16 | F::R8G8_UNORM => 2,
                F::R16G16B16A16_SFLOAT => 8,
                F::R32G32B32A32_SFLOAT => 16,
                _ => 4,
            };
            let [w, h, _] = size;
            let b = self.gpu.buffer((w * h * bytes) as u64, vk::BufferUsageFlags::TRANSFER_DST, true)?;
            let layers = vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1);
            let extent = vk::Extent3D { width: w, height: h, depth: 1 };
            let copy = vk::BufferImageCopy::default().image_subresource(layers).image_extent(extent);
            let main = self.main()?;
            let from = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
            crate::barrier(&self.gpu, main, image, all, layout, from);
            // SAFETY: the image is in this layout, and the buffer has room for all of it.
            unsafe { self.gpu.device.cmd_copy_image_to_buffer(main, image, from, b.buffer, &[copy]) };
            crate::barrier(&self.gpu, main, image, all, from, layout);
            self.submit(None)?;
            // SAFETY: the GPU is done with the buffer after the wait.
            let raw = unsafe {
                self.gpu.device.device_wait_idle()?;
                std::slice::from_raw_parts(b.mapped, (w * h * bytes) as usize).to_vec()
            };
            self.gpu.free_buffer(&b);
            let half = |c: &[u8]| {
                // Only for looking: no denormals, no infinities.
                let v = u16::from_le_bytes([c[0], c[1]]) as u32;
                let f = f32::from_bits(((v & 0x7fff) << 13) + (112 << 23));
                if v >> 15 != 0 || v & 0x7c00 == 0 { 0 } else { (f.min(1.0) * 255.0) as u8 }
            };
            let single = |c: &[u8]| (f32::from_le_bytes(c[..4].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
            let depth = |c: &[u8]| {
                // Near 1 is where everything is.
                let f = f32::from_le_bytes(c.try_into().unwrap()).clamp(0.0, 1.0);
                (f.powf(40.0) * 255.0) as u8
            };
            let out: Vec<u8> = raw
                .chunks_exact(bytes as usize)
                .flat_map(|c| match format {
                    _ if deep => [depth(c); 4],
                    F::R8_UNORM => [c[0]; 4],
                    F::R8G8_UNORM => [0, c[1], c[0], 0],
                    F::A1R5G5B5_UNORM_PACK16 | F::R5G6B5_UNORM_PACK16 => {
                        let v = u16::from_le_bytes([c[0], c[1]]);
                        let six = (format == F::R5G6B5_UNORM_PACK16) as u16;
                        [(v << 3) as u8, (v >> (2 + six) & 0xf8) as u8, (v >> (7 + six) & 0xf8) as u8, 0]
                    }
                    F::R16G16B16A16_SFLOAT => [half(&c[4..]), half(&c[2..]), half(c), 0],
                    F::R32G32B32A32_SFLOAT => [single(&c[8..]), single(&c[4..]), single(c), 0],
                    F::R32_SFLOAT => [single(c); 4],
                    F::R8G8B8A8_UNORM => [c[2], c[1], c[0], c[3]],
                    _ => [c[0], c[1], c[2], c[3]],
                })
                .collect();
            let n = if earlier { "before".into() } else { format!("{n:03}") };
            let name = format!("{n}-{place:08x}{}.png", if deep { "-depth" } else { "" });
            std::fs::write(folder.join(name), png(&out, w, h))?;
        }
        Ok(())
    }

    /// With `MECH_SHOT=folder`, writes every `MECH_SHOT_EVERY`th picture that is shown.
    pub(crate) fn picture(&mut self, image: vk::Image, [w, h]: [u32; 2]) -> Result<()> {
        let regular = self.pictures.as_ref().filter(|_| self.flips.is_multiple_of(self.picture_every));
        let regular = regular.map(|f| f.join(format!("{:06}.png", self.flips)));
        let Some(file) = ASKED.lock().unwrap().take().or(regular) else { return Ok(()) };
        let b = self.gpu.buffer((w * h * 4) as u64, vk::BufferUsageFlags::TRANSFER_DST, true)?;
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        let extent = vk::Extent3D { width: w, height: h, depth: 1 };
        let copy = vk::BufferImageCopy::default().image_subresource(layers).image_extent(extent);
        let main = self.main()?;
        // SAFETY: the image is in this layout, and the buffer has room for all of it.
        let mut pixels = unsafe {
            let layout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
            self.gpu.device.cmd_copy_image_to_buffer(main, image, layout, b.buffer, &[copy]);
            self.submit(None)?;
            self.gpu.device.device_wait_idle()?;
            std::slice::from_raw_parts(b.mapped, (w * h * 4) as usize).to_vec()
        };
        self.gpu.free_buffer(&b);
        self.paint_fps_picture(&mut pixels, [w, h]);
        std::fs::write(file, png(&pixels, w, h))?;
        Ok(())
    }
}

fn crc(d: &[u8], mut c: u32) -> u32 {
    for b in d {
        c ^= *b as u32;
        for _ in 0..8 {
            c = c >> 1 ^ (0xedb8_8320 & (c & 1).wrapping_neg());
        }
    }
    c
}

/// An uncompressed PNG of blue, green, red, unused.
fn png(bgrx: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w * h * 3 + h) as usize);
    for row in bgrx.chunks_exact(w as usize * 4) {
        raw.push(0);
        raw.extend(row.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]));
    }
    let mut z = vec![0x78, 1];
    let mut parts = raw.chunks(65535).peekable();
    while let Some(p) = parts.next() {
        z.push(parts.peek().is_none() as u8);
        z.extend((p.len() as u16).to_le_bytes());
        z.extend((!(p.len() as u16)).to_le_bytes());
        z.extend(p);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for c in raw.chunks(4096) {
        for x in c {
            a += *x as u32;
            b += a;
        }
        (a, b) = (a % 65521, b % 65521);
    }
    z.extend((b << 16 | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut head = [w.to_be_bytes(), h.to_be_bytes()].concat();
    head.extend([8, 2, 0, 0, 0]);
    for (name, d) in [(b"IHDR", &head), (b"IDAT", &z), (b"IEND", &Vec::new())] {
        out.extend((d.len() as u32).to_be_bytes());
        out.extend(name);
        out.extend(d);
        out.extend((!crc(d, crc(name, !0))).to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn checksums_are_the_standard_ones() {
        assert_eq!(!super::crc(b"123456789", !0), 0xcbf4_3926);
        assert_eq!(&super::png(&[0; 16], 2, 2)[12..16], b"IHDR");
    }
}
