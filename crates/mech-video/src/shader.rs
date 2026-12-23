//! From WGSL to SPIR-V.

use naga::back::spv;
use naga::proc::{BoundsCheckPolicies, BoundsCheckPolicy};
use naga::valid::{Capabilities, ValidationFlags, Validator};

#[derive(Clone, Copy, Debug)]
pub enum Stage {
    Vertex,
    Fragment,
}

pub fn compile(wgsl: &str, stage: Stage) -> Result<Vec<u32>, String> {
    let module = naga::front::wgsl::parse_str(wgsl).map_err(|e| e.emit_to_string(wgsl))?;
    // Games sample textures inside conditions, with the undefined derivatives that this gives on any chip.
    let flags = ValidationFlags::all() - ValidationFlags::CONTROL_FLOW_UNIFORMITY;
    let info = Validator::new(flags, Capabilities::all()).validate(&module).map_err(|e| e.emit_to_string(wgsl))?;
    let none = BoundsCheckPolicy::Unchecked;
    // A texture and its sampler are one binding: devices promise room for only 32.
    let mut binding_map = spv::BindingMap::default();
    for u in 0..16 {
        let to =
            spv::BindingInfo { descriptor_set: 0, binding: 8 + u, binding_array_size: None, external_texture: false };
        binding_map.insert(naga::ResourceBinding { group: 0, binding: 24 + u }, to);
    }
    let options = spv::Options {
        binding_map,
        lang_version: (1, 3),
        flags: spv::WriterFlags::empty(),
        // Every index is a constant, clamped in the shader, or inside what the draw uploaded.
        bounds_check_policies: BoundsCheckPolicies { index: none, buffer: none, image_load: none, binding_array: none },
        ..Default::default()
    };
    let shader_stage = match stage {
        Stage::Vertex => naga::ShaderStage::Vertex,
        Stage::Fragment => naga::ShaderStage::Fragment,
    };
    let entry = spv::PipelineOptions { shader_stage, entry_point: "main".into() };
    spv::write_vec(&module, &info, &options, Some(&entry)).map_err(|e| e.to_string())
}
