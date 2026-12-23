//! The SPU instruction set. Only decoding so far: it answers which instructions the game's SPU programs need.

/// (mnemonic, opcode length in bits, opcode).
const TABLE: &[(&str, u32, u32)] = &[
    ("selb", 4, 8),
    ("shufb", 4, 11),
    ("mpya", 4, 12),
    ("fnms", 4, 13),
    ("fma", 4, 14),
    ("fms", 4, 15),
    ("hbra", 7, 8),
    ("hbrr", 7, 9),
    ("ila", 7, 33),
    ("ori", 8, 4),
    ("orhi", 8, 5),
    ("orbi", 8, 6),
    ("sfi", 8, 12),
    ("sfhi", 8, 13),
    ("andi", 8, 20),
    ("andhi", 8, 21),
    ("andbi", 8, 22),
    ("ai", 8, 28),
    ("ahi", 8, 29),
    ("stqd", 8, 36),
    ("lqd", 8, 52),
    ("xori", 8, 68),
    ("xorhi", 8, 69),
    ("xorbi", 8, 70),
    ("cgti", 8, 76),
    ("cgthi", 8, 77),
    ("cgtbi", 8, 78),
    ("hgti", 8, 79),
    ("clgti", 8, 92),
    ("clgthi", 8, 93),
    ("clgtbi", 8, 94),
    ("hlgti", 8, 95),
    ("mpyi", 8, 116),
    ("mpyui", 8, 117),
    ("ceqi", 8, 124),
    ("ceqhi", 8, 125),
    ("ceqbi", 8, 126),
    ("heqi", 8, 127),
    ("brz", 9, 64),
    ("stqa", 9, 65),
    ("brnz", 9, 66),
    ("brhz", 9, 68),
    ("brhnz", 9, 70),
    ("stqr", 9, 71),
    ("bra", 9, 96),
    ("lqa", 9, 97),
    ("brasl", 9, 98),
    ("br", 9, 100),
    ("fsmbi", 9, 101),
    ("brsl", 9, 102),
    ("lqr", 9, 103),
    ("il", 9, 129),
    ("ilhu", 9, 130),
    ("ilh", 9, 131),
    ("iohl", 9, 193),
    ("cflts", 10, 472),
    ("cfltu", 10, 473),
    ("csflt", 10, 474),
    ("cuflt", 10, 475),
    ("stop", 11, 0),
    ("lnop", 11, 1),
    ("sync", 11, 2),
    ("dsync", 11, 3),
    ("mfspr", 11, 12),
    ("rdch", 11, 13),
    ("rchcnt", 11, 15),
    ("sf", 11, 64),
    ("or", 11, 65),
    ("bg", 11, 66),
    ("sfh", 11, 72),
    ("nor", 11, 73),
    ("absdb", 11, 83),
    ("rot", 11, 88),
    ("rotm", 11, 89),
    ("rotma", 11, 90),
    ("shl", 11, 91),
    ("roth", 11, 92),
    ("rothm", 11, 93),
    ("rotmah", 11, 94),
    ("shlh", 11, 95),
    ("roti", 11, 120),
    ("rotmi", 11, 121),
    ("rotmai", 11, 122),
    ("shli", 11, 123),
    ("rothi", 11, 124),
    ("rothmi", 11, 125),
    ("rotmahi", 11, 126),
    ("shlhi", 11, 127),
    ("a", 11, 192),
    ("and", 11, 193),
    ("cg", 11, 194),
    ("ah", 11, 200),
    ("nand", 11, 201),
    ("avgb", 11, 211),
    ("mtspr", 11, 268),
    ("wrch", 11, 269),
    ("biz", 11, 296),
    ("binz", 11, 297),
    ("bihz", 11, 298),
    ("bihnz", 11, 299),
    ("stopd", 11, 320),
    ("stqx", 11, 324),
    ("bi", 11, 424),
    ("bisl", 11, 425),
    ("iret", 11, 426),
    ("bisled", 11, 427),
    ("hbr", 11, 428),
    ("gb", 11, 432),
    ("gbh", 11, 433),
    ("gbb", 11, 434),
    ("fsm", 11, 436),
    ("fsmh", 11, 437),
    ("fsmb", 11, 438),
    ("frest", 11, 440),
    ("frsqest", 11, 441),
    ("lqx", 11, 452),
    ("rotqbybi", 11, 460),
    ("rotqmbybi", 11, 461),
    ("shlqbybi", 11, 463),
    ("cbx", 11, 468),
    ("chx", 11, 469),
    ("cwx", 11, 470),
    ("cdx", 11, 471),
    ("rotqbi", 11, 472),
    ("rotqmbi", 11, 473),
    ("shlqbi", 11, 475),
    ("rotqby", 11, 476),
    ("rotqmby", 11, 477),
    ("shlqby", 11, 479),
    ("orx", 11, 496),
    ("cbd", 11, 500),
    ("chd", 11, 501),
    ("cwd", 11, 502),
    ("cdd", 11, 503),
    ("rotqbii", 11, 504),
    ("rotqmbii", 11, 505),
    ("shlqbii", 11, 507),
    ("rotqbyi", 11, 508),
    ("rotqmbyi", 11, 509),
    ("shlqbyi", 11, 511),
    ("nop", 11, 513),
    ("cgt", 11, 576),
    ("xor", 11, 577),
    ("cgth", 11, 584),
    ("eqv", 11, 585),
    ("cgtb", 11, 592),
    ("sumb", 11, 595),
    ("hgt", 11, 600),
    ("clz", 11, 677),
    ("xswd", 11, 678),
    ("xshw", 11, 686),
    ("cntb", 11, 692),
    ("xsbh", 11, 694),
    ("clgt", 11, 704),
    ("andc", 11, 705),
    ("fcgt", 11, 706),
    ("dfcgt", 11, 707),
    ("fa", 11, 708),
    ("fs", 11, 709),
    ("fm", 11, 710),
    ("clgth", 11, 712),
    ("orc", 11, 713),
    ("fcmgt", 11, 714),
    ("dfcmgt", 11, 715),
    ("dfa", 11, 716),
    ("dfs", 11, 717),
    ("dfm", 11, 718),
    ("clgtb", 11, 720),
    ("hlgt", 11, 728),
    ("addx", 11, 832),
    ("sfx", 11, 833),
    ("cgx", 11, 834),
    ("bgx", 11, 835),
    ("mpyhha", 11, 838),
    ("mpyhhau", 11, 846),
    ("dfma", 11, 860),
    ("dfms", 11, 861),
    ("dfnms", 11, 862),
    ("dfnma", 11, 863),
    ("fscrrd", 11, 920),
    ("fesd", 11, 952),
    ("frds", 11, 953),
    ("fscrwr", 11, 954),
    ("dftsv", 11, 959),
    ("ceq", 11, 960),
    ("fceq", 11, 962),
    ("dfceq", 11, 963),
    ("mpy", 11, 964),
    ("mpyh", 11, 965),
    ("mpyhh", 11, 966),
    ("mpys", 11, 967),
    ("ceqh", 11, 968),
    ("fcmeq", 11, 970),
    ("dfcmeq", 11, 971),
    ("mpyu", 11, 972),
    ("mpyhhu", 11, 974),
    ("ceqb", 11, 976),
    ("fi", 11, 980),
    ("heq", 11, 984),
];

