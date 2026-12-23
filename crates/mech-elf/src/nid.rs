//! Import identifiers. A PS3 module exports functions by the first four bytes (little-endian) of
//! SHA-1(name + suffix), so a candidate name can be checked and a wrong one can never match by accident.

use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::sync::OnceLock;

const SUFFIX: [u8; 16] =
    [0x67, 0x59, 0x65, 0x99, 0x04, 0x25, 0x04, 0x90, 0x56, 0x64, 0x27, 0x49, 0x94, 0x89, 0x74, 0x1a];

/// Public function names, one per line.
const NAMES: &str = include_str!("../data/names.txt");

pub fn hash(name: &str) -> u32 {
    let d = Sha1::new().chain_update(name).chain_update(SUFFIX).finalize();
    u32::from_le_bytes(d[..4].try_into().unwrap())
}

pub fn table() -> &'static HashMap<u32, &'static str> {
    static T: OnceLock<HashMap<u32, &'static str>> = OnceLock::new();
    T.get_or_init(|| NAMES.lines().filter(|l| !l.is_empty()).map(|n| (hash(n), n)).collect())
}
