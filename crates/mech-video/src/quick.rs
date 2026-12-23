//! Small helpers that make looking up what a draw needs cheap: every draw does it a dozen times.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

/// A hash for short keys that nobody picks to cause trouble.
#[derive(Default)]
pub struct Quick(u64);
impl Quick {
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(23) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}
impl Hasher for Quick {
    fn write(&mut self, bytes: &[u8]) {
        let mut parts = bytes.chunks_exact(8);
        for p in &mut parts {
            self.add(u64::from_le_bytes(p.try_into().unwrap()));
        }
        for b in parts.remainder() {
            self.add(*b as u64);
        }
    }
    fn write_u8(&mut self, v: u8) {
        self.add(v as u64);
    }
    fn write_u16(&mut self, v: u16) {
        self.add(v as u64);
    }
    fn write_u32(&mut self, v: u32) {
        self.add(v as u64);
    }
    fn write_u64(&mut self, v: u64) {
        self.add(v);
    }
    fn write_usize(&mut self, v: usize) {
        self.add(v as u64);
    }
    fn finish(&self) -> u64 {
        // The table takes its place from the low bits, which a product mixes least.
        self.0 ^ self.0 >> 32
    }
}
pub type Map<K, V> = HashMap<K, V, BuildHasherDefault<Quick>>;

/// The instructions of a program. Those from one [`Codes`] are compared and hashed by number.
#[derive(Clone, Debug, Default)]
pub struct Code {
    id: u32,
    list: Arc<[[u32; 4]]>,
}
impl Deref for Code {
    type Target = [[u32; 4]];
    fn deref(&self) -> &Self::Target {
        &self.list
    }
}
impl PartialEq for Code {
    fn eq(&self, other: &Code) -> bool {
        self.id == other.id && (self.id != 0 || self.list == other.list)
    }
}
impl Eq for Code {}
impl Hash for Code {
    fn hash<H: Hasher>(&self, h: &mut H) {
        h.write_u32(self.id);
    }
}
impl From<Vec<[u32; 4]>> for Code {
    fn from(list: Vec<[u32; 4]>) -> Code {
        Code { id: 0, list: list.into() }
    }
}

/// Every program seen so far, each once.
#[derive(Default)]
pub struct Codes(Map<Arc<[[u32; 4]]>, Code>);
impl Codes {
    pub fn get(&mut self, list: &[[u32; 4]]) -> Code {
        if let Some(c) = self.0.get(list) {
            return c.clone();
        }
        let c = Code { id: self.0.len() as u32 + 1, list: list.into() };
        self.0.insert(c.list.clone(), c.clone());
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_programs_are_one() {
        let mut all = Codes::default();
        let (a, b) = (all.get(&[[1, 2, 3, 4]]), all.get(&[[1, 2, 3, 5]]));
        assert_ne!(a, b);
        assert_eq!(a, all.get(&[[1, 2, 3, 4]]));
        assert_eq!(b[..], [[1, 2, 3, 5]]);
    }
}
