//! Draws whose pipeline is not made yet.
//!
//! Something that appears for the first time brings up to dozens of new pipelines in one picture, and the driver takes
//! 10 to 100 ms for each. So other threads make them, all at the same time, while drawing goes on. A draw that has to
//! wait keeps its place in the picture: it gets a command buffer of its own, with everything but the pipeline and the draw
//! itself, which follow just before the frame is handed to the chip. Nothing is left out or drawn later than it should be.

use crate::pipeline::{Fixed, make, module};
use crate::shader::Stage;
use crate::{Renderer, fragment, new_work, vertex};
use anyhow::Result;
use ash::vk;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// A program for the chip. Whoever needs it first translates it.
pub(crate) struct Module {
    pub number: u32,
    made: OnceLock<Result<vk::ShaderModule, String>>,
}
impl Module {
    pub fn new(number: u32) -> Arc<Module> {
        Arc::new(Module { number, made: OnceLock::new() })
    }
    pub fn ready(number: u32, module: vk::ShaderModule) -> Arc<Module> {
        Arc::new(Module { number, made: Ok(module).into() })
    }
    fn get(
        &self,
        device: &ash::Device,
        stage: Stage,
        text: impl FnOnce() -> Result<String, String>,
    ) -> Result<vk::ShaderModule, String> {
        let make = || {
            let start = Instant::now();
            let text = text()?;
            if let Some(folder) = std::env::var_os("MECH_SHADERS") {
                let name =
                    format!("{:04}.{}.wgsl", self.number, if matches!(stage, Stage::Vertex) { "v" } else { "f" });
                let _ = std::fs::write(std::path::Path::new(&folder).join(name), &text);
            }
            let m = module(device, &text, stage)?;
            new_work(0, start, text.len() as u64);
            Ok(m)
        };
        self.made.get_or_init(make).clone()
    }
}

/// A pipeline, or why there is none, as soon as that is known.
pub(crate) type Promise = Arc<OnceLock<Result<vk::Pipeline, String>>>;

/// What a thread needs to make one.
pub(crate) struct Order {
    pub vertex: (vertex::Key, u32, Arc<Module>),
    pub fragment: (fragment::Key, Arc<Module>),
    pub fixed: Fixed,
    pub to: Promise,
}

/// The threads that make pipelines.
pub(crate) struct Makers(Sender<Order>);
impl Makers {
    pub fn new(device: &ash::Device, cache: vk::PipelineCache, layout: vk::PipelineLayout) -> Result<Makers> {
        let (send, receive) = channel::<Order>();
        let receive = Arc::new(Mutex::new(receive));
        let threads = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(2, 8));
        for _ in 0..threads {
            let (device, receive) = (device.clone(), receive.clone());
            let run = move || {
                while let Some(o) = next(&receive) {
                    // Whoever waits for this must hear of it in any case.
                    let work = std::panic::AssertUnwindSafe(|| build(&device, cache, layout, &o));
                    let made = std::panic::catch_unwind(work).unwrap_or_else(|_| Err("translating it failed".into()));
                    let _ = o.to.set(made);
                }
            };
            std::thread::Builder::new().name("make pipelines".into()).spawn(run)?;
        }
        Ok(Makers(send))
    }
    pub fn order(&self, o: Order) {
        // The threads never end while this is there.
        let _ = self.0.send(o);
    }
}
fn next(orders: &Mutex<Receiver<Order>>) -> Option<Order> {
    orders.lock().unwrap().recv().ok()
}

fn build(
    device: &ash::Device,
    cache: vk::PipelineCache,
    layout: vk::PipelineLayout,
    o: &Order,
) -> Result<vk::Pipeline, String> {
    let (key, start, m) = &o.vertex;
    let v = m.get(device, Stage::Vertex, || vertex::translate(key, *start).map(|v| v.wgsl));
    let v = v.map_err(|e| format!("a vertex program is not drawn: {e}"))?;
    let (key, m) = &o.fragment;
    let f = m.get(device, Stage::Fragment, || fragment::translate(key).map(|f| f.wgsl));
    let f = f.map_err(|e| format!("a fragment program is not drawn: {e}"))?;
    let start = Instant::now();
    let made = make(device, cache, layout, &o.fixed, v, f).map_err(|e| format!("{e:#}"))?;
    new_work(1, start, 0);
    Ok(made)
}

