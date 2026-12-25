//! Drawing: from registers to pipelines, dynamic state and draw calls.

use crate::gpu::{Gpu, Image};
use crate::kept;
use crate::late::{Makers, Module, Order, Promise, Shape};
use crate::quick::{Code, Codes, Few, Map};
use crate::recipe::{self, Made, Recipe};
use crate::record::{Command, Deepen, Draw};
use crate::shader::{Stage, compile};
use crate::target::{DEPTH, Targets};
use crate::texture::Description;
use crate::vertex::{self, CHANGING};
use crate::{Renderer, State, Vertices, fragment, scale, view};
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
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub(crate) struct Dynamic {
    size: [u32; 2],
    scissor: [u32; 4],
    cull: u32,
    clockwise: bool,
    depth: (bool, bool, u32),
    bias: Option<[u32; 2]>,
    constants: u32,
    stencil: Option<[[u32; 7]; 2]>,
}

impl Dynamic {
    /// Sets what is not the same in `old`.
    ///
    /// # Safety
    /// The command buffer is recording, and nobody else uses it.
    pub unsafe fn set(&self, d: &ash::Device, c: vk::CommandBuffer, old: Option<&Dynamic>) {
        let (first, new, old) = (old.is_none(), self, old.unwrap_or(self));
        // SAFETY: as the caller promises.
        unsafe {
            if first || old.size != new.size {
                let v = vk::Viewport {
                    width: new.size[0] as f32,
                    height: new.size[1] as f32,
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
    }
}

pub(crate) struct Pipelines {
    pub layout: vk::PipelineLayout,
    cache: vk::PipelineCache,
    vertex: Map<vertex::Key, Arc<Module>>,
    fragment: Map<fragment::Key, Arc<Module>>,
    all: Map<Fixed, Promise>,
    /// The last draw's programs with their numbers, and its pipeline: the next one often has the same.
    last: Option<(vertex::Key, fragment::Key, [u32; 2])>,
    last_all: Option<(Fixed, Promise)>,
    /// Started when the first new pipeline is needed.
    makers: Option<Makers>,
    /// New ones since the last frame, and their records for the next start.
    ordered: Vec<(Promise, Vec<u8>)>,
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
    /// What units sampled in this frame that has nothing to do with targets, by their registers.
    sampled: Map<([u32; 8], u32), Sampled>,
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
            one(5, T::UNIFORM_BUFFER, v),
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
                last: None,
                last_all: None,
                makers: None,
                ordered: Vec::new(),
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
                sampled: Map::default(),
                log: None,
                prepared: None,
            })
        }
    }

    /// The next draw sets all its states again.
    pub(crate) fn forget_state(&mut self) {
        self.frame = u64::MAX;
    }
    /// Keeps what the finished ones of the new pipelines are made from.
    pub(crate) fn write_down(&mut self) {
        for (made, record) in self.ordered.extract_if(.., |o| o.0.get().is_some()) {
            if let (Some(log), Some(Ok(_))) = (&mut self.log, made.get()) {
                log.add(&record);
            }
        }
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
            Module::ready(*modules, module)
        };
        // A module that is there already may be the same one, so the other stays, unused.
        let v = self.vertex.entry(vertex).or_insert_with(|| number(m.vertex));
        let f = self.fragment.entry(fragment).or_insert_with(|| number(m.fragment));
        (fixed.vertex, fixed.fragment) = (v.number, f.number);
        self.all.entry(fixed).or_insert_with(|| Arc::new(Ok(m.pipeline).into()));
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

