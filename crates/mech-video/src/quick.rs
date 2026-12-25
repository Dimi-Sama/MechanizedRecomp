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

/// A short list that needs no memory of its own.
#[derive(Clone, Copy)]
pub struct Few<T, const N: usize> {
    list: [T; N],
    len: usize,
}
impl<T: Copy + Default, const N: usize> Default for Few<T, N> {
    fn default() -> Self {
        Few { list: [T::default(); N], len: 0 }
    }
}
impl<T, const N: usize> Few<T, N> {
    /// Panics if it is full.
    pub fn push(&mut self, v: T) {
        self.list[self.len] = v;
        self.len += 1;
    }
    pub fn clear(&mut self) {
        self.len = 0;
    }
}
impl<T, const N: usize> Deref for Few<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.list[..self.len]
    }
}
impl<T, const N: usize> std::ops::DerefMut for Few<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.list[..self.len]
    }
}
impl<T: PartialEq, const N: usize> PartialEq for Few<T, N> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}
impl<T: Eq, const N: usize> Eq for Few<T, N> {}
impl<T: std::fmt::Debug, const N: usize> std::fmt::Debug for Few<T, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        (**self).fmt(f)
    }
}
impl<T: Copy + Default, const N: usize> FromIterator<T> for Few<T, N> {
    fn from_iter<I: IntoIterator<Item = T>>(all: I) -> Self {
        let mut few = Self::default();
        all.into_iter().for_each(|v| few.push(v));
        few
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_few_are_compared_by_what_is_there() {
        let mut a: Few<u32, 3> = [1, 2, 3].into_iter().collect();
        a.clear();
        a.push(4);
        assert_eq!(a, [4].into_iter().collect());
        assert_eq!(a[..], [4]);
    }

    #[test]
    fn equal_programs_are_one() {
        let mut all = Codes::default();
        let (a, b) = (all.get(&[[1, 2, 3, 4]]), all.get(&[[1, 2, 3, 5]]));
        assert_ne!(a, b);
        assert_eq!(a, all.get(&[[1, 2, 3, 4]]));
        assert_eq!(b[..], [[1, 2, 3, 5]]);
    }
}
