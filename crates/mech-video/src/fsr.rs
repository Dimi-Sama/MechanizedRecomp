//! Makes a picture larger for the window with sharper edges than plain blending gives.
//!
//! These are the two steps of AMD FidelityFX Super Resolution 1.0, written anew in WGSL after AMD's published shader headers
//! (MIT licence, see THIRD_PARTY.md): the first one looks for the direction of edges and samples along them, the second one
//! sharpens. Both need nothing but the finished picture.

use crate::barrier;
use crate::gpu::{Gpu, Image};
use crate::shader::{Stage, compile};
use anyhow::{Result, anyhow};
use ash::vk;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static ON: AtomicBool = AtomicBool::new(false);
pub fn set_upscaling(on: bool) {
    ON.store(on, Relaxed);
}
pub fn upscaling() -> bool {
    ON.load(Relaxed)
}

const VERTEX: &str = "
struct Out { @builtin(position) place: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex fn main(@builtin(vertex_index) n: u32) -> Out {
    let uv = vec2<f32>(f32(n << 1u & 2u), f32(n & 2u));
    return Out(vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0), uv);
}";

/// Its twelve samples have these names around the place `f`, which is the one up and to the left:
/// ```text
///     b c
///   e f g h
///   i j k l
///     n o
/// ```
const LARGER: &str = "
@group(0) @binding(0) var picture: texture_2d<f32>;

fn at(p: vec2<i32>, x: i32, y: i32) -> vec3<f32> {
    let most = vec2<i32>(textureDimensions(picture)) - 1;
    return textureLoad(picture, clamp(p + vec2<i32>(x, y), vec2<i32>(0), most), 0).rgb;
}
fn luma(c: vec3<f32>) -> f32 { return c.b * 0.5 + (c.r * 0.5 + c.g); }

struct Edge { way: vec2<f32>, long: f32 }
fn find(e: Edge, w: f32, a: f32, b: f32, c: f32, d: f32, f: f32) -> Edge {
    var x = 1.0 / max(max(abs(d - c), abs(c - b)), 1e-5);
    var y = 1.0 / max(max(abs(f - c), abs(c - a)), 1e-5);
    let way = vec2<f32>(d - b, f - a);
    x = saturate(abs(way.x) * x);
    y = saturate(abs(way.y) * y);
    return Edge(e.way + way * w, e.long + (x * x + y * y) * w);
}
fn tap(sum: vec4<f32>, off: vec2<f32>, way: vec2<f32>, long: vec2<f32>, lob: f32, cut: f32, c: vec3<f32>) -> vec4<f32> {
    let v = vec2<f32>(off.x * way.x + off.y * way.y, off.y * way.x - off.x * way.y) * long;
    let d = min(dot(v, v), cut);
    var b = 0.4 * d - 1.0;
    var a = lob * d - 1.0;
    b = 1.5625 * (b * b) - 0.5625;
    let w = b * (a * a);
    return sum + vec4<f32>(c * w, w);
}