const NONE: u8 = u8::MAX;

/// Indexed by the top eleven bits.
static LOOKUP: [u8; 2048] = {
    let mut t = [NONE; 2048];
    let mut i = 0;
    while i < TABLE.len() {
        let (_, bits, op) = TABLE[i];
        let shift = 11 - bits;
        let mut low = 0;
        while low < 1 << shift {
            let slot = (op << shift | low) as usize;
            assert!(t[slot] == NONE, "two instructions share an encoding");
            t[slot] = i as u8;
            low += 1;
        }
        i += 1;
    }
    t
};

/// The mnemonic of an instruction word, or `None` if it is not an SPU instruction.
pub fn decode(word: u32) -> Option<&'static str> {
    let i = LOOKUP[(word >> 21) as usize];
    (i != NONE).then(|| TABLE[i as usize].0)
}

/// Channel number of `rdch`, `rchcnt` and `wrch`.
pub fn channel(word: u32) -> u32 {
    word >> 7 & 0x7f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_encodings() {
        assert_eq!(decode(0x3500_0000), Some("bi"));
        assert_eq!(decode(0x4020_0000), Some("nop"));
        assert_eq!(decode(0x0020_0000), Some("lnop"));
        assert_eq!(decode(0x4080_0003), Some("il"));
        assert_eq!(decode(0x01a0_0000 | 24 << 7), Some("rdch"));
        assert_eq!(channel(0x01a0_0000 | 24 << 7), 24);
        assert_eq!(decode(0xffff_ffff), Some("fms"));
    }
}
