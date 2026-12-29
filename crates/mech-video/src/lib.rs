//! The graphics chip's drawing, on Vulkan.
//!
//! The command processor owns a [`State`] and calls [`Renderer`] for everything that makes pixels. Vertices, constants
//! and textures are copied when a command is processed, so the program may change its memory as soon as the chip says
//! that it is done with it.

mod count;
pub mod fragment;
mod fsr;
mod gpu;
pub mod kept;
mod late;
mod mirror;
mod panel;
mod picture;
mod pipeline;
pub mod quick;
mod recipe;
pub mod record;
mod scale;
pub mod shader;
mod swap;
mod target;
pub mod texture;
mod transfer;
pub mod vertex;

pub use fsr::{set_upscaling, upscaling};
pub use gpu::{Card, Window, cards, faster_than_screen, prefer, window_size};
pub use panel::{Panel, show_panel};
pub use picture::{ask_picture, ask_record};
pub use scale::{Quality, quality, set_quality};
pub use swap::{Swap, swap_texture};
pub use target::COPIES_LAST;
pub use transfer::{Area, Blit};

use anyhow::{Context, Result, bail};
use ash::vk;
use gpu::{Buffer, Gpu, Image, Next, Swapchain};
use pipeline::Pipelines;
use quick::Map;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use target::Surfaces;
use texture::{Description, Shape, digest, mapping};

/// Registers and program memory, as the command stream left them.
pub struct State {
    /// By method address divided by 4.
    pub r: Box<[u32; 0x4000]>,
    pub program: Box<[[u32; 4]; 512]>,
    pub constants: Box<[[u32; 4]; 512]>,
    /// Values of attributes that have no array.
    pub attributes: [[f32; 4]; 16],
    /// Counted up when the two memories change.
    pub program_version: u64,
    /// Counts changes of the first [`vertex::CHANGING`] constants and of the others.
    pub constants_version: [u64; 2],
}
impl State {
    pub fn get(&self, method: u32) -> u32 {
        self.r[method as usize / 4]
    }
    fn float(&self, method: u32) -> f32 {
        f32::from_bits(self.get(method))
    }
}
/// What the chip starts with where that is not zero. Programs rely on these: many never choose which side of a triangle
/// is its front, or which part of a target a clear covers.
const INITIAL: [(u32, u32); 45] = [
    (0x2b8, 0x1000_0000), // window clip: all
    (0x2bc, 0x1000_0000),
    (0x308, 0x207), // alpha test: always
    (0x314, 0x1_0001),
    (0x318, 0),
    (0x320, 0x8006_8006),
    (0x324, 0x0101_0101), // all channels are written
    (0x32c, 0xff),
    (0x330, 0x207),
    (0x338, 0xff),
    (0x33c, 0x1e00),
    (0x340, 0x1e00),
    (0x344, 0x1e00),
    (0x34c, 0xff),
    (0x350, 0x207),
    (0x358, 0xff),
    (0x35c, 0x1e00),
    (0x360, 0x1e00),
    (0x364, 0x1e00),
    (0x368, 0x1d01), // smooth shading
    (0x378, 0x1503),
    (0x398, 0x3f80_0000), // depth bounds: up to 1
    (0x3b8, 1 << 3),      // lines are one pixel wide
    (0x8c0, 0x1000_0000), // scissor: all
    (0x8c4, 0x1000_0000),
    (0x8cc, 0x800),
    (0x8d0, 0x3f80_0000),
    (0xa00, 0x1000_0000), // viewport: all
    (0xa04, 0x1000_0000),
    (0xa20, 0x4500_0000),
    (0xa24, 0x4500_0000),
    (0xa28, 0x3f00_0000),
    (0xa30, 0x4500_0000),
    (0xa34, 0x4500_0000),
    (0xa38, 0x3f00_0000),
    (0xa6c, 0x201), // depth test: less
    (0xa70, 1),
    (0x1828, 0x1b02), // filled triangles
    (0x182c, 0x1b02),
    (0x1830, 0x405), // the back is culled, and the front is counterclockwise
    (0x1834, 0x901),
    (0x1d98, 0x1000_0000), // clears cover all
    (0x1d9c, 0x1000_0000),
    (0x1db0, 0xffff_ffff),
    (0x1ee0, 0x3f80_0000), // points are one pixel big
];

impl Default for State {
    fn default() -> State {
        let mut r: Box<[u32; 0x4000]> = vec![0; 0x4000].try_into().unwrap();
        for (method, value) in INITIAL {
            r[method as usize / 4] = value;
        }
        State {
            r,
            program: vec![[0; 4]; 512].try_into().unwrap(),
            constants: vec![[0; 4]; 512].try_into().unwrap(),
            attributes: [[0.0, 0.0, 0.0, 1.0]; 16],
            program_version: 1,
            constants_version: [1; 2],
        }
    }
}

