//! Drawing: from registers to pipelines, dynamic state and draw calls.

use crate::gpu::{Gpu, Image};
use crate::quick::{Code, Codes, Map};
use crate::recipe::{self, Made, Recipe};
use crate::shader::{Stage, compile};
use crate::target::{DEPTH, Targets};
use crate::texture::Description;
use crate::{Renderer, State, Vertices, barrier, fragment, vertex, view};
use anyhow::{Context, Result, anyhow};
use ash::vk;
use mech_cache::Log;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub(crate) struct Blend {
    pub on: bool,
    pub factors: [u32; 2],
    pub equation: u32,
    pub mask: u8,
}
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Fixed {
    pub vertex: u32,
    pub fragment: u32,
    pub topology: i32,
    pub clamp: bool,
    pub formats: [vk::Format; 4],
    pub count: u8,
    pub depth: bool,
    pub blend: [Blend; 4],
}

/// State that is set while recording. Kept to leave out what has not changed.
#[derive(Clone, PartialEq, Default, Debug)]
struct Dynamic {
    size: [u32; 2],
    scissor: [u32; 4],
    cull: u32,
    clockwise: bool,
    depth: (bool, bool, u32),
    bias: Option<[u32; 2]>,
    constants: u32,
    stencil: Option<[[u32; 7]; 2]>,
}

pub(crate) struct Pipelines {
    layout: vk::PipelineLayout,
    cache: vk::PipelineCache,
    vertex: Map<vertex::Key, Option<(u32, vk::ShaderModule)>>,
    fragment: Map<fragment::Key, Option<(u32, vk::ShaderModule)>>,
    all: Map<Fixed, vk::Pipeline>,
    dynamic: Dynamic,
    bound: Option<vk::Pipeline>,
    /// Frame that `dynamic` and `bound` belong to.
    frame: u64,
    /// The reachable part of the vertex program, for this version and start.
    program: Option<(u64, u32, Code, u16, (u32, u32))>,
    codes: Codes,
    /// Fragment programs by their place in guest memory.
    fragments: Map<u32, Program>,
    /// What each texture unit sampled last.
    units: [Option<Sampled>; 16],
    /// Stands in for units that are off.
    nothing: Option<(Image, vk::ImageView, vk::Sampler)>,
    modules: u32,
    /// Writes colours as the depth they stand for.
    deepen: Option<vk::Pipeline>,
    /// Where new pipelines are written down for the next start, and those that the last one asked for.
    log: Option<Log>,
    prepared: Option<Receiver<Made>>,
}

const DEEPEN_VERTEX: &str = "
@vertex fn main(@builtin(vertex_index) n: u32) -> @builtin(position) vec4f {
    return vec4f(f32(n & 1u) * 4.0 - 1.0, f32(n >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}";
/// The upper 24 bits are depth, in the order alpha, red, green. The stencil bits in blue are lost.
const DEEPEN_FRAGMENT: &str = "
@group(0) @binding(8) var t: texture_2d<f32>;
@group(0) @binding(24) var s: sampler;
@fragment fn main(@builtin(position) at: vec4f) -> @builtin(frag_depth) f32 {
    let c = round(textureSampleLevel(t, s, at.xy / vec2f(textureDimensions(t)), 0.0) * 255.0);
    return (c.a * 65536.0 + c.r * 256.0 + c.g) / 16777215.0;
}";

impl Pipelines {
    pub fn new(gpu: &Gpu) -> Result<Pipelines> {
        use vk::DescriptorType as T;
        let one = |n: u32, kind, stage| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(n)
                .descriptor_type(kind)
                .descriptor_count(1)
                .stage_flags(stage)
        };
        let (v, f) = (vk::ShaderStageFlags::VERTEX, vk::ShaderStageFlags::FRAGMENT);
        let mut bindings = vec![
            one(0, T::STORAGE_BUFFER, v),
            one(1, T::UNIFORM_BUFFER, v),
            one(2, T::UNIFORM_BUFFER, v),
            one(3, T::UNIFORM_BUFFER, f),
            one(4, T::UNIFORM_BUFFER, f),
        ];
        bindings.extend((8..24).map(|n| one(n, T::COMBINED_IMAGE_SAMPLER, f)));
        // SAFETY: plain creation calls.
        unsafe {
            let info = vk::DescriptorSetLayoutCreateInfo::default()
                .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
                .bindings(&bindings);
            let sets = [gpu.device.create_descriptor_set_layout(&info, None)?];
            let info = vk::PipelineLayoutCreateInfo::default().set_layouts(&sets);
            let layout = gpu.device.create_pipeline_layout(&info, None)?;
            Ok(Pipelines {
                layout,
                cache: gpu.device.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None)?,
                vertex: Map::default(),
                fragment: Map::default(),
                all: Map::default(),
                dynamic: Dynamic::default(),
                bound: None,
                frame: u64::MAX,
                program: None,
                nothing: None,
                modules: 0,
                deepen: None,
                codes: Codes::default(),
                fragments: Map::default(),
                units: [None; 16],
                log: None,
                prepared: None,
            })
        }
    }

    fn module(&mut self, gpu: &Gpu, wgsl: &str, stage: Stage) -> Result<(u32, vk::ShaderModule), String> {
        let start = std::time::Instant::now();
        self.modules += 1;
        if let Some(folder) = std::env::var_os("MECH_SHADERS") {
            let name = format!("{:04}.{}.wgsl", self.modules, if matches!(stage, Stage::Vertex) { "v" } else { "f" });
            let _ = std::fs::write(std::path::Path::new(&folder).join(name), wgsl);
        }
        let m = module(&gpu.device, wgsl, stage)?;
        crate::new_work(0, start, wgsl.len() as u64);
        Ok((self.modules, m))
    }

    /// Takes over what was made in the background, or `most` of it.
    fn take_prepared(&mut self, most: usize) {
        for _ in 0..most {
            match self.prepared.as_ref().map(|p| p.try_recv()) {
                Some(Ok(m)) => self.take(m),
                Some(Err(TryRecvError::Disconnected)) => return self.prepared = None,
                _ => return,
            }
        }
    }
    fn take(&mut self, m: Made) {
        let Recipe { mut vertex, mut fragment, mut fixed, .. } = m.recipe;
        // From here on programs are compared by number.
        vertex.code = self.codes.get(&vertex.code);
        fragment.code = self.codes.get(&fragment.code);
        let modules = &mut self.modules;
        let mut number = |module| {
            *modules += 1;
            Some((*modules, module))
        };
        // A module that is there already may be the same one, so the other stays, unused.
        let v = *self.vertex.entry(vertex).or_insert_with(|| number(m.vertex));
        let f = *self.fragment.entry(fragment).or_insert_with(|| number(m.fragment));
        if let (Some(v), Some(f)) = (v, f) {
            (fixed.vertex, fixed.fragment) = (v.0, f.0);
            self.all.entry(fixed).or_insert(m.pipeline);
        }
    }
}

pub(crate) fn module(device: &ash::Device, wgsl: &str, stage: Stage) -> Result<vk::ShaderModule, String> {
    let code = compile(wgsl, stage)?;
    let info = vk::ShaderModuleCreateInfo::default().code(&code);
    // SAFETY: naga validated the module it wrote.
    unsafe { device.create_shader_module(&info, None) }.map_err(|e| e.to_string())
}