/// The answer for a texture unit, which holds as long as its registers, the frame and all targets stay the same. If the
/// texture has nothing to do with targets, only a new one can change that.
#[derive(Clone, Copy)]
struct Sampled {
    registers: [u32; 8],
    control: u32,
    frame: u64,
    clock: u64,
    apart: Option<u64>,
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
            self.ready()?;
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
                let device = &self.gpu.device;
                let v = module(device, DEEPEN_VERTEX, Stage::Vertex).map_err(|e| anyhow!(e))?;
                let f = module(device, DEEPEN_FRAGMENT, Stage::Fragment).map_err(|e| anyhow!(e))?;
                let fixed = Fixed {
                    vertex: 0,
                    fragment: 0,
                    topology: vk::PrimitiveTopology::TRIANGLE_LIST.as_raw(),
                    clamp: false,
                    formats: [vk::Format::UNDEFINED; 4],
                    count: 0,
                    depth: true,
                    blend: Default::default(),
                };
                let made = make(&self.gpu.device, self.pipelines.cache, self.pipelines.layout, &fixed, v, f)?;
                *self.pipelines.deepen.insert(made)
            }
        };
        self.ready()?;
        let (read, write) =
            (vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
        let c = self.surfaces.colors.get_mut(&place).unwrap();
        let (from, was) = ((c.image.image, c.image.aspect), std::mem::replace(&mut c.image.layout, read));
        let source = c.view;
        let d = self.surfaces.depths.get_mut(&place).unwrap();
        let (to, had) = ((d.image.image, d.image.aspect), std::mem::replace(&mut d.image.layout, write));
        let (depth, clear) = (d.view, d.is_new());
        self.later(Command::Barrier(from.0, from.1, was, read));
        self.later(Command::Barrier(to.0, to.1, had, write));
        self.later(Command::Deepen(Deepen { pipeline, source, sampler, depth, clear, size }));
        self.pipelines.forget_state();
        self.deepened(place);
        Ok(())
    }

    /// What unit `n` samples, and how the shader has to treat it.
    fn texture(&mut self, s: &State, n: u32) -> Result<(Texture, fragment::Unit, [f32; 4])> {
        let (registers, control) = (Self::unit(s, n), s.get(0x1840 + n * 4));
        self.ready()?;
        let (clock, frame, places) = (self.surfaces.clock, self.frame, self.surfaces.places);
        let holds = |k: &Sampled| k.frame == frame && (k.clock == clock || k.apart == Some(places));
        if let Some(k) = &self.pipelines.units[n as usize]
            && k.control == control
            && k.registers == registers
            && holds(k)
        {
            return Ok((k.texture, k.kind, k.size));
        }
        if let Some(k) = self.pipelines.sampled.get(&(registers, control)).filter(|k| holds(k)) {
            self.pipelines.units[n as usize] = Some(*k);
            return Ok((k.texture, k.kind, k.size));
        }
        let start = std::time::Instant::now();
        let (texture, kind, size) = self.find_texture(s, n)?;
        crate::new_work(5, start, 0);
        let (clock, frame) = (self.surfaces.clock, self.frame);
        let place = Description::new(&registers, control).map(|t| t.place);
        let apart = place.filter(|p| self.is_apart(*p)).map(|_| self.surfaces.places);
        let new = Sampled { registers, control, frame, clock, apart, texture, kind, size };
        self.pipelines.units[n as usize] = Some(new);
        if apart.is_some() {
            if self.pipelines.sampled.len() > 4096 {
                self.pipelines.sampled.clear();
            }
            self.pipelines.sampled.insert((registers, control), new);
        }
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
        let is_depth = t.is_depth();
        let compared = is_depth && !matches!(r[2] >> 28 & 7, 0 | 7);
        // Depth formats read what was drawn; the size of their elements is all that has to fit.
        let like = if is_depth { Description { format: 0x85, ..t } } else { t };
        if is_depth {
            self.deepen(t.place)?;
        }
        if let Some((view, deep)) = self.drawn(&like, r[4])? {
            let shadow = deep && compared;
            let sampler = self.sampler(&r, 1, shadow)?;
            let kind = match (deep, shadow) {
                (_, true) => Unit::Shadow,
                (true, _) => Unit::DepthAsColor,
                _ => Unit::Flat,
            };
            return Ok((Texture { view, sampler, layout }, kind, size));
        }
        // Depth that nothing drew, or not any more, is read from memory like any other texture.
        if is_depth && t.shape != crate::Shape::Flat {
            self.note(format!("texture format {:#x} in the shape {:?}", t.format, t.shape));
            return Ok((self.nothing()?, Unit::Flat, one));
        }
        if (is_depth || !self.assemble(&t)?) && !self.load(&t)? {
            return Ok((self.nothing()?, Unit::Flat, one));
        }
        let kind = match t.shape {
            _ if compared => Unit::Shadow,
            _ if is_depth => Unit::DepthAsColor,
            crate::Shape::Flat => Unit::Flat,
            crate::Shape::Volume => Unit::Volume,
            crate::Shape::Cube => Unit::Cube,
        };
        let sampler = self.sampler(&r, t.levels, compared)?;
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
        self.intend(&targets)?;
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
        let mut kept = None;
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
            Vertices::Indexed(ranges) if s.get(0x181c) >= kept::START && s.get(0x1820) & 15 == 0 => {
                let (offset, base) = (s.get(0x181c), s.get(0x173c));
                let mut count = 0;
                let whole = ranges.iter().all(|r| {
                    count += r.1;
                    r.0 + r.1 == count
                });
                match self.kept.find(&self.gpu, offset)? {
                    Some((buffer, l)) if whole && count == l.count && primitive == 5 && base <= 0xf_0000 => {
                        kept = Some(Shape::Kept(buffer, l.at as u64, count / 3 * 3, base as i32));
                        (base + l.reach.0 as u32, base + l.reach.1 as u32 + 1)
                    }
                    _ => {
                        self.note(format!("kept indices at {offset:#x} are not what was put there"));
                        return Ok(());
                    }
                }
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
        if high <= low || (indices.is_empty() && short.is_empty() && direct.is_none() && kept.is_none()) {
            return Ok(());
        }
        if primitive == 1 {
            indices = indices.iter().flat_map(|i| [0, 1, 2, 2, 1, 3].map(|corner| i * 4 + corner)).collect();
        }

        clock.lap(2);
        // Which bytes each attribute needs. Attributes that share an array are copied once.
        #[derive(Clone, Copy, Default)]
        struct Array {
            main: bool,
            start: u32,
            len: u32,
            stride: u32,
            first: u32,
        }
        let mut arrays = Few::<Array, 16>::default();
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
            for a in arrays.iter() {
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
        let mut starts = Few::<u32, 16>::default();
        for a in copied.iter() {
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
        let middle = scale::middle();
        let mut fit = [[1.0, 0.0]; 2];
        if middle != [1.0; 2] && (is_inset(s, &targets) || self.is_movie(s, &targets)) {
            fit = middle.map(|m| [m, 0.0]);
        } else if middle != [1.0; 2] && is_flat(s, &targets, used) {
            // The first attribute is the place.
            let (k, start) = place[0];
            let reach = match arrays.get(k) {
                Some(a) if !inline && vkey.attributes[0].kind == 2 => {
                    self.reach(s, a.main, start, a.stride, high - low)
                }
                _ => None,
            };
            // Texts and pictures keep their proportions, but plain areas, patterns and what was drawn before need not.
            let drawn = |n: usize| textures[n].is_some() && self.is_drawn(s, n as u32);
            let plain = |n: usize| textures[n].is_none() || Self::unit(s, n as u32)[2] & 15 == REPEATS;
            let stretch = (0..16).all(plain) || (0..16).any(drawn);
            fit = [0, 1].map(|n| scale::fit(reach.map(|r| r[n]), middle[n], stretch));
            self.record(|| format!("  flat, reaches {reach:?}, stretch {stretch}, fit {fit:?}"));
        }
        let f = |m: u32, n: u32| s.float(m + n * 4);
        let half = [size[0] as f32 / 2.0, size[1] as f32 / 2.0];
        let scale = |n: u32| f(0xa30, n) / half[n as usize] * fit[n as usize][0];
        let offset = |n: u32| {
            let [factor, more] = fit[n as usize];
            (f(0xa20, n) / half[n as usize] - 1.0) * factor + more * f(0xa30, n).signum()
        };
        d.scale = [scale(0), scale(1), f(0xa30, 2), 0.0];
        d.offset = [offset(0), offset(1), f(0xa20, 2), 0.0];
        d.bits = [s.get(0x1ff8), s.get(0x1ee0), size[0], size[1]];
        let draw_at = self.upload(d.bytes(), 256)?;

        let constants_at = [self.constants_part(s, 0, used)?, self.constants_part(s, 1, used)?];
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
        // What one of the host's pixels is of the program's.
        let real = targets.real(self.scale(&targets, s));
        let one = [0, 1].map(|n| targets.size[n] as f32 / real[n] as f32);
        let center = if window >> 16 & 1 != 0 { -0.5 } else { 0.0 };
        px[2] = if window >> 12 & 1 != 0 {
            [one[0], -one[1], center, (window & 0xfff) as f32 + center]
        } else {
            [one[0], one[1], center, center]
        };
        px[3..].copy_from_slice(&sizes);
        let px_at = self.upload(as_bytes(&px), 256)?;
        let index_at = if direct.is_some() || kept.is_some() {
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
            for a in arrays.iter() {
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
        let promise = self.pipeline(s, &targets, vkey, key, start & 511, topology)?;
        if self.recorded.is_some() {
            // The pictures of each pass would come too early otherwise.
            promise.wait();
        }
        let pipeline = match promise.get() {
            Some(Ok(p)) => Some(*p),
            Some(Err(e)) => {
                self.note(e.clone());
                return Ok(());
            }
            None => None,
        };
        clock.lap(5);
        if pipeline.is_none() {
            self.begin_late()?;
        }
        self.begin_pass(&targets, s)?;
        if s.get(0xa74) != 0 && s.get(0xa70) != 0 {
            self.depth_changes(&targets);
        }
        clock.lap(6);
        if self.recorded.is_some() {
            let a = attributes[0];
            if a.kind == 2 && !inline {
                let (k, start) = place[0];
                let r = &arrays[k];
                let mut b = [[f32::MAX, f32::MIN]; 3];
                for i in 0..high - low {
                    let raw = (self.fetch)(r.main, start + i * r.stride, a.size as u32 * 4).unwrap_or_default();
                    for (b, w) in b.iter_mut().zip(raw.chunks_exact(4)) {
                        let v = f32::from_be_bytes(w.try_into().unwrap());
                        *b = [b[0].min(v), b[1].max(v)];
                    }
                }
                self.record(|| format!("  box {b:?} constants {used:?} of {} vertices", high - low));
            }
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
        self.dynamic(s, &targets, primitive == 1, fit);
        self.begin_query(&s.constants);

        let ring = self.now().ring.buffer;
        let buffers = [
            (mirror.unwrap_or(ring), 0, vk::WHOLE_SIZE),
            (ring, draw_at, size_of::<DrawData>() as u64),
            (ring, constants_at[0], CHANGING as u64 * 16),
            (ring, k_at, k.len() as u64 * 16),
            (ring, px_at, 19 * 16),
            (ring, constants_at[1], (512 - CHANGING as u64) * 16),
        ];
        let shape = if let Some(shape) = kept {
            shape
        } else if let Some((first, count)) = direct {
            Shape::Direct(first, count / 3 * 3)
        } else if !short.is_empty() {
            Shape::Short(index_at, short.len() as u32, short_base as i32)
        } else {
            Shape::Long(index_at, indices.len() as u32)
        };
        let used = textures.iter().enumerate().filter_map(|(n, t)| Some((n as u32, t.as_ref()?)));
        let images = used.map(|(n, t)| (n, t.view, t.sampler, t.layout)).collect();
        let new = pipeline.filter(|p| self.pipelines.bound != Some(*p));
        self.pipelines.bound = pipeline.or(self.pipelines.bound);
        // A pass is open, the pipeline fits its formats, and all buffers and views live until the frame ends.
        let shape_now = pipeline.map(|_| shape);
        self.later(Command::Draw(Draw { pipeline: new, buffers, images, shape: shape_now, ring }));
        if pipeline.is_none() {
            self.end_late(promise, shape)?;
        }
        (self.indices, self.short_indices) = (indices, short);
        clock.lap(7);
        Ok(())
    }

    /// Where the first or the second part of the vertex constants is, of which a program reads this range.
    fn constants_part(&mut self, s: &State, part: usize, used: (u32, u32)) -> Result<u64> {
        let (from, to) = [(0, CHANGING), (CHANGING, 512)][part];
        let (low, high) = (used.0.clamp(from, to), used.1.clamp(from, to));
        let version = s.constants_version[part];
        if let Some((at, had, (first, end))) = self.constants[part]
            && (low >= high || had == version && first <= low && high <= end)
        {
            return Ok(at);
        }
        // Room for all of them, so that the shader finds each at its number, but only what it reads.
        let (at, room) = self.room((to - from) as u64 * 16, 256)?;
        let raw = as_bytes(&s.constants[low as usize..high.max(low) as usize]);
        // SAFETY: `room` gave space for all of the part, and the range lies in it.
        unsafe { room.add((low - from) as usize * 16).copy_from_nonoverlapping(raw.as_ptr(), raw.len()) };
        self.constants[part] = Some((at, version, (low, high)));
        Ok(at)
    }

    /// Makes sure that what one draw uploads ends up in one buffer.
    fn reserve(&mut self, bytes: u64) -> Result<()> {
        self.ready()?;
        let f = self.now();
        if f.used + bytes > f.ring.size {
            self.submit(None)?;
            self.ready()?;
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
    ) -> Result<Promise> {
        let p = &mut self.pipelines;
        let [vertex, fragment] = match &p.last {
            Some((v, f, numbers)) if *v == vkey && *f == fkey => *numbers,
            _ => {
                if !p.vertex.contains_key(&vkey) || !p.fragment.contains_key(&fkey) {
                    p.take_prepared(usize::MAX);
                    let modules = &mut p.modules;
                    let mut new = || {
                        *modules += 1;
                        Module::new(*modules)
                    };
                    if !p.vertex.contains_key(&vkey) {
                        p.vertex.insert(vkey.clone(), new());
                    }
                    if !p.fragment.contains_key(&fkey) {
                        p.fragment.insert(fkey.clone(), new());
                    }
                }
                let numbers = [p.vertex[&vkey].number, p.fragment[&fkey].number];
                p.last = Some((vkey.clone(), fkey.clone(), numbers));
                numbers
            }
        };
        let mut fixed = Fixed {
            vertex,
            fragment,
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
        if let Some((_, promise)) = p.last_all.as_ref().filter(|l| l.0 == fixed) {
            return Ok(promise.clone());
        }
        if let Some(promise) = p.all.get(&fixed) {
            let promise = promise.clone();
            p.last_all = Some((fixed, promise.clone()));
            return Ok(promise);
        }
        let (v, f) = (&p.vertex[&vkey], &p.fragment[&fkey]);
        let to = Promise::default();
        p.all.insert(fixed.clone(), to.clone());
        let (vertex, fragment) = ((vkey.clone(), start, v.clone()), (fkey.clone(), f.clone()));
        let order = Order { vertex, fragment, fixed: fixed.clone(), to: to.clone() };
        (fixed.vertex, fixed.fragment) = (0, 0);
        p.ordered.push((to.clone(), Recipe { vertex: vkey, start, fragment: fkey, fixed }.record()));
        let makers = match p.makers.take() {
            Some(m) => m,
            None => Makers::new(&self.gpu.device, p.cache, p.layout)?,
        };
        p.makers.insert(makers).order(order);
        Ok(to)
    }

    fn dynamic(&mut self, s: &State, t: &Targets, points: bool, fit: [[f32; 2]; 2]) {
        let size = t.real(self.scale(t, s));
        let side = |back: u32| {
            let b = 0x20 * back;
            [0x330, 0x334, 0x338, 0x32c, 0x33c, 0x340, 0x344].map(|m| s.get(m + b))
        };
        let new = Dynamic {
            size,
            scissor: self.scissor(s, t, fit),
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
        let old = std::mem::replace(&mut self.pipelines.dynamic, new);
        if first || old != new {
            self.later(Command::Dynamic(new, (!first).then_some(old)));
        }
    }

    /// Scissor and viewport rectangle, cut to the target.
    fn scissor(&self, s: &State, t: &Targets, fit: [[f32; 2]; 2]) -> [u32; 4] {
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
        // It moves with what is drawn. Down is the other way round there.
        self.real_rectangle(s, t, fitted(r, t.size, [fit[0], [fit[1][0], -fit[1][1]]]))
    }

    /// From where to where the vertices go across and down, from -1 to 1 for the whole picture. The program
    /// moves them with its first four constants.
    fn reach(&self, s: &State, main: bool, start: u32, stride: u32, count: u32) -> Option<[[f32; 2]; 2]> {
        // The longest text has a few hundred.
        if !(1..=4096).contains(&count) || stride < 8 {
            return None;
        }
        let data = (self.fetch)(main, start, (count - 1) * stride + 8)?;
        let k = [0, 1, 3].map(|n| s.constants[n].map(f32::from_bits));
        let mut reach = [[f32::MAX, f32::MIN]; 2];
        for raw in data.chunks(stride as usize) {
            let [x, y] = [0, 4].map(|b| f32::from_be_bytes([raw[b], raw[b + 1], raw[b + 2], raw[b + 3]]));
            for (n, r) in reach.iter_mut().enumerate() {
                let v = x * k[0][n] + y * k[1][n] + k[2][n];
                *r = [r[0].min(v), r[1].max(v)];
            }
        }
        Some(reach)
    }
    /// Whether this unit samples something that was drawn as a picture.
    fn is_drawn(&self, s: &State, n: u32) -> bool {
        let t = Description::new(&Self::unit(s, n), s.get(0x1840 + n * 4));
        t.is_some_and(|t| !self.is_apart(t.place))
    }
    /// Whether this puts a picture of a movie on the whole target. The program decodes them into memory itself, with the
    /// channels the other way round than in everything that it draws.
    fn is_movie(&self, s: &State, t: &Targets) -> bool {
        const TURNED: u32 = 0xa993;
        let unit = Self::unit(s, 0);
        t.size == PICTURE
            && unit[4] & 0xffff == TURNED
            && Description::new(&unit, s.get(0x1840))
                .is_some_and(|d| d.linear && [d.width, d.height] == PICTURE && self.is_apart(d.place))
    }
    /// In the host's pixels.
    fn real_rectangle(&self, s: &State, t: &Targets, r: [u32; 4]) -> [u32; 4] {
        let [across, down] = t.samples;
        scale::rectangle([r[0] * across, r[1] * down, r[2] * across, r[3] * down], self.scale(t, s))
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
        if t.size == PICTURE {
            r = fitted(r, t.size, scale::middle().map(|m| [m, 0.0]));
        }
        let mut parts = Few::<_, 5>::default();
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
        self.begin_pass(&t, s)?;
        if what & 1 != 0 {
            self.depth_changes(&t);
        }
        self.record(|| format!("clear {what:x} to {:x} and {:x}, {r:?}", s.get(0x1d90), s.get(0x1d8c)));
        let [x, y, width, height] = self.real_rectangle(s, &t, r);
        if width == 0 || height == 0 {
            return Ok(());
        }
        let rect = vk::ClearRect {
            rect: vk::Rect2D {
                offset: vk::Offset2D { x: x as i32, y: y as i32 },
                extent: vk::Extent2D { width, height },
            },
            base_array_layer: 0,
            layer_count: 1,
        };
        // A pass with these attachments is open, and the rectangle lies inside.
        self.later(Command::Clear(parts, rect));
        Ok(())
    }
}

/// How a texture goes on outside of itself.
const REPEATS: u32 = 1;
const PICTURE: [u32; 2] = [1280, 720];
/// Whether the program draws into a part of the picture only, like the machine in a frame of the workshop.
fn is_inset(s: &State, t: &Targets) -> bool {
    let len = |n: u32| s.get(0xa00 + 4 * n) >> 16;
    t.size == PICTURE && (0..2).any(|n| len(n) != 0 && len(n) < PICTURE[n as usize])
}
/// A rectangle of the program's pixels after [`scale::fit`] in both directions. The whole picture stays.
fn fitted(mut r: [u32; 4], size: [u32; 2], fit: [[f32; 2]; 2]) -> [u32; 4] {
    for n in (0..2).filter(|n| fit[*n] != [1.0, 0.0]) {
        if r[n + 2] == size[n] {
            continue;
        }
        let half = size[n] as f32 / 2.0;
        let new = |v: u32| (half + (v as f32 - half) * fit[n][0] + half * fit[n][1]).round().max(0.0) as u32;
        let end = new(r[n] + r[n + 2]).min(size[n]);
        r[n] = new(r[n]);
        r[n + 2] = end.saturating_sub(r[n]);
    }
    r
}
/// Whether this is a menu, a text or the like, which the program puts on top of a finished picture in pixels and without
/// depth. Its matrix then has nothing to do with distance.
fn is_flat(s: &State, t: &Targets, used: (u32, u32)) -> bool {
    let whole = t.size == PICTURE && t.colors.len() == 1 && t.colors[0].1 == vk::Format::B8G8R8A8_UNORM;
    let last = |n: usize| f32::from_bits(s.constants[n][3]);
    whole && s.get(0xa74) == 0 && used.0 == 0 && used.1 >= 4 && [0, 1, 2, 3].map(last) == [0.0, 0.0, 0.0, 1.0]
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
