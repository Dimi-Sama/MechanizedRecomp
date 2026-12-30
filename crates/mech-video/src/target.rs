//! Render targets: which images stand for which guest memory, and the render pass in work.

use crate::gpu::Image;
use crate::quick::{Few, Map};
use crate::record::{Attachment, Command};
use crate::texture::{Description, Shape, digest, mapping};
use crate::{Renderer, State, barrier, scale, view};
use anyhow::Result;
use ash::vk;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct Surface {
    /// Of as many of the host's pixels as `scale` makes of `size`.
    pub image: Image,
    /// In the program's pixels.
    pub size: [u32; 2],
    pub scale: scale::Scale,
    /// The [`scale::changes`] of that time.
    changes: u32,
    /// The whole image, for drawing.
    pub view: vk::ImageView,
    /// The same with a texture unit's remap.
    remapped: HashMap<u32, vk::ImageView>,
    pub pitch: u32,
    /// Digest of parts of the guest memory below, to notice when the program puts something else there.
    mark: u64,
    /// The frame in which `mark` was last found right. Within a frame it is not checked again: reading that much memory
    /// for every texture of every draw would take longer than drawing.
    checked: Cell<u64>,
    /// When it was last drawn into, by the clock in [`Surfaces`].
    version: u64,
    /// Something was copied from it since. For depth only.
    copied: bool,
    /// The version that guest memory holds as well.
    written: u64,
    fresh: bool,
    used: u64,
}

impl Surface {
    /// Square, of ordinary colours, and as small as a picture of the surroundings.
    fn is_small(&self) -> bool {
        self.size[0] == self.size[1] && self.size[0] <= 128 && self.image.format == vk::Format::B8G8R8A8_UNORM
    }
    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn is_new(&self) -> bool {
        self.fresh
    }
}

/// What a pass draws into.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct Targets {
    /// Places of the colour targets that are on, in order.
    pub colors: Few<(u32, vk::Format), 4>,
    pub depth: Option<u32>,
    pub size: [u32; 2],
    /// Samples across and down, which are drawn as pixels.
    pub samples: [u32; 2],
}
impl Targets {
    /// The size in pixels of the host.
    pub(crate) fn real(&self, scale: scale::Scale) -> [u32; 2] {
        scale::size([self.size[0] * self.samples[0], self.size[1] * self.samples[1]], scale)
    }
}

#[derive(Default)]
pub struct Surfaces {
    pub colors: Map<u32, Surface>,
    pub depths: Map<u32, Surface>,
    pub(crate) pass: Option<Targets>,
    /// Of the pass.
    scale: scale::Scale,
    /// What the draw being prepared is for, or the last one. The pass can end while its textures are looked up.
    next: Option<Targets>,
    /// Counts passes and copies.
    pub clock: u64,
    /// Counts the surfaces that came to be somewhere.
    pub places: u64,
    /// Something was drawn into main memory that the program cannot see there yet.
    unwritten: bool,
    /// Surfaces whose memory is used for another kind of target. Programs often change back in the next frame.
    spare: Vec<Surface>,
    /// Copies of parts of surfaces, with the version they show.
    parts: Map<Description, (Image, HashMap<u32, vk::ImageView>, u64)>,
}

pub const DEPTH: vk::Format = vk::Format::D32_SFLOAT_S8_UINT;

/// Colour formats: host format and bytes per pixel.
fn color_format(n: u32) -> Option<(vk::Format, u32)> {
    Some(match n {
        1 | 2 => (vk::Format::A1R5G5B5_UNORM_PACK16, 2),
        3 => (vk::Format::R5G6B5_UNORM_PACK16, 2),
        4 | 5 | 8 => (vk::Format::B8G8R8A8_UNORM, 4),
        0xe..=0x10 => (vk::Format::R8G8B8A8_UNORM, 4),
        9 => (vk::Format::R8_UNORM, 1),
        0xa => (vk::Format::R8G8_UNORM, 2),
        0xb => (vk::Format::R16G16B16A16_SFLOAT, 8),
        0xc => (vk::Format::R32G32B32A32_SFLOAT, 16),
        0xd => (vk::Format::R32_SFLOAT, 4),
        _ => return None,
    })
}

/// Whether a copy of depth is used again until depth changes. Off only to compare the two.
pub static COPIES_LAST: AtomicBool = AtomicBool::new(true);

