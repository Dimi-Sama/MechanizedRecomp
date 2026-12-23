//! What earlier runs drew with, made again in the background before it is needed.
//!
//! Translating a program and building its pipeline takes milliseconds, which shows as a jerk when an effect appears for
//! the first time. The file only says what was drawn: programs as the game gave them, and the state that is part of a
//! pipeline. The driver keeps the results of the last step itself.

use crate::pipeline::{Blend, Fixed, make, module};
use crate::quick::Code;
use crate::shader::Stage;
use crate::{fragment, vertex};
use anyhow::Result;
use ash::vk;
use mech_cache::{Log, Words};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};

/// Everything one pipeline is made from. The program numbers in `fixed` mean nothing here.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Recipe {
    pub vertex: vertex::Key,
    pub start: u32,
    pub fragment: fragment::Key,
    pub fixed: Fixed,
}
pub(crate) struct Made {
    pub recipe: Recipe,
    pub vertex: vk::ShaderModule,
    pub fragment: vk::ShaderModule,
    pub pipeline: vk::Pipeline,
}

/// Layout of the records.
const RECORDS: u32 = 0x4750_0001;

impl Recipe {
    pub fn record(&self) -> Vec<u8> {
        let (v, f, x) = (&self.vertex, &self.fragment, &self.fixed);
        let mut w = vec![self.start, v.wanted as u32, v.points as u32];
        w.extend(v.attributes.iter().map(|a| u32::from_le_bytes([a.kind, a.size, a.aligned as u8, a.step])));
        w.extend([f.texels as u32, f.control, f.alpha as u32, f.targets as u32]);
        w.extend(f.units.iter().map(|u| *u as u32));
        w.extend([x.topology as u32, x.clamp as u32, x.count as u32, x.depth as u32]);
        w.extend(x.formats.iter().map(|f| f.as_raw() as u32));
        for b in &x.blend {
            w.extend([b.on as u32, b.factors[0], b.factors[1], b.equation, b.mask as u32]);
        }
        for code in [&v.code, &f.code] {
            w.push(code.len() as u32);
            w.extend(code.iter().flatten());
        }
        w.iter().flat_map(|n| n.to_le_bytes()).collect()
    }

    pub fn read(d: &[u8]) -> Option<Recipe> {
        let mut w = Words::new(d);
        let start = w.word().filter(|s| *s < 512)?;
        let (wanted, points) = (w.word()? as u16, w.word()? as u16);
        let mut attributes = [vertex::Attribute::default(); 16];
        for a in &mut attributes {
            let [kind, size, aligned, step] = w.word()?.to_le_bytes();
            *a = vertex::Attribute { kind, size, aligned: aligned != 0, step };
        }
        let (texels, control) = (w.word()? as u16, w.word()?);
        let (alpha, targets) = (w.word()? as u8, w.word()? as u8);
        let mut units = [fragment::Unit::Flat; 16];
        for u in &mut units {
            *u = *fragment::UNITS.get(w.word()? as usize)?;
        }
        let topology = w.word()? as i32;
        let (clamp, count, depth) = (w.word()? != 0, w.word().filter(|n| *n <= 4)? as u8, w.word()? != 0);
        let mut formats = [vk::Format::UNDEFINED; 4];
        for f in &mut formats {
            *f = vk::Format::from_raw(w.word()? as i32);
        }
        let mut blend = [Blend::default(); 4];
        for b in &mut blend {
            let on = w.word()? != 0;
            *b = Blend { on, factors: [w.word()?, w.word()?], equation: w.word()?, mask: w.word()? as u8 };
        }
        let mut code = || -> Option<Code> {
            let n = w.word().filter(|n| *n <= 0x1000)?;
            let mut list = Vec::new();
            for _ in 0..n {
                list.push([w.word()?, w.word()?, w.word()?, w.word()?]);
            }
            Some(list.into())
        };
        let (v, f) = (code()?, code()?);
        w.is_empty().then_some(Recipe {
            vertex: vertex::Key { code: v, attributes, wanted, points },
            start,
            fragment: fragment::Key { code: f, units, texels, control, alpha, targets },
            fixed: Fixed { vertex: 0, fragment: 0, topology, clamp, formats, count, depth, blend },
        })
    }
}

