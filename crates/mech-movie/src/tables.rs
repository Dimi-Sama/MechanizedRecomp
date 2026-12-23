//! Code tables of ISO/IEC 13818-2, annex B, as the standard prints them.

/// Built from pairs of a code, written as a string of bits, and its value.
pub struct Codes<T> {
    bits: u32,
    /// For every value of the next `bits` bits: length and value of the code there. Length 0: no such code.
    all: Vec<(u8, T)>,
}
impl<T: Copy + Default> Codes<T> {
    fn new(list: impl IntoIterator<Item = (String, T)>) -> Codes<T> {
        let list: Vec<_> = list.into_iter().collect();
        let bits = list.iter().map(|c| c.0.len()).max().unwrap() as u32;
        let mut all = vec![(0, T::default()); 1 << bits];
        for (code, value) in list {
            let free = bits - code.len() as u32;
            let first = usize::from_str_radix(&code, 2).unwrap() << free;
            for e in &mut all[first..first + (1 << free)] {
                assert!(e.0 == 0, "two codes start alike");
                *e = (code.len() as u8, value);
            }
        }
        Codes { bits, all }
    }
    pub fn get(&self, b: &mut crate::bits::Bits) -> Option<T> {
        let (len, value) = self.all[b.peek(self.bits) as usize];
        b.skip(len as u32);
        (len != 0).then_some(value)
    }
}

/// Codes separated by spaces, in the order of their values.
fn row(first: i32, codes: &str) -> Vec<(String, i32)> {
    codes.split_whitespace().enumerate().map(|(n, c)| (c.into(), first + n as i32)).collect()
}
/// The same with a sign bit behind each code.
fn signed(codes: Vec<(String, i32)>) -> Vec<(String, i32)> {
    codes.into_iter().flat_map(|(c, v)| [(format!("{c}0"), v), (format!("{c}1"), -v)]).collect()
}

/// What a macroblock type says is there.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Kind {
    pub quant: bool,
    pub forward: bool,
    pub backward: bool,
    pub pattern: bool,
    pub intra: bool,
}

/// End of the block, and the prefix of a run and level given in full.
pub const END: (u8, u8) = (0, 0);
pub const ESCAPE: (u8, u8) = (255, 0);

pub struct Tables {
    /// Steps in macroblock addresses; 34 is the escape for 33 more.
    pub step: Codes<i32>,
    /// For I, P and B pictures.
    pub kind: [Codes<Kind>; 3],
    pub pattern: Codes<i32>,
    pub motion: Codes<i32>,
    /// Size of the difference of the first coefficient, for brightness and for colour.
    pub dc: [Codes<i32>; 2],
    /// Run and level without its sign.
    pub coefficients: [Codes<(u8, u8)>; 2],
}

/// Codes that both coefficient tables share: length, first code, and the run and level of it and those that follow.
fn shared() -> Vec<(String, (u8, u8))> {
    let mut out = Vec::new();
    let mut add = |bits: usize, first: usize, list: &[(u8, u8)]| {
        out.extend(list.iter().enumerate().map(|(n, v)| (format!("{:0bits$b}", first + n), *v)));
    };
    #[rustfmt::skip]
    add(13, 0b10000, &[(10, 2), (9, 2), (5, 3), (3, 4), (2, 5), (1, 7), (1, 6), (0, 15), (0, 14), (0, 13), (0, 12),
        (26, 1), (25, 1), (24, 1), (23, 1), (22, 1)]);
    let zero = |from: u8, n: u8| (0..n).map(|k| (0, from - k)).collect::<Vec<_>>();
    add(14, 0b10000, &zero(31, 16));
    add(15, 0b10000, &zero(40, 9));
    add(15, 0b11001, &[(1, 14), (1, 13), (1, 12), (1, 11), (1, 10), (1, 9), (1, 8)]);
    #[rustfmt::skip]
    add(16, 0b10000, &[(1, 18), (1, 17), (1, 16), (1, 15), (6, 3), (16, 2), (15, 2), (14, 2), (13, 2), (12, 2),
        (11, 2), (31, 1), (30, 1), (29, 1), (28, 1), (27, 1)]);
    out
}

/// `run,level code` for each entry.
fn coefficients(text: &str) -> Vec<(String, (u8, u8))> {
    let mut out: Vec<(String, (u8, u8))> = Vec::new();
    for e in text.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        let (v, code) = e.split_once(' ').unwrap();
        let (run, level) = v.split_once(',').unwrap();
        out.push((code.replace(' ', ""), (run.parse().unwrap(), level.parse().unwrap())));
    }
    out.push(("000001".into(), ESCAPE));
    out
}