impl Renderer {
    /// The targets that the registers select, or `None` if nothing can be drawn into them. `colored` tells whether
    /// colours will change, `deep` whether depth or stencil will be used.
    pub(crate) fn targets(&mut self, s: &State, colored: bool, deep: bool) -> Option<Targets> {
        let format = s.get(0x208);
        let samples = match format >> 12 & 15 {
            3 => [2, 1],
            4 | 5 => [2, 2],
            _ => [1, 1],
        };
        let size = [s.get(0x200) >> 16, s.get(0x204) >> 16];
        if size[0] == 0 || size[1] == 0 {
            return None;
        }
        let place = |dma: u32, offset: u32| (s.get(dma) == 0xfeed_0001) as u32 * (1 << 31) | s.get(offset);
        let on = match s.get(0x220) {
            0 => 0,
            1 => 1,
            2 => 2,
            0x13 => 3,
            0x17 => 7,
            0x1f => 15,
            n => {
                self.note(format!("colour target selection {n:#x}"));
                return None;
            }
        };
        let mut t = Targets { size, samples, ..Default::default() };
        if on != 0 {
            let Some((f, _)) = color_format(format & 31) else {
                self.note(format!("colour target format {:#x}", format & 31));
                return None;
            };
            let all = [(0x194, 0x210), (0x18c, 0x218), (0x1b4, 0x288), (0x1b8, 0x28c)];
            t.colors =
                all.iter().enumerate().filter(|(n, _)| on >> n & 1 != 0).map(|(_, a)| (place(a.0, a.1), f)).collect();
        }
        // Programs leave targets set that they do not use, sometimes one on top of the other: the depth target when they
        // draw colours, or the colour target when they draw a shadow map.
        let depth = place(0x198, 0x214);
        let same = t.colors.iter().any(|c| c.0 == depth);
        if deep && !(same && colored) {
            t.depth = Some(depth);
            if same {
                t.colors.clear();
            }
        }
        (!t.colors.is_empty() || t.depth.is_some()).then_some(t)
    }

    fn mark(&self, place: u32, bytes: u32) -> u64 {
        let step = (bytes / 16).next_multiple_of(64).max(64);
        let mut h = 0;
        for at in (0..bytes).step_by(step as usize) {
            if let Some(d) = (self.fetch)(place >> 31 != 0, (place & 0x7fff_ffff) + at, 64) {
                h = digest(&[digest(d).to_le_bytes(), u64::to_le_bytes(h)].concat());
            }
        }
        h
    }

    /// Whether guest memory still holds what the surface was drawn over.
    fn holds(&self, place: u32, s: &Surface) -> bool {
        if s.checked.get() == self.frame {
            return true;
        }
        let same = self.mark(place, s.pitch * s.size[1]) == s.mark;
        if same {
            s.checked.set(self.frame);
        }
        same
    }

    /// How many of the host's pixels a draw into these targets has for each of the program's. All targets of a pass need the
    /// same, so one that is there already decides.
    pub(crate) fn scale(&self, t: &Targets, s: &State) -> scale::Scale {
        if self.surfaces.pass.as_ref() == Some(t) {
            return self.surfaces.scale;
        }
        let size = [t.size[0] * t.samples[0], t.size[1] * t.samples[1]];
        let pitches = [0x20c, 0x21c, 0x280, 0x284].map(|m| s.get(m));
        let colors =
            t.colors.iter().zip(pitches).map(|((place, format), p)| (self.surfaces.colors.get(place), *format, p));
        let depth = t.depth.map(|d| (self.surfaces.depths.get(&d), DEPTH, s.get(0x22c)));
        let there = colors.chain(depth).find_map(|(s, format, pitch)| {
            s.filter(|s| {
                let same = s.image.format == format && s.pitch == pitch && s.changes == scale::changes();
                same && s.size[0] >= size[0] && s.size[1] >= size[1]
            })
        });
        there.map_or_else(|| scale::of(&scale::quality(), size, t.colors.is_empty()), |s| s.scale)
    }

    /// That of the pass in work.
    pub(crate) fn pass_scale(&self) -> scale::Scale {
        self.surfaces.scale
    }

