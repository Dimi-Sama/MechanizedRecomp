//! A thread of its own that writes the frame's draws into its command buffer.
//!
//! The driver's part of a draw takes about a third of the drawing thread's time, and needs nothing from it but a few
//! handles. So those go through a queue, in order. All that is rare is still recorded where it is decided on, after
//! waiting for the queue to run empty: [`Renderer::main`](crate::Renderer) does so, and gives the command buffer to nobody
//! before that.

use crate::late::Shape;
use crate::pipeline::Dynamic;
use crate::quick::Few;
use ash::vk;
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering, fence};
use std::thread::Thread;

/// Off only to compare: then everything is recorded by whoever asks for it.
pub static APART: AtomicBool = AtomicBool::new(true);

/// A part of a buffer: position and length.
pub(crate) type Part = (vk::Buffer, u64, u64);
#[derive(Clone, Copy)]
pub(crate) struct Draw {
    /// If it is not the one that the last draw used.
    pub pipeline: Option<vk::Pipeline>,
    /// One storage buffer, then uniform buffers.
    pub buffers: [Part; 6],
    /// Unit, view, sampler.
    pub images: Few<(u32, vk::ImageView, vk::Sampler, vk::ImageLayout), 16>,
    /// `None` if the pipeline is not there yet: the rest follows later.
    pub shape: Option<Shape>,
    pub ring: vk::Buffer,
}
#[derive(Clone, Copy, Default)]
pub(crate) struct Attachment {
    pub view: vk::ImageView,
    pub layout: vk::ImageLayout,
    pub load: vk::AttachmentLoadOp,
}
/// Draws the bytes of colours as depth, over all of the size.
#[derive(Clone, Copy)]
pub(crate) struct Deepen {
    pub pipeline: vk::Pipeline,
    pub source: vk::ImageView,
    pub sampler: vk::Sampler,
    pub depth: vk::ImageView,
    /// Nothing was in the depth buffer before.
    pub clear: bool,
    pub size: [u32; 2],
}
#[derive(Clone, Copy)]
#[expect(clippy::large_enum_variant, reason = "nearly all commands are draws, and the queue has a fixed size")]
pub(crate) enum Command {
    Draw(Draw),
    /// The states that changed since the other one, or all of them.
    Dynamic(Dynamic, Option<Dynamic>),
    Barrier(vk::Image, vk::ImageAspectFlags, vk::ImageLayout, vk::ImageLayout),
    /// From an image that is ready to be copied from into one that is ready to be written.
    Copy(vk::Image, vk::Image, vk::ImageCopy),
    Deepen(Deepen),
    Begin([u32; 2], Few<Attachment, 4>, Option<Attachment>),
    End,
    BeginQuery(vk::QueryPool, u32),
    EndQuery(vk::QueryPool, u32),
    Clear(Few<vk::ClearAttachment, 5>, vk::ClearRect),
}

const ROOM: usize = 256;
/// Commands that are worth waking the thread for. A waiting drawer wakes it for less.
const BATCH: usize = 32;

struct Queue {
    list: Box<[UnsafeCell<MaybeUninit<(vk::CommandBuffer, Command)>>]>,
    /// How many were ever put in, and how many are done.
    put: AtomicUsize,
    done: AtomicUsize,
    asleep: AtomicBool,
}
// SAFETY: a slot is written only by the one that puts in, while it lies outside of `done..put`, and read only by the
// thread, while it lies inside. The two counters are passed on with release and acquire.
unsafe impl Sync for Queue {}
// SAFETY: handles and numbers.
unsafe impl Send for Queue {}

struct Writer {
    device: ash::Device,
    push: ash::khr::push_descriptor::Device,
    layout: vk::PipelineLayout,
}

pub(crate) struct Recorder {
    queue: Arc<Queue>,
    thread: Thread,
    writer: Arc<Writer>,
    put: usize,
}

impl Recorder {
    pub fn new(gpu: &crate::Gpu, layout: vk::PipelineLayout) -> std::io::Result<Recorder> {
        let queue = Arc::new(Queue {
            list: (0..ROOM).map(|_| UnsafeCell::new(MaybeUninit::uninit())).collect(),
            put: AtomicUsize::new(0),
            done: AtomicUsize::new(0),
            asleep: AtomicBool::new(false),
        });
        let writer = Arc::new(Writer { device: gpu.device.clone(), push: gpu.push.clone(), layout });
        let (q, w) = (queue.clone(), writer.clone());
        let thread = std::thread::Builder::new().name("record".into()).spawn(move || run(&q, &w))?;
        Ok(Recorder { queue, thread: thread.thread().clone(), writer, put: 0 })
    }