/// The draw call itself.
#[derive(Clone, Copy)]
pub(crate) enum Shape {
    /// First and count.
    Direct(u32, u32),
    /// Position of the indices, how many, and what is added to each.
    Short(u64, u32, i32),
    Long(u64, u32),
    /// Like `Short`, but in a buffer of their own.
    Kept(vk::Buffer, u64, u32, i32),
}
impl Shape {
    /// # Safety
    /// A pass is open in `c`, with the pipeline, its state and its bindings set, and the indices are in `ring`.
    pub unsafe fn draw(self, d: &ash::Device, c: vk::CommandBuffer, ring: vk::Buffer) {
        // SAFETY: as the caller promises.
        unsafe {
            match self {
                Shape::Direct(first, count) => d.cmd_draw(c, count, 1, first, 0),
                Shape::Short(at, count, base) => {
                    d.cmd_bind_index_buffer(c, ring, at, vk::IndexType::UINT16);
                    d.cmd_draw_indexed(c, count, 1, 0, base, 0);
                }
                Shape::Kept(buffer, at, count, base) => {
                    d.cmd_bind_index_buffer(c, buffer, at, vk::IndexType::UINT16);
                    d.cmd_draw_indexed(c, count, 1, 0, base, 0);
                }
                Shape::Long(at, count) => {
                    d.cmd_bind_index_buffer(c, ring, at, vk::IndexType::UINT32);
                    d.cmd_draw_indexed(c, count, 1, 0, 0, 0);
                }
            }
        }
    }
}

struct Waiting {
    pipeline: Promise,
    shape: Shape,
    query: Option<u32>,
}
/// Commands of a frame that come before those in work.
pub(crate) struct Part {
    pub buffer: vk::CommandBuffer,
    /// This part is not complete: a pass is open in it, and everything is set but the pipeline.
    waiting: Option<Waiting>,
}

impl Renderer {
    /// The command buffer in work is complete. The commands from here on go to another one.
    pub(crate) fn begin_late(&mut self) -> Result<()> {
        self.ready()?;
        self.finish_pass()?;
        let main = self.main()?;
        // SAFETY: it is recording, and no pass or query is open in it.
        unsafe { self.gpu.device.end_command_buffer(main)? };
        self.next_part(None)
    }
    /// The commands since [`begin_late`](Self::begin_late), with a pass that is still open, wait for this pipeline.
    pub(crate) fn end_late(&mut self, pipeline: Promise, shape: Shape) -> Result<()> {
        let query = self.counts.leave_open();
        self.surfaces.pass = None;
        self.next_part(Some(Waiting { pipeline, shape, query }))
    }
    fn next_part(&mut self, waiting: Option<Waiting>) -> Result<()> {
        self.recorder.finish();
        let f = &mut self.frames[self.frame as usize % crate::FRAMES];
        let d = &self.gpu.device;
        // SAFETY: the buffers in `free` are not in use, and the pool is this thread's.
        let new = unsafe {
            let new = match f.free.pop() {
                Some(c) => c,
                None => {
                    let info = vk::CommandBufferAllocateInfo::default().command_pool(f.pool).command_buffer_count(1);
                    d.allocate_command_buffers(&info)?[0]
                }
            };
            let info = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            d.begin_command_buffer(new, &info)?;
            new
        };
        let buffer = std::mem::replace(&mut f.main, new);
        f.parts.push(Part { buffer, waiting });
        // The new buffer knows no state.
        self.pipelines.forget_state();
        Ok(())
    }

    /// Completes all parts of the frame in work.
    pub(crate) fn finish_late(&mut self) -> Result<()> {
        let f = &mut self.frames[self.frame as usize % crate::FRAMES];
        let mut parts = std::mem::take(&mut f.parts);
        let (ring, pool) = (f.ring.buffer, f.query_pool);
        for p in &mut parts {
            let Some(w) = p.waiting.take() else { continue };
            // Keep recording the delayed draws out of the wait counter. Most are ready by now.
            let result = w.pipeline.get().unwrap_or_else(|| {
                let start = Instant::now();
                let result = w.pipeline.wait();
                new_work(7, start, 0);
                result
            });
            match result {
                // SAFETY: `end_late` left the pass open, and set all else.
                Ok(pipeline) => unsafe {
                    self.gpu.device.cmd_bind_pipeline(p.buffer, vk::PipelineBindPoint::GRAPHICS, *pipeline);
                    w.shape.draw(&self.gpu.device, p.buffer, ring);
                },
                Err(e) => self.note(e.clone()),
            }
            // SAFETY: the query, if any, was begun in this pass, and the pass is open.
            unsafe {
                if let Some(n) = w.query {
                    self.gpu.device.cmd_end_query(p.buffer, pool, n);
                }
                self.gpu.device.cmd_end_rendering(p.buffer);
                self.gpu.device.end_command_buffer(p.buffer)?;
            }
        }
        self.now().parts = parts;
        self.pipelines.write_down();
        Ok(())
    }
}
