//! Keeps a compiled program in a file, so that the next start does not compile it again.
//!
//! The code in the file is run, so it is only taken if a hash says that every byte is as it was written, and if its key is
//! the one asked for. The key has to stand for everything that the code depends on: see [`key`].

use crate::program::{Image, Stats};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::OnceLock;

const MAGIC: [u8; 8] = *b"MCHCODE1";
/// Parts of this size are packed side by side.
const PART: usize = 4 << 20;
const LEVEL: u8 = 4;
/// Magic, key, and hash of the rest.
const HEADER: usize = 8 + 32 + 32;

/// What tells one build of the running program from another.
#[cfg(not(mech_ps5))]
fn program() -> Result<Vec<u8>> {
    let path = std::env::current_exe().context("looking for the running program")?;
    std::fs::read(path).context("reading the running program")
}
/// The system there does not say where the program is, but it is always at the same place. Its size and time are enough: a
/// new one is copied there as a whole.
#[cfg(mech_ps5)]
fn program() -> Result<Vec<u8>> {
    let m = std::fs::metadata("/app0/eboot.bin").context("looking at the running program")?;
    Ok(format!("{} {} {:?}", env!("CARGO_PKG_VERSION"), m.len(), m.modified().ok()).into_bytes())
}
/// Stands for the compiler, which is part of the running program, and for the kind of code it makes.
pub fn build() -> Result<[u8; 32]> {
    static KNOWN: OnceLock<[u8; 32]> = OnceLock::new();
    if let Some(b) = KNOWN.get() {
        return Ok(*b);
    }
    let this = program()?;
    let b = Sha256::new().chain_update([crate::spu::native_loops() as u8]).chain_update(this).finalize().into();
    Ok(*KNOWN.get_or_init(|| b))
}
/// Stands for the program that is compiled and for the compiler.
pub fn key(sources: &[&[u8]]) -> Result<[u8; 32]> {
    let mut h = Sha256::new();
    for s in sources.iter().chain([&&build()?[..]]) {
        h.update((s.len() as u64).to_le_bytes());
        h.update(s);
    }
    Ok(h.finalize().into())
}

/// The numbers of the image and the sizes of the packed parts, then the parts.
fn pack(image: &Image) -> Vec<u8> {
    let table: Vec<u8> = image.dispatch.iter().flat_map(|d| d.to_le_bytes()).collect();
    let parts: Vec<&[u8]> = image.code.chunks(PART).chain(table.chunks(PART)).collect();
    let packed: Vec<Vec<u8>> = parts.par_iter().map(|p| miniz_oxide::deflate::compress_to_vec(p, LEVEL)).collect();
    let numbers =
        [image.code.len(), table.len(), image.enter as usize, image.dispatch_base as usize, image.stats.compiled];
    let words = numbers.into_iter().chain(packed.iter().map(Vec::len));
    let mut out: Vec<u8> = words.flat_map(|n| (n as u64).to_le_bytes()).collect();
    out.extend(packed.iter().flatten());
    out
}

fn unpack(d: &[u8]) -> Option<Image> {
    let number = |n: usize| Some(u64::from_le_bytes(d.get(n * 8..n * 8 + 8)?.try_into().unwrap()) as usize);
    let (code, table) = (number(0)?, number(1)?);
    let sizes: Vec<usize> =
        [code, table].iter().flat_map(|all| (0..all.div_ceil(PART)).map(move |n| PART.min(all - n * PART))).collect();
    let mut at = (5 + sizes.len()) * 8;
    let mut parts = Vec::new();
    for (n, size) in sizes.iter().enumerate() {
        let packed = number(5 + n)?;
        parts.push((d.get(at..at.checked_add(packed)?)?, *size));
        at += packed;
    }
    let all: Option<Vec<Vec<u8>>> = parts
        .par_iter()
        .map(|(p, size)| miniz_oxide::inflate::decompress_to_vec_with_limit(p, *size).ok().filter(|v| v.len() == *size))
        .collect();
    let all = all?;
    let (code, table) = all.split_at(code.div_ceil(PART));
    let table = table.concat();
    let stats = Stats { compiled: number(4)?, functions: number(4)?, ..Default::default() };
    Some(Image {
        code: code.concat(),
        enter: number(2)? as u32,
        dispatch: table.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect(),
        dispatch_base: number(3)? as u32,
        stats,
    })
}

/// The image that was stored under this key, if it is there and whole.
pub fn load(path: &Path, key: &[u8; 32]) -> Option<Image> {
    let d = std::fs::read(path).ok()?;
    let rest = d.get(HEADER..)?;
    // The key first: a file of another version is the usual case, and hashing it would be for nothing.
    (d[..8] == MAGIC && d[8..40] == *key && d[40..72] == *Sha256::digest(rest)).then(|| unpack(rest))?
}

/// Replaces what is in the file.
pub fn save(path: &Path, key: &[u8; 32], image: &Image) -> Result<()> {
    ensure!(image.stats.failed.is_empty(), "the program is not complete");
    let rest = pack(image);
    let folder = path.parent().context("a path without a folder")?;
    std::fs::create_dir_all(folder)?;
    // Another process may do the same now.
    let new = folder.join(format!("program.{}.new", std::process::id()));
    let written = std::fs::write(&new, [&MAGIC[..], key, &Sha256::digest(&rest), &rest].concat());
    let done = written.and_then(|()| std::fs::rename(&new, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done.with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_files_with_the_right_key_are_taken() {
        let folder = std::env::temp_dir().join(format!("mech-stored-{}", std::process::id()));
        let path = folder.join("program.bin");
        let image = Image {
            code: (0..PART + 1000).map(|n| (n * n >> 7) as u8).collect(),
            enter: 16,
            dispatch: vec![0, 32, 0, 64],
            dispatch_base: 0x1_0000,
            stats: Stats { compiled: 2, ..Default::default() },
        };
        assert!(load(&path, &[7; 32]).is_none());
        save(&path, &[7; 32], &image).unwrap();
        let back = load(&path, &[7; 32]).unwrap();
        assert!(back.code == image.code && back.dispatch == image.dispatch);
        assert_eq!((back.enter, back.dispatch_base, back.stats.compiled), (16, 0x1_0000, 2));
        assert!(load(&path, &[8; 32]).is_none());
        let good = std::fs::read(&path).unwrap();
        for n in [0, 9, 41, HEADER, HEADER + 50, good.len() - 1] {
            let mut bad = good.clone();
            bad[n] ^= 1;
            std::fs::write(&path, bad).unwrap();
            assert!(load(&path, &[7; 32]).is_none(), "byte {n}");
        }
        std::fs::write(&path, &good[..good.len() - 1]).unwrap();
        assert!(load(&path, &[7; 32]).is_none());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn keys_tell_where_one_source_ends() {
        assert_ne!(key(&[b"ab", b"c"]).unwrap(), key(&[b"a", b"bc"]).unwrap());
        assert_eq!(key(&[b"ab"]).unwrap(), key(&[b"ab"]).unwrap());
    }
}
