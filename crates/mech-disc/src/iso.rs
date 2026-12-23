//! PS3 disc layout: the region map in sector 0, the disc identity in sector 1, and an ISO 9660 file system.

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub const SECTOR: u64 = 2048;
const MAX_DEPTH: u32 = 16;
const MAX_DIR_BYTES: u32 = 16 << 20;

/// A run of sectors. On a retail disc every other region is encrypted with the disc key.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Region {
    pub first_sector: u32,
    pub last_sector: u32,
    pub encrypted_on_disc: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Extent {
    pub sector: u32,
    pub bytes: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub extents: Vec<Extent>,
}

pub struct Disc {
    file: File,
    pub image_bytes: u64,
    /// The identity string in sector 1, for example `BLUS-31194`.
    pub disc_id: String,
    pub regions: Vec<Region>,
    pub volume_id: String,
    pub volume_sectors: u32,
    pub entries: Vec<Entry>,
}

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// The region map: `count` plain regions, with an encrypted region in each gap between them.
pub fn parse_regions(sector0: &[u8]) -> Result<Vec<Region>> {
    ensure!(sector0.len() >= SECTOR as usize, "short sector 0");
    let count = be32(sector0, 0) as usize;
    ensure!((1..=127).contains(&count), "implausible plain region count {count}");
    let mut out: Vec<Region> = Vec::new();
    for i in 0..count {
        let first_sector = be32(sector0, 8 + i * 8);
        let last_sector = be32(sector0, 12 + i * 8);
        ensure!(first_sector <= last_sector, "region {i} is reversed");
        if let Some(prev) = out.last().copied() {
            ensure!(first_sector > prev.last_sector, "region {i} overlaps the one before");
            if first_sector > prev.last_sector + 1 {
                out.push(Region {
                    first_sector: prev.last_sector + 1,
                    last_sector: first_sector - 1,
                    encrypted_on_disc: true,
                });
            }
        }
        out.push(Region { first_sector, last_sector, encrypted_on_disc: false });
    }
    Ok(out)
}

struct Record {
    name: String,
    sector: u32,
    bytes: u32,
    is_dir: bool,
    continues: bool,
}

/// The records of one directory extent, without the `.` and `..` entries. Joliet names are 16-bit.
fn parse_directory(data: &[u8], joliet: bool) -> Result<Vec<Record>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < data.len() {
        let len = data[at] as usize;
        if len == 0 {
            // Records never cross a sector; the rest of this one is padding.
            at = (at / SECTOR as usize + 1) * SECTOR as usize;
            continue;
        }
        let rec = data.get(at..at + len).context("directory record runs past its extent")?;
        ensure!(len >= 34, "directory record of {len} bytes");
        let name = rec.get(33..33 + rec[32] as usize).context("name runs past its record")?;
        at += len;
        if name == [0] || name == [1] {
            continue;
        }
        let wide = || name.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>();
        let name = if joliet { String::from_utf16_lossy(&wide()).into() } else { String::from_utf8_lossy(name) };
        let name = name.split(';').next().unwrap_or_default().trim_end_matches('.').to_string();
        ensure!(!name.is_empty() && !name.contains(['/', '\\']), "unsafe file name {name:?}");
        out.push(Record {
            name,
            sector: le32(rec, 2),
            bytes: le32(rec, 10),
            is_dir: rec[25] & 2 != 0,
            continues: rec[25] & 0x80 != 0,
        });
    }
    Ok(out)
}