@fragment fn main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let place = uv * vec2<f32>(textureDimensions(picture)) - 0.5;
    let p = vec2<i32>(floor(place));
    let t = fract(place);
    let b = at(p, 0, -1); let c = at(p, 1, -1);
    let e = at(p, -1, 0); let f = at(p, 0, 0); let g = at(p, 1, 0); let h = at(p, 2, 0);
    let i = at(p, -1, 1); let j = at(p, 0, 1); let k = at(p, 1, 1); let l = at(p, 2, 1);
    let n = at(p, 0, 2); let o = at(p, 1, 2);
    let bl = luma(b); let cl = luma(c); let el = luma(e); let fl = luma(f); let gl = luma(g); let hl = luma(h);
    let il = luma(i); let jl = luma(j); let kl = luma(k); let ll = luma(l); let nl = luma(n); let ol = luma(o);

    var edge = Edge(vec2<f32>(0.0), 0.0);
    edge = find(edge, (1.0 - t.x) * (1.0 - t.y), bl, el, fl, gl, jl);
    edge = find(edge, t.x * (1.0 - t.y), cl, fl, gl, hl, kl);
    edge = find(edge, (1.0 - t.x) * t.y, fl, il, jl, kl, nl);
    edge = find(edge, t.x * t.y, gl, jl, kl, ll, ol);

    var way = vec2<f32>(1.0, 0.0);
    let size = dot(edge.way, edge.way);
    if size >= 1.0 / 32768.0 { way = edge.way * inverseSqrt(size); }
    let half = edge.long * 0.5;
    let much = half * half;
    let stretch = 1.0 / max(abs(way.x), abs(way.y));
    let long = vec2<f32>(1.0 + (stretch - 1.0) * much, 1.0 - 0.5 * much);
    let lob = 0.5 + ((0.25 - 0.04) - 0.5) * much;
    let cut = 1.0 / lob;

    var s = vec4<f32>(0.0);
    s = tap(s, vec2<f32>(0.0, -1.0) - t, way, long, lob, cut, b);
    s = tap(s, vec2<f32>(1.0, -1.0) - t, way, long, lob, cut, c);
    s = tap(s, vec2<f32>(-1.0, 1.0) - t, way, long, lob, cut, i);
    s = tap(s, vec2<f32>(0.0, 1.0) - t, way, long, lob, cut, j);
    s = tap(s, vec2<f32>(0.0, 0.0) - t, way, long, lob, cut, f);
    s = tap(s, vec2<f32>(-1.0, 0.0) - t, way, long, lob, cut, e);
    s = tap(s, vec2<f32>(1.0, 1.0) - t, way, long, lob, cut, k);
    s = tap(s, vec2<f32>(2.0, 1.0) - t, way, long, lob, cut, l);
    s = tap(s, vec2<f32>(2.0, 0.0) - t, way, long, lob, cut, h);
    s = tap(s, vec2<f32>(1.0, 0.0) - t, way, long, lob, cut, g);
    s = tap(s, vec2<f32>(1.0, 2.0) - t, way, long, lob, cut, o);
    s = tap(s, vec2<f32>(0.0, 2.0) - t, way, long, lob, cut, n);
    // Never darker or brighter than the four around it, so that no edge gets a halo.
    let low = min(min(f, g), min(j, k));
    let high = max(max(f, g), max(j, k));
    return vec4<f32>(clamp(s.rgb / s.a, low, high), 1.0);
}";

/// The strength is 2^-0.2 of the most, as AMD proposes.
const SHARPER: &str = "
@group(0) @binding(0) var picture: texture_2d<f32>;

fn at(p: vec2<i32>, x: i32, y: i32) -> vec3<f32> {
    let most = vec2<i32>(textureDimensions(picture)) - 1;
    return textureLoad(picture, clamp(p + vec2<i32>(x, y), vec2<i32>(0), most), 0).rgb;
}
@fragment fn main(@builtin(position) place: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(place.xy);
    let b = at(p, 0, -1); let d = at(p, -1, 0); let e = at(p, 0, 0); let f = at(p, 1, 0); let h = at(p, 0, 1);
    let low = min(min(b, d), min(f, h));
    let high = max(max(b, d), max(f, h));
    let dark = min(low, e) / max(4.0 * high, vec3<f32>(1e-5));
    let light = (1.0 - max(high, e)) / min(4.0 * low - 4.0, vec3<f32>(-1e-5));
    let each = max(-dark, light);
    let lobe = max(-0.1875, min(max(max(each.r, each.g), each.b), 0.0)) * 0.8705506;
    return vec4<f32>((lobe * (b + d + f + h) + e) / (4.0 * lobe + 1.0), 1.0);
}";

const FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;

/// An image that one step draws and the next one reads.
struct Part {
    image: Image,
    view: vk::ImageView,
}
pub(crate) struct Fsr {
    layout: vk::PipelineLayout,
    /// Larger, and sharper.
    steps: [vk::Pipeline; 2],
    /// A copy of the picture, the larger one, and the sharper one, with the two sizes that they are for.
    parts: Option<([Part; 3], [[u32; 2]; 2])>,
}