    /// # Safety
    /// The buffer is recording, and what is in the queue before this makes the command valid there. The buffer's pool is
    /// not used by anyone until [`finish`](Self::finish).
    pub unsafe fn put(&mut self, c: vk::CommandBuffer, command: Command) {
        if !APART.load(Ordering::Relaxed) {
            self.finish();
            // SAFETY: as promised by the caller; the thread has nothing to do.
            return unsafe { self.writer.write(c, &command) };
        }
        let q = &*self.queue;
        if self.put - q.done.load(Ordering::Acquire) == ROOM {
            self.wake();
            while self.put - q.done.load(Ordering::Acquire) == ROOM {
                std::hint::spin_loop();
            }
        }
        // SAFETY: the slot is free, as the queue is not full, and only this one puts in.
        unsafe { (*q.list[self.put % ROOM].get()).write((c, command)) };
        self.put += 1;
        q.put.store(self.put, Ordering::Release);
        if self.put.is_multiple_of(BATCH) {
            self.wake();
        }
    }
    fn wake(&self) {
        // Either the thread sees the new commands before it sleeps, or this sees that it sleeps.
        fence(Ordering::SeqCst);
        if self.queue.asleep.load(Ordering::Relaxed) {
            self.thread.unpark();
        }
    }
    /// Returns when all is recorded.
    pub fn finish(&self) {
        if self.queue.done.load(Ordering::Acquire) == self.put {
            return;
        }
        self.wake();
        let mut n = 0u32;
        while self.queue.done.load(Ordering::Acquire) != self.put {
            n += 1;
            if n < 2000 {
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
    }
}

fn run(q: &Queue, w: &Writer) {
    let mut done = 0;
    loop {
        let mut n = 0;
        while q.put.load(Ordering::Acquire) == done {
            n += 1;
            if n < 100 {
                std::hint::spin_loop();
                continue;
            }
            q.asleep.store(true, Ordering::Relaxed);
            fence(Ordering::SeqCst);
            if q.put.load(Ordering::Acquire) == done {
                std::thread::park();
            }
            q.asleep.store(false, Ordering::Relaxed);
        }
        while q.put.load(Ordering::Acquire) != done {
            // SAFETY: the slot was filled before `put` passed it, and is not written again before `done` does.
            let (c, command) = unsafe { (*q.list[done % ROOM].get()).assume_init_ref() };
            // SAFETY: whoever put it in promised that it is valid here, and records nothing itself until `finish`.
            unsafe { w.write(*c, command) };
            done += 1;
            q.done.store(done, Ordering::Release);
        }
    }
}

impl Writer {
    /// # Safety
    /// See [`Recorder::put`].
    unsafe fn write(&self, c: vk::CommandBuffer, command: &Command) {
        let d = &self.device;
        // SAFETY: as the caller promises.
        unsafe {
            match command {
                Command::Draw(x) => self.draw(c, x),
                Command::Dynamic(new, old) => new.set(d, c, old.as_ref()),
                Command::Barrier(image, aspect, old, new) => crate::barrier_in(d, c, *image, *aspect, *old, *new),
                Command::Copy(from, to, region) => {
                    use vk::ImageLayout as L;
                    d.cmd_copy_image(c, *from, L::TRANSFER_SRC_OPTIMAL, *to, L::TRANSFER_DST_OPTIMAL, &[*region])
                }
                Command::Deepen(x) => self.deepen(c, x),
                Command::Begin([width, height], colors, depth) => {
                    let of = |a: &Attachment| {
                        let info = vk::RenderingAttachmentInfo::default().image_view(a.view).image_layout(a.layout);
                        info.load_op(a.load)
                    };
                    let list: Few<vk::RenderingAttachmentInfo, 4> = colors.iter().map(of).collect();
                    let far = vk::ClearDepthStencilValue { depth: 1.0, stencil: 0 };
                    let depth = depth.as_ref().map(|a| of(a).clear_value(vk::ClearValue { depth_stencil: far }));
                    let extent = vk::Extent2D { width: *width, height: *height };
                    let area = vk::Rect2D { extent, ..Default::default() };
                    let mut info =
                        vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&list);
                    if let Some(a) = &depth {
                        info = info.depth_attachment(a).stencil_attachment(a);
                    }
                    d.cmd_begin_rendering(c, &info)
                }
                Command::End => d.cmd_end_rendering(c),
                Command::BeginQuery(pool, n) => d.cmd_begin_query(c, *pool, *n, vk::QueryControlFlags::PRECISE),
                Command::EndQuery(pool, n) => d.cmd_end_query(c, *pool, *n),
                Command::Clear(parts, rect) => d.cmd_clear_attachments(c, parts, &[*rect]),
            }
        }
    }

    /// The colours are ready to be read, and the depth to be drawn into. Leaves every dynamic state and the pipeline
    /// changed.
    unsafe fn deepen(&self, c: vk::CommandBuffer, x: &Deepen) {
        let (read, write) =
            (vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
        let to = vk::RenderingAttachmentInfo::default().image_view(x.depth).image_layout(write);
        let to = to.load_op(if x.clear { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD });
        let far = vk::ClearDepthStencilValue { depth: 1.0, stencil: 0 };
        let to = to.clear_value(vk::ClearValue { depth_stencil: far });
        let extent = vk::Extent2D { width: x.size[0], height: x.size[1] };
        let area = vk::Rect2D { extent, ..Default::default() };
        let info = vk::RenderingInfo::default().render_area(area).layer_count(1);
        let info = info.depth_attachment(&to).stencil_attachment(&to);
        let image = [vk::DescriptorImageInfo::default().image_view(x.source).sampler(x.sampler).image_layout(read)];
        let kind = vk::DescriptorType::COMBINED_IMAGE_SAMPLER;
        let unit = [vk::WriteDescriptorSet::default().dst_binding(8).descriptor_type(kind).image_info(&image)];
        let (w, h) = (x.size[0] as f32, x.size[1] as f32);
        let view = vk::Viewport { width: w, height: h, max_depth: 1.0, ..Default::default() };
        let point = vk::PipelineBindPoint::GRAPHICS;
        let both = vk::StencilFaceFlags::FRONT_AND_BACK;
        let keep = vk::StencilOp::KEEP;
        let d = &self.device;
        // SAFETY: no pass is open, both images are in the named layouts and at least as big as the area, and every
        // dynamic state is set.
        unsafe {
            d.cmd_begin_rendering(c, &info);
            d.cmd_bind_pipeline(c, point, x.pipeline);
            d.cmd_set_viewport(c, 0, &[view]);
            d.cmd_set_scissor(c, 0, &[area]);
            d.cmd_set_cull_mode(c, vk::CullModeFlags::NONE);
            d.cmd_set_front_face(c, vk::FrontFace::CLOCKWISE);
            d.cmd_set_depth_test_enable(c, true);
            d.cmd_set_depth_write_enable(c, true);
            d.cmd_set_depth_compare_op(c, vk::CompareOp::ALWAYS);
            d.cmd_set_depth_bias_enable(c, false);
            d.cmd_set_depth_bias(c, 0.0, 0.0, 0.0);
            d.cmd_set_blend_constants(c, &[0.0; 4]);
            d.cmd_set_stencil_test_enable(c, false);
            d.cmd_set_stencil_op(c, both, keep, keep, keep, vk::CompareOp::ALWAYS);
            d.cmd_set_stencil_reference(c, both, 0);
            d.cmd_set_stencil_compare_mask(c, both, 0);
            d.cmd_set_stencil_write_mask(c, both, 0);
            self.push.cmd_push_descriptor_set(c, point, self.layout, 0, &unit);
            d.cmd_draw(c, 3, 1, 0, 0);
            d.cmd_end_rendering(c);
        }
    }

    unsafe fn draw(&self, c: vk::CommandBuffer, x: &Draw) {
        let buffers = x.buffers.map(|(b, at, len)| [vk::DescriptorBufferInfo { buffer: b, offset: at, range: len }]);
        let mut images = [[vk::DescriptorImageInfo::default()]; 16];
        for (to, (_, view, sampler, layout)) in images.iter_mut().zip(x.images.iter()) {
            to[0] = vk::DescriptorImageInfo { sampler: *sampler, image_view: *view, image_layout: *layout };
        }
        let mut writes = Few::<vk::WriteDescriptorSet, 22>::default();
        for (n, b) in buffers.iter().enumerate() {
            let kind = if n == 0 { vk::DescriptorType::STORAGE_BUFFER } else { vk::DescriptorType::UNIFORM_BUFFER };
            writes.push(vk::WriteDescriptorSet::default().dst_binding(n as u32).descriptor_type(kind).buffer_info(b));
        }
        for (i, (n, ..)) in images.iter().zip(x.images.iter()) {
            let kind = vk::DescriptorType::COMBINED_IMAGE_SAMPLER;
            writes.push(vk::WriteDescriptorSet::default().dst_binding(8 + n).descriptor_type(kind).image_info(i));
        }
        let point = vk::PipelineBindPoint::GRAPHICS;
        // SAFETY: as the caller of `write` promises: a pass is open that the pipeline fits, and all buffers and views
        // live until the frame ends.
        unsafe {
            self.push.cmd_push_descriptor_set(c, point, self.layout, 0, &writes);
            if let Some(p) = x.pipeline {
                self.device.cmd_bind_pipeline(c, point, p);
            }
            if let Some(shape) = x.shape {
                shape.draw(&self.device, c, x.ring);
            }
        }
    }
}