    /// Makes sure that there is a target of this kind.
    pub(crate) fn surface(
        &mut self,
        place: u32,
        format: vk::Format,
        size: [u32; 2],
        pitch: u32,
        scale: scale::Scale,
    ) -> Result<()> {
        let deep = format == DEPTH;
        let map = if deep { &self.surfaces.depths } else { &self.surfaces.colors };
        // A smaller pass may only use a corner of a target, or have one attached that it does not touch.
        let same = |s: &&Surface| s.image.format == format && s.pitch == pitch && s.scale == scale;
        let old = map.get(&place).filter(same).map(|s| s.size);
        let size = match old {
            Some(old) if old[0] >= size[0] && old[1] >= size[1] => return Ok(()),
            Some(old) => [old[0].max(size[0]), old[1].max(size[1])],
            None => size,
        };
        let real = scale::size(size, scale);
        self.end_pass();
        use vk::ImageUsageFlags as U;
        let used = self.frame;
        let fits = |s: &Surface| s.image.format == format && s.image.size[..2] == real;
        let kept = self.surfaces.spare.iter().position(fits).filter(|_| old.is_none());
        if let Some(n) = kept {
            let kept = self.surfaces.spare.swap_remove(n);
            let s = Surface {
                size,
                scale,
                changes: scale::changes(),
                pitch,
                mark: 0,
                checked: Cell::new(u64::MAX),
                version: 0,
                copied: false,
                written: 0,
                fresh: true,
                used,
                ..kept
            };
            return self.replace(place, deep, s);
        }
        let target = if deep { U::DEPTH_STENCIL_ATTACHMENT } else { U::COLOR_ATTACHMENT };
        let usage = target | U::SAMPLED | U::TRANSFER_SRC | U::TRANSFER_DST;
        let image = self.gpu.image(vk::ImageType::TYPE_2D, format, [real[0], real[1], 1], 1, false, usage)?;
        let v = view(&self.gpu, &image, vk::ImageViewType::TYPE_2D, Default::default(), image.aspect)?;
        let mut s = Surface {
            image,
            size,
            scale,
            changes: scale::changes(),
            view: v,
            remapped: HashMap::new(),
            pitch,
            mark: 0,
            checked: Cell::new(u64::MAX),
            version: 0,
            copied: false,
            written: 0,
            fresh: true,
            used: self.frame,
        };
        if let Some([width, height]) = old.map(|o| scale::size(o, scale)) {
            // It grows: keep what is there.
            let main = self.main()?;
            let map = if deep { &mut self.surfaces.depths } else { &mut self.surfaces.colors };
            let from = map.get_mut(&place).unwrap();
            let (read, write) = (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            barrier(&self.gpu, main, from.image.image, from.image.aspect, from.image.layout, read);
            from.image.layout = read;
            barrier(&self.gpu, main, s.image.image, s.image.aspect, s.image.layout, write);
            s.image.layout = write;
            let all = vk::ImageSubresourceRange::default().aspect_mask(s.image.aspect).level_count(1).layer_count(1);
            let layers = vk::ImageSubresourceLayers::default().aspect_mask(s.image.aspect).layer_count(1);
            let region = vk::ImageCopy::default()
                .src_subresource(layers)
                .dst_subresource(layers)
                .extent(vk::Extent3D { width, height, depth: 1 });
            let (device, to) = (&self.gpu.device, s.image.image);
            // SAFETY: both images are in these layouts, and the region lies in both.
            unsafe {
                if deep {
                    let far = vk::ClearDepthStencilValue { depth: 1.0, stencil: 0 };
                    device.cmd_clear_depth_stencil_image(main, to, write, &far, &[all]);
                } else {
                    device.cmd_clear_color_image(main, to, write, &Default::default(), &[all]);
                }
                barrier(&self.gpu, main, to, s.image.aspect, write, write);
                device.cmd_copy_image(main, from.image.image, read, to, write, &[region]);
            }
            s.fresh = false;
            self.surfaces.clock += 1;
            s.version = self.surfaces.clock;
        }
        self.replace(place, deep, s)
    }

    /// Puts a surface in its place and keeps the one that was there for later.
    fn replace(&mut self, place: u32, deep: bool, s: Surface) -> Result<()> {
        self.surfaces.places += 1;
        let map = if deep { &mut self.surfaces.depths } else { &mut self.surfaces.colors };
        let Some(old) = map.insert(place, s) else { return Ok(()) };
        self.surfaces.spare.push(old);
        if self.surfaces.spare.len() > 24 {
            let old = self.surfaces.spare.remove(0);
            self.main()?;
            let f = self.now();
            f.images.push(old.image);
            f.views.push(old.view);
            f.views.extend(old.remapped.into_values());
        }
        Ok(())
    }

    /// Before the program is told that drawing is done: it reads targets in main memory itself, and small pictures with
    /// all their smaller levels in local memory too. Those are the surroundings of a machine, out of which it works out the
    /// light that comes from everywhere. Not if the program has put something else into that memory since.
    pub fn write_targets(&mut self) -> Result<()> {
        if !std::mem::take(&mut self.surfaces.unwritten) {
            return Ok(());
        }
        let new = |(p, s): (&u32, &Surface)| {
            ((*p >> 31 != 0 || self.is_level(*p, s) && self.holds(*p, s)) && s.version > s.written)
                .then_some((*p, s.version))
        };
        let mut all: Vec<_> = self.surfaces.colors.iter().filter_map(new).collect();
        all.sort_by_key(|a| a.1);
        let mut back = Vec::new();
        for (place, _) in all {
            let s = &self.surfaces.colors[&place];
            if s.image.format != vk::Format::B8G8R8A8_UNORM {
                let format = s.image.format;
                self.note(format!("a target in main memory with format {format:?} is not written there"));
                continue;
            }
            let [width, height] = s.size;
            let area =
                crate::Area { main: place >> 31 != 0, offset: place & 0x7fff_ffff, pitch: s.pitch, width, height };
            back.push((area, s.image.image, [0, 0]));
        }
        if back.is_empty() {
            return Ok(());
        }
        self.end_pass();
        self.write_all_back(&back)
    }
    /// Whether a target in local memory is one level of a small square picture whose next smaller or larger level was drawn
    /// as well, right behind it or before it.
    fn is_level(&self, place: u32, s: &Surface) -> bool {
        let level = |at: Option<u32>, size: u32| {
            let other = at.and_then(|at| self.surfaces.colors.get(&at));
            other.is_some_and(|o| o.is_small() && o.size[0] == size && o.pitch == s.pitch)
        };
        let size = s.size[0];
        // The smallest targets have 8 pixels, also for levels that are smaller.
        s.is_small()
            && (level(place.checked_add(s.pitch * size), (size / 2).max(8))
                || level(place.checked_sub(s.pitch * size * 2), size * 2))
    }
    /// Before the program looks at a place in local memory: what was drawn there goes into guest memory, if it is not there yet.
    pub fn write_drawn(&mut self, offset: u32, pitch: u32) -> Result<()> {
        let Some((place, ..)) = self.surface_at(offset, pitch, 4) else { return Ok(()) };
        let s = &self.surfaces.colors[&place];
        if s.version <= s.written {
            return Ok(());
        }
        let ([width, height], image) = (s.size, s.image.image);
        self.end_pass();
        self.write_back(&crate::Area { main: false, offset: place, pitch, width, height }, image, [0, 0])
    }
    /// Takes note that guest memory holds what this target shows.
    pub(crate) fn is_written(&mut self, place: u32) {
        let s = self.surfaces.colors.get_mut(&place).unwrap();
        s.written = s.version;
    }

    /// Says which targets the next draw is for, before its textures are looked up: it cannot sample one of them directly,
    /// but those of the pass before, which ends here if it has others.
    pub(crate) fn intend(&mut self, t: &Targets) -> Result<()> {
        if self.surfaces.pass.as_ref().is_some_and(|p| p != t) {
            self.finish_pass()?;
        }
        if self.surfaces.next.as_ref() != Some(t) {
            if self.surfaces.pass.is_none() {
                // What was found for the draws before may be one of them.
                self.surfaces.clock += 1;
            }
            self.surfaces.next = Some(t.clone());
        }
        Ok(())
    }

    /// Starts drawing into these targets, or goes on if they are the current ones.
    pub(crate) fn begin_pass(&mut self, t: &Targets, s: &State) -> Result<()> {
        self.ready()?;
        if self.surfaces.pass.as_ref() == Some(t) {
            return Ok(());
        }
        self.finish_pass()?;
        self.record(|| format!("pass {t:x?}"));
        let size = [t.size[0] * t.samples[0], t.size[1] * t.samples[1]];
        let pitches = [0x20c, 0x21c, 0x280, 0x284].map(|m| s.get(m));
        let scale = self.scale(t, s);
        for (n, (place, format)) in t.colors.iter().enumerate() {
            self.surface(*place, *format, size, pitches[n], scale)?;
        }
        if let Some(d) = t.depth {
            self.surface(d, DEPTH, size, s.get(0x22c), scale)?;
            self.deepen(d)?;
        }
        self.ready()?;
        let frame = self.frame;
        let colors = t.colors.iter().map(|c| (c.0, &self.surfaces.colors[&c.0]));
        let marks: Few<u64, 5> = colors
            .chain(t.depth.map(|d| (d, &self.surfaces.depths[&d])))
            .map(|(place, s)| self.mark(place, s.pitch * s.size[1]))
            .collect();
        self.surfaces.clock += 1;
        let clock = self.surfaces.clock;
        let mut barriers = Few::<_, 5>::default();
        let lasting = COPIES_LAST.load(Ordering::Relaxed);
        let mut start = |s: &mut Surface, layout: vk::ImageLayout, mark: u64| {
            barriers.push((s.image.image, s.image.aspect, s.image.layout, layout));
            s.image.layout = layout;
            (s.mark, s.used) = (mark, frame);
            s.checked.set(frame);
            // Depth is often only looked at, and says itself when it changes.
            if layout == vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL || s.fresh || !lasting {
                s.version = clock;
            }
            let load = if s.fresh { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD };
            s.fresh = false;
            Attachment { view: s.view, layout, load }
        };
        let mut colors = Few::default();
        for (n, (place, _)) in t.colors.iter().enumerate() {
            let s = self.surfaces.colors.get_mut(place).unwrap();
            colors.push(start(s, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, marks[n]));
        }
        let depth = t.depth.map(|d| {
            let s = self.surfaces.depths.get_mut(&d).unwrap();
            start(s, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL, *marks.last().unwrap())
        });
        for (image, aspect, old, new) in barriers.iter().copied() {
            self.later(Command::Barrier(image, aspect, old, new));
        }
        // The views belong to images in the right layouts, all at least as big as the area.
        self.later(Command::Begin(t.real(scale), colors, depth));
        self.surfaces.scale = scale;
        let small = |c: &(u32, vk::Format)| self.surfaces.colors.get(&c.0).is_some_and(|s| s.is_small());
        self.surfaces.unwritten |= t.colors.iter().any(|c| c.0 >> 31 != 0 || small(c));
        self.surfaces.pass = Some(t.clone());
        Ok(())
    }
    /// Takes note that what follows in the current pass writes depth. Until then a copy of it stays good, however many draws
    /// look at it: smoke and the like compare themselves with what is behind them, dozens of times in a picture.
    pub(crate) fn depth_changes(&mut self, t: &Targets) {
        let Some(s) = t.depth.and_then(|d| self.surfaces.depths.get_mut(&d)) else { return };
        if std::mem::take(&mut s.copied) {
            // Also for what units are remembered to sample.
            self.surfaces.clock += 1;
        }
        s.version = self.surfaces.clock;
    }

    /// Ends the pass and keeps pictures of it if a record is made.
    pub(crate) fn finish_pass(&mut self) -> Result<()> {
        let last = self.surfaces.pass.clone();
        self.end_pass();
        match last {
            Some(t) => self.record_targets(&t),
            None => Ok(()),
        }
    }
    pub(crate) fn end_pass(&mut self) {
        self.end_query();
        if self.surfaces.pass.take().is_some() {
            self.later(Command::End);
        }
    }

    /// The colour target that holds this pixel and still shows what is in memory: its place, and x and y in it.
    pub(crate) fn surface_at(&self, place: u32, pitch: u32, bytes: u32) -> Option<(u32, u32, u32)> {
        let holds = |p: u32, s: &Surface| {
            let within = place.wrapping_sub(p);
            s.image.format == vk::Format::B8G8R8A8_UNORM && s.pitch == pitch && within < s.pitch * s.size[1]
        };
        let all = self.surfaces.colors.iter().filter(|(p, s)| holds(**p, s));
        let (p, s) = all.max_by_key(|(p, s)| (s.used, s.version, **p))?;
        let within = place - p;
        self.holds(*p, s).then_some((*p, within % pitch / bytes, within / pitch))
    }
    /// Takes note that the depth here is what was drawn as colours.
    pub(crate) fn deepened(&mut self, place: u32) {
        let s = &self.surfaces.depths[&place];
        let mark = self.mark(place, s.pitch * s.size[1]);
        let frame = self.frame;
        self.surfaces.clock += 1;
        let clock = self.surfaces.clock;
        let s = self.surfaces.depths.get_mut(&place).unwrap();
        (s.mark, s.used, s.fresh, s.version) = (mark, frame, false, clock);
        s.checked.set(frame);
    }
    /// Takes note that a target was changed by a copy.
    pub(crate) fn mark_drawn(&mut self, place: u32) {
        let s = &self.surfaces.colors[&place];
        let mark = self.mark(place, s.pitch * s.size[1]);
        let frame = self.frame;
        self.surfaces.clock += 1;
        let clock = self.surfaces.clock;
        let s = self.surfaces.colors.get_mut(&place).unwrap();
        (s.mark, s.used, s.fresh, s.version) = (mark, frame, false, clock);
        s.checked.set(frame);
    }
    /// The program wrote here, so targets that overlap no longer show what is in memory.
    pub(crate) fn forget_drawn(&mut self, place: u32, bytes: u32) {
        self.surfaces.clock += 1;
        for (p, s) in self.surfaces.colors.iter_mut().chain(&mut self.surfaces.depths) {
            let size = s.pitch * s.size[1];
            if place < p + size && *p < place + bytes {
                s.mark = !s.mark;
                s.checked.set(u64::MAX);
            }
        }
    }

    fn surface_layout(&mut self, deep: bool, place: u32, layout: vk::ImageLayout) {
        let map = if deep { &mut self.surfaces.depths } else { &mut self.surfaces.colors };
        map.get_mut(&place).unwrap().image.layout = layout;
    }

    /// Whether a texture starts outside of all surfaces, and so has nothing to do with them for as long as there is none
    /// in a new place.
    pub(crate) fn is_apart(&self, place: u32) -> bool {
        let mut all = self.surfaces.colors.iter().chain(&self.surfaces.depths);
        all.all(|(p, s)| place != *p && place.wrapping_sub(*p) >= s.pitch * s.size[1])
    }

    /// If a texture lies in memory that was drawn into, the view to sample, and whether it holds depth.
    pub(crate) fn drawn(&mut self, t: &Description, remap: u32) -> Result<Option<(vk::ImageView, bool)>> {
        if t.shape != Shape::Flat || t.levels != 1 {
            return Ok(None);
        }
        let bytes = t.element().map_or(4, |e| e.0);
        let host = t.host().map(|h| h.0);
        let fits = |s: &Surface| match s.image.format {
            DEPTH => bytes == 4,
            vk::Format::R8G8B8A8_UNORM => host == Some(vk::Format::B8G8R8A8_UNORM),
            f => host == Some(f),
        };
        // Surfaces that start at the texture or contain its first texel, the likeliest first: where it starts, then what
        // was drawn into last. Memory is used again for other targets, so some may be of another kind.
        let colors = self.surfaces.colors.iter().map(|(p, s)| (*p, s, false));
        let depths = self.surfaces.depths.iter().map(|(p, s)| (*p, s, true));
        let mut found: Vec<_> = colors
            .chain(depths)
            .filter(|(p, s, _)| {
                let within = t.place.wrapping_sub(*p);
                within == 0 || (s.pitch != 0 && t.pitch == s.pitch && within < s.pitch * s.size[1])
            })
            .collect();
        found.sort_by_key(|(p, s, deep)| std::cmp::Reverse((*p == t.place, s.used, s.version, *deep)));
        let Some(first) = found.first().map(|f| f.1.image.format) else { return Ok(None) };
        let best = found.iter().find(|(p, s, _)| fits(s) && self.holds(*p, s));
        let Some(&(place, s, deep)) = best else {
            // Memory where nothing drawn is left has been given to a texture since.
            let other = found.iter().find(|(p, s, _)| !fits(s) && self.holds(*p, s)).map(|f| f.1.image.format);
            self.record(|| format!("    {t:x?}: no surface that fits is left, the first had {first:?}"));
            if let Some(other) = other {
                self.note(format!("a target of format {other:?} read as texture format {:#x}", t.format));
            }
            return Ok(None);
        };
        let (pitch, size, version, scale) = (s.pitch, s.size, s.version, s.scale);
        let aspect = if deep { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::COLOR };
        let argb = t.host().map_or_else(Default::default, |h| h.1);
        let mapped = if deep { Default::default() } else { mapping(remap, argb) };
        let bound = [&self.surfaces.pass, &self.surfaces.next]
            .into_iter()
            .flatten()
            .any(|p| if deep { p.depth == Some(place) } else { p.colors.iter().any(|c| c.0 == place) });
        let layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        if place == t.place && size == [t.width, t.height] && !bound {
            let map = if deep { &self.surfaces.depths } else { &self.surfaces.colors };
            if map[&place].image.layout != layout {
                self.finish_pass()?;
            }
            self.ready()?;
            let gpu = &self.gpu;
            let map = if deep { &mut self.surfaces.depths } else { &mut self.surfaces.colors };
            let s = map.get_mut(&place).unwrap();
            let v = match s.remapped.get(&remap) {
                Some(v) => *v,
                None => *s
                    .remapped
                    .entry(remap)
                    .insert_entry(view(gpu, &s.image, vk::ImageViewType::TYPE_2D, mapped, aspect)?)
                    .get(),
            };
            let old = std::mem::replace(&mut s.image.layout, layout);
            let (image, aspect) = (s.image.image, s.image.aspect);
            if old != layout {
                self.later(Command::Barrier(image, aspect, old, layout));
            }
            return Ok(Some((v, deep)));
        }

        // Only a part of it, or it is being drawn into: sample a copy.
        if let Some((_, views, v)) = self.surfaces.parts.get(t)
            && *v == version
            && let Some(view) = views.get(&remap)
        {
            return Ok(Some((*view, deep)));
        }
        let start = std::time::Instant::now();
        let within = t.place - place;
        let (x, y) = (within.checked_rem(pitch).unwrap_or(0) / bytes, within.checked_div(pitch).unwrap_or(0));
        self.finish_pass()?;
        self.ready()?;
        let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
        let map = if deep { &mut self.surfaces.depths } else { &mut self.surfaces.colors };
        let format = map[&place].image.format;
        let real = scale::size([t.width, t.height], scale);
        // The last copy can be written over: the barrier below lets everything recorded so far read it first. Effects
        // that look at what is behind them need a new copy for every draw, and new images would take the longest part.
        let (mut copy, mut views) = match self.surfaces.parts.remove(t) {
            Some((image, views, _)) if image.format == format && image.size[..2] == real => (image, views),
            other => {
                if let Some((image, views, _)) = other {
                    let f = &mut self.frames[self.frame as usize % crate::FRAMES];
                    f.images.push(image);
                    f.views.extend(views.into_values());
                }
                let size = [real[0], real[1], 1];
                (self.gpu.image(vk::ImageType::TYPE_2D, format, size, 1, false, usage)?, HashMap::new())
            }
        };
        let s = map.get_mut(&place).unwrap();
        let (x, y, all) = (scale::at(x, scale[0]), scale::at(y, scale[1]), s.image.size);
        s.copied = deep;
        let (from, to) = (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let (source, old) = (s.image.image, std::mem::replace(&mut s.image.layout, from));
        self.later(Command::Barrier(source, copy.aspect, old, from));
        self.later(Command::Barrier(copy.image, copy.aspect, copy.layout, to));
        copy.layout = to;
        // Nobody samples stencil.
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1);
        let region = vk::ImageCopy::default()
            .src_subresource(layers)
            .dst_subresource(layers)
            .src_offset(vk::Offset3D { x: x as i32, y: y as i32, z: 0 })
            .extent(vk::Extent3D {
                width: real[0].min(all[0].saturating_sub(x)),
                height: real[1].min(all[1].saturating_sub(y)),
                depth: 1,
            });
        if region.extent.width == 0 || region.extent.height == 0 {
            let f = self.now();
            f.images.push(copy);
            f.views.extend(views.into_values());
            return Ok(None);
        }
        // The region lies in both images.
        self.later(Command::Copy(source, copy.image, region));
        self.later(Command::Barrier(copy.image, copy.aspect, to, layout));
        copy.layout = layout;
        // Another unit may sample the whole of it.
        self.later(Command::Barrier(source, copy.aspect, from, layout));
        self.surface_layout(deep, place, layout);
        let v = match views.get(&remap) {
            Some(v) => *v,
            None => view(&self.gpu, &copy, vk::ImageViewType::TYPE_2D, mapped, aspect)?,
        };
        views.insert(remap, v);
        self.surfaces.parts.insert(*t, (copy, views, version));
        crate::new_work(8, start, (real[0] * real[1] * bytes) as u64);
        Ok(Some((v, deep)))
    }

    /// Puts a texture with several faces or levels together from what was drawn, for example a reflection that the program
    /// renders into a cube. True if it is now among the textures. All faces must be there in full size. Smaller levels
    /// that nothing drew come from memory: programs make them one after the other out of the larger ones, and the unit
    /// has all levels by then.
    pub(crate) fn assemble(&mut self, t: &Description) -> Result<bool> {
        if t.levels == 1 && t.shape == Shape::Flat || !self.surfaces.colors.contains_key(&t.place) {
            return Ok(false);
        }
        let (Some(parts), Some((format, _))) = (t.rectangles(), t.host()) else { return Ok(false) };
        let mut versions = Vec::new();
        let mut missing = Vec::new();
        for (face, level, place, pitch) in &parts {
            let size = t.size_of_level(*level);
            let s = self.surfaces.colors.get(place).filter(|s| {
                let fits = s.image.format == format && s.pitch == *pitch && s.scale == [1.0; 2];
                fits && s.size[0] >= size[0] && s.size[1] >= size[1] && self.holds(*place, s)
            });
            let version = match s {
                Some(s) => s.version,
                None if *level == 0 => return Ok(false),
                None => {
                    missing.push((*face, *level));
                    self.mark(*place, pitch * size[1])
                }
            };
            versions.extend(version.to_le_bytes());
            versions.push(s.is_some() as u8);
        }
        let now = digest(&versions);
        let frame = self.frame;
        if let Some(c) = self.textures.get_mut(t).filter(|c| c.digest == now) {
            c.checked = frame;
            return Ok(true);
        }
        let mut levels = Vec::new();
        if !missing.is_empty() {
            let data = t.bytes().and_then(|n| (self.fetch)(t.place >> 31 != 0, t.place & 0x7fff_ffff, n));
            let Some(all) = data.and_then(|d| t.decode(d)) else { return Ok(false) };
            levels.extend(all.into_iter().filter(|l| missing.contains(&(l.face, l.level))));
        }
        self.finish_pass()?;
        self.record(|| format!("{t:x?} is put together, from memory: {missing:?}"));
        self.ready()?;
        let total = levels.iter().map(|l| l.data.len().next_multiple_of(16) as u64).sum::<u64>();
        let from_memory = if total == 0 {
            None
        } else {
            let b = self.gpu.buffer(total, vk::BufferUsageFlags::TRANSFER_SRC, false)?;
            let mut at = 0;
            let mut copies = Vec::new();
            for l in &levels {
                // SAFETY: the levels' sizes add up to `total`.
                unsafe { b.mapped.add(at).copy_from_nonoverlapping(l.data.as_ptr(), l.data.len()) };
                let layers = vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .mip_level(l.level)
                    .base_array_layer(l.face)
                    .layer_count(1);
                let extent = vk::Extent3D { width: l.size[0], height: l.size[1], depth: l.size[2] };
                let copy = vk::BufferImageCopy::default().buffer_offset(at as u64);
                copies.push(copy.image_subresource(layers).image_extent(extent));
                at += l.data.len().next_multiple_of(16);
            }
            let source = b.buffer;
            self.now().buffers.push(b);
            Some((source, copies))
        };
        let main = self.main()?;
        let usage =
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC;
        let size = [t.width, t.height, 1];
        let cube = t.shape == Shape::Cube;
        let mut image = self.gpu.image(vk::ImageType::TYPE_2D, format, size, t.levels, cube, usage)?;
        let (from, to) = (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        self.change(main, &mut image, to);
        if let Some((source, copies)) = from_memory {
            // SAFETY: the image is in this layout, and the copies stay inside of both.
            unsafe { self.gpu.device.cmd_copy_buffer_to_image(main, source, image.image, to, &copies) };
        }
        let drawn = parts.into_iter().filter(|(face, level, ..)| !missing.contains(&(*face, *level)));
        for (face, level, place, _) in drawn {
            let s = self.surfaces.colors.get_mut(&place).unwrap();
            barrier(&self.gpu, main, s.image.image, s.image.aspect, s.image.layout, from);
            s.image.layout = from;
            let layers = vk::ImageSubresourceLayers::default().aspect_mask(s.image.aspect).layer_count(1);
            let [width, height] = t.size_of_level(level);
            let region = vk::ImageCopy::default()
                .src_subresource(layers)
                .dst_subresource(layers.base_array_layer(face).mip_level(level))
                .extent(vk::Extent3D { width, height, depth: 1 });
            // SAFETY: both images are in these layouts, and the level fits in the surface.
            unsafe { self.gpu.device.cmd_copy_image(main, s.image.image, from, image.image, to, &[region]) };
            let ready = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            barrier(&self.gpu, main, s.image.image, s.image.aspect, from, ready);
            s.image.layout = ready;
        }
        self.change(main, &mut image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        if let Some(old) = self.textures.remove(t) {
            self.retire(old);
        }
        self.textures
            .insert(*t, crate::Cached { image, view: HashMap::new(), digest: now, version: None, checked: frame });
        Ok(true)
    }

    /// The image behind a display buffer, ready to be copied from, and its size in the host's pixels.
    pub(crate) fn shown(&mut self, offset: u32, pitch: u32, w: u32, h: u32) -> Result<Option<(vk::Image, [u32; 2])>> {
        let to = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        let ours = self.surfaces.colors.get(&offset).filter(|s| self.holds(offset, s)).map(|s| (s.size, s.scale));
        if let Some((size, scale)) = ours {
            let main = self.main()?;
            let s = self.surfaces.colors.get_mut(&offset).unwrap();
            barrier(&self.gpu, main, s.image.image, s.image.aspect, s.image.layout, to);
            s.image.layout = to;
            return Ok(Some((s.image.image, scale::size([size[0].min(w), size[1].min(h)], scale))));
        }
        // Written by the program itself.
        let t = Description {
            place: offset,
            format: 0x85,
            linear: true,
            shape: Shape::Flat,
            width: w,
            height: h,
            depth: 1,
            levels: 1,
            pitch,
        };
        if w == 0 || h == 0 || !self.load(&t)? {
            return Ok(None);
        }
        let main = self.main()?;
        let i = &mut self.textures.get_mut(&t).unwrap().image;
        barrier(&self.gpu, main, i.image, i.aspect, i.layout, to);
        let image = i.image;
        // The cache expects its images ready for sampling; the copy happens in between.
        i.layout = to;
        Ok(Some((image, [w, h])))
    }
}