impl Disc {
    pub fn open(path: &Path) -> Result<Disc> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let image_bytes = file.metadata()?.len();
        let mut disc = Disc {
            file,
            image_bytes,
            disc_id: String::new(),
            regions: Vec::new(),
            volume_id: String::new(),
            volume_sectors: 0,
            entries: Vec::new(),
        };
        disc.regions = parse_regions(&disc.sectors(0, SECTOR as u32)?)?;
        let ident = disc.sectors(1, SECTOR as u32)?;
        ensure!(&ident[..12] == b"PlayStation3", "sector 1 has no PlayStation3 signature");
        disc.disc_id = String::from_utf8_lossy(&ident[16..48]).trim().to_string();
        let pvd = disc.sectors(16, SECTOR as u32)?;
        ensure!(pvd[0] == 1 && &pvd[1..6] == b"CD001", "no ISO 9660 volume descriptor");
        disc.volume_id = String::from_utf8_lossy(&pvd[40..72]).trim().to_string();
        disc.volume_sectors = le32(&pvd, 80);
        // The Joliet tree has the names that programs use; the plain one shortens them: `a.b.c` becomes `A_B.C`.
        let mut root = (pvd, false);
        for n in 17..32 {
            let d = disc.sectors(n, SECTOR as u32)?;
            if d[0] == 255 || &d[1..6] != b"CD001" {
                break;
            }
            if d[0] == 2 && matches!(&d[88..91], b"%/@" | b"%/C" | b"%/E") {
                root = (d, true);
            }
        }
        let (d, joliet) = root;
        let mut entries = Vec::new();
        disc.walk((le32(&d, 158), le32(&d, 166)), joliet, "", 0, &mut entries)?;
        disc.entries = entries;
        Ok(disc)
    }

    fn sectors(&self, sector: u32, bytes: u32) -> Result<Vec<u8>> {
        let start = sector as u64 * SECTOR;
        ensure!(start + bytes as u64 <= self.image_bytes, "sector {sector:#x} is past the end of the image");
        let mut buf = vec![0; bytes as usize];
        let mut f = &self.file;
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn walk(&self, at: (u32, u32), joliet: bool, prefix: &str, depth: u32, out: &mut Vec<Entry>) -> Result<()> {
        let (sector, bytes) = at;
        ensure!(depth < MAX_DEPTH, "directories nested too deeply at {prefix}");
        ensure!(bytes <= MAX_DIR_BYTES, "directory {prefix} is implausibly large");
        let mut open: Option<Entry> = None;
        for r in parse_directory(&self.sectors(sector, bytes)?, joliet)? {
            let path = format!("{prefix}/{}", r.name);
            if r.is_dir {
                self.walk((r.sector, r.bytes), joliet, &path, depth + 1, out)?;
                continue;
            }
            let end = r.sector as u64 * SECTOR + r.bytes as u64;
            ensure!(end <= self.image_bytes, "{path} runs past the end of the image");
            let mut e = match open.take() {
                Some(e) if e.path == path => e,
                Some(e) => bail!("{} is missing its last extent", e.path),
                None => Entry { path, size: 0, extents: Vec::new() },
            };
            e.size += r.bytes as u64;
            e.extents.push(Extent { sector: r.sector, bytes: r.bytes });
            if r.continues { open = Some(e) } else { out.push(e) }
        }
        ensure!(open.is_none(), "unterminated multi-extent file in {prefix}");
        Ok(())
    }

    pub fn find(&self, path: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.path.eq_ignore_ascii_case(path))
    }

    pub fn file<'a>(&'a self, entry: &'a Entry) -> DiscFile<'a> {
        DiscFile { disc: self, entry, pos: 0 }
    }

    pub fn read(&self, entry: &Entry) -> Result<Vec<u8>> {
        let mut v = Vec::with_capacity(entry.size as usize);
        self.file(entry).read_to_end(&mut v)?;
        Ok(v)
    }

    pub fn sha256(&self, entry: &Entry) -> Result<String> {
        hash(&mut self.file(entry))
    }
}

pub fn hash(r: &mut dyn Read) -> Result<String> {
    let mut h = Sha256::new();
    let mut buf = vec![0; 4 << 20];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A file inside the image, read in place.
pub struct DiscFile<'a> {
    disc: &'a Disc,
    entry: &'a Entry,
    pos: u64,
}