impl Tables {
    pub fn new() -> Tables {
        let kind = |text: &str| {
            Codes::new(text.split(';').map(|e| {
                let (code, what) = e.trim().split_once(' ').unwrap();
                let has = |c| what.contains(c);
                let k =
                    Kind { quant: has('q'), forward: has('f'), backward: has('b'), pattern: has('p'), intra: has('i') };
                (code.into(), k)
            }))
        };
        let steps = "1 011 010 0011 0010 00011 00010 0000111 0000110 00001011 00001010 00001001 00001000 00000111 \
            00000110 0000010111 0000010110 0000010101 0000010100 0000010011 0000010010 00000100011 00000100010 \
            00000100001 00000100000 00000011111 00000011110 00000011101 00000011100 00000011011 00000011010 \
            00000011001 00000011000 00000001000";
        let pattern = [
            (60, "111"),
            (4, "1101"),
            (8, "1100"),
            (16, "1011"),
            (32, "1010"),
            (12, "10011"),
            (48, "10010"),
            (20, "10001"),
            (40, "10000"),
            (28, "01111"),
            (44, "01110"),
            (52, "01101"),
            (56, "01100"),
            (1, "01011"),
            (61, "01010"),
            (2, "01001"),
            (62, "01000"),
            (24, "001111"),
            (36, "001110"),
            (3, "001101"),
            (63, "001100"),
            (5, "0010111"),
            (9, "0010110"),
            (17, "0010101"),
            (33, "0010100"),
            (6, "0010011"),
            (10, "0010010"),
            (18, "0010001"),
            (34, "0010000"),
            (7, "00011111"),
            (11, "00011110"),
            (19, "00011101"),
            (35, "00011100"),
            (13, "00011011"),
            (49, "00011010"),
            (21, "00011001"),
            (41, "00011000"),
            (14, "00010111"),
            (50, "00010110"),
            (22, "00010101"),
            (42, "00010100"),
            (15, "00010011"),
            (51, "00010010"),
            (23, "00010001"),
            (43, "00010000"),
            (25, "00001111"),
            (37, "00001110"),
            (26, "00001101"),
            (38, "00001100"),
            (29, "00001011"),
            (45, "00001010"),
            (53, "00001001"),
            (57, "00001000"),
            (30, "00000111"),
            (46, "00000110"),
            (54, "00000101"),
            (58, "00000100"),
            (31, "000000111"),
            (47, "000000110"),
            (55, "000000101"),
            (59, "000000100"),
            (27, "000000011"),
            (39, "000000010"),
        ];
        let motion = "01 001 0001 000011 0000101 0000100 0000011 000001011 000001010 000001001 0000010001 0000010000 \
            0000001111 0000001110 0000001101 0000001100";
        let mut motion = signed(row(1, motion));
        motion.push(("1".into(), 0));
        let zero = coefficients(
            "0,0 10; 0,1 11; 1,1 011; 0,2 0100; 2,1 0101; 0,3 00101; 4,1 00110; 3,1 00111; 7,1 000100; 6,1 000101; \
             1,2 000110; 5,1 000111; 2,2 0000100; 9,1 0000101; 0,4 0000110; 8,1 0000111; 13,1 00100000; \
             0,6 00100001; 12,1 00100010; 11,1 00100011; 3,2 00100100; 1,3 00100101; 0,5 00100110; 10,1 00100111; \
             16,1 0000001000; 5,2 0000001001; 0,7 0000001010; 2,3 0000001011; 1,4 0000001100; 15,1 0000001101; \
             14,1 0000001110; 4,2 0000001111; 0,11 000000010000; 8,2 000000010001; 4,3 000000010010; \
             0,10 000000010011; 2,4 000000010100; 7,2 000000010101; 21,1 000000010110; 20,1 000000010111; \
             0,9 000000011000; 19,1 000000011001; 18,1 000000011010; 1,5 000000011011; 3,3 000000011100; \
             0,8 000000011101; 6,2 000000011110; 17,1 000000011111",
        );
        let one = coefficients(
            "0,0 0110; 0,1 10; 1,1 010; 0,2 110; 2,1 00101; 0,3 0111; 3,1 00111; 4,1 000110; 1,2 00110; 5,1 000111; \
             6,1 0000110; 7,1 0000100; 0,4 11100; 2,2 0000111; 8,1 0000101; 9,1 1111000; 0,5 11101; 0,6 000101; \
             1,3 1111001; 3,2 00100110; 10,1 1111010; 11,1 00100001; 12,1 00100101; 13,1 00100100; 0,7 000100; \
             1,4 00100111; 2,3 11111100; 4,2 11111101; 5,2 000000100; 14,1 000000101; 15,1 000000111; \
             16,1 0000001101; 0,8 1111011; 0,9 1111100; 0,10 00100011; 0,11 00100010; 1,5 00100000; \
             2,4 0000001100; 3,3 000000011100; 4,3 000000010010; 6,2 000000011110; 7,2 000000010101; \
             8,2 000000010001; 17,1 000000011111; 18,1 000000011010; 19,1 000000011001; 20,1 000000010111; \
             21,1 000000010110; 0,12 11111010; 0,13 11111011; 0,14 11111110; 0,15 11111111",
        );
        // The second table has shorter codes for four of the shared entries.
        let rest = |t: &[(String, (u8, u8))]| -> Vec<(String, (u8, u8))> {
            shared().into_iter().filter(|s| !t.iter().any(|e| e.1 == s.1)).collect()
        };
        let (more_zero, more_one) = (rest(&zero), rest(&one));
        Tables {
            step: Codes::new(row(1, steps)),
            kind: [
                kind("1 i; 01 qi"),
                kind("1 fp; 01 p; 001 f; 00011 i; 00010 qfp; 00001 qp; 000001 qi"),
                kind(
                    "10 fb; 11 fbp; 010 b; 011 bp; 0010 f; 0011 fp; 00011 i; 00010 qfbp; 000011 qfp; 000010 qbp; 000001 qi",
                ),
            ],
            pattern: Codes::new(pattern.iter().map(|(v, c)| (c.to_string(), *v))),
            motion: Codes::new(motion),
            dc: [
                Codes::new(row(0, "100 00 01 101 110 1110 11110 111110 1111110 11111110 111111110 111111111")),
                Codes::new(row(0, "00 01 10 110 1110 11110 111110 1111110 11111110 111111110 1111111110 1111111111")),
            ],
            coefficients: [Codes::new(zero.into_iter().chain(more_zero)), Codes::new(one.into_iter().chain(more_one))],
        }
    }
}