/// Opens the file and starts making what it lists.
pub(crate) fn start(
    file: &Path,
    threads: usize,
    device: &ash::Device,
    cache: vk::PipelineCache,
    layout: vk::PipelineLayout,
) -> Result<(Log, Receiver<Made>)> {
    let (log, records) = Log::open(file, RECORDS)?;
    // One thread gets all pipelines of a vertex program, so that it is translated once.
    let mut groups: HashMap<(vertex::Key, u32), Vec<Recipe>> = HashMap::new();
    let mut order = Vec::new();
    for r in records.iter().filter_map(|r| Recipe::read(r)) {
        let key = (r.vertex.clone(), r.start);
        groups.entry(key.clone()).or_insert_with(|| (order.push(key), Vec::new()).1).push(r);
    }
    // In the order in which they were needed.
    let groups: Vec<_> = order.iter().map(|k| groups.remove(k).unwrap()).collect();
    let work = Arc::new((groups, AtomicUsize::new(0)));
    let (send, receive) = channel();
    for _ in 0..threads {
        let (work, send, device) = (work.clone(), send.clone(), device.clone());
        let run = move || {
            let mut fragments: HashMap<fragment::Key, Option<vk::ShaderModule>> = HashMap::new();
            while let Some(group) = work.0.get(work.1.fetch_add(1, Ordering::Relaxed)) {
                // What does not work out here is tried again, with a message, when it is drawn.
                let first = &group[0];
                let Ok(v) =
                    vertex::translate(&first.vertex, first.start).and_then(|v| module(&device, &v.wgsl, Stage::Vertex))
                else {
                    continue;
                };
                for r in group {
                    let f = *fragments.entry(r.fragment.clone()).or_insert_with(|| {
                        let f = fragment::translate(&r.fragment);
                        f.and_then(|f| module(&device, &f.wgsl, Stage::Fragment)).ok()
                    });
                    let Some(f) = f else { continue };
                    let Ok(pipeline) = make(&device, cache, layout, &r.fixed, v, f) else { continue };
                    if send.send(Made { recipe: r.clone(), vertex: v, fragment: f, pipeline }).is_err() {
                        return;
                    }
                }
            }
        };
        std::thread::Builder::new().name("prepare drawing".into()).spawn(run)?;
    }
    Ok((log, receive))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recipe_comes_back_from_its_record() {
        let mut attributes = [vertex::Attribute::default(); 16];
        attributes[3] = vertex::Attribute { kind: 2, size: 3, aligned: true, step: 1 };
        let mut units = [fragment::Unit::Flat; 16];
        units[..5].copy_from_slice(&fragment::UNITS);
        let mut formats = [vk::Format::UNDEFINED; 4];
        formats[0] = vk::Format::R16G16B16A16_SFLOAT;
        let mut blend = [Blend::default(); 4];
        blend[1] = Blend { on: true, factors: [0x302_0302, 0x303_0303], equation: 0x8006_8006, mask: 7 };
        let r = Recipe {
            vertex: vertex::Key { code: vec![[1, 2, 3, 4]; 3].into(), attributes, wanted: 0x3ffe, points: 1 << 15 },
            start: 511,
            fragment: fragment::Key {
                code: vec![[5, 6, 7, 8]].into(),
                units,
                texels: 0x8001,
                control: 0x40,
                alpha: 8,
                targets: 3,
            },
            fixed: Fixed { vertex: 0, fragment: 0, topology: 3, clamp: true, formats, count: 2, depth: true, blend },
        };
        let d = r.record();
        assert_eq!(Recipe::read(&d), Some(r));
        assert_eq!(Recipe::read(&d[..d.len() - 4]), None);
        assert_eq!(Recipe::read(&[&d[..], &[0; 4]].concat()), None);
    }
}
