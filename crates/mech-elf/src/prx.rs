//! Links firmware modules (PRX) into the executable before compilation, so that their code is analysed and compiled
//! like the game's own.
//!
//! A module is placed at a fixed address, relocated, and appended to the [`Elf`] as extra segments. Imports that one of
//! the modules exports are resolved here by filling their slots; all others are left for the runtime.

use crate::{Be, Elf, Import, PT_LOAD, Section, Segment, cstr, nid};
use anyhow::{Context, Result, bail, ensure};
use std::collections::HashMap;

const TYPE_PRX: u16 = 0xffa4;
const PT_RELOCATIONS: u32 = 0x7000_00a4;
const MODULE_START: u32 = 0xbc9a_0086;
const PAGE: u32 = 0x1_0000;

#[derive(Debug, Clone)]
pub struct Module {
    pub name: String,
    pub base: u32,
    pub end: u32,
    pub toc: u32,
    /// Descriptor of the module's start function, if it has one.
    pub start: Option<u32>,
    /// (library, identifier) to descriptor address.
    pub exports: HashMap<(String, u32), u32>,
    pub imports: Vec<Import>,
}

/// An executable with its modules in place, and the imports nobody provides.
pub struct Linked {
    pub elf: Elf,
    pub modules: Vec<Module>,
    pub imports: Vec<Import>,
    /// Those that a module provides, each with the descriptor there.
    pub joined: Vec<(Import, u32)>,
}

pub fn link(mut elf: Elf, prx: &[Vec<u8>]) -> Result<Linked> {
    let mut imports = elf.imports()?;
    let mut base = elf.segments.iter().filter(|s| s.kind == PT_LOAD).map(|s| (s.vaddr + s.mem_size) as u32).max();
    let mut modules = Vec::new();
    for data in prx {
        let at = base.unwrap_or(0).next_multiple_of(PAGE);
        let m = place(&mut elf, data, at)?;
        base = Some(m.end);
        modules.push(m);
    }
    let (mut left, mut joined) = (Vec::new(), Vec::new());
    imports.extend(modules.iter().flat_map(|m: &Module| m.imports.clone()));
    for i in imports {
        match modules.iter().find_map(|m| m.exports.get(&(i.module.clone(), i.nid))) {
            Some(descriptor) => {
                elf.write_u32(i.slot, *descriptor)?;
                joined.push((i, *descriptor));
            }
            None => left.push(i),
        }
    }
    Ok(Linked { elf, modules, imports: left, joined })
}

fn place(elf: &mut Elf, data: &[u8], base: u32) -> Result<Module> {
    let b = Be(data);
    ensure!(b.bytes(0, 4)? == b"\x7fELF" && b.u16(16)? == TYPE_PRX, "not a decrypted firmware module");
    let (phoff, phnum) = (b.u64(32)? as usize, b.u16(56)? as usize);
    let header = |i: usize, at: usize| b.u64(phoff + i * 56 + at);
    let mut segments = Vec::new();
    let mut end = base;
    for i in 0..phnum {
        if b.u32(phoff + i * 56)? != PT_LOAD {
            continue;
        }
        let (offset, vaddr, size, mem) =
            (header(i, 8)? as usize, header(i, 16)? as u32, header(i, 32)? as usize, header(i, 40)? as u32);
        let at = base + vaddr;
        let new = elf.data.len().next_multiple_of(16);
        elf.data.resize(new, 0);
        elf.data.extend(b.bytes(offset, size)?);
        let flags = b.u32(phoff + i * 56 + 4)?;
        segments.push(Segment {
            kind: PT_LOAD,
            flags,
            offset: new as u64,
            vaddr: at as u64,
            file_size: size as u64,
            mem_size: mem as u64,
        });
        end = end.max(at + mem);
    }
    ensure!(!segments.is_empty(), "module without segments");
    elf.segments.extend(segments.iter().cloned());
    for i in (0..phnum).filter(|i| b.u32(phoff + i * 56).is_ok_and(|k| k == PT_RELOCATIONS)) {
        let (offset, size) = (header(i, 8)? as usize, header(i, 32)? as usize);
        for r in (offset..offset + size).step_by(24) {
            let segment = |n: u8| segments.get(n as usize).map(|s| s.vaddr as u32).context("relocation segment");
            let at = segment(b.u8(r + 11)?)? + b.u64(r)? as u32;
            let value = b.u64(r + 16)? as u32 + if b.u8(r + 10)? == 0xff { 0 } else { segment(b.u8(r + 10)?)? };
            let half = |elf: &mut Elf, v: u32| -> Result<()> {
                let word = elf.u32_at(at & !3).context("relocation outside the module")?;
                let shift = if at & 2 == 0 { 16 } else { 0 };
                elf.write_u32(at & !3, word & !(0xffff << shift) | (v & 0xffff) << shift)
            };
            match b.u32(r + 12)? {
                1 => elf.write_u32(at, value)?,
                4 => half(elf, value)?,
                5 => half(elf, value >> 16)?,
                6 => half(elf, value.wrapping_add(0x8000) >> 16)?,
                kind => bail!("relocation type {kind} is not supported"),
            }
        }
    }

    // The first segment's physical address is the file offset of the module information.
    let info = header(0, 24)? as usize;
    let name = cstr(data, info + 4);
    let table = |at: usize| Ok::<u32, anyhow::Error>(base + b.u32(info + at)?);
    let (toc, exports_at, exports_end) = (table(32)?, table(36)?, table(40)?);
    let imports = elf.import_table(table(44)?, table(48)?)?;
    // The import table begins behind the export table, and both behind the code.
    elf.sections.push(Section {
        name: name.clone(),
        kind: 1,
        flags: 4,
        addr: base as u64,
        offset: segments[0].offset,
        size: (exports_at - base) as u64 & !3,
    });
    let mut module = Module { name, base, end, toc, start: None, exports: HashMap::new(), imports };
    let mut at = exports_at;
    while at < exports_end {
        let e = Be(elf.at(at).context("export table")?);
        let (size, functions) = (e.u8(0)? as u32, e.u16(6)? as u32);
        ensure!(size >= 0x1c, "export record of {size} bytes");
        let (library, nids, addresses) = (e.u32(16)?, e.u32(20)?, e.u32(24)?);
        let library = if library == 0 { String::new() } else { cstr(elf.at(library).context("library name")?, 0) };
        for n in 0..functions {
            let id = elf.u32_at(nids + n * 4).context("export identifier")?;
            let descriptor = elf.u32_at(addresses + n * 4).context("export address")?;
            if library.is_empty() {
                if id == MODULE_START {
                    module.start = Some(descriptor);
                }
            } else {
                module.exports.insert((library.clone(), id), descriptor);
            }
        }
        at += size;
    }
    elf.tocs.push(toc);
    Ok(module)
}

impl Module {
    pub fn export(&self, library: &str, name: &str) -> Option<u32> {
        self.export_by_nid(library, nid::hash(name))
    }
    pub fn export_by_nid(&self, library: &str, nid: u32) -> Option<u32> {
        self.exports.get(&(library.to_string(), nid)).copied()
    }
}
