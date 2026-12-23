//! PlayStation 3 executables: the `SCE` (SELF) wrapper, 64-bit big-endian PPU ELFs, the PS3's own program headers
//! (process parameters, module imports), and the 32-bit SPU ELFs embedded in them.
//!
//! Decryption is deliberately absent. [`SelfHeader`] only reports what a wrapper says about itself.

pub mod nid;
pub mod prx;

use anyhow::{Context, Result, ensure};
use serde::Serialize;

pub const PT_LOAD: u32 = 1;
pub const PT_TLS: u32 = 7;
pub const PT_PROC_PARAM: u32 = 0x6000_0001;
pub const PT_PROC_PRX_PARAM: u32 = 0x6000_0002;

/// Bounds-checked big-endian reads.
#[derive(Clone, Copy)]
pub struct Be<'a>(pub &'a [u8]);

impl<'a> Be<'a> {
    pub fn bytes(self, at: usize, len: usize) -> Result<&'a [u8]> {
        at.checked_add(len)
            .and_then(|end| self.0.get(at..end))
            .with_context(|| format!("read of {len} bytes at {at:#x} is out of bounds"))
    }
    pub fn u8(self, at: usize) -> Result<u8> {
        Ok(self.bytes(at, 1)?[0])
    }
    pub fn u16(self, at: usize) -> Result<u16> {
        Ok(u16::from_be_bytes(self.bytes(at, 2)?.try_into().unwrap()))
    }
    pub fn u32(self, at: usize) -> Result<u32> {
        Ok(u32::from_be_bytes(self.bytes(at, 4)?.try_into().unwrap()))
    }
    pub fn u64(self, at: usize) -> Result<u64> {
        Ok(u64::from_be_bytes(self.bytes(at, 8)?.try_into().unwrap()))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SelfHeader {
    pub key_revision: u16,
    pub header_type: u16,
    pub elf_size: u64,
    pub program_type: u32,
    pub app_version: u64,
    /// Fake-signed (debug) wrappers carry revision 0x8000 and are not encrypted.
    pub debug_signed: bool,
}

impl SelfHeader {
    pub fn parse(data: &[u8]) -> Result<SelfHeader> {
        let b = Be(data);
        ensure!(b.bytes(0, 4)? == b"SCE\0", "not an SCE wrapper");
        let info = b.u64(0x28)? as usize;
        let key_revision = b.u16(8)?;
        Ok(SelfHeader {
            key_revision,
            header_type: b.u16(10)?,
            elf_size: b.u64(0x18)?,
            program_type: b.u32(info + 12)?,
            app_version: b.u64(info + 16)?,
            debug_signed: key_revision == 0x8000,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Segment {
    pub kind: u32,
    pub flags: u32,
    pub offset: u64,
    pub vaddr: u64,
    pub file_size: u64,
    pub mem_size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Section {
    pub name: String,
    pub kind: u32,
    pub flags: u64,
    pub addr: u64,
    pub offset: u64,
    pub size: u64,
}

impl Section {
    pub fn is_code(&self) -> bool {
        self.kind == 1 && self.flags & 4 != 0
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Import {
    pub module: String,
    pub nid: u32,
    pub name: Option<&'static str>,
    /// Address of the slot the loader fills with a function descriptor pointer.
    pub slot: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcParam {
    pub sdk_version: u32,
    pub primary_priority: i32,
    pub primary_stack: u32,
    pub malloc_page_size: u32,
}

pub struct Elf {
    pub data: Vec<u8>,
    pub entry: u64,
    pub segments: Vec<Segment>,
    pub sections: Vec<Section>,
    /// TOC bases known from linked modules.
    pub tocs: Vec<u32>,
}

impl Elf {
    pub fn parse(data: Vec<u8>) -> Result<Elf> {
        let b = Be(&data);
        ensure!(b.bytes(0, 4)? == b"\x7fELF", "not an ELF (an encrypted SELF has to be decrypted first)");
        ensure!(b.u8(4)? == 2 && b.u8(5)? == 2, "not a 64-bit big-endian ELF");
        ensure!(b.u16(18)? == 21, "machine {} is not PPC64", b.u16(18)?);
        let (entry, phoff, shoff) = (b.u64(24)?, b.u64(32)? as usize, b.u64(40)? as usize);
        let (phnum, shnum, strndx) = (b.u16(56)? as usize, b.u16(60)? as usize, b.u16(62)? as usize);
        let segments = (0..phnum)
            .map(|i| {
                let p = phoff + i * 56;
                Ok(Segment {
                    kind: b.u32(p)?,
                    flags: b.u32(p + 4)?,
                    offset: b.u64(p + 8)?,
                    vaddr: b.u64(p + 16)?,
                    file_size: b.u64(p + 32)?,
                    mem_size: b.u64(p + 40)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        for s in &segments {
            b.bytes(s.offset as usize, s.file_size as usize).context("segment outside the file")?;
        }
        let names = if shnum > strndx { b.u64(shoff + strndx * 64 + 24)? as usize } else { 0 };
        let sections = (0..shnum)
            .map(|i| {
                let s = shoff + i * 64;
                Ok(Section {
                    name: cstr(&data, names + b.u32(s)? as usize),
                    kind: b.u32(s + 4)?,
                    flags: b.u64(s + 8)?,
                    addr: b.u64(s + 16)?,
                    offset: b.u64(s + 24)?,
                    size: b.u64(s + 32)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Elf { data, entry, segments, sections, tocs: Vec::new() })
    }

    /// File-backed bytes at a guest address, up to the end of its segment.
    pub fn at(&self, addr: u32) -> Option<&[u8]> {
        self.segments.iter().filter(|s| s.kind == PT_LOAD).find_map(|s| {
            let d = (addr as u64).checked_sub(s.vaddr).filter(|d| *d < s.file_size)?;
            self.data.get((s.offset + d) as usize..(s.offset + s.file_size) as usize)
        })
    }

    /// Changes a word that is backed by the file.
    fn write_u32(&mut self, addr: u32, v: u32) -> Result<()> {
        let at = self.segments.iter().filter(|s| s.kind == PT_LOAD).find_map(|s| {
            let d = (addr as u64).checked_sub(s.vaddr).filter(|d| d + 4 <= s.file_size)?;
            Some((s.offset + d) as usize)
        });
        let at = at.with_context(|| format!("no file data at {addr:#x}"))?;
        self.data[at..at + 4].copy_from_slice(&v.to_be_bytes());
        Ok(())
    }

    pub fn u32_at(&self, addr: u32) -> Option<u32> {
        Some(u32::from_be_bytes(self.at(addr)?.get(..4)?.try_into().unwrap()))
    }

    /// Whether an address is inside a loaded segment, zero-filled memory included.
    pub fn is_mapped(&self, addr: u32) -> bool {
        self.segments
            .iter()
            .any(|s| s.kind == PT_LOAD && (addr as u64) >= s.vaddr && (addr as u64) < s.vaddr + s.mem_size)
    }

    /// Guest address ranges that hold instructions. Sections are used when the file has them, because the executable
    /// segment also holds read-only data.
    pub fn code_ranges(&self) -> Vec<(u32, u32)> {
        let v: Vec<_> = self
            .sections
            .iter()
            .filter(|s| s.is_code() && s.size > 0)
            .map(|s| (s.addr as u32, (s.addr + s.size) as u32))
            .collect();
        if !v.is_empty() {
            return v;
        }
        self.segments
            .iter()
            .filter(|s| s.kind == PT_LOAD && s.flags & 1 != 0)
            .map(|s| (s.vaddr as u32, (s.vaddr + s.file_size) as u32))
            .collect()
    }

    fn special(&self, kind: u32) -> Option<&[u8]> {
        let s = self.segments.iter().find(|s| s.kind == kind && s.file_size > 0)?;
        self.data.get(s.offset as usize..(s.offset + s.file_size) as usize)
    }

    pub fn proc_param(&self) -> Result<Option<ProcParam>> {
        let Some(p) = self.special(PT_PROC_PARAM) else { return Ok(None) };
        let b = Be(p);
        ensure!(b.u32(4)? == 0x13bc_c5f6, "bad process parameter magic");
        Ok(Some(ProcParam {
            sdk_version: b.u32(12)?,
            primary_priority: b.u32(16)? as i32,
            primary_stack: b.u32(20)?,
            malloc_page_size: b.u32(24)?,
        }))
    }

    pub fn imports(&self) -> Result<Vec<Import>> {
        let Some(p) = self.special(PT_PROC_PRX_PARAM) else { return Ok(Vec::new()) };
        let b = Be(p);
        ensure!(b.u32(4)? == 0x1b43_4cec, "bad module parameter magic");
        self.import_table(b.u32(24)?, b.u32(28)?)
    }

    fn import_table(&self, mut at: u32, end: u32) -> Result<Vec<Import>> {
        let names = nid::table();
        let mut out = Vec::new();
        while at < end {
            let stub = Be(self.at(at).with_context(|| format!("import table at {at:#x}"))?);
            let size = stub.u8(0)? as u32;
            ensure!(size >= 0x2c, "import record of {size} bytes at {at:#x}");
            let (functions, variables) = (stub.u16(6)? as u32, stub.u16(8)?);
            ensure!(variables == 0, "imported variables are not supported");
            let name_at = stub.u32(16)?;
            let module = cstr(self.at(name_at).context("module name")?, 0);
            let (nids, slots) = (stub.u32(20)?, stub.u32(24)?);
            for i in 0..functions {
                let nid = self.u32_at(nids + i * 4).context("import identifier")?;
                let name = names.get(&nid).copied();
                out.push(Import { module: module.clone(), nid, name, slot: slots + i * 4 });
            }
            at += size;
        }
        Ok(out)
    }

    /// SPU ELFs embedded anywhere in this file.
    pub fn spu_images(&self) -> Vec<SpuImage> {
        const MAGIC: &[u8] = b"\x7fELF\x01\x02\x01";
        let mut out = Vec::new();
        for at in (0..self.data.len().saturating_sub(52)).step_by(4) {
            if self.data[at..].starts_with(MAGIC)
                && let Ok(image) = SpuImage::parse(&self.data[at..], at)
            {
                out.push(image);
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SpuImage {
    pub file_offset: usize,
    pub size: usize,
    pub entry: u32,
    pub segments: Vec<Segment>,
}

impl SpuImage {
    fn parse(d: &[u8], file_offset: usize) -> Result<SpuImage> {
        let b = Be(d);
        ensure!(b.u16(18)? == 23, "not an SPU ELF");
        let (phoff, shoff) = (b.u32(28)? as usize, b.u32(32)? as usize);
        let (phnum, shnum) = (b.u16(44)? as usize, b.u16(48)? as usize);
        let mut size = (phoff + phnum * 32).max(shoff + shnum * 40);
        let mut segments = Vec::new();
        for i in 0..phnum {
            let p = phoff + i * 32;
            let s = Segment {
                kind: b.u32(p)?,
                offset: b.u32(p + 4)? as u64,
                vaddr: b.u32(p + 8)? as u64,
                file_size: b.u32(p + 16)? as u64,
                mem_size: b.u32(p + 20)? as u64,
                flags: b.u32(p + 24)?,
            };
            size = size.max((s.offset + s.file_size) as usize);
            segments.push(s);
        }
        b.bytes(0, size)?;
        Ok(SpuImage { file_offset, size, entry: b.u32(24)?, segments })
    }

    pub fn bytes<'a>(&self, elf: &'a Elf) -> &'a [u8] {
        &elf.data[self.file_offset..self.file_offset + self.size]
    }

    /// (local-store address, bytes) of each executable segment.
    pub fn code<'a>(&self, elf: &'a Elf) -> Vec<(u32, &'a [u8])> {
        let d = self.bytes(elf);
        self.segments
            .iter()
            .filter(|s| s.kind == PT_LOAD && s.flags & 1 != 0)
            .map(|s| (s.vaddr as u32, &d[s.offset as usize..(s.offset + s.file_size) as usize]))
            .collect()
    }
}

fn cstr(d: &[u8], at: usize) -> String {
    let s = d.get(at..).unwrap_or_default();
    String::from_utf8_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(0)]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage_without_panicking() {
        assert!(Elf::parse(vec![]).is_err());
        let mut head = b"\x7fELF\x02\x02\x01".to_vec();
        head.resize(64, 0xff);
        head[18..20].copy_from_slice(&21u16.to_be_bytes());
        assert!(Elf::parse(head).is_err());
        assert!(SelfHeader::parse(b"SCE\0").is_err());
    }

    #[test]
    fn nid_hash_matches_a_published_value() {
        // As listed in ps3recomp (runtime headers) and other public NID lists.
        assert_eq!(nid::hash("sys_lwmutex_lock"), 0x1573_dc3f);
        assert_eq!(nid::hash("sys_process_exit"), 0xe6f2_c1e7);
    }
}
