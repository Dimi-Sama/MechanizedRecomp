//! The SPU: instruction set and a reference interpreter.

pub mod interp;
pub mod place;

macro_rules! operations {
    ($($id:ident = $name:literal, $bits:literal, $code:literal;)*) => {
        /// One SPU instruction kind.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(u8)]
        pub enum Op { $($id),* }
        /// (operation, mnemonic, opcode length in bits, opcode).
        pub const TABLE: &[(Op, &str, u32, u32)] = &[$((Op::$id, $name, $bits, $code)),*];
    };
}
operations! {
    Selb = "selb", 4, 8;
    Shufb = "shufb", 4, 11;
    Mpya = "mpya", 4, 12;
    Fnms = "fnms", 4, 13;
    Fma = "fma", 4, 14;
    Fms = "fms", 4, 15;
    Hbra = "hbra", 7, 8;
    Hbrr = "hbrr", 7, 9;
    Ila = "ila", 7, 33;
    Ori = "ori", 8, 4;
    Orhi = "orhi", 8, 5;
    Orbi = "orbi", 8, 6;
    Sfi = "sfi", 8, 12;
    Sfhi = "sfhi", 8, 13;
    Andi = "andi", 8, 20;
    Andhi = "andhi", 8, 21;
    Andbi = "andbi", 8, 22;
    Ai = "ai", 8, 28;
    Ahi = "ahi", 8, 29;
    Stqd = "stqd", 8, 36;
    Lqd = "lqd", 8, 52;
    Xori = "xori", 8, 68;
    Xorhi = "xorhi", 8, 69;
    Xorbi = "xorbi", 8, 70;
    Cgti = "cgti", 8, 76;
    Cgthi = "cgthi", 8, 77;
    Cgtbi = "cgtbi", 8, 78;
    Hgti = "hgti", 8, 79;
    Clgti = "clgti", 8, 92;
    Clgthi = "clgthi", 8, 93;
    Clgtbi = "clgtbi", 8, 94;
    Hlgti = "hlgti", 8, 95;
    Mpyi = "mpyi", 8, 116;
    Mpyui = "mpyui", 8, 117;
    Ceqi = "ceqi", 8, 124;
    Ceqhi = "ceqhi", 8, 125;
    Ceqbi = "ceqbi", 8, 126;
    Heqi = "heqi", 8, 127;
    Brz = "brz", 9, 64;
    Stqa = "stqa", 9, 65;
    Brnz = "brnz", 9, 66;
    Brhz = "brhz", 9, 68;
    Brhnz = "brhnz", 9, 70;
    Stqr = "stqr", 9, 71;
    Bra = "bra", 9, 96;
    Lqa = "lqa", 9, 97;
    Brasl = "brasl", 9, 98;
    Br = "br", 9, 100;
    Fsmbi = "fsmbi", 9, 101;
    Brsl = "brsl", 9, 102;
    Lqr = "lqr", 9, 103;
    Il = "il", 9, 129;
    Ilhu = "ilhu", 9, 130;
    Ilh = "ilh", 9, 131;
    Iohl = "iohl", 9, 193;
    Cflts = "cflts", 10, 472;
    Cfltu = "cfltu", 10, 473;
    Csflt = "csflt", 10, 474;
    Cuflt = "cuflt", 10, 475;
    Stop = "stop", 11, 0;
    Lnop = "lnop", 11, 1;
    Sync = "sync", 11, 2;
    Dsync = "dsync", 11, 3;
    Mfspr = "mfspr", 11, 12;
    Rdch = "rdch", 11, 13;
    Rchcnt = "rchcnt", 11, 15;
    Sf = "sf", 11, 64;
    Or = "or", 11, 65;
    Bg = "bg", 11, 66;
    Sfh = "sfh", 11, 72;
    Nor = "nor", 11, 73;
    Absdb = "absdb", 11, 83;
    Rot = "rot", 11, 88;
    Rotm = "rotm", 11, 89;
    Rotma = "rotma", 11, 90;
    Shl = "shl", 11, 91;
    Roth = "roth", 11, 92;
    Rothm = "rothm", 11, 93;
    Rotmah = "rotmah", 11, 94;
    Shlh = "shlh", 11, 95;
    Roti = "roti", 11, 120;
    Rotmi = "rotmi", 11, 121;
    Rotmai = "rotmai", 11, 122;
    Shli = "shli", 11, 123;
    Rothi = "rothi", 11, 124;
    Rothmi = "rothmi", 11, 125;
    Rotmahi = "rotmahi", 11, 126;
    Shlhi = "shlhi", 11, 127;
    A = "a", 11, 192;
    And = "and", 11, 193;
    Cg = "cg", 11, 194;
    Ah = "ah", 11, 200;
    Nand = "nand", 11, 201;
    Avgb = "avgb", 11, 211;
    Mtspr = "mtspr", 11, 268;
    Wrch = "wrch", 11, 269;
    Biz = "biz", 11, 296;
    Binz = "binz", 11, 297;
    Bihz = "bihz", 11, 298;
    Bihnz = "bihnz", 11, 299;
    Stopd = "stopd", 11, 320;
    Stqx = "stqx", 11, 324;
    Bi = "bi", 11, 424;
    Bisl = "bisl", 11, 425;
    Iret = "iret", 11, 426;
    Bisled = "bisled", 11, 427;
    Hbr = "hbr", 11, 428;
    Gb = "gb", 11, 432;
    Gbh = "gbh", 11, 433;
    Gbb = "gbb", 11, 434;
    Fsm = "fsm", 11, 436;
    Fsmh = "fsmh", 11, 437;
    Fsmb = "fsmb", 11, 438;
    Frest = "frest", 11, 440;
    Frsqest = "frsqest", 11, 441;
    Lqx = "lqx", 11, 452;
    Rotqbybi = "rotqbybi", 11, 460;
    Rotqmbybi = "rotqmbybi", 11, 461;
    Shlqbybi = "shlqbybi", 11, 463;
    Cbx = "cbx", 11, 468;
    Chx = "chx", 11, 469;
    Cwx = "cwx", 11, 470;
    Cdx = "cdx", 11, 471;
    Rotqbi = "rotqbi", 11, 472;
    Rotqmbi = "rotqmbi", 11, 473;
    Shlqbi = "shlqbi", 11, 475;
    Rotqby = "rotqby", 11, 476;
    Rotqmby = "rotqmby", 11, 477;
    Shlqby = "shlqby", 11, 479;
    Orx = "orx", 11, 496;
    Cbd = "cbd", 11, 500;
    Chd = "chd", 11, 501;
    Cwd = "cwd", 11, 502;
    Cdd = "cdd", 11, 503;
    Rotqbii = "rotqbii", 11, 504;
    Rotqmbii = "rotqmbii", 11, 505;
    Shlqbii = "shlqbii", 11, 507;
    Rotqbyi = "rotqbyi", 11, 508;
    Rotqmbyi = "rotqmbyi", 11, 509;
    Shlqbyi = "shlqbyi", 11, 511;
    Nop = "nop", 11, 513;
    Cgt = "cgt", 11, 576;
    Xor = "xor", 11, 577;
    Cgth = "cgth", 11, 584;
    Eqv = "eqv", 11, 585;
    Cgtb = "cgtb", 11, 592;
    Sumb = "sumb", 11, 595;
    Hgt = "hgt", 11, 600;
    Clz = "clz", 11, 677;
    Xswd = "xswd", 11, 678;
    Xshw = "xshw", 11, 686;
    Cntb = "cntb", 11, 692;
    Xsbh = "xsbh", 11, 694;
    Clgt = "clgt", 11, 704;
    Andc = "andc", 11, 705;
    Fcgt = "fcgt", 11, 706;
    Dfcgt = "dfcgt", 11, 707;
    Fa = "fa", 11, 708;
    Fs = "fs", 11, 709;
    Fm = "fm", 11, 710;
    Clgth = "clgth", 11, 712;
    Orc = "orc", 11, 713;
    Fcmgt = "fcmgt", 11, 714;
    Dfcmgt = "dfcmgt", 11, 715;
    Dfa = "dfa", 11, 716;
    Dfs = "dfs", 11, 717;
    Dfm = "dfm", 11, 718;
    Clgtb = "clgtb", 11, 720;
    Hlgt = "hlgt", 11, 728;
    Addx = "addx", 11, 832;
    Sfx = "sfx", 11, 833;
    Cgx = "cgx", 11, 834;
    Bgx = "bgx", 11, 835;
    Mpyhha = "mpyhha", 11, 838;
    Mpyhhau = "mpyhhau", 11, 846;
    Dfma = "dfma", 11, 860;
    Dfms = "dfms", 11, 861;
    Dfnms = "dfnms", 11, 862;
    Dfnma = "dfnma", 11, 863;
    Fscrrd = "fscrrd", 11, 920;
    Fesd = "fesd", 11, 952;
    Frds = "frds", 11, 953;
    Fscrwr = "fscrwr", 11, 954;
    Dftsv = "dftsv", 11, 959;
    Ceq = "ceq", 11, 960;
    Fceq = "fceq", 11, 962;
    Dfceq = "dfceq", 11, 963;
    Mpy = "mpy", 11, 964;
    Mpyh = "mpyh", 11, 965;
    Mpyhh = "mpyhh", 11, 966;
    Mpys = "mpys", 11, 967;
    Ceqh = "ceqh", 11, 968;
    Fcmeq = "fcmeq", 11, 970;
    Dfcmeq = "dfcmeq", 11, 971;
    Mpyu = "mpyu", 11, 972;
    Mpyhhu = "mpyhhu", 11, 974;
    Ceqb = "ceqb", 11, 976;
    Fi = "fi", 11, 980;
    Heq = "heq", 11, 984;
}