fn factor(v: u32) -> vk::BlendFactor {
    use vk::BlendFactor as F;
    match v {
        0 => F::ZERO,
        1 => F::ONE,
        0x300 => F::SRC_COLOR,
        0x301 => F::ONE_MINUS_SRC_COLOR,
        0x302 => F::SRC_ALPHA,
        0x303 => F::ONE_MINUS_SRC_ALPHA,
        0x304 => F::DST_ALPHA,
        0x305 => F::ONE_MINUS_DST_ALPHA,
        0x306 => F::DST_COLOR,
        0x307 => F::ONE_MINUS_DST_COLOR,
        0x308 => F::SRC_ALPHA_SATURATE,
        0x8001 => F::CONSTANT_COLOR,
        0x8002 => F::ONE_MINUS_CONSTANT_COLOR,
        0x8003 => F::CONSTANT_ALPHA,
        0x8004 => F::ONE_MINUS_CONSTANT_ALPHA,
        _ => F::ONE,
    }
}
fn equation(v: u32) -> vk::BlendOp {
    match v {
        0x8007 => vk::BlendOp::MIN,
        0x8008 => vk::BlendOp::MAX,
        0x800a | 0xf005 => vk::BlendOp::SUBTRACT,
        0x800b | 0xf007 => vk::BlendOp::REVERSE_SUBTRACT,
        _ => vk::BlendOp::ADD,
    }
}
fn stencil_op(v: u32) -> vk::StencilOp {
    match v {
        0 => vk::StencilOp::ZERO,
        0x1e01 => vk::StencilOp::REPLACE,
        0x1e02 => vk::StencilOp::INCREMENT_AND_CLAMP,
        0x1e03 => vk::StencilOp::DECREMENT_AND_CLAMP,
        0x150a => vk::StencilOp::INVERT,
        0x8507 => vk::StencilOp::INCREMENT_AND_WRAP,
        0x8508 => vk::StencilOp::DECREMENT_AND_WRAP,
        _ => vk::StencilOp::KEEP,
    }
}
fn comparison(v: u32) -> vk::CompareOp {
    vk::CompareOp::from_raw((v & 7) as i32)
}

/// Any thread may do this.
pub(crate) fn make(
    device: &ash::Device,
    cache: vk::PipelineCache,
    layout: vk::PipelineLayout,
    x: &Fixed,
    v: vk::ShaderModule,
    f: vk::ShaderModule,
) -> Result<vk::Pipeline> {
    use vk::DynamicState as D;
    let stage = |s, m| vk::PipelineShaderStageCreateInfo::default().stage(s).module(m).name(c"main");
    let stages = [stage(vk::ShaderStageFlags::VERTEX, v), stage(vk::ShaderStageFlags::FRAGMENT, f)];
    let input = vk::PipelineVertexInputStateCreateInfo::default();
    let topology = vk::PrimitiveTopology::from_raw(x.topology);
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(topology)
        .primitive_restart_enable(topology == vk::PrimitiveTopology::TRIANGLE_STRIP);
    let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    let raster = vk::PipelineRasterizationStateCreateInfo::default().depth_clamp_enable(x.clamp).line_width(1.0);
    let samples = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let depth = vk::PipelineDepthStencilStateCreateInfo::default();
    let blends: Vec<_> = x.blend[..x.count as usize]
        .iter()
        .map(|b| {
            vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(b.on)
                .src_color_blend_factor(factor(b.factors[0] & 0xffff))
                .dst_color_blend_factor(factor(b.factors[1] & 0xffff))
                .src_alpha_blend_factor(factor(b.factors[0] >> 16))
                .dst_alpha_blend_factor(factor(b.factors[1] >> 16))
                .color_blend_op(equation(b.equation & 0xffff))
                .alpha_blend_op(equation(b.equation >> 16))
                .color_write_mask(vk::ColorComponentFlags::from_raw(b.mask as u32))
        })
        .collect();
    let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blends);
    let dynamic = [
        D::VIEWPORT,
        D::SCISSOR,
        D::BLEND_CONSTANTS,
        D::DEPTH_BIAS,
        D::DEPTH_BIAS_ENABLE,
        D::CULL_MODE,
        D::FRONT_FACE,
        D::DEPTH_TEST_ENABLE,
        D::DEPTH_WRITE_ENABLE,
        D::DEPTH_COMPARE_OP,
        D::STENCIL_TEST_ENABLE,
        D::STENCIL_OP,
        D::STENCIL_COMPARE_MASK,
        D::STENCIL_WRITE_MASK,
        D::STENCIL_REFERENCE,
    ];
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
    let deep = if x.depth { DEPTH } else { vk::Format::UNDEFINED };
    let mut formats = vk::PipelineRenderingCreateInfo::default()
        .color_attachment_formats(&x.formats[..x.count as usize])
        .depth_attachment_format(deep)
        .stencil_attachment_format(deep);
    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport)
        .rasterization_state(&raster)
        .multisample_state(&samples)
        .depth_stencil_state(&depth)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(layout)
        .push_next(&mut formats);
    // SAFETY: everything the description points to lives through the call.
    let made = unsafe { device.create_graphics_pipelines(cache, &[info], None) };
    made.map_err(|e| anyhow!("{:?}", e.1)).context("building a pipeline").map(|p| p[0])
}

/// Bytes of one attribute in its array.
fn attribute_bytes(kind: u8, size: u8) -> u32 {
    size as u32
        * match kind {
            2 => 4,
            4 | 7 => 1,
            6 => return 4,
            _ => 2,
        }
}

/// Turns the chip's primitives into lists of points, lines or triangles.
fn expand(primitive: u32, n: u32, at: impl Fn(u32) -> u32, out: &mut Vec<u32>) {
    let mut put = |v: &[u32]| out.extend(v.iter().map(|i| at(*i)));
    match primitive {
        1 => (0..n).for_each(|i| put(&[i])),
        2 => (0..n / 2).for_each(|i| put(&[i * 2, i * 2 + 1])),
        3 | 4 => {
            (1..n).for_each(|i| put(&[i - 1, i]));
            if primitive == 3 && n > 2 {
                put(&[n - 1, 0]);
            }
        }
        5 => (0..n / 3 * 3).for_each(|i| put(&[i])),
        6 => (2..n).for_each(|i| if i % 2 == 0 { put(&[i - 2, i - 1, i]) } else { put(&[i - 1, i - 2, i]) }),
        7 | 10 => (2..n).for_each(|i| put(&[0, i - 1, i])),
        8 => (0..n / 4).map(|i| i * 4).for_each(|i| put(&[i, i + 1, i + 2, i, i + 2, i + 3])),
        9 => (0..(n / 2).saturating_sub(1)).map(|i| i * 2).for_each(|i| put(&[i, i + 1, i + 3, i, i + 3, i + 2])),
        _ => {}
    }
}

/// What a list of indices reaches.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reach {
    /// The lowest one, and the highest but for `0xffff`.
    low: u16,
    high: u16,
    /// Whether there is an index `0xffff`.
    cut: bool,
}
impl Default for Reach {
    fn default() -> Reach {
        Reach { low: u16::MAX, high: 0, cut: false }
    }
}
/// Adds short indices of the guest to a list.
fn read_indices(from: &[u8], to: &mut Vec<u16>, reach: &mut Reach) {
    fn plain(from: &[u8], to: &mut Vec<u16>, r: &mut Reach) {
        to.extend(from.chunks_exact(2).map(|b| {
            let i = u16::from_be_bytes([b[0], b[1]]);
            r.low = r.low.min(i);
            if i == u16::MAX {
                r.cut = true
            } else {
                r.high = r.high.max(i)
            }
            i
        }));
    }
    #[target_feature(enable = "avx2")]
    fn wide(from: &[u8], to: &mut Vec<u16>, r: &mut Reach) {
        use std::arch::x86_64::*;
        let (groups, rest) = from.as_chunks::<32>();
        to.reserve(from.len() / 2);
        let swap = _mm256_broadcastsi128_si256(_mm_set_epi8(14, 15, 12, 13, 10, 11, 8, 9, 6, 7, 4, 5, 2, 3, 0, 1));
        let ones = _mm256_set1_epi8(-1);
        let (mut low, mut high, mut cuts) = (ones, _mm256_setzero_si256(), _mm256_setzero_si256());
        for g in groups {
            // SAFETY: the group has 32 bytes, and there is room for all indices behind the end of the list.
            unsafe {
                let v = _mm256_shuffle_epi8(_mm256_loadu_si256(g.as_ptr().cast()), swap);
                let cut = _mm256_cmpeq_epi16(v, ones);
                cuts = _mm256_or_si256(cuts, cut);
                (low, high) = (_mm256_min_epu16(low, v), _mm256_max_epu16(high, _mm256_andnot_si256(cut, v)));
                _mm256_storeu_si256(to.as_mut_ptr().add(to.len()).cast(), v);
                to.set_len(to.len() + 16);
            }
        }
        let (mut lows, mut highs) = ([0u16; 16], [0u16; 16]);
        // SAFETY: both have 32 bytes.
        unsafe {
            _mm256_storeu_si256(lows.as_mut_ptr().cast(), low);
            _mm256_storeu_si256(highs.as_mut_ptr().cast(), high);
        }
        r.low = lows.iter().fold(r.low, |a, b| a.min(*b));
        r.high = highs.iter().fold(r.high, |a, b| a.max(*b));
        r.cut |= _mm256_movemask_epi8(cuts) != 0;
        plain(rest, to, r);
    }
    if is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has what the function needs.
        unsafe { wide(from, to, reach) }
    } else {
        plain(from, to, reach)
    }
}

