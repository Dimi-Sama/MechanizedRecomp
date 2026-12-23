//! `PARAM.SFO`: the title's key/value metadata.

use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;

fn u16le(b: &[u8], o: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?) as usize)
}
fn u32le(b: &[u8], o: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?) as usize)
}

pub fn parse(b: &[u8]) -> Result<BTreeMap<String, String>> {
    ensure!(b.get(..4) == Some(b"\0PSF"), "not a PARAM.SFO");
    let head = |o| u32le(b, o).context("short header");
    let (keys, data, count) = (head(8)?, head(12)?, head(16)?);
    let mut out = BTreeMap::new();
    for i in 0..count {
        let e = 20 + i * 16;
        let entry = (|| {
            let key = b.get(keys + u16le(b, e)?..)?;
            let key = &key[..key.iter().position(|&c| c == 0)?];
            let (format, len, off) = (u16le(b, e + 2)?, u32le(b, e + 4)?, u32le(b, e + 12)?);
            let value = b.get(data.checked_add(off)?..)?.get(..len)?;
            let value = match format {
                0x0404 => u32le(value, 0)?.to_string(),
                _ => String::from_utf8_lossy(value).trim_end_matches('\0').to_string(),
            };
            Some((String::from_utf8_lossy(key).to_string(), value))
        })();
        let (k, v) = entry.with_context(|| format!("entry {i} is out of bounds"))?;
        out.insert(k, v);
    }
    Ok(out)
}

/// Builds a file from text values. Keys must be sorted, as in every such file.
pub fn write(values: &[(&str, String)]) -> Vec<u8> {
    let (mut index, mut keys, mut data) = (Vec::new(), Vec::new(), Vec::new());
    for (k, v) in values {
        let (len, room) = (v.len() as u32 + 1, (v.len() as u32 + 1).next_multiple_of(4));
        index.extend((keys.len() as u16).to_le_bytes());
        index.extend(0x0204u16.to_le_bytes());
        for n in [len, room, data.len() as u32] {
            index.extend(n.to_le_bytes());
        }
        keys.extend(k.bytes().chain([0]));
        data.extend(v.bytes());
        data.resize(data.len().next_multiple_of(4).max((data.len() / 4 + 1) * 4), 0);
    }
    keys.resize(keys.len().next_multiple_of(4), 0);
    let at = 20 + index.len() as u32;
    let mut out = b"\0PSF".to_vec();
    for n in [0x101, at, at + keys.len() as u32, values.len() as u32] {
        out.extend(n.to_le_bytes());
    }
    [out, index, keys, data].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut b = b"\0PSF".to_vec();
        for v in [0x101u32, 52, 60, 2] {
            b.extend(v.to_le_bytes());
        }
        for (key, fmt, len, off) in [(0u16, 0x204u16, 4u32, 0u32), (2, 0x404, 4, 4)] {
            b.extend(key.to_le_bytes());
            b.extend(fmt.to_le_bytes());
            b.extend(len.to_le_bytes());
            b.extend(4u32.to_le_bytes());
            b.extend(off.to_le_bytes());
        }
        b.extend(b"A\0BC\0\0\0\0xyz\0");
        b.extend(7u32.to_le_bytes());
        b
    }

    #[test]
    fn what_is_written_reads_back() {
        let m = parse(&write(&[("A", "x".into()), ("BC", "four".into()), ("D", String::new())])).unwrap();
        assert_eq!((m["A"].as_str(), m["BC"].as_str(), m["D"].as_str()), ("x", "four", ""));
    }

    #[test]
    fn strings_and_integers() {
        let m = parse(&sample()).unwrap();
        assert_eq!((m["A"].as_str(), m["BC"].as_str()), ("xyz", "7"));
    }

    #[test]
    fn every_truncation_is_an_error() {
        let s = sample();
        for n in 0..s.len() {
            assert!(parse(&s[..n]).is_err(), "{n} bytes were accepted");
        }
    }
}