const NONE: u8 = u8::MAX;

/// Indexed by the top eleven bits.
static LOOKUP: [u8; 2048] = {
    let mut t = [NONE; 2048];
    let mut i = 0;
    while i < TABLE.len() {
        let (_, _, bits, op) = TABLE[i];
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

/// The operation of an instruction word, or `None` if it is not an SPU instruction.
#[inline]
pub fn operation(word: u32) -> Option<Op> {
    let i = LOOKUP[(word >> 21) as usize];
    TABLE.get(i as usize).map(|t| t.0)
}
/// Its mnemonic.
pub fn decode(word: u32) -> Option<&'static str> {
    TABLE.get(LOOKUP[(word >> 21) as usize] as usize).map(|t| t.1)
}

/// Operand fields, by the names the architecture manual gives them.
pub mod field {
    pub fn rt(w: u32) -> usize {
        (w & 127) as usize
    }
    pub fn ra(w: u32) -> usize {
        (w >> 7 & 127) as usize
    }
    pub fn rb(w: u32) -> usize {
        (w >> 14 & 127) as usize
    }
    /// Target of the four-operand instructions, whose third source is in the usual target field.
    pub fn rt4(w: u32) -> usize {
        (w >> 21 & 127) as usize
    }
    pub fn i7(w: u32) -> u32 {
        w >> 14 & 127
    }
    pub fn i8(w: u32) -> u32 {
        w >> 14 & 255
    }
    /// Sign-extended.
    pub fn i10(w: u32) -> i32 {
        (w << 8) as i32 >> 22
    }
    /// Sign-extended.
    pub fn i16(w: u32) -> i32 {
        (w << 9) as i32 >> 16
    }
    pub fn i18(w: u32) -> u32 {
        w >> 7 & 0x3_ffff
    }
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
