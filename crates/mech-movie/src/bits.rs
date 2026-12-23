//! Reading numbers of any length in bits.

pub struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}
impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, at: 0 }
    }
    /// The next `n` bits, at most 32. Behind the end come zeros.
    pub fn peek(&self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let from = self.at / 8;
        let v = match self.data.get(from..from + 8) {
            Some(b) => u64::from_be_bytes(b.try_into().unwrap()),
            None => (0..8).fold(0, |v, k| v << 8 | self.data.get(from + k).copied().unwrap_or(0) as u64),
        };
        (v << (self.at % 8) >> (64 - n)) as u32
    }
    pub fn skip(&mut self, n: u32) {
        self.at += n as usize;
    }
    pub fn get(&mut self, n: u32) -> u32 {
        let v = self.peek(n);
        self.skip(n);
        v
    }
    pub fn flag(&mut self) -> bool {
        self.get(1) != 0
    }
    pub fn is_past_end(&self) -> bool {
        self.at > self.data.len() * 8
    }
}