/// A fragment program as it was when it was last used.
#[derive(Clone)]
struct Program {
    raw: Arc<[u8]>,
    code: Code,
    constants: Arc<[[u32; 4]]>,
    inputs: u16,
    units: u16,
    /// Frame and position of its constants in the upload memory.
    uploaded: Option<(u64, u64)>,
}

/// The answer for a texture unit, which holds as long as its registers, the frame and all targets stay the same.
#[derive(Clone, Copy)]
struct Sampled {
    registers: [u32; 8],
    control: u32,
    frame: u64,
    clock: u64,
    texture: Texture,
    kind: fragment::Unit,
    size: [f32; 4],
}

#[derive(Clone, Copy)]
struct Texture {
    view: vk::ImageView,
    sampler: vk::Sampler,
    layout: vk::ImageLayout,
}

impl Renderer {
    /// Prepares what earlier runs drew with, in the background, and writes down what this one needs in addition.
    pub fn remember(&mut self, file: &std::path::Path, threads: usize) -> Result<()> {
        let p = &mut self.pipelines;
        let (log, made) = recipe::start(file, threads, &self.gpu.device, p.cache, p.layout)?;
        (p.log, p.prepared) = (Some(log), Some(made));
        Ok(())
    }
    /// Between pictures, so that little is left to do when something new is drawn.
    pub(crate) fn take_prepared(&mut self) {
        self.pipelines.take_prepared(100);
    }

    /// Registers of a texture unit.
    fn unit(s: &State, n: u32) -> [u32; 8] {
        std::array::from_fn(|k| s.get(0x1a00 + n * 0x20 + k as u32 * 4))
    }

    fn nothing(&mut self) -> Result<Texture> {
        let layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        if self.pipelines.nothing.is_none() {
            self.main()?;
            let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
            let format = vk::Format::B8G8R8A8_UNORM;
            let mut i = self.gpu.image(vk::ImageType::TYPE_2D, format, [1, 1, 1], 1, false, usage)?;
            let before = self.now().before;
            let to = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
            self.change(before, &mut i, to);
            let range = vk::ImageSubresourceRange::default().aspect_mask(i.aspect).level_count(1).layer_count(1);
            // SAFETY: the image is in this layout; sampler creation has no conditions.
            let sampler = unsafe {
                self.gpu.device.cmd_clear_color_image(before, i.image, to, &vk::ClearColorValue::default(), &[range]);
                self.gpu.device.create_sampler(&vk::SamplerCreateInfo::default(), None)?
            };
            self.change(before, &mut i, layout);
            let v = view(&self.gpu, &i, vk::ImageViewType::TYPE_2D, Default::default(), i.aspect)?;
            self.pipelines.nothing = Some((i, v, sampler));
        }
        let (_, view, sampler) = self.pipelines.nothing.as_ref().unwrap();
        Ok(Texture { view: *view, sampler: *sampler, layout })
    }