/// Where the time of the thread that draws goes, in nanoseconds, if anybody wants to know.
pub static TIMES: [std::sync::atomic::AtomicU64; 12] = [const { std::sync::atomic::AtomicU64::new(0) }; 12];
pub const TIME_NAMES: [&str; 12] = [
    "program",
    "textures",
    "vertices",
    "upload",
    "constants",
    "pipeline",
    "pass",
    "commands",
    "submit",
    "gpu wait",
    "recorder",
    "window",
];
static TIMED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("MECH_STATS").is_some());
/// Work that most draws do not need: how often, nanoseconds, and bytes.
pub static NEW: [[std::sync::atomic::AtomicU64; 3]; 10] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; 10];
pub const NEW_NAMES: [&str; 10] = [
    "new shaders",
    "new pipelines",
    "new textures",
    "textures asked about",
    "textures compared",
    "texture units looked up",
    "blocks of vertices copied",
    "waits for new pipelines",
    "copies of targets",
    "targets copied to memory",
];
pub(crate) fn new_work(kind: usize, since: std::time::Instant, bytes: u64) {
    for (a, v) in NEW[kind].iter().zip([1, since.elapsed().as_nanos() as u64, bytes]) {
        a.fetch_add(v, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Counts the time between its calls. There are eight for each draw, so asking the system would show in what is measured.
pub(crate) struct Clock(Option<u64>);
/// The processor's own clock, which runs at the same speed on all cores and at all times.
fn ticks() -> u64 {
    // SAFETY: every x86-64 processor has this instruction, and it only reads.
    unsafe { std::arch::x86_64::_rdtsc() }
}
static NANOSECONDS_PER_TICK: std::sync::LazyLock<f64> = std::sync::LazyLock::new(|| {
    let (start, first) = (std::time::Instant::now(), ticks());
    std::thread::sleep(std::time::Duration::from_millis(20));
    let last = ticks();
    start.elapsed().as_nanos() as f64 / (last - first) as f64
});
impl Clock {
    pub(crate) fn new() -> Clock {
        Clock(TIMED.then(ticks))
    }
    pub(crate) fn lap(&mut self, n: usize) {
        if let Some(last) = &mut self.0 {
            let now = ticks();
            let time = now.saturating_sub(*last) as f64 * *NANOSECONDS_PER_TICK;
            TIMES[n].fetch_add(time as u64, std::sync::atomic::Ordering::Relaxed);
            *last = now;
        }
    }
}

/// Guest memory: `main` memory or local memory, an offset, and a length.
pub type Fetch = fn(main: bool, offset: u32, len: u32) -> Option<&'static [u8]>;

/// A number that stays the same until something writes near this range, which [`Fetch`] has found. `None` if nobody knows.
pub type Version = fn(main: bool, offset: u32, len: u32) -> Option<u32>;

/// Writes guest memory. Only called where [`Fetch`] has found the same range.
pub type Store = fn(main: bool, offset: u32, data: &[u8]);

/// The vertices of one draw. Ranges are (first, count).
pub enum Vertices<'a> {
    Arrays(&'a [(u32, u32)]),
    Indexed(&'a [(u32, u32)]),
    /// Vertex data inside the command stream.
    Inline(&'a [u32]),
}

pub(crate) const FRAMES: usize = 2;
const RING: u64 = 96 << 20;

struct Frame {
    /// For all but `before`, which is written while the recording thread writes the others.
    pool: vk::CommandPool,
    early_pool: vk::CommandPool,
    /// Uploads, which run before everything in `main`.
    before: vk::CommandBuffer,
    main: vk::CommandBuffer,
    /// What runs between `before` and `main`.
    parts: Vec<late::Part>,
    /// Command buffers for later.
    free: Vec<vk::CommandBuffer>,
    fence: vk::Fence,
    ready: vk::Semaphore,
    ring: Buffer,
    used: u64,
    submitted: bool,
    images: Vec<Image>,
    views: Vec<vk::ImageView>,
    buffers: Vec<Buffer>,
    query_pool: vk::QueryPool,
    /// What each query used so far belongs to: a count, and which part of it.
    queries: Vec<(u64, usize, f32)>,
}

struct Cached {
    image: Image,
    view: HashMap<u32, vk::ImageView>,
    digest: u64,
    /// What [`Version`] said when the digest was made.
    version: Option<u32>,
    /// Frame in which the contents were last compared, and last used.
    checked: u64,
}

pub struct Renderer {
    gpu: Gpu,
    counts: count::Counts,
    fetch: Fetch,
    version: Version,
    store: Store,
    frames: Vec<Frame>,
    /// Counts up; the frame in work is this modulo [`FRAMES`].
    frame: u64,
    recording: bool,
    window: Option<Swapchain>,
    has_window: bool,
    pipelines: Pipelines,
    recorder: record::Recorder,
    surfaces: Surfaces,
    textures: Map<Description, Cached>,
    samplers: Map<[u32; 4], vk::Sampler>,
    /// Where this frame's copies of the two parts of the vertex constants are, which version, and which of them are there.
    constants: [Option<(u64, u64, (u32, u32))>; 2],
    /// Kept for its memory.
    indices: Vec<u32>,
    short_indices: Vec<u16>,
    kept: kept::Kept,
    /// Made when first needed. `Some(None)` if that was not possible.
    mirror: Option<Option<mirror::Mirror>>,
    pictures: Option<PathBuf>,
    picture_every: u64,
    recorded: Option<picture::Record>,
    /// The picture with a panel over it.
    composed: Option<Image>,
    swapped: swap::Swapped,
    /// Made when first needed. `Some(None)` if that was not possible.
    fsr: Option<Option<fsr::Fsr>>,
    fps_panel: Option<Panel>,
    fps_image: Option<Image>,
    fps_changed: bool,
    pub flips: u64,
    said: HashSet<String>,
}

pub(crate) fn align(n: u64, to: u64) -> u64 {
    n.next_multiple_of(to)
}

impl Renderer {
    pub fn new(window: Option<Window>, fetch: Fetch, store: Store, version: Version) -> Result<Renderer> {
        let gpu = Gpu::new(window.as_ref())?;
        eprintln!("drawing on {}", gpu.name);
        let mut frames = Vec::new();
        for _ in 0..FRAMES {
            use vk::BufferUsageFlags as U;
            let usage = U::STORAGE_BUFFER | U::UNIFORM_BUFFER | U::INDEX_BUFFER | U::TRANSFER_SRC;
            let ring = gpu.buffer(RING, usage, false)?;
            // SAFETY: plain creation calls on a live device.
            unsafe {
                let info = vk::CommandPoolCreateInfo::default().queue_family_index(gpu.family);
                let pools =
                    [gpu.device.create_command_pool(&info, None)?, gpu.device.create_command_pool(&info, None)?];
                let one = |pool| {
                    let info = vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1);
                    gpu.device.allocate_command_buffers(&info).map(|c| c[0])
                };
                frames.push(Frame {
                    pool: pools[0],
                    early_pool: pools[1],
                    before: one(pools[1])?,
                    main: one(pools[0])?,
                    parts: Vec::new(),
                    free: Vec::new(),
                    fence: gpu.device.create_fence(&vk::FenceCreateInfo::default(), None)?,
                    ready: gpu.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?,
                    ring,
                    used: 0,
                    submitted: false,
                    images: Vec::new(),
                    views: Vec::new(),
                    buffers: Vec::new(),
                    query_pool: gpu.device.create_query_pool(
                        &vk::QueryPoolCreateInfo::default()
                            .query_type(vk::QueryType::OCCLUSION)
                            .query_count(count::QUERIES),
                        None,
                    )?,
                    queries: Vec::new(),
                });
            }
        }
        let chain = Swapchain::new(&gpu, None)?;
        let every = std::env::var("MECH_SHOT_EVERY").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
        let pipelines = Pipelines::new(&gpu)?;
        Ok(Renderer {
            recorder: record::Recorder::new(&gpu, pipelines.layout)?,
            pipelines,
            gpu,
            fetch,
            version,
            store,
            frames,
            frame: 0,
            recording: false,
            window: chain,
            has_window: window.is_some(),
            surfaces: Surfaces::default(),
            textures: Map::default(),
            samplers: Map::default(),
            indices: Vec::new(),
            short_indices: Vec::new(),
            kept: Default::default(),
            mirror: None,
            constants: [None; 2],
            pictures: std::env::var_os("MECH_SHOT").map(PathBuf::from),
            picture_every: every,
            recorded: None,
            composed: None,
            swapped: Default::default(),
            fsr: None,
            fps_panel: None,
            fps_image: None,
            fps_changed: false,
            flips: 0,
            said: HashSet::new(),
            counts: Default::default(),
        })
    }

    /// Something is not drawn as it should be. Said once for each kind.
    pub fn note(&mut self, what: String) {
        if self.said.insert(what.clone()) {
            eprintln!("note: graphics: {what}");
        }
    }

    fn now(&mut self) -> &mut Frame {
        &mut self.frames[self.frame as usize % FRAMES]
    }

    /// The command buffer in work, to record there right now. Not to be kept: whatever draws, or begins or ends a pass,
    /// hands it back to the recording thread.
    fn main(&mut self) -> Result<vk::CommandBuffer> {
        let main = self.ready()?;
        self.recorder.finish();
        Ok(main)
    }
    /// Puts a command into the queue for the command buffer in work.
    fn later(&mut self, command: record::Command) {
        let main = self.now().main;
        // SAFETY: it is recording, as everyone calls `ready` first, and its pool is only used by `main` and what follows
        // from it, after waiting for the queue. Commands are given in the order that makes them valid.
        unsafe { self.recorder.put(main, command) };
    }

    /// Starts a frame if there is none, and gives its command buffer, which the recording thread may be writing.
    fn ready(&mut self) -> Result<vk::CommandBuffer> {
        if !self.recording {
            self.reclaim(self.frame as usize % FRAMES)?;
            let f = &mut self.frames[self.frame as usize % FRAMES];
            f.free.extend(f.parts.drain(..).map(|p| p.buffer));
            let info = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            // SAFETY: `reclaim` waited for the last use of this frame.
            unsafe {
                for pool in [f.pool, f.early_pool] {
                    self.gpu.device.reset_command_pool(pool, vk::CommandPoolResetFlags::empty())?;
                }
                self.gpu.device.begin_command_buffer(f.before, &info)?;
                self.gpu.device.begin_command_buffer(f.main, &info)?;
                self.gpu.device.cmd_reset_query_pool(f.before, f.query_pool, 0, count::QUERIES);
            }
            self.recording = true;
            self.constants = [None; 2];
        }
        Ok(self.now().main)
    }

    /// Waits for a frame and frees what only it used.
    fn reclaim(&mut self, n: usize) -> Result<()> {
        if self.frames[n].submitted {
            let mut clock = Clock::new();
            // SAFETY: the fence belongs to a frame that was handed to the chip.
            unsafe {
                self.gpu
                    .device
                    .wait_for_fences(&[self.frames[n].fence], true, u64::MAX)
                    .with_context(|| format!("waiting on fence {n}, frame {}, flip {}", self.frame, self.flips))?
            };
            clock.lap(9);
            self.collect_counts()?;
        }
        let f = &mut self.frames[n];
        f.queries.clear();
        // SAFETY: after the wait nothing on the GPU uses the frame's objects.
        unsafe {
            if f.submitted {
                self.gpu.device.reset_fences(&[f.fence])?;
                f.submitted = false;
            }
            f.used = 0;
            for v in f.views.drain(..) {
                self.gpu.device.destroy_image_view(v, None);
            }
            for b in f.buffers.drain(..) {
                self.gpu.free_buffer(&b);
            }
            for i in std::mem::take(&mut f.images) {
                self.gpu.free_image(&i);
            }
        }
        Ok(())
    }

    /// Hands the work so far to the GPU and moves to the next frame.
    fn submit(&mut self, show: Option<(vk::Semaphore, vk::Semaphore)>) -> Result<()> {
        self.end_pass();
        if !self.recording {
            return Ok(());
        }
        let mut clock = Clock::new();
        self.recorder.finish();
        self.finish_late()?;
        clock.lap(10);
        let f = &mut self.frames[self.frame as usize % FRAMES];
        // SAFETY: both buffers are recording, and the fence is unsignalled.
        unsafe {
            let d = &self.gpu.device;
            let all = vk::PipelineStageFlags2::ALL_COMMANDS;
            let sync = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                .dst_stage_mask(all)
                .dst_access_mask(vk::AccessFlags2::MEMORY_READ)];
            d.cmd_pipeline_barrier2(f.before, &vk::DependencyInfo::default().memory_barriers(&sync));
            d.end_command_buffer(f.before)?;
            d.end_command_buffer(f.main)?;
            let all_parts = std::iter::once(f.before).chain(f.parts.iter().map(|p| p.buffer)).chain([f.main]);
            let buffers: Vec<_> = all_parts.map(|c| vk::CommandBufferSubmitInfo::default().command_buffer(c)).collect();
            let point = |s| [vk::SemaphoreSubmitInfo::default().semaphore(s).stage_mask(all)];
            let (wait, signal) = show.map_or((None, None), |(w, s)| (Some(point(w)), Some(point(s))));
            let mut info = vk::SubmitInfo2::default().command_buffer_infos(&buffers);
            if let (Some(w), Some(s)) = (&wait, &signal) {
                info = info.wait_semaphore_infos(w).signal_semaphore_infos(s);
            }
            d.queue_submit2(self.gpu.queue, &[info], f.fence).with_context(|| {
                format!(
                    "submitting frame {}, flip {}, {} buffers, presenting {}",
                    self.frame,
                    self.flips,
                    buffers.len(),
                    show.is_some()
                )
            })?;
        }
        clock.lap(8);
        f.submitted = true;
        self.recording = false;
        self.frame += 1;
        Ok(())
    }

    /// Room in the frame's upload memory: position, and where to write.
    fn room(&mut self, size: u64, to: u64) -> Result<(u64, *mut u8)> {
        self.ready()?;
        let f = self.now();
        let at = align(f.used, to);
        if at + size > f.ring.size {
            if size > f.ring.size {
                bail!("one draw needs {size} bytes");
            }
            // More than one frame's worth of data: start over in the next buffer.
            self.submit(None)?;
            self.ready()?;
            let f = self.now();
            f.used = size;
            return Ok((0, f.ring.mapped));
        }
        f.used = at + size;
        // SAFETY: inside the mapping, as checked above.
        Ok((at, unsafe { f.ring.mapped.add(at as usize) }))
    }
    fn upload(&mut self, data: &[u8], to: u64) -> Result<u64> {
        let (at, p) = self.room(data.len() as u64, to)?;
        // SAFETY: `room` gave that many bytes, which nothing else uses.
        unsafe { p.copy_from_nonoverlapping(data.as_ptr(), data.len()) };
        Ok(at)
    }

    // Textures --------------------------------------------------------------------------------------------------------

    fn retire(&mut self, c: Cached) {
        let f = self.now();
        f.images.push(c.image);
        f.views.extend(c.view.into_values());
    }

    /// Makes the texture's contents current. False if it cannot be read.
    fn load(&mut self, t: &Description) -> Result<bool> {
        let frame = self.frame;
        let ready = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        if self.textures.get(t).is_some_and(|c| c.image.layout != ready) {
            // It was shown on the screen.
            self.end_pass();
            let main = self.main()?;
            let i = &mut self.textures.get_mut(t).unwrap().image;
            barrier(&self.gpu, main, i.image, i.aspect, i.layout, ready);
            i.layout = ready;
        }
        if self.textures.get(t).is_some_and(|c| c.checked == frame) {
            return Ok(true);
        }
        let (Some(bytes), Some((format, _))) = (t.bytes(), t.host()) else {
            self.note(format!("texture format {:#x}", t.format));
            return Ok(false);
        };
        let Some(data) = (self.fetch)(t.place >> 31 != 0, t.place & 0x7fff_ffff, bytes) else {
            self.note(format!("texture outside of memory: {t:x?}"));
            return Ok(false);
        };
        // Asked before reading, so that a write during the reading counts as a later one.
        let start = std::time::Instant::now();
        let version = (self.version)(t.place >> 31 != 0, t.place & 0x7fff_ffff, bytes);
        new_work(3, start, bytes as u64);
        if let Some(c) = self.textures.get_mut(t)
            && version.is_some()
            && c.version == version
        {
            c.checked = frame;
            return Ok(true);
        }
        let start = std::time::Instant::now();
        let new = digest(data);
        new_work(4, start, bytes as u64);
        if let Some(c) = self.textures.get_mut(t)
            && c.digest == new
        {
            (c.checked, c.version) = (frame, version);
            return Ok(true);
        }
        let start = std::time::Instant::now();
        let instead = swap::instead(new).filter(|_| t.shape == Shape::Flat);
        let other = instead.is_some();
        let Some(levels) = instead.map(|l| vec![l]).or_else(|| t.decode(data)) else { return Ok(false) };
        self.ready()?;
        if let Some(old) = self.textures.remove(t) {
            self.retire(old);
        }
        let kind = if t.shape == Shape::Volume { vk::ImageType::TYPE_3D } else { vk::ImageType::TYPE_2D };
        let usage =
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC;
        let format = if other { vk::Format::R8G8B8A8_UNORM } else { format };
        let (size, count) = if other { (levels[0].size, 1) } else { ([t.width, t.height, t.depth], t.levels) };
        let mut image = self.gpu.image(kind, format, size, count, t.shape == Shape::Cube, usage)?;

        let total: u64 = levels.iter().map(|l| align(l.data.len() as u64, 16)).sum();
        // Big textures get memory of their own, so that they do not crowd out the frame's vertices.
        let (source, base, to) = if total > RING / 8 {
            let b = self.gpu.buffer(total, vk::BufferUsageFlags::TRANSFER_SRC, false)?;
            let r = (b.buffer, 0, b.mapped);
            self.now().buffers.push(b);
            r
        } else {
            let (at, p) = self.room(total, 16)?;
            (self.now().ring.buffer, at, p)
        };
        let mut at = 0u64;
        let mut copies = Vec::new();
        for l in &levels {
            // SAFETY: the levels' sizes add up to `total`.
            unsafe { to.add(at as usize).copy_from_nonoverlapping(l.data.as_ptr(), l.data.len()) };
            let layers = vk::ImageSubresourceLayers::default()
                .aspect_mask(image.aspect)
                .mip_level(l.level)
                .base_array_layer(l.face)
                .layer_count(1);
            let extent = vk::Extent3D { width: l.size[0], height: l.size[1], depth: l.size[2] };
            copies.push(
                vk::BufferImageCopy::default().buffer_offset(base + at).image_subresource(layers).image_extent(extent),
            );
            at += align(l.data.len() as u64, 16);
        }
        let before = self.now().before;
        self.change(before, &mut image, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        // SAFETY: the copies stay inside the buffer and the image.
        unsafe {
            let layout = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
            self.gpu.device.cmd_copy_buffer_to_image(before, source, image.image, layout, &copies);
        }
        self.change(before, &mut image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        self.textures.insert(*t, Cached { image, view: HashMap::new(), digest: new, version, checked: frame });
        new_work(2, start, bytes as u64);
        Ok(true)
    }

    /// The texture's image as a unit with this remap sees it.
    fn view(&mut self, t: &Description, remap: u32) -> Result<vk::ImageView> {
        let c = self.textures.get_mut(t).unwrap();
        if let Some(v) = c.view.get(&remap) {
            return Ok(*v);
        }
        let kind = match t.shape {
            Shape::Flat => vk::ImageViewType::TYPE_2D,
            Shape::Volume => vk::ImageViewType::TYPE_3D,
            Shape::Cube => vk::ImageViewType::CUBE,
        };
        // Shaders put the channels of depth together themselves.
        let map = if t.is_depth() { Default::default() } else { mapping(remap, t.host().unwrap().1) };
        let v = view(&self.gpu, &c.image, kind, map, c.image.aspect)?;
        c.view.insert(remap, v);
        Ok(v)
    }

    /// `r` are the unit's registers; `depth` asks for a comparison instead of a value.
    fn sampler(&mut self, r: &[u32; 8], levels: u32, depth: bool) -> Result<vk::Sampler> {
        let (address, control, filter) = (r[2], r[3], r[5]);
        let compare = if depth { address >> 28 & 7 | 8 } else { 0 };
        let key = [address & 0x000f_0f0f | compare << 28, control & 0x7fff_ffff, filter & 0x0707_1fff, border(r[7])];
        if let Some(s) = self.samplers.get(&key) {
            return Ok(*s);
        }
        use vk::SamplerAddressMode as A;
        let wrap = |v: u32| match v & 15 {
            1 => A::REPEAT,
            2 => A::MIRRORED_REPEAT,
            4 => A::CLAMP_TO_BORDER,
            _ => A::CLAMP_TO_EDGE,
        };
        let linear = |on: bool| if on { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        let min = filter >> 16 & 7;
        let mips = matches!(min, 3..=6) && levels > 1;
        let lod = |v: u32| (v & 0xfff) as f32 / 256.0;
        // Signed, 8 bits behind the point.
        let bias = ((filter & 0x1fff) << 19) as i32 as f32 / (1 << 19) as f32 / 256.0;
        let aniso: f32 = [1.0, 2.0, 4.0, 6.0, 8.0, 10.0, 12.0, 16.0][(control >> 4 & 7) as usize];
        let least = quality().anisotropy as f32;
        let aniso = if mips && matches!(min, 4 | 6) { aniso.max(least) } else { aniso };
        let compares = [
            vk::CompareOp::NEVER,
            // The chip compares the texture with the coordinate; Vulkan the other way round.
            vk::CompareOp::GREATER,
            vk::CompareOp::EQUAL,
            vk::CompareOp::GREATER_OR_EQUAL,
            vk::CompareOp::LESS,
            vk::CompareOp::NOT_EQUAL,
            vk::CompareOp::LESS_OR_EQUAL,
            vk::CompareOp::ALWAYS,
        ];
        let info = vk::SamplerCreateInfo::default()
            .min_filter(linear(matches!(min, 2 | 4 | 6 | 7)))
            .mag_filter(linear(filter >> 24 & 7 != 1))
            .mipmap_mode(if min >= 5 { vk::SamplerMipmapMode::LINEAR } else { vk::SamplerMipmapMode::NEAREST })
            .address_mode_u(wrap(address))
            .address_mode_v(wrap(address >> 8))
            .address_mode_w(wrap(address >> 16))
            .mip_lod_bias(bias.clamp(-15.0, 15.0))
            .min_lod(if mips { lod(control >> 19) } else { 0.0 })
            .max_lod(if mips { lod(control >> 7) } else { 0.0 })
            .anisotropy_enable(aniso > 1.0 && mips)
            .max_anisotropy(f32::min(aniso, self.gpu.anisotropy))
            .compare_enable(depth)
            .compare_op(compares[(compare & 7) as usize])
            .border_color(match border(r[7]) {
                0 => vk::BorderColor::FLOAT_TRANSPARENT_BLACK,
                1 => vk::BorderColor::FLOAT_OPAQUE_BLACK,
                _ => vk::BorderColor::FLOAT_OPAQUE_WHITE,
            });
        // SAFETY: a plain creation call. There are few distinct samplers, so they stay.
        let s = unsafe { self.gpu.device.create_sampler(&info, None)? };
        self.samplers.insert(key, s);
        Ok(s)
    }

    // The window ------------------------------------------------------------------------------------------------------

    /// Shows a buffer of 32-bit colours in local memory.
    pub fn flip(&mut self, offset: u32, pitch: u32, width: u32, height: u32) -> Result<()> {
        self.flips += 1;
        self.collect_counts()?;
        self.main()?;
        self.end_pass();
        let source = self.shown(offset, pitch, width, height)?;
        if let Some((image, size)) = source {
            let image = self.with_panel(image, size)?;
            self.picture(image, size)?;
            self.show(image, size)?;
        }
        if self.recording {
            self.submit(None)?;
        }
        self.forget_old();
        self.follow_swaps()?;
        self.take_prepared();
        self.turn_record()
    }

    /// Shows a panel as the whole picture, before the program has one.
    pub fn still(&mut self, p: &Panel) -> Result<()> {
        self.flips += 1;
        // Before anything is recorded, since it may start a new command buffer.
        let at = self.upload(p.bytes(), 16)?;
        let usage = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
        if self.composed.as_ref().is_none_or(|i| i.size[..2] != p.size) {
            let size = [p.size[0], p.size[1], 1];
            let new = self.gpu.image(vk::ImageType::TYPE_2D, vk::Format::B8G8R8A8_UNORM, size, 1, false, usage)?;
            if let Some(old) = self.composed.replace(new) {
                self.now().images.push(old);
            }
        }
        let main = self.main()?;
        let ring = self.now().ring.buffer;
        let to = self.composed.as_mut().unwrap();
        let (from_l, to_l) = (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        let whole = vk::BufferImageCopy::default()
            .buffer_offset(at)
            .image_subresource(layers)
            .image_extent(vk::Extent3D { width: p.size[0], height: p.size[1], depth: 1 });
        barrier(&self.gpu, main, to.image, to.aspect, vk::ImageLayout::UNDEFINED, to_l);
        // SAFETY: the image is in the named layout and as large as the panel, and the buffer holds the pixels.
        unsafe { self.gpu.device.cmd_copy_buffer_to_image(main, ring, to.image, to_l, &[whole]) };
        barrier(&self.gpu, main, to.image, to.aspect, to_l, from_l);
        to.layout = from_l;
        let image = to.image;
        self.picture(image, p.size)?;
        self.show(image, p.size)?;
        if self.recording {
            self.submit(None)?;
        }
        Ok(())
    }

    fn show(&mut self, image: vk::Image, size: [u32; 2]) -> Result<()> {
        if !self.has_window {
            return Ok(());
        }
        if self.window.is_none() {
            self.window = Swapchain::new(&self.gpu, None)?;
        } else if self.window.as_ref().is_some_and(|w| !w.fits()) {
            self.remake()?;
        }
        self.prepare_fps_image()?;
        let ready = self.now().ready;
        let mut clock = Clock::new();
        let next = match &self.window {
            Some(w) => w.acquire(ready)?,
            None => return Ok(()),
        };
        clock.lap(11);
        let n = match next {
            Next::Image(n) => n,
            Next::Busy => return Ok(()),
            Next::Changed => return self.remake(),
        };
        let w = self.window.as_ref().unwrap();
        let (to, extent, done) = (w.images[n as usize], w.extent, w.done[n as usize]);
        // As large as fits, with the picture's own proportions.
        let k = (extent.width as f32 / size[0] as f32).min(extent.height as f32 / size[1] as f32);
        let (sw, sh) = ((size[0] as f32 * k) as i32, (size[1] as f32 * k) as i32);
        let (image, size) = self.larger(image, size, [sw as u32, sh as u32])?;
        let main = self.main()?;
        let (x, y) = ((extent.width as i32 - sw) / 2, (extent.height as i32 - sh) / 2);
        let whole =
            vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        let corner = |x, y, z| vk::Offset3D { x, y, z };
        let blit = vk::ImageBlit::default()
            .src_subresource(layers)
            .src_offsets([corner(0, 0, 0), corner(size[0] as i32, size[1] as i32, 1)])
            .dst_subresource(layers)
            .dst_offsets([corner(x, y, 0), corner(x + sw, y + sh, 1)]);
        let (from_l, to_l) = (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        barrier(&self.gpu, main, to, vk::ImageAspectFlags::COLOR, vk::ImageLayout::UNDEFINED, to_l);
        // SAFETY: both images are in the named layouts, and the rectangles are inside them.
        unsafe {
            let d = &self.gpu.device;
            d.cmd_clear_color_image(main, to, to_l, &vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 1.0] }, &[whole]);
            barrier(&self.gpu, main, to, vk::ImageAspectFlags::COLOR, to_l, to_l);
            d.cmd_blit_image(main, image, from_l, to, to_l, &[blit], vk::Filter::LINEAR);
        }
        self.draw_fps_image(main, to, [x, y], [sw as u32, sh as u32]);
        barrier(&self.gpu, main, to, vk::ImageAspectFlags::COLOR, to_l, vk::ImageLayout::PRESENT_SRC_KHR);
        self.submit(Some((ready, done)))?;
        let mut clock = Clock::new();
        let fits = self.window.as_ref().unwrap().present(&self.gpu, n)?;
        clock.lap(11);
        if !fits {
            self.remake()?;
        }
        Ok(())
    }
    /// The picture as large as it is shown, if the player wants that done well. It lies ready to be copied, as before.
    fn larger(&mut self, image: vk::Image, size: [u32; 2], to: [u32; 2]) -> Result<(vk::Image, [u32; 2])> {
        if !fsr::wanted(size, to) {
            return Ok((image, size));
        }
        if self.fsr.is_none() {
            let made = fsr::Fsr::new(&self.gpu);
            self.fsr = Some(made.map_err(|e| eprintln!("note: pictures are made larger the plain way: {e:#}")).ok());
        }
        let Some(Some(f)) = &mut self.fsr else { return Ok((image, size)) };
        if let Some((images, views)) = f.prepare(&mut self.gpu, [size, to])? {
            let now = self.now();
            now.images.extend(images);
            now.views.extend(views);
        }
        let main = self.main()?;
        let Some(Some(f)) = &self.fsr else { unreachable!("made above") };
        Ok((f.draw(&self.gpu, main, image), to))
    }
    fn remake(&mut self) -> Result<()> {
        // SAFETY: this thread owns the device's only queue.
        unsafe { self.gpu.device.device_wait_idle()? };
        self.window = Swapchain::new(&self.gpu, self.window.take())?;
        Ok(())
    }

    /// Frees textures that nothing has used for a while.
    fn forget_old(&mut self) {
        if !self.flips.is_multiple_of(64) {
            return;
        }
        let limit = self.frame.saturating_sub(600);
        let old: Vec<_> = self.textures.iter().filter(|(_, c)| c.checked < limit).map(|(k, _)| *k).collect();
        for k in old {
            let c = self.textures.remove(&k).unwrap();
            self.retire(c);
        }
    }
}

/// The nearest colour that Vulkan has for the area outside a texture.
fn border(argb: u32) -> u32 {
    if argb >> 24 < 128 {
        0
    } else if argb >> 8 & 0xff < 128 {
        1
    } else {
        2
    }
}

fn view(
    gpu: &Gpu,
    i: &Image,
    kind: vk::ImageViewType,
    map: vk::ComponentMapping,
    aspect: vk::ImageAspectFlags,
) -> Result<vk::ImageView> {
    let range = vk::ImageSubresourceRange::default().aspect_mask(aspect).level_count(i.levels).layer_count(i.layers);
    let info = vk::ImageViewCreateInfo::default()
        .image(i.image)
        .view_type(kind)
        .format(i.format)
        .components(map)
        .subresource_range(range);
    // SAFETY: the view matches how the image was made.
    Ok(unsafe { gpu.device.create_image_view(&info, None)? })
}

/// Everything before is finished and visible to everything after, with the image in its new layout.
fn barrier(
    gpu: &Gpu,
    c: vk::CommandBuffer,
    image: vk::Image,
    aspect: vk::ImageAspectFlags,
    from: vk::ImageLayout,
    to: vk::ImageLayout,
) {
    barrier_in(&gpu.device, c, image, aspect, from, to)
}
fn barrier_in(
    device: &ash::Device,
    c: vk::CommandBuffer,
    image: vk::Image,
    aspect: vk::ImageAspectFlags,
    from: vk::ImageLayout,
    to: vk::ImageLayout,
) {
    let all = vk::PipelineStageFlags2::ALL_COMMANDS;
    let range = vk::ImageSubresourceRange::default()
        .aspect_mask(aspect)
        .level_count(vk::REMAINING_MIP_LEVELS)
        .layer_count(vk::REMAINING_ARRAY_LAYERS);
    let b = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(all)
        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
        .dst_stage_mask(all)
        .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
        .old_layout(from)
        .new_layout(to)
        .image(image)
        .subresource_range(range)];
    // SAFETY: the command buffer is recording outside of a render pass.
    unsafe { device.cmd_pipeline_barrier2(c, &vk::DependencyInfo::default().image_memory_barriers(&b)) };
}
impl Renderer {
    fn change(&self, c: vk::CommandBuffer, i: &mut Image, to: vk::ImageLayout) {
        barrier(&self.gpu, c, i.image, i.aspect, i.layout, to);
        i.layout = to;
    }
}