impl Fsr {
    pub fn new(gpu: &Gpu) -> Result<Fsr> {
        let d = &gpu.device;
        let binding = [vk::DescriptorSetLayoutBinding::default()
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
        let flags = vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR;
        // SAFETY: plain creation calls; what they point to lives through them. All of it stays until the process ends.
        unsafe {
            let info = vk::DescriptorSetLayoutCreateInfo::default().flags(flags).bindings(&binding);
            let unit = d.create_descriptor_set_layout(&info, None)?;
            let layout =
                d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&[unit]), None)?;
            let module = |wgsl: &str, stage: Stage| -> Result<vk::ShaderModule> {
                let code = compile(wgsl, stage).map_err(|e| anyhow!("the shaders for larger pictures: {e}"))?;
                Ok(d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)?)
            };
            let vertex = module(VERTEX, Stage::Vertex)?;
            let step = |fragment: &str| -> Result<vk::Pipeline> {
                let fragment = module(fragment, Stage::Fragment)?;
                let stage = |kind, module| {
                    vk::PipelineShaderStageCreateInfo::default().stage(kind).module(module).name(c"main")
                };
                let stages =
                    [stage(vk::ShaderStageFlags::VERTEX, vertex), stage(vk::ShaderStageFlags::FRAGMENT, fragment)];
                let input = vk::PipelineVertexInputStateCreateInfo::default();
                let assembly =
                    vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
                let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
                let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
                let samples = vk::PipelineMultisampleStateCreateInfo::default()
                    .rasterization_samples(vk::SampleCountFlags::TYPE_1);
                let all =
                    [vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)];
                let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&all);
                let states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
                let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&states);
                let mut formats = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&[FORMAT]);
                let info = vk::GraphicsPipelineCreateInfo::default()
                    .stages(&stages)
                    .vertex_input_state(&input)
                    .input_assembly_state(&assembly)
                    .viewport_state(&viewport)
                    .rasterization_state(&raster)
                    .multisample_state(&samples)
                    .color_blend_state(&blend)
                    .dynamic_state(&dynamic)
                    .layout(layout)
                    .push_next(&mut formats);
                let made = d.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None);
                d.destroy_shader_module(fragment, None);
                Ok(made.map_err(|e| anyhow!("{:?}", e.1))?[0])
            };
            let steps = [step(LARGER)?, step(SHARPER)?];
            d.destroy_shader_module(vertex, None);
            Ok(Fsr { layout, steps, parts: None })
        }
    }

    /// Makes room for pictures of these sizes. What was there before is given back, for when the chip is done with it.
    pub fn prepare(&mut self, gpu: &mut Gpu, sizes: [[u32; 2]; 2]) -> Result<Option<([Image; 3], [vk::ImageView; 3])>> {
        if self.parts.as_ref().is_some_and(|p| p.1 == sizes) {
            return Ok(None);
        }
        let mut part = |size: [u32; 2], usage| -> Result<Part> {
            let image = gpu.image(vk::ImageType::TYPE_2D, FORMAT, [size[0], size[1], 1], 1, false, usage)?;
            let info = vk::ImageViewCreateInfo::default()
                .image(image.image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(FORMAT)
                .subresource_range(WHOLE);
            // SAFETY: a plain creation call for a live image.
            let view = unsafe { gpu.device.create_image_view(&info, None)? };
            Ok(Part { image, view })
        };
        use vk::ImageUsageFlags as U;
        let parts = [
            part(sizes[0], U::TRANSFER_DST | U::SAMPLED)?,
            part(sizes[1], U::COLOR_ATTACHMENT | U::SAMPLED)?,
            part(sizes[1], U::COLOR_ATTACHMENT | U::TRANSFER_SRC)?,
        ];
        let old = self.parts.replace((parts, sizes));
        Ok(old.map(|(p, _)| {
            let views = [p[0].view, p[1].view, p[2].view];
            (p.map(|p| p.image), views)
        }))
    }

    /// Records both steps for a picture that lies ready to be copied. The result does too.
    pub fn draw(&self, gpu: &Gpu, c: vk::CommandBuffer, picture: vk::Image) -> vk::Image {
        use vk::ImageLayout as L;
        let ([copy, larger, sharper], [small, large]) = self.parts.as_ref().expect("prepared before");
        let color = vk::ImageAspectFlags::COLOR;
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(color).layer_count(1);
        let ends = [vk::Offset3D::default(), vk::Offset3D { x: small[0] as i32, y: small[1] as i32, z: 1 }];
        let same = vk::ImageBlit::default()
            .src_subresource(layers)
            .src_offsets(ends)
            .dst_subresource(layers)
            .dst_offsets(ends);
        barrier(gpu, c, copy.image.image, color, L::UNDEFINED, L::TRANSFER_DST_OPTIMAL);
        let d = &gpu.device;
        // SAFETY: both images are in the named layouts and as large as the area. It also turns one format into the other.
        unsafe {
            let (from, to) = (L::TRANSFER_SRC_OPTIMAL, L::TRANSFER_DST_OPTIMAL);
            d.cmd_blit_image(c, picture, from, copy.image.image, to, &[same], vk::Filter::NEAREST);
        }
        barrier(gpu, c, copy.image.image, color, L::TRANSFER_DST_OPTIMAL, L::SHADER_READ_ONLY_OPTIMAL);
        let area =
            vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: large[0], height: large[1] } };
        let view = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: large[0] as f32,
            height: large[1] as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        for (pipeline, from, to, then) in [
            (self.steps[0], copy, larger, L::SHADER_READ_ONLY_OPTIMAL),
            (self.steps[1], larger, sharper, L::TRANSFER_SRC_OPTIMAL),
        ] {
            barrier(gpu, c, to.image.image, color, L::UNDEFINED, L::COLOR_ATTACHMENT_OPTIMAL);
            let target = [vk::RenderingAttachmentInfo::default()
                .image_view(to.view)
                .image_layout(L::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::DONT_CARE)
                .store_op(vk::AttachmentStoreOp::STORE)];
            let info = vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&target);
            let read =
                [vk::DescriptorImageInfo::default().image_view(from.view).image_layout(L::SHADER_READ_ONLY_OPTIMAL)];
            let write = [vk::WriteDescriptorSet::default()
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(&read)];
            let point = vk::PipelineBindPoint::GRAPHICS;
            // SAFETY: the pipeline was made for this layout and format, and all images are in the named layouts.
            unsafe {
                d.cmd_begin_rendering(c, &info);
                d.cmd_bind_pipeline(c, point, pipeline);
                d.cmd_set_viewport(c, 0, &[view]);
                d.cmd_set_scissor(c, 0, &[area]);
                gpu.push.cmd_push_descriptor_set(c, point, self.layout, 0, &write);
                d.cmd_draw(c, 3, 1, 0, 0);
                d.cmd_end_rendering(c);
            }
            barrier(gpu, c, to.image.image, color, L::COLOR_ATTACHMENT_OPTIMAL, then);
        }
        sharper.image.image
    }
}
const WHOLE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};
/// Whether a picture gets larger, so that this has something to do. A pixel more is only rounding.
pub(crate) fn wanted(small: [u32; 2], large: [u32; 2]) -> bool {
    upscaling() && small[0] + 1 < large[0] && small[1] + 1 < large[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shaders_are_good() {
        for (code, stage) in [(VERTEX, Stage::Vertex), (LARGER, Stage::Fragment), (SHARPER, Stage::Fragment)] {
            assert!(!compile(code, stage).unwrap().is_empty());
        }
    }

    /// Draws a picture larger, if this computer has a graphics chip that can. Pixels are blue, green, red and one more.
    fn larger(picture: &[[u8; 4]], small: [u32; 2], large: [u32; 2]) -> Option<Vec<[u8; 4]>> {
        use vk::ImageLayout as L;
        let mut gpu = Gpu::new(None).map_err(|e| eprintln!("not tried without a graphics chip: {e:#}")).ok()?;
        let mut f = Fsr::new(&gpu).unwrap();
        assert!(f.prepare(&mut gpu, [small, large]).unwrap().is_none());
        assert!(f.prepare(&mut gpu, [small, large]).unwrap().is_none());
        let bytes = (large[0] * large[1] * 4) as u64;
        let usage = vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST;
        let buffer = gpu.buffer(bytes, usage, true).unwrap();
        let size = [small[0], small[1], 1];
        let usage = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
        let from = gpu.image(vk::ImageType::TYPE_2D, FORMAT, size, 1, false, usage).unwrap();
        let d = gpu.device.clone();
        let color = vk::ImageAspectFlags::COLOR;
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(color).layer_count(1);
        let whole = |s: [u32; 2]| {
            let extent = vk::Extent3D { width: s[0], height: s[1], depth: 1 };
            [vk::BufferImageCopy::default().image_subresource(layers).image_extent(extent)]
        };
        // SAFETY: the buffer is larger than both pictures, all commands are done before it is read, and nothing else runs.
        unsafe {
            buffer.mapped.cast::<[u8; 4]>().copy_from_nonoverlapping(picture.as_ptr(), picture.len());
            let info = vk::CommandPoolCreateInfo::default().queue_family_index(gpu.family);
            let pool = d.create_command_pool(&info, None).unwrap();
            let info = vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1);
            let c = d.allocate_command_buffers(&info).unwrap()[0];
            d.begin_command_buffer(c, &vk::CommandBufferBeginInfo::default()).unwrap();
            barrier(&gpu, c, from.image, color, L::UNDEFINED, L::TRANSFER_DST_OPTIMAL);
            d.cmd_copy_buffer_to_image(c, buffer.buffer, from.image, L::TRANSFER_DST_OPTIMAL, &whole(small));
            barrier(&gpu, c, from.image, color, L::TRANSFER_DST_OPTIMAL, L::TRANSFER_SRC_OPTIMAL);
            let to = f.draw(&gpu, c, from.image);
            d.cmd_copy_image_to_buffer(c, to, L::TRANSFER_SRC_OPTIMAL, buffer.buffer, &whole(large));
            d.end_command_buffer(c).unwrap();
            let all = [c];
            d.queue_submit(gpu.queue, &[vk::SubmitInfo::default().command_buffers(&all)], vk::Fence::null()).unwrap();
            d.device_wait_idle().unwrap();
            Some(std::slice::from_raw_parts(buffer.mapped.cast(), (large[0] * large[1]) as usize).to_vec())
        }
    }

    #[test]
    fn edges_stay_edges_and_areas_stay_even() {
        let (small, large) = ([64, 36], [160, 90]);
        // Bright on one side of a slanted line, dark on the other.
        let side = |x: f32, y: f32| x * 0.6 + y * 0.8 > 34.0;
        let (dark, bright) = ([40, 30, 20, 255], [180, 200, 220, 255]);
        let pixels = (0..small[0] * small[1]).map(|n| ((n % small[0]) as f32 + 0.5, (n / small[0]) as f32 + 0.5));
        let picture: Vec<_> = pixels.map(|(x, y)| if side(x, y) { bright } else { dark }).collect();
        let Some(new) = larger(&picture, small, large) else { return };
        let mut wrong = 0;
        for (n, p) in new.iter().enumerate() {
            let place = |n: u32, k: usize| (n as f32 + 0.5) * small[k] as f32 / large[k] as f32;
            let (x, y) = (place(n as u32 % large[0], 0), place(n as u32 / large[0], 1));
            let far = (x * 0.6 + y * 0.8 - 34.0).abs();
            let want = if side(x, y) { bright } else { dark };
            let off = (0..3).map(|c| p[c].abs_diff(want[c])).max().unwrap();
            assert!(far < 2.0 || off <= 1, "{x} {y}: {p:?}");
            wrong += (far > 0.8 && off > 60) as u32;
        }
        // Plain blending would leave a blurred band here.
        assert!(wrong < 40, "{wrong} pixels beside the edge");
    }
}