impl Read for DiscFile<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut skip = self.pos;
        for x in &self.entry.extents {
            if skip < x.bytes as u64 {
                let n = buf.len().min((x.bytes as u64 - skip) as usize);
                let mut f = &self.disc.file;
                f.seek(SeekFrom::Start(x.sector as u64 * SECTOR + skip))?;
                let n = f.read(&mut buf[..n])?;
                self.pos += n as u64;
                return Ok(n);
            }
            skip -= x.bytes as u64;
        }
        Ok(0)
    }
}

impl Seek for DiscFile<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.entry.size.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = p.ok_or(std::io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_between_plain_ones_are_encrypted() {
        let mut s = vec![0u8; 2048];
        for (o, v) in [(0, 2u32), (8, 0), (12, 9), (16, 20), (20, 29)] {
            s[o..o + 4].copy_from_slice(&v.to_be_bytes());
        }
        let r = parse_regions(&s).unwrap();
        assert_eq!(r.len(), 3);
        assert_eq!(r[1], Region { first_sector: 10, last_sector: 19, encrypted_on_disc: true });
        s[3] = 0;
        assert!(parse_regions(&s).is_err());
    }

    fn record(name: &str, sector: u32, bytes: u32, flags: u8) -> Vec<u8> {
        let mut r = vec![0u8; (33 + name.len()).next_multiple_of(2)];
        r[0] = r.len() as u8;
        r[2..6].copy_from_slice(&sector.to_le_bytes());
        r[10..14].copy_from_slice(&bytes.to_le_bytes());
        r[25] = flags;
        r[32] = name.len() as u8;
        r[33..33 + name.len()].copy_from_slice(name.as_bytes());
        r
    }

    /// A tiny image with one two-extent file, to check stitching and seeking without any game data.
    #[test]
    fn reads_multi_extent_files() {
        let mut img = vec![0u8; 24 * 2048];
        img[3] = 1;
        img[15] = 23;
        img[2048..2060].copy_from_slice(b"PlayStation3");
        img[2064..2074].copy_from_slice(b"TEST-00000");
        let p = 16 * 2048;
        img[p] = 1;
        img[p + 1..p + 6].copy_from_slice(b"CD001");
        img[p + 158..p + 162].copy_from_slice(&20u32.to_le_bytes());
        img[p + 166..p + 170].copy_from_slice(&2048u32.to_le_bytes());
        let mut d = record("BIG.BIN;1", 21, 2048, 0x80);
        d.extend(record("BIG.BIN;1", 22, 3, 0));
        img[20 * 2048..20 * 2048 + d.len()].copy_from_slice(&d);
        img[21 * 2048..22 * 2048].fill(7);
        img[22 * 2048..22 * 2048 + 3].copy_from_slice(b"end");
        let path = std::env::temp_dir().join(format!("mech-disc-{}.img", std::process::id()));
        std::fs::write(&path, &img).unwrap();
        let disc = Disc::open(&path).unwrap();
        let e = disc.find("/big.bin").unwrap();
        assert_eq!((e.size, e.extents.len()), (2051, 2));
        let all = disc.read(e).unwrap();
        assert_eq!(&all[2046..], [7, 7, b'e', b'n', b'd']);
        let mut f = disc.file(e);
        f.seek(SeekFrom::End(-2)).unwrap();
        let mut tail = Vec::new();
        f.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, b"nd");
        drop(disc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn joliet_names_keep_their_dots() {
        let wide: Vec<u8> = "a.b.c;1".encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut r = record("", 5, 6, 0);
        r.truncate(33);
        r[32] = wide.len() as u8;
        r.extend(wide);
        r.push(0);
        r[0] = r.len() as u8;
        assert_eq!(parse_directory(&r, true).unwrap()[0].name, "a.b.c");
    }

    /// Damaged directories must give an error, never a panic.
    #[test]
    fn damaged_directories_do_not_panic() {
        let mut seed = 0x1234_5678u32;
        for _ in 0..20_000 {
            let mut d = record("A.BIN;1", 1, 2, 0);
            d.resize(64, 0);
            for _ in 0..4 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let i = seed as usize % d.len();
                d[i] = (seed >> 24) as u8;
            }
            let _ = (parse_directory(&d, false), parse_directory(&d, true));
        }
    }
}