pub const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
    28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54,
    47, 55, 62, 63,
];
pub const ALTERNATE: [u8; 64] = [
    0, 8, 16, 24, 1, 9, 2, 10, 17, 25, 32, 40, 48, 56, 57, 49, 41, 33, 26, 18, 3, 11, 4, 12, 19, 27, 34, 42, 50, 58,
    35, 43, 51, 59, 20, 28, 5, 13, 6, 14, 21, 29, 36, 44, 52, 60, 37, 45, 53, 61, 22, 30, 7, 15, 23, 31, 38, 46, 54,
    62, 39, 47, 55, 63,
];
/// In rows, not in the order of the scan.
pub const INTRA: [u8; 64] = [
    8, 16, 19, 22, 26, 27, 29, 34, 16, 16, 22, 24, 27, 29, 34, 37, 19, 22, 26, 27, 29, 34, 34, 38, 22, 22, 26, 27, 29,
    34, 37, 40, 22, 26, 27, 29, 32, 35, 40, 48, 26, 27, 29, 32, 35, 40, 48, 58, 26, 27, 29, 34, 38, 46, 56, 69, 27, 29,
    35, 38, 46, 56, 69, 83,
];
pub const SCALES: [i32; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64, 72, 80, 88, 96, 104,
    112,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// How many values of the next bits no code stands for.
    fn holes<T>(c: &Codes<T>) -> usize {
        c.all.iter().filter(|e| e.0 == 0).count()
    }

    #[test]
    fn the_codes_fill_the_space_the_standard_leaves() {
        // `new` already checks that no code is the start of another.
        let t = Tables::new();
        // All codes of 11 bits that start with seven zeros, except the escape and the two that stand for stuffing.
        assert_eq!(holes(&t.step), 24 - 1);
        assert_eq!(holes(&t.pattern), 2);
        assert_eq!(holes(&t.dc[0]) + holes(&t.dc[1]), 0);
        // Ten pairs have shorter codes in the second table, and nothing took the place of their old ones: six of 12 bits
        // and four of 13.
        assert_eq!(t.coefficients.each_ref().map(holes), [16, 16 + 6 * 16 + 4 * 8]);
        let mut seen = std::collections::BTreeSet::new();
        for c in &t.coefficients {
            let all: std::collections::BTreeSet<(u8, u8)> = c.all.iter().filter(|e| e.0 != 0).map(|e| e.1).collect();
            assert_eq!(all.len(), 113, "111 pairs, the end and the escape");
            seen.extend(all);
        }
        assert_eq!(seen.len(), 113);
    }

    #[test]
    fn the_scans_visit_every_place() {
        for s in [ZIGZAG, ALTERNATE] {
            let mut s = s;
            s.sort();
            assert!(s.iter().enumerate().all(|(n, v)| n == *v as usize));
        }
    }
}
