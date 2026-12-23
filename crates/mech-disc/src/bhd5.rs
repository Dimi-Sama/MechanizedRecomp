//! The index of FromSoftware's `BHD5`/`BDT` archive pair, big-endian variant.
//!
//! The index holds hashes of paths, not the paths. Layout read from both Verdict Day discs: a header, `buckets` pairs
//! of (count, offset), then 16-byte records of (path hash, stored size, 64-bit offset in the `BDT`).

use anyhow::{Context, Result, ensure};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub hash: u32,
    pub size: u32,
    pub offset: u64,
}

pub fn parse(b: &[u8]) -> Result<Vec<Record>> {
    let u = |o: usize| -> Result<u32> {
        Ok(u32::from_be_bytes(b.get(o..o + 4).context("index is truncated")?.try_into().unwrap()))
    };
    ensure!(b.get(..4) == Some(b"BHD5"), "not a BHD5 index");
    ensure!(u(4)? == 0, "unexpected BHD5 flags {:#x}", u(4)?);
    let (buckets, table) = (u(16)? as usize, u(20)? as usize);
    ensure!(buckets <= b.len() / 8, "implausible bucket count {buckets}");
    let mut out = Vec::new();
    for i in 0..buckets {
        let (count, at) = (u(table + i * 8)? as usize, u(table + i * 8 + 4)? as usize);
        for r in 0..count {
            let r = at + r * 16;
            let offset = (u(r + 8)? as u64) << 32 | u(r + 12)? as u64;
            out.push(Record { hash: u(r)?, size: u(r + 4)?, offset });
        }
    }
    Ok(out)
}
