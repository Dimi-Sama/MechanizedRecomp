//! One file with all that the game needs: a copy of the disc image with the decrypted files behind it.
//!
//! After the image, at the next sector: the files, a list of them, and an end mark. The image keeps its beginning, so it can still be
//! used as one. The end mark is what a copy lacks that was cut off.

use crate::Disc;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const MARK: [u8; 8] = *b"MECHPACK";
const SECTOR: u64 = 2048;
/// Name with zeros behind it, start, size, SHA-256.
const ENTRY: usize = 48 + 8 + 8 + 32;
/// Where the list starts, how many files it has, how long the image is, and the mark.
const END: usize = 8 + 8 + 8 + 8;

/// Where the bytes of a decrypted file are.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    File(PathBuf),
    /// Inside another file.
    Part {
        file: PathBuf,
        start: u64,
        size: u64,
    },
}
impl Source {
    pub fn read(&self) -> io::Result<Vec<u8>> {
        match self {
            Source::File(p) => std::fs::read(p),
            Source::Part { file, start, size } => part(&mut File::open(file)?, *start, *size),
        }
    }
}
/// A name and where its bytes are.
pub type Named = (String, Source);

fn part(f: &mut File, start: u64, size: u64) -> io::Result<Vec<u8>> {
    f.seek(SeekFrom::Start(start))?;
    let mut v = Vec::new();
    f.take(size).read_to_end(&mut v)?;
    if v.len() as u64 == size { Ok(v) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
}
fn number(b: &[u8]) -> u64 {
    u64::from_le_bytes(b.try_into().unwrap())
}

pub struct Pack {
    /// Without what is behind it.
    pub image_bytes: u64,
    pub files: Vec<Named>,
}

/// Whether there is something behind the image. This only looks at the end.
pub fn is(path: &Path) -> bool {
    let end = || {
        let mut f = File::open(path)?;
        let at = f.seek(SeekFrom::End(-(MARK.len() as i64)))?;
        part(&mut f, at, MARK.len() as u64)
    };
    end().is_ok_and(|e| e == MARK)
}
/// `None` if this is only a disc image, or something else. Reasons are sentences for the user.
pub fn open(path: &Path) -> Result<Option<Pack>, String> {
    let wrong = |_| "This file is damaged. Copy it again.".to_string();
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let length = f.metadata().map_err(wrong)?.len();
    if length < END as u64 {
        return Ok(None);
    }
    let end = part(&mut f, length - END as u64, END as u64).map_err(wrong)?;
    if end[24..] != MARK {
        return Ok(None);
    }
    let (list, count, image_bytes) = (number(&end[..8]), number(&end[8..16]), number(&end[16..24]));
    // Nothing in a damaged file may ask for more than there is.
    if count > 64 || list.checked_add(count * ENTRY as u64 + END as u64) != Some(length) || image_bytes > list {
        return Err(wrong(io::Error::other("list")));
    }
    let table = part(&mut f, list, count * ENTRY as u64).map_err(wrong)?;
    let mut files = Vec::new();
    for e in table.chunks_exact(ENTRY) {
        let name = String::from_utf8_lossy(&e[..48]).trim_end_matches('\0').to_string();
        let (start, size) = (number(&e[48..56]), number(&e[56..64]));
        if start < image_bytes || start.checked_add(size).is_none_or(|end| end > list) {
            return Err(wrong(io::Error::other("place")));
        }
        if Sha256::digest(part(&mut f, start, size).map_err(wrong)?)[..] != e[64..] {
            return Err(wrong(io::Error::other("contents")));
        }
        files.push((name, Source::Part { file: path.into(), start, size }));
    }
    Ok(Some(Pack { image_bytes, files }))
}

/// Writes `to`, which is not there before it is whole. `progress` gets how much is done, from 0 to 1.
pub fn write(disc: &Path, files: &[(&str, &Source)], to: &Path, progress: &dyn Fn(f32)) -> Result<(), String> {
    let old = open(disc)?;
    let begun = to.with_extension("partial");
    let work = || -> io::Result<()> {
        let mut from = File::open(disc)?;
        let image = old.map_or(from.metadata()?.len(), |p| p.image_bytes);
        let mut out = File::create(&begun)?;
        let mut buffer = vec![0; 8 << 20];
        let mut at = 0;
        while at < image {
            let n = (image - at).min(buffer.len() as u64) as usize;
            from.read_exact(&mut buffer[..n])?;
            out.write_all(&buffer[..n])?;
            at += n as u64;
            progress(at as f32 / image as f32);
        }
        let mut table = Vec::new();
        for (name, source) in files {
            let bytes = source.read()?;
            let start = at.next_multiple_of(SECTOR);
            out.write_all(&vec![0; (start - at) as usize])?;
            out.write_all(&bytes)?;
            at = start + bytes.len() as u64;
            let mut field = [0; 48];
            let name = name.as_bytes();
            field.get_mut(..name.len()).ok_or(io::ErrorKind::InvalidInput)?.copy_from_slice(name);
            table.extend(field);
            table.extend(start.to_le_bytes());
            table.extend((bytes.len() as u64).to_le_bytes());
            table.extend(Sha256::digest(&bytes));
        }
        out.write_all(&table)?;
        for n in [at, files.len() as u64, image] {
            out.write_all(&n.to_le_bytes())?;
        }
        out.write_all(&MARK)?;
        out.sync_all()
    };
    let done = work().map_err(|e| match e.kind() {
        io::ErrorKind::StorageFull => "There is not enough space for a copy of your disc image.".to_string(),
        _ => format!("{}: {e}", begun.display()),
    });
    let done = done.and_then(|()| {
        // Read again as the game will.
        open(&begun)?.ok_or("The file could not be written.")?;
        Disc::open(&begun).map_err(|e| format!("{e:#}"))?;
        std::fs::rename(&begun, to).map_err(|e| format!("{}: {e}", to.display()))
    });
    if done.is_err() {
        // Only what this began.
        let _ = std::fs::remove_file(&begun);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_come_back_and_damage_is_noticed() {
        let dir = std::env::temp_dir().join(format!("mech-pack-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (disc, out, file) = (dir.join("a.iso"), dir.join("b.iso"), dir.join("one.elf"));
        std::fs::write(&disc, tiny_disc()).unwrap();
        std::fs::write(&file, b"program").unwrap();
        assert!(open(&disc).unwrap().is_none() && !is(&disc));
        let one = Source::File(file);
        write(&disc, &[("one.elf", &one), ("empty", &one)], &out, &|_| {}).unwrap();
        assert!(is(&out) && !dir.join("b.partial").exists());
        let p = open(&out).unwrap().unwrap();
        assert_eq!(p.image_bytes, std::fs::metadata(&disc).unwrap().len());
        assert_eq!((p.files.len(), p.files[0].0.as_str()), (2, "one.elf"));
        assert_eq!(p.files[0].1.read().unwrap(), b"program");
        // Of a copy, only the image is taken again.
        let again = dir.join("c.iso");
        write(&out, &[("one.elf", &p.files[0].1), ("empty", &one)], &again, &|_| {}).unwrap();
        let mut bytes = std::fs::read(&out).unwrap();
        assert_eq!(std::fs::read(&again).unwrap(), bytes);
        // One that was cut off is like an image without anything.
        std::fs::write(&again, &bytes[..bytes.len() - 9]).unwrap();
        assert!(open(&again).unwrap().is_none());
        let start = bytes.windows(7).position(|w| w == b"program").unwrap();
        bytes[start] ^= 1;
        std::fs::write(&again, &bytes).unwrap();
        assert!(open(&again).is_err());
        let last = bytes.len() - END;
        bytes[last..last + 16].fill(0xff);
        std::fs::write(&again, &bytes).unwrap();
        assert!(open(&again).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An image with a root folder that has nothing in it.
    fn tiny_disc() -> Vec<u8> {
        let mut d = vec![0; 20 * 2048];
        d[3] = 1;
        d[15] = 19;
        d[2048..2060].copy_from_slice(b"PlayStation3");
        d[16 * 2048] = 1;
        d[16 * 2048 + 1..][..5].copy_from_slice(b"CD001");
        d[16 * 2048 + 158] = 18;
        d[16 * 2048 + 166..][..2].copy_from_slice(&2048u16.to_le_bytes());
        d[17 * 2048] = 255;
        d
    }
}