    /// Programs compute a depth buffer by drawing its bytes as colours. Before the depth at this place is used, takes
    /// over what was drawn there as colours since.
    pub(crate) fn deepen(&mut self, place: u32) -> Result<()> {
        let (Some(c), Some(d)) = (self.surfaces.colors.get(&place), self.surfaces.depths.get(&place)) else {
            return Ok(());
        };
        let fits = c.pitch == d.pitch && c.image.format == vk::Format::B8G8R8A8_UNORM;
        if !fits || c.version() <= d.version() {
            return Ok(());
        }
        let size = [0, 1].map(|n| c.image.size[n].min(d.image.size[n]));
        self.finish_pass()?;
        self.record(|| format!("colours at {place:x} become depth"));
        let sampler = self.nothing()?.sampler;
        let pipeline = match self.pipelines.deepen {
            Some(p) => p,
            None => {
                let p = &mut self.pipelines;
                let v = p.module(&self.gpu, DEEPEN_VERTEX, Stage::Vertex).map_err(|e| anyhow!(e))?;
                let f = p.module(&self.gpu, DEEPEN_FRAGMENT, Stage::Fragment).map_err(|e| anyhow!(e))?;
                let fixed = Fixed {
                    vertex: v.0,
                    fragment: f.0,
                    topology: vk::PrimitiveTopology::TRIANGLE_LIST.as_raw(),
                    clamp: false,
                    formats: [vk::Format::UNDEFINED; 4],
                    count: 0,
                    depth: true,
                    blend: Default::default(),
                };
                let made = make(&self.gpu.device, self.pipelines.cache, self.pipelines.layout, &fixed, v.1, f.1)?;
                *self.pipelines.deepen.insert(made)
            }
        };
        let main = self.main()?;
        let (read, write) =
            (vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
        let c = self.surfaces.colors.get_mut(&place).unwrap();
        barrier(&self.gpu, main, c.image.image, c.image.aspect, c.image.layout, read);
        c.image.layout = read;
        let source = c.view;
        let d = self.surfaces.depths.get_mut(&place).unwrap();
        barrier(&self.gpu, main, d.image.image, d.image.aspect, d.image.layout, write);
        d.image.layout = write;
        let to = vk::RenderingAttachmentInfo::default().image_view(d.view).image_layout(write);
        let to = to.load_op(if d.is_new() { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD });
        let far = vk::ClearDepthStencilValue { depth: 1.0, stencil: 0 };
        let to = to.clear_value(vk::ClearValue { depth_stencil: far });
        let extent = vk::Extent2D { width: size[0], height: size[1] };
        let area = vk::Rect2D { extent, ..Default::default() };
        let info = vk::RenderingInfo::default().render_area(area).layer_count(1);
        let info = info.depth_attachment(&to).stencil_attachment(&to);
        let image = [vk::DescriptorImageInfo::default().image_view(source).sampler(sampler).image_layout(read)];
        let kind = vk::DescriptorType::COMBINED_IMAGE_SAMPLER;
        let unit = [vk::WriteDescriptorSet::default().dst_binding(8).descriptor_type(kind).image_info(&image)];
        let (w, h) = (size[0] as f32, size[1] as f32);
        let view = vk::Viewport { width: w, height: h, max_depth: 1.0, ..Default::default() };
        let gpu = &self.gpu;
        let point = vk::PipelineBindPoint::GRAPHICS;
        // SAFETY: both images are in the named layouts and as big as the area, and every dynamic state is set.
        unsafe {
            let d = &gpu.device;
            d.cmd_begin_rendering(main, &info);
            d.cmd_bind_pipeline(main, point, pipeline);
            d.cmd_set_viewport(main, 0, &[view]);
            d.cmd_set_scissor(main, 0, &[area]);
            d.cmd_set_cull_mode(main, vk::CullModeFlags::NONE);
            d.cmd_set_front_face(main, vk::FrontFace::CLOCKWISE);
            d.cmd_set_depth_test_enable(main, true);
            d.cmd_set_depth_write_enable(main, true);
            d.cmd_set_depth_compare_op(main, vk::CompareOp::ALWAYS);
            d.cmd_set_depth_bias_enable(main, false);
            d.cmd_set_depth_bias(main, 0.0, 0.0, 0.0);
            d.cmd_set_blend_constants(main, &[0.0; 4]);
            d.cmd_set_stencil_test_enable(main, false);
            let both = vk::StencilFaceFlags::FRONT_AND_BACK;
            let keep = vk::StencilOp::KEEP;
            d.cmd_set_stencil_op(main, both, keep, keep, keep, vk::CompareOp::ALWAYS);
            d.cmd_set_stencil_reference(main, both, 0);
            d.cmd_set_stencil_compare_mask(main, both, 0);
            d.cmd_set_stencil_write_mask(main, both, 0);
            gpu.push.cmd_push_descriptor_set(main, point, self.pipelines.layout, 0, &unit);
            d.cmd_draw(main, 3, 1, 0, 0);
            d.cmd_end_rendering(main);
        }
        // The next draw sets all its states again.
        self.pipelines.frame = u64::MAX;
        self.deepened(place);
        Ok(())
    }

    /// What unit `n` samples, and how the shader has to treat it.
    fn texture(&mut self, s: &State, n: u32) -> Result<(Texture, fragment::Unit, [f32; 4])> {
        let (registers, control) = (Self::unit(s, n), s.get(0x1840 + n * 4));
        self.main()?;
        if let Some(k) = &self.pipelines.units[n as usize]
            && (k.clock, k.frame, k.control) == (self.surfaces.clock, self.frame, control)
            && k.registers == registers
        {
            return Ok((k.texture, k.kind, k.size));
        }
        let start = std::time::Instant::now();
        let (texture, kind, size) = self.find_texture(s, n)?;
        crate::new_work(5, start, 0);
        let (clock, frame) = (self.surfaces.clock, self.frame);
        self.pipelines.units[n as usize] = Some(Sampled { registers, control, frame, clock, texture, kind, size });
        Ok((texture, kind, size))
    }

    /// The fragment program at this address (location in the lowest bits).
    fn fragment_program(&mut self, program: u32) -> Option<Program> {
        let (main, at) = (program & 3 == 2, program & !3);
        if let Some(p) = self.pipelines.fragments.get(&program)
            && (self.fetch)(main, at, p.raw.len() as u32).is_some_and(|now| *now == *p.raw)
        {
            return Some(p.clone());
        }
        // The length is not known before; the end of memory may be near.
        let read = |len| (self.fetch)(main, at, len).and_then(|d| Some((d, fragment::parse(d)?)));
        let (raw, parsed) = [0x800, 0x2000, 0x1_0000, 0x400, 0x100, 0x40].into_iter().find_map(read)?;
        let (inputs, units) = fragment::uses(&parsed.code);
        let p = Program {
            raw: raw[..(parsed.code.len() + parsed.constants.len()) * 16].into(),
            code: self.pipelines.codes.get(&parsed.code),
            constants: parsed.constants.into(),
            inputs,
            units,
            uploaded: None,
        };
        self.pipelines.fragments.insert(program, p.clone());
        Some(p)
    }

    fn find_texture(&mut self, s: &State, n: u32) -> Result<(Texture, fragment::Unit, [f32; 4])> {
        use fragment::Unit;
        let r = Self::unit(s, n);
        let one = [1.0; 4];
        let Some(t) = Description::new(&r, s.get(0x1840 + n * 4)) else {
            return Ok((self.nothing()?, Unit::Flat, one));
        };
        let size = [1.0 / t.width as f32, 1.0 / t.height as f32, 1.0, 1.0];
        let layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let is_depth = matches!(t.format, 0x90..=0x93);
        // Depth formats read what was drawn; the size of their elements is all that has to fit.
        let like = if is_depth { Description { format: 0x85, ..t } } else { t };
        if is_depth {
            self.deepen(t.place)?;
        }
        if let Some((view, deep)) = self.drawn(&like, r[4])? {
            let shadow = deep && is_depth && !matches!(r[2] >> 28 & 7, 0 | 7);
            let sampler = self.sampler(&r, 1, shadow)?;
            let kind = match (deep, shadow) {
                (_, true) => Unit::Shadow,
                (true, _) => Unit::DepthAsColor,
                _ => Unit::Flat,
            };
            return Ok((Texture { view, sampler, layout }, kind, size));
        }
        if !self.assemble(&t)? && !self.load(&t)? {
            return Ok((self.nothing()?, Unit::Flat, one));
        }
        let kind = match t.shape {
            crate::Shape::Flat => Unit::Flat,
            crate::Shape::Volume => Unit::Volume,
            crate::Shape::Cube => Unit::Cube,
        };
        let sampler = self.sampler(&r, t.levels, false)?;
        Ok((Texture { view: self.view(&t, r[4])?, sampler, layout }, kind, size))
    }

    fn attributes(s: &State) -> [vertex::Attribute; 16] {
        let base = s.get(0x1738);
        std::array::from_fn(|n| {
            let (format, offset) = (s.get(0x1740 + n as u32 * 4), s.get(0x1680 + n as u32 * 4));
            let (kind, size, stride) = ((format & 15) as u8, (format >> 4 & 15) as u8, format >> 8 & 255);
            if s.get(0x1ff0) >> n & 1 == 0 || size == 0 || kind == 0 {
                return vertex::Attribute::default();
            }
            let step = if format >> 16 < 2 { 0 } else { 1 + (s.get(0x1fc0) >> n & 1) as u8 };
            vertex::Attribute { kind, size, aligned: (offset | stride | base) & 3 == 0, step }
        })
    }

    /// Draws with the registers as they are.
    pub fn draw(&mut self, s: &State, primitive: u32, vertices: Vertices) -> Result<()> {
        if self.pipelines.nothing.is_none() {
            self.nothing()?;
        }
        let mut clock = crate::Clock::new();
        // The fragment program.
        let program = s.get(0x8e4);
        let Some(parsed) = self.fragment_program(program) else {
            self.note(format!("fragment program {program:#x} has no end"));
            return Ok(());
        };
        let (inputs, units) = (parsed.inputs, parsed.units);
        let colored = s.get(0x324) != 0 || s.get(0x370) != 0;
        let Some(targets) = self.targets(s, colored, s.get(0xa74) != 0 || s.get(0x328) != 0) else { return Ok(()) };
        clock.lap(0);
        // Textures first: loading many of them can start a new frame's memory.
        let mut key = fragment::Key { code: parsed.code.clone(), control: s.get(0x1d60) & 0x4e, ..Default::default() };
        let mut textures: [Option<Texture>; 16] = Default::default();
        let mut sizes = [[1.0f32; 4]; 16];
        for n in (0..16).filter(|n| units >> n & 1 != 0) {
            let (t, kind, size) = self.texture(s, n as u32)?;
            textures[n] = Some(t);
            key.units[n] = kind;
            if self.recorded.is_some() {
                let r = Self::unit(s, n as u32);
                let t = Description::new(&r, s.get(0x1840 + n as u32 * 4));
                if let Some((t, r)) = t.zip(self.recorded.as_ref()) {
                    let name = format!("tex-{:x}-{:x}-{}x{}.bin", t.place, t.format, t.width, t.height);
                    let data = t.bytes().and_then(|n| (self.fetch)(t.place >> 31 != 0, t.place & 0x7fff_ffff, n));
                    let file = r.folder.join(name);
                    if !file.exists() {
                        std::fs::write(file, data.unwrap_or_default())?;
                    }
                }
                self.record(|| format!("  unit {n} {kind:?} {t:x?} remap {:x} registers {r:x?}", r[4]));
            }
            sizes[n] = size;
            key.texels |= ((s.get(0x1a04 + n as u32 * 0x20) >> 14 & 1) as u16) << n;
        }
        clock.lap(1);
        key.targets = (1u32 << targets.colors.len()).wrapping_sub(1) as u8;
        if s.get(0x304) != 0 {
            key.alpha = (s.get(0x308) & 7) as u8 + 1;
        }

        // The vertex program.
        let start = s.get(0x1ea0);
        if self.pipelines.program.as_ref().is_none_or(|p| (p.0, p.1) != (s.program_version, start)) {
            let code = vertex::reachable(&s.program, start & 511);
            let (reads, used) = (vertex::inputs(&code), vertex::constants(&code));
            let code = self.pipelines.codes.get(&code);
            self.pipelines.program = Some((s.program_version, start, code, reads, used));
        }
        let (code, reads, used) = self.pipelines.program.as_ref().map(|p| (p.2.clone(), p.3, p.4)).unwrap();
        let inline = matches!(vertices, Vertices::Inline(_));
        let mut attributes = Self::attributes(s);
        let enabled = attributes;
        for (n, a) in attributes.iter_mut().enumerate() {
            if reads >> n & 1 == 0 {
                *a = Default::default();
            } else if inline {
                (a.aligned, a.step) = (true, 0);
            }
        }
        let points = if primitive == 1 {
            let (sprite, sized) = (s.get(0x1ee8), s.get(0x1ff4) >> 5 & 1 != 0);
            let coordinates = if sprite & 1 != 0 { (sprite >> 8 & 0x3ff) as u16 } else { 0 };
            vertex::POINTS | if sized { vertex::SIZED } else { 0 } | coordinates
        } else {
            0
        };
        let vkey = vertex::Key { code, attributes, wanted: inputs & 0x3ffe, points };

        // Indices, and the vertices they reach.
        let mut indices = std::mem::take(&mut self.indices);
        indices.clear();
        // Used instead where the program's own numbers will do, with what is to be added to each.
        let mut short = std::mem::take(&mut self.short_indices);
        short.clear();
        let mut short_base = 0;
        let mut strip = false;
        let mut direct = None;
        let mut inline_data: (&[u32], u32) = (&[], 0);
        let (low, high) = match vertices {
            Vertices::Arrays(ranges) => {
                let mut joined: Vec<(u32, u32)> = Vec::new();
                for &(first, count) in ranges {
                    match joined.last_mut() {
                        Some(l) if l.0 + l.1 == first => l.1 += count,
                        _ => joined.push((first, count)),
                    }
                }
                let low = joined.iter().map(|r| r.0).min().unwrap_or(0);
                let high = joined.iter().map(|r| r.0 + r.1).max().unwrap_or(0);
                if let ([one], 5) = (&joined[..], primitive) {
                    direct = Some(*one);
                } else {
                    for (first, count) in joined {
                        expand(primitive, count, |i| first + i, &mut indices);
                    }
                }
                (low, high)
            }
            Vertices::Indexed(ranges) => {
                let (offset, kind) = (s.get(0x181c), s.get(0x1820));
                let (main, bytes) = (kind & 15 == 1, if kind >> 4 & 15 == 1 { 2 } else { 4 });
                let restart = (s.get(0x1dac) != 0).then(|| s.get(0x1db0) & if bytes == 2 { 0xffff } else { !0 });
                let base = s.get(0x173c);
                // Nearly all draws are lists or strips of triangles with short indices, which the host knows as well.
                strip = primitive == 6;
                let all = ranges.iter().map(|r| r.1).sum::<u32>();
                let mut plain = (strip || primitive == 5 && all.is_multiple_of(3))
                    && bytes == 2
                    && restart.is_none_or(|r| r == 0xffff)
                    && base <= 0xf_ffff - 0xffff;
                let mut reach = Reach::default();
                if plain {
                    for &(first, count) in ranges {
                        let Some(d) = (self.fetch)(main, offset + first * 2, count * 2) else {
                            self.note(format!("indices outside of memory at {offset:#x}"));
                            return Ok(());
                        };
                        read_indices(d, &mut short, &mut reach);
                    }
                    // A strip starts anew at the highest number. Lists here do not, and it may be an index as well.
                    plain = !reach.cut || strip && restart.is_some();
                    if !plain {
                        short.clear();
                    }
                }
                strip &= plain;
                let mut list: Vec<u32> = Vec::new();
                for &(first, count) in ranges.iter().filter(|_| !plain) {
                    let Some(d) = (self.fetch)(main, offset + first * bytes, count * bytes) else {
                        self.note(format!("indices outside of memory at {offset:#x}"));
                        return Ok(());
                    };
                    if bytes == 2 {
                        list.extend(d.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]]) as u32));
                    } else {
                        list.extend(d.chunks_exact(4).map(|b| u32::from_be_bytes(b.try_into().unwrap())));
                    }
                }
                for part in list.split(|i| Some(*i) == restart) {
                    expand(
                        primitive,
                        part.len() as u32,
                        |i| part[i as usize].wrapping_add(base) & 0xf_ffff,
                        &mut indices,
                    );
                }
                if plain {
                    short_base = base;
                    if reach.high < reach.low {
                        (0, 0)
                    } else {
                        (base + reach.low as u32, base + reach.high as u32 + 1)
                    }
                } else {
                    let reach = indices.iter().fold((u32::MAX, 0), |(a, b), i| (a.min(*i), b.max(*i + 1)));
                    (reach.0.min(reach.1), reach.1)
                }
            }
            Vertices::Inline(words) => {
                let each = |a: &vertex::Attribute| attribute_bytes(a.kind, a.size).div_ceil(4);
                let stride: u32 = enabled.iter().filter(|a| a.kind != 0).map(each).sum();
                if stride == 0 {
                    return Ok(());
                }
                inline_data = (words, stride);
                let n = words.len() as u32 / stride;
                expand(primitive, n, |i| i, &mut indices);
                (0, n)
            }
        };
        if high <= low || (indices.is_empty() && short.is_empty() && direct.is_none()) {
            return Ok(());
        }
        if primitive == 1 {
            indices = indices.iter().flat_map(|i| [0, 1, 2, 2, 1, 3].map(|corner| i * 4 + corner)).collect();
        }

        clock.lap(2);
        // Which bytes each attribute needs. Attributes that share an array are copied once.
        struct Array {
            main: bool,
            start: u32,
            len: u32,
            stride: u32,
            first: u32,
        }
        let mut arrays: Vec<Array> = Vec::new();
        let mut place = [(0usize, 0u32); 16];
        if !inline {
            for (n, a) in vkey.attributes.iter().enumerate().filter(|(_, a)| a.kind != 0) {
                let (format, offset) = (s.get(0x1740 + n as u32 * 4), s.get(0x1680 + n as u32 * 4));
                let (stride, step) = (format >> 8 & 255, format >> 16);
                let (first, last) = match a.step {
                    1 => (low / step, (high - 1) / step),
                    2 if high - low < step && low % step <= (high - 1) % step => (low % step, (high - 1) % step),
                    2 => (0, step - 1),
                    _ => (low, high - 1),
                };
                let main = offset >> 31 != 0;
                let start = (offset & 0x7fff_ffff).wrapping_add(s.get(0x1738)).wrapping_add(first * stride);
                let len = (last - first) * stride + attribute_bytes(a.kind, a.size);
                let same = |b: &Array| {
                    b.main == main && b.stride == stride && b.first == first && b.start.abs_diff(start) < stride
                };
                if let Some(k) = arrays.iter().position(same) {
                    let b = &mut arrays[k];
                    let end = (b.start + b.len).max(start + len);
                    b.start = b.start.min(start);
                    b.len = end - b.start;
                    place[n] = (k, start);
                } else {
                    place[n] = (arrays.len(), start);
                    arrays.push(Array { main, start, len, stride, first });
                }
            }
        }
        // Vertices in local memory are already there as a rule.
        let mut mirror = None;
        if arrays.iter().all(|a| !a.main) {
            for a in &arrays {
                mirror = self.mirrored(a.start, a.len)?;
                if mirror.is_none() {
                    break;
                }
            }
        }
        let copied = if mirror.is_some() { &[][..] } else { &arrays[..] };
        let bytes: u64 = copied.iter().map(|a| a.len as u64 + 16).sum();
        let lists = indices.len() as u64 * 4 + short.len() as u64 * 2;
        let need = bytes + inline_data.0.len() as u64 * 4 + lists + 0x2000 + 0x4000;
        self.reserve(need)?;

        let mut d = DrawData::default();
        let mut starts = Vec::new();
        for a in copied {
            let Some(data) = (self.fetch)(a.main, a.start, a.len) else {
                self.note(format!("vertices outside of memory at {:#x}, {:#x} bytes", a.start, a.len));
                return Ok(());
            };
            // Keep the position within a word, so that aligned data stays aligned.
            let shift = a.start & 3;
            let (at, to) = self.room(a.len as u64 + 12, 16)?;
            // SAFETY: `room` gave this many bytes.
            unsafe { to.add(shift as usize).copy_from_nonoverlapping(data.as_ptr(), data.len()) };
            starts.push(at as u32 + shift);
        }
        if inline {
            let raw: Vec<u8> = inline_data.0.iter().flat_map(|w| w.to_be_bytes()).collect();
            let base = self.upload(&raw, 16)? as u32;
            let mut at = base;
            for (n, a) in enabled.iter().enumerate().filter(|(_, a)| a.kind != 0) {
                d.array[n] = [at, inline_data.1 * 4, 1, 0];
                at += attribute_bytes(a.kind, a.size).next_multiple_of(4);
            }
        } else {
            for (n, _) in vkey.attributes.iter().enumerate().filter(|(_, a)| a.kind != 0) {
                let (k, start) = place[n];
                let a = &arrays[k];
                let at = if mirror.is_some() { start } else { starts[k] + (start - a.start) };
                let step = (s.get(0x1740 + n as u32 * 4) >> 16).max(1);
                d.array[n] = [at.wrapping_sub(a.first * a.stride), a.stride, step, 0];
            }
        }
        clock.lap(3);
        d.fixed = s.attributes;
        let size = targets.size;
        let f = |m: u32, n: u32| s.float(m + n * 4);
        let half = [size[0] as f32 / 2.0, size[1] as f32 / 2.0];
        d.scale = [f(0xa30, 0) / half[0], f(0xa30, 1) / half[1], f(0xa30, 2), 0.0];
        d.offset = [f(0xa20, 0) / half[0] - 1.0, f(0xa20, 1) / half[1] - 1.0, f(0xa20, 2), 0.0];
        d.bits = [s.get(0x1ff8), s.get(0x1ee0), size[0], size[1]];
        let draw_at = self.upload(d.bytes(), 256)?;

        let constants_at = match self.constants {
            Some((at, version, had)) if version == s.constants_version && had.0 <= used.0 && used.1 <= had.1 => at,
            _ => {
                // Room for all of them, so that the shader finds each at its number, but only what it reads.
                let part = used.0 as usize..used.1.max(used.0) as usize;
                let raw = as_bytes(&s.constants[part]);
                let (at, to) = self.room(0x2000, 256)?;
                // SAFETY: `room` gave space for all 512.
                unsafe { to.add(used.0 as usize * 16).copy_from_nonoverlapping(raw.as_ptr(), raw.len()) };
                self.constants = Some((at, s.constants_version, used));
                at
            }
        };
        let none = [[0u32; 4]];
        let k = if parsed.constants.is_empty() { &none[..] } else { &parsed.constants };
        let k_at = match parsed.uploaded {
            Some((frame, at)) if frame == self.frame => at,
            _ => {
                let at = self.upload(as_bytes(k), 256)?;
                let frame = self.frame;
                if let Some(p) = self.pipelines.fragments.get_mut(&program) {
                    p.uploaded = Some((frame, at));
                }
                at
            }
        };
        let mut px = [[0.0f32; 4]; 19];
        let mode = match s.get(0x8cc) {
            0x2601 => 0.0,
            0x800 => 1.0,
            0x801 => 2.0,
            0x804 => 3.0,
            0x802 => 4.0,
            0x803 => 5.0,
            _ => 1.0,
        };
        px[0] = [s.float(0x8d0), s.float(0x8d4), mode, 0.0];
        let wide = targets.colors.first().is_some_and(|c| {
            matches!(c.1, vk::Format::R16G16B16A16_SFLOAT | vk::Format::R32G32B32A32_SFLOAT | vk::Format::R32_SFLOAT)
        });
        px[1][0] = if wide { s.float(0x30c) } else { (s.get(0x30c) & 255) as f32 / 255.0 };
        let window = s.get(0x1d88);
        let samples = targets.samples.map(|n| n as f32);
        let center = if window >> 16 & 1 != 0 { -0.5 } else { 0.0 };
        px[2] = if window >> 12 & 1 != 0 {
            [1.0 / samples[0], -1.0 / samples[1], center, (window & 0xfff) as f32 + center]
        } else {
            [1.0 / samples[0], 1.0 / samples[1], center, center]
        };
        px[3..].copy_from_slice(&sizes);
        let px_at = self.upload(as_bytes(&px), 256)?;
        let index_at = if direct.is_some() {
            0
        } else if short.is_empty() {
            self.upload(as_bytes(&indices), 4)?
        } else {
            self.upload(as_bytes(&short), 4)?
        };

        clock.lap(4);
        if let Some(r) = &mut self.recorded
            && r.programs.insert((start, program))
        {
            let mut text = format!("attributes {attributes:x?}\nscale {:?} offset {:?}\n", d.scale, d.offset);
            for a in &arrays {
                let data = (self.fetch)(a.main, a.start, a.len.min(a.stride.max(16) * 4)).unwrap_or_default();
                let words: Vec<String> =
                    data.chunks(4).map(|w| w.iter().map(|b| format!("{b:02x}")).collect()).collect();
                text += &format!(
                    "array main {} at {:x}, {:x} bytes, stride {}, from {}: {words:?}\n",
                    a.main, a.start, a.len, a.stride, a.first
                );
            }
            text += &format!("indices {:?}\n", &indices[..indices.len().min(12)]);
            text += &format!("short indices {:?}, from {short_base}\n", &short[..short.len().min(12)]);
            for (n, k) in s.constants.iter().enumerate().filter(|(_, k)| **k != [0; 4]) {
                text += &format!("c{n} {:?}\n", k.map(f32::from_bits));
            }
            match vertex::translate(&vkey, start & 511) {
                Ok(v) => text += &v.wgsl,
                Err(e) => text += &e.to_string(),
            }
            match fragment::translate(&key) {
                Ok(v) => {
                    text += &format!(
                        "\n---- fragment, constants {:?}\n{}",
                        parsed.constants.iter().map(|k| k.map(f32::from_bits)).collect::<Vec<_>>(),
                        v.wgsl
                    )
                }
                Err(e) => text += &e.to_string(),
            }
            std::fs::write(r.folder.join(format!("program-{start:x}-{program:x}.txt")), text)?;
        }
        let topology = match primitive {
            2..=4 => vk::PrimitiveTopology::LINE_LIST,
            _ if strip => vk::PrimitiveTopology::TRIANGLE_STRIP,
            _ => vk::PrimitiveTopology::TRIANGLE_LIST,
        };
        let Some(pipeline) = self.pipeline(s, &targets, vkey, key, start & 511, topology)? else { return Ok(()) };
        clock.lap(5);
        let c = self.begin_pass(&targets, s)?;
        clock.lap(6);
        if self.recorded.is_some() {
            let g = |m: u32| s.get(m);
            let n = direct.map_or(indices.len() + short.len(), |d| d.1 as usize);
            self.record(|| {
                format!(
                    "draw {n} of kind {primitive}, program {program:x}, mask {:x}, blend {:x} {:x} {:x} {:x}, depth {} {:x} write {}, alpha {} {:x} {:x}, cull {} {:x}, stencil {} {:x} {:x} {:x}, viewport {:x?} {:?} {:?}, scissor {:x} {:x}",
                    g(0x324), g(0x310), g(0x314), g(0x318), g(0x320), g(0xa74), g(0xa6c), g(0xa70), g(0x304), g(0x308), g(0x30c),
                    g(0x183c), g(0x1830), g(0x328), g(0x330), g(0x334), g(0x32c), [g(0xa00), g(0xa04)], d.scale, d.offset, g(0x8c0), g(0x8c4)
                )
            });
        }
        self.dynamic(c, s, &targets, primitive == 1)?;
        self.begin_query();

        let ring = self.now().ring.buffer;
        let part = |at: u64, range: u64| [vk::DescriptorBufferInfo::default().buffer(ring).offset(at).range(range)];
        let buffers = [
            [vk::DescriptorBufferInfo::default().buffer(mirror.unwrap_or(ring)).range(vk::WHOLE_SIZE)],
            part(draw_at, size_of::<DrawData>() as u64),
            part(constants_at, 0x2000),
            part(k_at, k.len() as u64 * 16),
            part(px_at, 19 * 16),
        ];
        let images: Vec<(u32, [vk::DescriptorImageInfo; 1])> = textures
            .iter()
            .enumerate()
            .filter_map(|(n, t)| t.as_ref().map(|t| (n as u32, t)))
            .map(|(n, t)| {
                let i = vk::DescriptorImageInfo::default().image_view(t.view).sampler(t.sampler).image_layout(t.layout);
                (n, [i])
            })
            .collect();
        let mut writes = Vec::with_capacity(21);
        for (n, b) in buffers.iter().enumerate() {
            let kind = if n == 0 { vk::DescriptorType::STORAGE_BUFFER } else { vk::DescriptorType::UNIFORM_BUFFER };
            writes.push(vk::WriteDescriptorSet::default().dst_binding(n as u32).descriptor_type(kind).buffer_info(b));
        }
        for (n, i) in &images {
            let kind = vk::DescriptorType::COMBINED_IMAGE_SAMPLER;
            writes.push(vk::WriteDescriptorSet::default().dst_binding(8 + n).descriptor_type(kind).image_info(i));
        }
        // SAFETY: a pass is open, the pipeline fits its formats, and all buffers and views live until the frame ends.
        unsafe {
            let point = vk::PipelineBindPoint::GRAPHICS;
            if self.pipelines.bound != Some(pipeline) {
                self.gpu.device.cmd_bind_pipeline(c, point, pipeline);
                self.pipelines.bound = Some(pipeline);
            }
            self.gpu.push.cmd_push_descriptor_set(c, point, self.pipelines.layout, 0, &writes);
            if let Some((first, count)) = direct {
                self.gpu.device.cmd_draw(c, count / 3 * 3, 1, first, 0);
            } else if !short.is_empty() {
                self.gpu.device.cmd_bind_index_buffer(c, ring, index_at, vk::IndexType::UINT16);
                self.gpu.device.cmd_draw_indexed(c, short.len() as u32, 1, 0, short_base as i32, 0);
            } else {
                self.gpu.device.cmd_bind_index_buffer(c, ring, index_at, vk::IndexType::UINT32);
                self.gpu.device.cmd_draw_indexed(c, indices.len() as u32, 1, 0, 0, 0);
            }
        }
        (self.indices, self.short_indices) = (indices, short);
        clock.lap(7);
        Ok(())
    }

    /// Makes sure that what one draw uploads ends up in one buffer.
    fn reserve(&mut self, bytes: u64) -> Result<()> {
        self.main()?;
        let f = self.now();
        if f.used + bytes > f.ring.size {
            self.submit(None)?;
            self.main()?;
        }
        Ok(())
    }

    fn pipeline(
        &mut self,
        s: &State,
        t: &Targets,
        vkey: vertex::Key,
        fkey: fragment::Key,
        start: u32,
        topology: vk::PrimitiveTopology,
    ) -> Result<Option<vk::Pipeline>> {
        let p = &mut self.pipelines;
        let known = |p: &Pipelines| Some((*p.vertex.get(&vkey)?, *p.fragment.get(&fkey)?));
        let mut both = known(p);
        if both.is_none() {
            p.take_prepared(usize::MAX);
            both = known(p);
        }
        let mut trouble = None;
        if both.is_none() && !p.vertex.contains_key(&vkey) {
            let m = vertex::translate(&vkey, start).and_then(|v| p.module(&self.gpu, &v.wgsl, Stage::Vertex));
            let m = m.map_err(|e| trouble = Some(format!("a vertex program is not drawn: {e}"))).ok();
            p.vertex.insert(vkey.clone(), m);
        }
        if both.is_none() && !p.fragment.contains_key(&fkey) {
            let m = fragment::translate(&fkey).and_then(|v| p.module(&self.gpu, &v.wgsl, Stage::Fragment));
            let m = m.map_err(|e| trouble = Some(format!("a fragment program is not drawn: {e}"))).ok();
            p.fragment.insert(fkey.clone(), m);
        }
        let (v, f) = both.unwrap_or_else(|| (p.vertex[&vkey], p.fragment[&fkey]));
        if let Some(t) = trouble {
            self.note(t);
        }
        let (Some(v), Some(f)) = (v, f) else { return Ok(None) };

        let mut fixed = Fixed {
            vertex: v.0,
            fragment: f.0,
            topology: topology.as_raw(),
            clamp: s.get(0x1d78) >> 4 & 1 != 0,
            formats: [vk::Format::UNDEFINED; 4],
            count: t.colors.len() as u8,
            depth: t.depth.is_some(),
            blend: Default::default(),
        };
        let (mask, more) = (s.get(0x324), s.get(0x370));
        for (n, (_, format)) in t.colors.iter().enumerate() {
            fixed.formats[n] = *format;
            // As bits: red, green, blue, alpha.
            let write = if n == 0 {
                [16, 8, 0, 24].iter().enumerate().fold(0, |m, (k, b)| m | (mask >> b & 1) << k)
            } else {
                let m = more >> (4 * n);
                m >> 1 & 7 | (m & 1) << 3
            } as u8;
            let on = if n == 0 { s.get(0x310) != 0 } else { s.get(0x36c) >> n & 1 != 0 };
            fixed.blend[n] = if on {
                Blend { on, factors: [s.get(0x314), s.get(0x318)], equation: s.get(0x320), mask: write }
            } else {
                Blend { mask: write, ..Default::default() }
            };
        }
        if let Some(p) = self.pipelines.all.get(&fixed) {
            return Ok(Some(*p));
        }
        let start_time = std::time::Instant::now();
        let p = &mut self.pipelines;
        let made = make(&self.gpu.device, p.cache, p.layout, &fixed, v.1, f.1)?;
        crate::new_work(1, start_time, 0);
        if let Some(log) = &mut p.log {
            let mut fixed = fixed.clone();
            (fixed.vertex, fixed.fragment) = (0, 0);
            log.add(&Recipe { vertex: vkey, start, fragment: fkey, fixed }.record());
        }
        p.all.insert(fixed, made);
        Ok(Some(made))
    }

    fn dynamic(&mut self, c: vk::CommandBuffer, s: &State, t: &Targets, points: bool) -> Result<()> {
        let size = [t.size[0] * t.samples[0], t.size[1] * t.samples[1]];
        let side = |back: u32| {
            let b = 0x20 * back;
            [0x330, 0x334, 0x338, 0x32c, 0x33c, 0x340, 0x344].map(|m| s.get(m + b))
        };
        let new = Dynamic {
            size,
            scissor: self.scissor(s, t),
            // Points have no back.
            cull: if s.get(0x183c) == 0 || points { 0 } else { s.get(0x1830) },
            clockwise: s.get(0x1834) != 0x901,
            depth: (s.get(0xa74) != 0, s.get(0xa70) != 0, s.get(0xa6c) & 7),
            bias: (s.get(0xa68) != 0).then(|| [s.get(0xa78), s.get(0xa7c)]),
            constants: s.get(0x31c),
            stencil: (s.get(0x328) != 0).then(|| {
                let front = side(0);
                [front, if s.get(0x348) != 0 { side(1) } else { front }]
            }),
        };
        let first = self.pipelines.frame != self.frame;
        if first {
            self.pipelines.frame = self.frame;
            self.pipelines.bound = None;
        }
        let old = std::mem::replace(&mut self.pipelines.dynamic, new.clone());
        let d = &self.gpu.device;
        // SAFETY: the command buffer is recording.
        unsafe {
            if first || old.size != new.size {
                let v = vk::Viewport {
                    width: size[0] as f32,
                    height: size[1] as f32,
                    max_depth: 1.0,
                    ..Default::default()
                };
                d.cmd_set_viewport(c, 0, &[v]);
            }
            if first || old.scissor != new.scissor {
                let [x, y, w, h] = new.scissor;
                let r = vk::Rect2D {
                    offset: vk::Offset2D { x: x as i32, y: y as i32 },
                    extent: vk::Extent2D { width: w, height: h },
                };
                d.cmd_set_scissor(c, 0, &[r]);
            }
            if first || (old.cull, old.clockwise) != (new.cull, new.clockwise) {
                d.cmd_set_cull_mode(
                    c,
                    match new.cull {
                        0x404 => vk::CullModeFlags::FRONT,
                        0x405 => vk::CullModeFlags::BACK,
                        0x408 => vk::CullModeFlags::FRONT_AND_BACK,
                        _ => vk::CullModeFlags::NONE,
                    },
                );
                let cw = new.clockwise;
                d.cmd_set_front_face(c, if cw { vk::FrontFace::CLOCKWISE } else { vk::FrontFace::COUNTER_CLOCKWISE });
            }
            if first || old.depth != new.depth {
                d.cmd_set_depth_test_enable(c, new.depth.0);
                d.cmd_set_depth_write_enable(c, new.depth.1);
                d.cmd_set_depth_compare_op(c, comparison(new.depth.2));
            }
            if first || old.bias != new.bias {
                d.cmd_set_depth_bias_enable(c, new.bias.is_some());
                let [scale, bias] = new.bias.unwrap_or_default().map(f32::from_bits);
                d.cmd_set_depth_bias(c, bias, 0.0, scale);
            }
            if first || old.constants != new.constants {
                let v = new.constants;
                let part = |b: u32| (v >> b & 255) as f32 / 255.0;
                d.cmd_set_blend_constants(c, &[part(16), part(8), part(0), part(24)]);
            }
            if first || old.stencil != new.stencil {
                d.cmd_set_stencil_test_enable(c, new.stencil.is_some());
                let sides = new.stencil.unwrap_or_default();
                for (face, [func, reference, read, write, fail, zfail, zpass]) in
                    [vk::StencilFaceFlags::FRONT, vk::StencilFaceFlags::BACK].into_iter().zip(sides)
                {
                    let ops = [fail, zpass, zfail].map(stencil_op);
                    d.cmd_set_stencil_op(c, face, ops[0], ops[1], ops[2], comparison(func));
                    d.cmd_set_stencil_reference(c, face, reference & 255);
                    d.cmd_set_stencil_compare_mask(c, face, read & 255);
                    d.cmd_set_stencil_write_mask(c, face, write & 255);
                }
            }
        }
        Ok(())
    }

    /// Scissor and viewport rectangle, cut to the target.
    fn scissor(&self, s: &State, t: &Targets) -> [u32; 4] {
        let mut r = [0, 0, t.size[0], t.size[1]];
        for m in [0x8c0, 0xa00] {
            for k in 0..2 {
                let (at, len) = (s.get(m + 4 * k) & 0xffff, s.get(m + 4 * k) >> 16);
                if m == 0xa00 && len == 0 {
                    continue;
                }
                let k = k as usize;
                let end = (r[k] + r[k + 2]).min(at + len);
                r[k] = r[k].max(at).min(t.size[k]);
                r[k + 2] = end.saturating_sub(r[k]);
            }
        }
        [r[0] * t.samples[0], r[1] * t.samples[1], r[2] * t.samples[0], r[3] * t.samples[1]]
    }

    /// Clears parts of the current targets.
    pub fn clear(&mut self, s: &State, what: u32) -> Result<()> {
        let Some(mut t) = self.targets(s, what & 0xf0 != 0, what & 3 != 0) else { return Ok(()) };
        if what & 0xf0 == 0 && t.depth.is_some() {
            t.colors.clear();
        }
        let mut r = [0, 0, t.size[0], t.size[1]];
        for (k, m) in [(0, 0x1d98), (1, 0x1d9c), (0, 0x8c0), (1, 0x8c4)] {
            let v = s.get(m);
            let end = (r[k] + r[k + 2]).min((v & 0xffff) + (v >> 16));
            r[k] = r[k].max(v & 0xffff).min(t.size[k]);
            r[k + 2] = end.saturating_sub(r[k]);
        }
        if r[2] == 0 || r[3] == 0 {
            return Ok(());
        }
        let mut parts = Vec::new();
        let colors = what >> 4 & 15;
        if colors != 0 {
            if colors != 15 {
                self.note(format!("a clear of some channels ({colors:#x}) clears all"));
            }
            let v = s.get(0x1d90);
            let part = |b: u32| (v >> b & 255) as f32 / 255.0;
            let color = vk::ClearColorValue { float32: [part(16), part(8), part(0), part(24)] };
            for n in 0..t.colors.len() as u32 {
                parts.push(
                    vk::ClearAttachment::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .color_attachment(n)
                        .clear_value(vk::ClearValue { color }),
                );
            }
        }
        if what & 3 != 0 && t.depth.is_some() {
            let v = s.get(0x1d8c);
            let small = s.get(0x208) >> 5 & 7 == 1;
            let depth = if small { (v & 0xffff) as f32 / 65535.0 } else { ((v >> 8) as f64 / 16777215.0) as f32 };
            let mut aspect = vk::ImageAspectFlags::empty();
            if what & 1 != 0 {
                aspect |= vk::ImageAspectFlags::DEPTH;
            }
            if what & 2 != 0 && !small {
                aspect |= vk::ImageAspectFlags::STENCIL;
            }
            let depth_stencil = vk::ClearDepthStencilValue { depth, stencil: v & 255 };
            if !aspect.is_empty() {
                let value = vk::ClearValue { depth_stencil };
                parts.push(vk::ClearAttachment::default().aspect_mask(aspect).clear_value(value));
            }
        }
        if parts.is_empty() {
            return Ok(());
        }
        let c = self.begin_pass(&t, s)?;
        self.record(|| format!("clear {what:x} to {:x} and {:x}, {r:?}", s.get(0x1d90), s.get(0x1d8c)));
        let rect = vk::ClearRect {
            rect: vk::Rect2D {
                offset: vk::Offset2D { x: (r[0] * t.samples[0]) as i32, y: (r[1] * t.samples[1]) as i32 },
                extent: vk::Extent2D { width: r[2] * t.samples[0], height: r[3] * t.samples[1] },
            },
            base_array_layer: 0,
            layer_count: 1,
        };
        // SAFETY: a pass with these attachments is open, and the rectangle lies inside.
        unsafe { self.gpu.device.cmd_clear_attachments(c, &parts, &[rect]) };
        Ok(())
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrawData {
    scale: [f32; 4],
    offset: [f32; 4],
    bits: [u32; 4],
    array: [[u32; 4]; 16],
    fixed: [[f32; 4]; 16],
}
impl DrawData {
    fn bytes(&self) -> &[u8] {
        as_bytes(std::slice::from_ref(self))
    }
}
/// Only for types of 32-bit numbers without padding.
fn as_bytes<T: Copy>(v: &[T]) -> &[u8] {
    // SAFETY: every caller passes numbers without padding, and any byte may be read.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), size_of_val(v)) }
}

#[cfg(test)]
mod tests {
    use super::{Reach, expand, read_indices};

    #[test]
    fn short_indices_are_read_with_their_reach() {
        // Lengths around the 16 that are read at once, with the lowest, the highest and a cut at every place.
        for n in 3..70usize {
            for at in 0..n {
                let mut all: Vec<u16> = (0..n).map(|k| 0x7f00 + (k as u16 * 37) % 0x200).collect();
                (all[at], all[(at + 1) % n]) = (0x00ff, 0xff00);
                let mut expected = Reach { low: 0x00ff, high: 0xff00, cut: false };
                for cut in [false, true] {
                    if cut {
                        (all[(at + 2) % n], expected.cut) = (0xffff, true);
                    }
                    let bytes: Vec<u8> = all.iter().flat_map(|i| i.to_be_bytes()).collect();
                    let (mut list, mut reach) = (vec![7], Reach::default());
                    read_indices(&bytes, &mut list, &mut reach);
                    assert_eq!(reach, expected);
                    assert_eq!((list[0], &list[1..]), (7, &all[..]));
                }
            }
        }
    }

    fn list(p: u32, n: u32) -> Vec<u32> {
        let mut v = Vec::new();
        expand(p, n, |i| i + 10, &mut v);
        v
    }
    #[test]
    fn primitives_become_lists() {
        assert_eq!(list(5, 7), [10, 11, 12, 13, 14, 15]);
        assert_eq!(list(6, 4), [10, 11, 12, 12, 11, 13]);
        assert_eq!(list(7, 4), [10, 11, 12, 10, 12, 13]);
        assert_eq!(list(8, 5), [10, 11, 12, 10, 12, 13]);
        assert_eq!(list(9, 4), [10, 11, 13, 10, 13, 12]);
        assert_eq!(list(3, 3), [10, 11, 11, 12, 12, 10]);
        assert!(list(9, 1).is_empty() && list(4, 0).is_empty());
    }
}
