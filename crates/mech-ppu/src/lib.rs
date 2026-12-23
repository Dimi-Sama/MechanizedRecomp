//! The PPU instruction set: 64-bit PowerPC, VMX, and the Cell's extra loads and stores.
//!
//! [`decode`] says what an instruction is; [`Insn`] gives its fields. An encoding that is not in the table decodes to
//! `None`, and callers must report it: nothing here turns an unknown instruction into a no-op.

pub mod interp;

macro_rules! ops {
    ($($id:ident = $name:literal, $primary:literal, $mask:literal, $value:literal;)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[repr(u16)]
        pub enum Op { $($id),* }

        /// Mnemonic, primary opcode, and the mask and value of the low eleven bits.
        const TABLE: &[(Op, &str, u32, u32, u32)] = &[$((Op::$id, $name, $primary, $mask, $value)),*];
    };
}

ops! {
    Tdi = "tdi", 2, 0x000, 0x000;
    Twi = "twi", 3, 0x000, 0x000;
    Mulli = "mulli", 7, 0x000, 0x000;
    Subfic = "subfic", 8, 0x000, 0x000;
    Cmpli = "cmpli", 10, 0x000, 0x000;
    Cmpi = "cmpi", 11, 0x000, 0x000;
    Addic = "addic", 12, 0x000, 0x000;
    AddicRc = "addic.", 13, 0x000, 0x000;
    Addi = "addi", 14, 0x000, 0x000;
    Addis = "addis", 15, 0x000, 0x000;
    Bc = "bc", 16, 0x000, 0x000;
    Sc = "sc", 17, 0x000, 0x000;
    B = "b", 18, 0x000, 0x000;
    Rlwimi = "rlwimi", 20, 0x000, 0x000;
    Rlwinm = "rlwinm", 21, 0x000, 0x000;
    Rlwnm = "rlwnm", 23, 0x000, 0x000;
    Ori = "ori", 24, 0x000, 0x000;
    Oris = "oris", 25, 0x000, 0x000;
    Xori = "xori", 26, 0x000, 0x000;
    Xoris = "xoris", 27, 0x000, 0x000;
    Andi = "andi.", 28, 0x000, 0x000;
    Andis = "andis.", 29, 0x000, 0x000;
    Lwz = "lwz", 32, 0x000, 0x000;
    Lwzu = "lwzu", 33, 0x000, 0x000;
    Lbz = "lbz", 34, 0x000, 0x000;
    Lbzu = "lbzu", 35, 0x000, 0x000;
    Stw = "stw", 36, 0x000, 0x000;
    Stwu = "stwu", 37, 0x000, 0x000;
    Stb = "stb", 38, 0x000, 0x000;
    Stbu = "stbu", 39, 0x000, 0x000;
    Lhz = "lhz", 40, 0x000, 0x000;
    Lhzu = "lhzu", 41, 0x000, 0x000;
    Lha = "lha", 42, 0x000, 0x000;
    Lhau = "lhau", 43, 0x000, 0x000;
    Sth = "sth", 44, 0x000, 0x000;
    Sthu = "sthu", 45, 0x000, 0x000;
    Lmw = "lmw", 46, 0x000, 0x000;
    Stmw = "stmw", 47, 0x000, 0x000;
    Lfs = "lfs", 48, 0x000, 0x000;
    Lfsu = "lfsu", 49, 0x000, 0x000;
    Lfd = "lfd", 50, 0x000, 0x000;
    Lfdu = "lfdu", 51, 0x000, 0x000;
    Stfs = "stfs", 52, 0x000, 0x000;
    Stfsu = "stfsu", 53, 0x000, 0x000;
    Stfd = "stfd", 54, 0x000, 0x000;
    Stfdu = "stfdu", 55, 0x000, 0x000;
    Ld = "ld", 58, 0x003, 0x000;
    Ldu = "ldu", 58, 0x003, 0x001;
    Lwa = "lwa", 58, 0x003, 0x002;
    Std = "std", 62, 0x003, 0x000;
    Stdu = "stdu", 62, 0x003, 0x001;
    Rldicl = "rldicl", 30, 0x01c, 0x000;
    Rldicr = "rldicr", 30, 0x01c, 0x004;
    Rldic = "rldic", 30, 0x01c, 0x008;
    Rldimi = "rldimi", 30, 0x01c, 0x00c;
    Rldcl = "rldcl", 30, 0x01e, 0x010;
    Rldcr = "rldcr", 30, 0x01e, 0x012;
    Mcrf = "mcrf", 19, 0x7fe, 0x000;
    Bclr = "bclr", 19, 0x7fe, 0x020;
    Crnor = "crnor", 19, 0x7fe, 0x042;
    Crandc = "crandc", 19, 0x7fe, 0x102;
    Isync = "isync", 19, 0x7fe, 0x12c;
    Crxor = "crxor", 19, 0x7fe, 0x182;
    Crnand = "crnand", 19, 0x7fe, 0x1c2;
    Crand = "crand", 19, 0x7fe, 0x202;
    Creqv = "creqv", 19, 0x7fe, 0x242;
    Crorc = "crorc", 19, 0x7fe, 0x342;
    Cror = "cror", 19, 0x7fe, 0x382;
    Bcctr = "bcctr", 19, 0x7fe, 0x420;
    Subfc = "subfc", 31, 0x3fe, 0x010;
    Mulhdu = "mulhdu", 31, 0x3fe, 0x012;
    Addc = "addc", 31, 0x3fe, 0x014;
    Mulhwu = "mulhwu", 31, 0x3fe, 0x016;
    Subf = "subf", 31, 0x3fe, 0x050;
    Mulhd = "mulhd", 31, 0x3fe, 0x092;
    Mulhw = "mulhw", 31, 0x3fe, 0x096;
    Neg = "neg", 31, 0x3fe, 0x0d0;
    Subfe = "subfe", 31, 0x3fe, 0x110;
    Adde = "adde", 31, 0x3fe, 0x114;
    Subfze = "subfze", 31, 0x3fe, 0x190;
    Addze = "addze", 31, 0x3fe, 0x194;
    Subfme = "subfme", 31, 0x3fe, 0x1d0;
    Mulld = "mulld", 31, 0x3fe, 0x1d2;
    Addme = "addme", 31, 0x3fe, 0x1d4;
    Mullw = "mullw", 31, 0x3fe, 0x1d6;
    Add = "add", 31, 0x3fe, 0x214;
    Divdu = "divdu", 31, 0x3fe, 0x392;
    Divwu = "divwu", 31, 0x3fe, 0x396;
    Divd = "divd", 31, 0x3fe, 0x3d2;
    Divw = "divw", 31, 0x3fe, 0x3d6;
    Cmp = "cmp", 31, 0x7fe, 0x000;
    Tw = "tw", 31, 0x7fe, 0x008;
    Lvsl = "lvsl", 31, 0x7fe, 0x00c;
    Lvebx = "lvebx", 31, 0x7fe, 0x00e;
    Mfcr = "mfcr", 31, 0x7fe, 0x026;
    Lwarx = "lwarx", 31, 0x7fe, 0x028;
    Ldx = "ldx", 31, 0x7fe, 0x02a;
    Lwzx = "lwzx", 31, 0x7fe, 0x02e;
    Slw = "slw", 31, 0x7fe, 0x030;
    Cntlzw = "cntlzw", 31, 0x7fe, 0x034;
    Sld = "sld", 31, 0x7fe, 0x036;
    And = "and", 31, 0x7fe, 0x038;
    Cmpl = "cmpl", 31, 0x7fe, 0x040;
    Lvsr = "lvsr", 31, 0x7fe, 0x04c;
    Lvehx = "lvehx", 31, 0x7fe, 0x04e;
    Ldux = "ldux", 31, 0x7fe, 0x06a;
    Dcbst = "dcbst", 31, 0x7fe, 0x06c;
    Lwzux = "lwzux", 31, 0x7fe, 0x06e;
    Cntlzd = "cntlzd", 31, 0x7fe, 0x074;
    Andc = "andc", 31, 0x7fe, 0x078;
    Td = "td", 31, 0x7fe, 0x088;
    Lvewx = "lvewx", 31, 0x7fe, 0x08e;
    Ldarx = "ldarx", 31, 0x7fe, 0x0a8;
    Dcbf = "dcbf", 31, 0x7fe, 0x0ac;
    Lbzx = "lbzx", 31, 0x7fe, 0x0ae;
    Lvx = "lvx", 31, 0x7fe, 0x0ce;
    Lbzux = "lbzux", 31, 0x7fe, 0x0ee;
    Nor = "nor", 31, 0x7fe, 0x0f8;
    Stvebx = "stvebx", 31, 0x7fe, 0x10e;
    Mtcrf = "mtcrf", 31, 0x7fe, 0x120;
    Stdx = "stdx", 31, 0x7fe, 0x12a;
    Stwcx = "stwcx.", 31, 0x7fe, 0x12c;
    Stwx = "stwx", 31, 0x7fe, 0x12e;
    Stvehx = "stvehx", 31, 0x7fe, 0x14e;
    Stdux = "stdux", 31, 0x7fe, 0x16a;
    Stwux = "stwux", 31, 0x7fe, 0x16e;
    Stvewx = "stvewx", 31, 0x7fe, 0x18e;
    Stdcx = "stdcx.", 31, 0x7fe, 0x1ac;
    Stbx = "stbx", 31, 0x7fe, 0x1ae;
    Stvx = "stvx", 31, 0x7fe, 0x1ce;
    Dcbtst = "dcbtst", 31, 0x7fe, 0x1ec;
    Stbux = "stbux", 31, 0x7fe, 0x1ee;
    Dcbt = "dcbt", 31, 0x7fe, 0x22c;
    Lhzx = "lhzx", 31, 0x7fe, 0x22e;
    Eqv = "eqv", 31, 0x7fe, 0x238;
    Eciwx = "eciwx", 31, 0x7fe, 0x26c;
    Lhzux = "lhzux", 31, 0x7fe, 0x26e;
    Xor = "xor", 31, 0x7fe, 0x278;
    Mfspr = "mfspr", 31, 0x7fe, 0x2a6;
    Lwax = "lwax", 31, 0x7fe, 0x2aa;
    Dst = "dst", 31, 0x7fe, 0x2ac;
    Lhax = "lhax", 31, 0x7fe, 0x2ae;
    Lvxl = "lvxl", 31, 0x7fe, 0x2ce;
    Mftb = "mftb", 31, 0x7fe, 0x2e6;
    Lwaux = "lwaux", 31, 0x7fe, 0x2ea;
    Dstst = "dstst", 31, 0x7fe, 0x2ec;
    Lhaux = "lhaux", 31, 0x7fe, 0x2ee;
    Sthx = "sthx", 31, 0x7fe, 0x32e;
    Orc = "orc", 31, 0x7fe, 0x338;
    Ecowx = "ecowx", 31, 0x7fe, 0x36c;
    Sthux = "sthux", 31, 0x7fe, 0x36e;
    Or = "or", 31, 0x7fe, 0x378;
    Mtspr = "mtspr", 31, 0x7fe, 0x3a6;
    Nand = "nand", 31, 0x7fe, 0x3b8;
    Stvxl = "stvxl", 31, 0x7fe, 0x3ce;
    Lvlx = "lvlx", 31, 0x7fe, 0x40e;
    Ldbrx = "ldbrx", 31, 0x7fe, 0x428;
    Lswx = "lswx", 31, 0x7fe, 0x42a;
    Lwbrx = "lwbrx", 31, 0x7fe, 0x42c;
    Lfsx = "lfsx", 31, 0x7fe, 0x42e;
    Srw = "srw", 31, 0x7fe, 0x430;
    Srd = "srd", 31, 0x7fe, 0x436;
    Lvrx = "lvrx", 31, 0x7fe, 0x44e;
    Lfsux = "lfsux", 31, 0x7fe, 0x46e;
    Lswi = "lswi", 31, 0x7fe, 0x4aa;
    Sync = "sync", 31, 0x7fe, 0x4ac;
    Lfdx = "lfdx", 31, 0x7fe, 0x4ae;
    Lfdux = "lfdux", 31, 0x7fe, 0x4ee;
    Stvlx = "stvlx", 31, 0x7fe, 0x50e;
    Stdbrx = "stdbrx", 31, 0x7fe, 0x528;
    Stswx = "stswx", 31, 0x7fe, 0x52a;
    Stwbrx = "stwbrx", 31, 0x7fe, 0x52c;
    Stfsx = "stfsx", 31, 0x7fe, 0x52e;
    Stvrx = "stvrx", 31, 0x7fe, 0x54e;
    Stfsux = "stfsux", 31, 0x7fe, 0x56e;
    Stswi = "stswi", 31, 0x7fe, 0x5aa;
    Stfdx = "stfdx", 31, 0x7fe, 0x5ae;
    Stfdux = "stfdux", 31, 0x7fe, 0x5ee;
    Lvlxl = "lvlxl", 31, 0x7fe, 0x60e;
    Lhbrx = "lhbrx", 31, 0x7fe, 0x62c;
    Sraw = "sraw", 31, 0x7fe, 0x630;
    Srad = "srad", 31, 0x7fe, 0x634;
    Lvrxl = "lvrxl", 31, 0x7fe, 0x64e;
    Dss = "dss", 31, 0x7fe, 0x66c;
    Srawi = "srawi", 31, 0x7fe, 0x670;
    Eieio = "eieio", 31, 0x7fe, 0x6ac;
    Stvlxl = "stvlxl", 31, 0x7fe, 0x70e;
    Sthbrx = "sthbrx", 31, 0x7fe, 0x72c;
    Extsh = "extsh", 31, 0x7fe, 0x734;
    Stvrxl = "stvrxl", 31, 0x7fe, 0x74e;
    Extsb = "extsb", 31, 0x7fe, 0x774;
    Icbi = "icbi", 31, 0x7fe, 0x7ac;
    Stfiwx = "stfiwx", 31, 0x7fe, 0x7ae;
    Extsw = "extsw", 31, 0x7fe, 0x7b4;
    Dcbz = "dcbz", 31, 0x7fe, 0x7ec;
    Sradi = "sradi", 31, 0x7fc, 0x674;
    Fdivs = "fdivs", 59, 0x03e, 0x024;
    Fsubs = "fsubs", 59, 0x03e, 0x028;
    Fadds = "fadds", 59, 0x03e, 0x02a;
    Fsqrts = "fsqrts", 59, 0x03e, 0x02c;
    Fres = "fres", 59, 0x03e, 0x030;
    Fmuls = "fmuls", 59, 0x03e, 0x032;
    Fmsubs = "fmsubs", 59, 0x03e, 0x038;
    Fmadds = "fmadds", 59, 0x03e, 0x03a;
    Fnmsubs = "fnmsubs", 59, 0x03e, 0x03c;
    Fnmadds = "fnmadds", 59, 0x03e, 0x03e;
    Fdiv = "fdiv", 63, 0x03e, 0x024;
    Fsub = "fsub", 63, 0x03e, 0x028;
    Fadd = "fadd", 63, 0x03e, 0x02a;
    Fsqrt = "fsqrt", 63, 0x03e, 0x02c;
    Fsel = "fsel", 63, 0x03e, 0x02e;
    Fmul = "fmul", 63, 0x03e, 0x032;
    Frsqrte = "frsqrte", 63, 0x03e, 0x034;
    Fmsub = "fmsub", 63, 0x03e, 0x038;
    Fmadd = "fmadd", 63, 0x03e, 0x03a;
    Fnmsub = "fnmsub", 63, 0x03e, 0x03c;
    Fnmadd = "fnmadd", 63, 0x03e, 0x03e;
    Fcmpu = "fcmpu", 63, 0x7fe, 0x000;
    Frsp = "frsp", 63, 0x7fe, 0x018;
    Fctiw = "fctiw", 63, 0x7fe, 0x01c;
    Fctiwz = "fctiwz", 63, 0x7fe, 0x01e;
    Fcmpo = "fcmpo", 63, 0x7fe, 0x040;
    Mtfsb1 = "mtfsb1", 63, 0x7fe, 0x04c;
    Fneg = "fneg", 63, 0x7fe, 0x050;
    Mcrfs = "mcrfs", 63, 0x7fe, 0x080;
    Mtfsb0 = "mtfsb0", 63, 0x7fe, 0x08c;
    Fmr = "fmr", 63, 0x7fe, 0x090;
    Mtfsfi = "mtfsfi", 63, 0x7fe, 0x10c;
    Fnabs = "fnabs", 63, 0x7fe, 0x110;
    Fabs = "fabs", 63, 0x7fe, 0x210;
    Mffs = "mffs", 63, 0x7fe, 0x48e;
    Mtfsf = "mtfsf", 63, 0x7fe, 0x58e;
    Fctid = "fctid", 63, 0x7fe, 0x65c;
    Fctidz = "fctidz", 63, 0x7fe, 0x65e;
    Fcfid = "fcfid", 63, 0x7fe, 0x69c;
    Vmhaddshs = "vmhaddshs", 4, 0x03f, 0x020;
    Vmhraddshs = "vmhraddshs", 4, 0x03f, 0x021;
    Vmladduhm = "vmladduhm", 4, 0x03f, 0x022;
    Vmsumubm = "vmsumubm", 4, 0x03f, 0x024;
    Vmsummbm = "vmsummbm", 4, 0x03f, 0x025;
    Vmsumuhm = "vmsumuhm", 4, 0x03f, 0x026;
    Vmsumuhs = "vmsumuhs", 4, 0x03f, 0x027;
    Vmsumshm = "vmsumshm", 4, 0x03f, 0x028;
    Vmsumshs = "vmsumshs", 4, 0x03f, 0x029;
    Vsel = "vsel", 4, 0x03f, 0x02a;
    Vperm = "vperm", 4, 0x03f, 0x02b;
    Vsldoi = "vsldoi", 4, 0x03f, 0x02c;
    Vmaddfp = "vmaddfp", 4, 0x03f, 0x02e;
    Vnmsubfp = "vnmsubfp", 4, 0x03f, 0x02f;
    Vcmpequb = "vcmpequb", 4, 0x3ff, 0x006;
    Vcmpequh = "vcmpequh", 4, 0x3ff, 0x046;
    Vcmpequw = "vcmpequw", 4, 0x3ff, 0x086;
    Vcmpeqfp = "vcmpeqfp", 4, 0x3ff, 0x0c6;
    Vcmpgefp = "vcmpgefp", 4, 0x3ff, 0x1c6;
    Vcmpgtub = "vcmpgtub", 4, 0x3ff, 0x206;
    Vcmpgtuh = "vcmpgtuh", 4, 0x3ff, 0x246;
    Vcmpgtuw = "vcmpgtuw", 4, 0x3ff, 0x286;
    Vcmpgtfp = "vcmpgtfp", 4, 0x3ff, 0x2c6;
    Vcmpgtsb = "vcmpgtsb", 4, 0x3ff, 0x306;
    Vcmpgtsh = "vcmpgtsh", 4, 0x3ff, 0x346;
    Vcmpgtsw = "vcmpgtsw", 4, 0x3ff, 0x386;
    Vcmpbfp = "vcmpbfp", 4, 0x3ff, 0x3c6;
    Vaddubm = "vaddubm", 4, 0x7ff, 0x000;
    Vadduhm = "vadduhm", 4, 0x7ff, 0x040;
    Vadduwm = "vadduwm", 4, 0x7ff, 0x080;
    Vaddcuw = "vaddcuw", 4, 0x7ff, 0x180;
    Vaddubs = "vaddubs", 4, 0x7ff, 0x200;
    Vadduhs = "vadduhs", 4, 0x7ff, 0x240;
    Vadduws = "vadduws", 4, 0x7ff, 0x280;
    Vaddsbs = "vaddsbs", 4, 0x7ff, 0x300;
    Vaddshs = "vaddshs", 4, 0x7ff, 0x340;
    Vaddsws = "vaddsws", 4, 0x7ff, 0x380;
    Vmaxub = "vmaxub", 4, 0x7ff, 0x002;
    Vmaxuh = "vmaxuh", 4, 0x7ff, 0x042;
    Vmaxuw = "vmaxuw", 4, 0x7ff, 0x082;
    Vmaxsb = "vmaxsb", 4, 0x7ff, 0x102;
    Vmaxsh = "vmaxsh", 4, 0x7ff, 0x142;
    Vmaxsw = "vmaxsw", 4, 0x7ff, 0x182;
    Vminub = "vminub", 4, 0x7ff, 0x202;
    Vminuh = "vminuh", 4, 0x7ff, 0x242;
    Vminuw = "vminuw", 4, 0x7ff, 0x282;
    Vminsb = "vminsb", 4, 0x7ff, 0x302;
    Vminsh = "vminsh", 4, 0x7ff, 0x342;
    Vminsw = "vminsw", 4, 0x7ff, 0x382;
    Vavgub = "vavgub", 4, 0x7ff, 0x402;
    Vavguh = "vavguh", 4, 0x7ff, 0x442;
    Vavguw = "vavguw", 4, 0x7ff, 0x482;
    Vavgsb = "vavgsb", 4, 0x7ff, 0x502;
    Vavgsh = "vavgsh", 4, 0x7ff, 0x542;
    Vavgsw = "vavgsw", 4, 0x7ff, 0x582;
    Vrlb = "vrlb", 4, 0x7ff, 0x004;
    Vrlh = "vrlh", 4, 0x7ff, 0x044;
    Vrlw = "vrlw", 4, 0x7ff, 0x084;
    Vslb = "vslb", 4, 0x7ff, 0x104;
    Vslh = "vslh", 4, 0x7ff, 0x144;
    Vslw = "vslw", 4, 0x7ff, 0x184;
    Vsl = "vsl", 4, 0x7ff, 0x1c4;
    Vsrb = "vsrb", 4, 0x7ff, 0x204;
    Vsrh = "vsrh", 4, 0x7ff, 0x244;
    Vsrw = "vsrw", 4, 0x7ff, 0x284;
    Vsr = "vsr", 4, 0x7ff, 0x2c4;
    Vsrab = "vsrab", 4, 0x7ff, 0x304;
    Vsrah = "vsrah", 4, 0x7ff, 0x344;
    Vsraw = "vsraw", 4, 0x7ff, 0x384;
    Vmuloub = "vmuloub", 4, 0x7ff, 0x008;
    Vmulouh = "vmulouh", 4, 0x7ff, 0x048;
    Vmulosb = "vmulosb", 4, 0x7ff, 0x108;
    Vmulosh = "vmulosh", 4, 0x7ff, 0x148;
    Vmuleub = "vmuleub", 4, 0x7ff, 0x208;
    Vmuleuh = "vmuleuh", 4, 0x7ff, 0x248;
    Vmulesb = "vmulesb", 4, 0x7ff, 0x308;
    Vmulesh = "vmulesh", 4, 0x7ff, 0x348;
    Vsum4ubs = "vsum4ubs", 4, 0x7ff, 0x608;
    Vsum4sbs = "vsum4sbs", 4, 0x7ff, 0x708;
    Vsum4shs = "vsum4shs", 4, 0x7ff, 0x648;
    Vsum2sws = "vsum2sws", 4, 0x7ff, 0x688;
    Vsumsws = "vsumsws", 4, 0x7ff, 0x788;
    Vaddfp = "vaddfp", 4, 0x7ff, 0x00a;
    Vsubfp = "vsubfp", 4, 0x7ff, 0x04a;
    Vrefp = "vrefp", 4, 0x7ff, 0x10a;
    Vrsqrtefp = "vrsqrtefp", 4, 0x7ff, 0x14a;
    Vexptefp = "vexptefp", 4, 0x7ff, 0x18a;
    Vlogefp = "vlogefp", 4, 0x7ff, 0x1ca;
    Vrfin = "vrfin", 4, 0x7ff, 0x20a;
    Vrfiz = "vrfiz", 4, 0x7ff, 0x24a;
    Vrfip = "vrfip", 4, 0x7ff, 0x28a;
    Vrfim = "vrfim", 4, 0x7ff, 0x2ca;
    Vcfux = "vcfux", 4, 0x7ff, 0x30a;
    Vcfsx = "vcfsx", 4, 0x7ff, 0x34a;
    Vctuxs = "vctuxs", 4, 0x7ff, 0x38a;
    Vctsxs = "vctsxs", 4, 0x7ff, 0x3ca;
    Vmaxfp = "vmaxfp", 4, 0x7ff, 0x40a;
    Vminfp = "vminfp", 4, 0x7ff, 0x44a;
    Vmrghb = "vmrghb", 4, 0x7ff, 0x00c;
    Vmrghh = "vmrghh", 4, 0x7ff, 0x04c;
    Vmrghw = "vmrghw", 4, 0x7ff, 0x08c;
    Vmrglb = "vmrglb", 4, 0x7ff, 0x10c;
    Vmrglh = "vmrglh", 4, 0x7ff, 0x14c;
    Vmrglw = "vmrglw", 4, 0x7ff, 0x18c;
    Vspltb = "vspltb", 4, 0x7ff, 0x20c;
    Vsplth = "vsplth", 4, 0x7ff, 0x24c;
    Vspltw = "vspltw", 4, 0x7ff, 0x28c;
    Vspltisb = "vspltisb", 4, 0x7ff, 0x30c;
    Vspltish = "vspltish", 4, 0x7ff, 0x34c;
    Vspltisw = "vspltisw", 4, 0x7ff, 0x38c;
    Vslo = "vslo", 4, 0x7ff, 0x40c;
    Vsro = "vsro", 4, 0x7ff, 0x44c;
    Vpkuhum = "vpkuhum", 4, 0x7ff, 0x00e;
    Vpkuwum = "vpkuwum", 4, 0x7ff, 0x04e;
    Vpkuhus = "vpkuhus", 4, 0x7ff, 0x08e;
    Vpkuwus = "vpkuwus", 4, 0x7ff, 0x0ce;
    Vpkshus = "vpkshus", 4, 0x7ff, 0x10e;
    Vpkswus = "vpkswus", 4, 0x7ff, 0x14e;
    Vpkshss = "vpkshss", 4, 0x7ff, 0x18e;
    Vpkswss = "vpkswss", 4, 0x7ff, 0x1ce;
    Vupkhsb = "vupkhsb", 4, 0x7ff, 0x20e;
    Vupkhsh = "vupkhsh", 4, 0x7ff, 0x24e;
    Vupklsb = "vupklsb", 4, 0x7ff, 0x28e;
    Vupklsh = "vupklsh", 4, 0x7ff, 0x2ce;
    Vpkpx = "vpkpx", 4, 0x7ff, 0x30e;
    Vupkhpx = "vupkhpx", 4, 0x7ff, 0x34e;
    Vupklpx = "vupklpx", 4, 0x7ff, 0x3ce;
    Vsububm = "vsububm", 4, 0x7ff, 0x400;
    Vsubuhm = "vsubuhm", 4, 0x7ff, 0x440;
    Vsubuwm = "vsubuwm", 4, 0x7ff, 0x480;
    Vsubcuw = "vsubcuw", 4, 0x7ff, 0x580;
    Vsububs = "vsububs", 4, 0x7ff, 0x600;
    Vsubuhs = "vsubuhs", 4, 0x7ff, 0x640;
    Vsubuws = "vsubuws", 4, 0x7ff, 0x680;
    Vsubsbs = "vsubsbs", 4, 0x7ff, 0x700;
    Vsubshs = "vsubshs", 4, 0x7ff, 0x740;
    Vsubsws = "vsubsws", 4, 0x7ff, 0x780;
    Vand = "vand", 4, 0x7ff, 0x404;
    Vandc = "vandc", 4, 0x7ff, 0x444;
    Vor = "vor", 4, 0x7ff, 0x484;
    Vnor = "vnor", 4, 0x7ff, 0x504;
    Vxor = "vxor", 4, 0x7ff, 0x4c4;
    Mfvscr = "mfvscr", 4, 0x7ff, 0x604;
    Mtvscr = "mtvscr", 4, 0x7ff, 0x644;
}

impl Op {
    pub const COUNT: usize = TABLE.len();

    pub fn mnemonic(self) -> &'static str {
        TABLE[self as usize].1
    }

    /// The compact number used by dense per-opcode tables.
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(i: usize) -> Option<Op> {
        TABLE.get(i).map(|t| t.0)
    }

    pub fn is_vector(self) -> bool {
        let (_, name, primary, ..) = TABLE[self as usize];
        primary == 4 || name.starts_with("lv") || name.starts_with("stv")
    }

    pub fn is_float(self) -> bool {
        let (_, name, primary, ..) = TABLE[self as usize];
        matches!(primary, 48..=55 | 59 | 63) || name.starts_with("lf") || name.starts_with("stf")
    }
}

const NONE: u16 = u16::MAX;

/// Indexed by primary opcode and the low eleven bits.
static LOOKUP: [u16; 64 << 11] = {
    let mut t = [NONE; 64 << 11];
    let mut i = 0;
    while i < TABLE.len() {
        let (_, _, primary, mask, value) = TABLE[i];
        let mut low = 0;
        while low < 2048 {
            if low & mask == value {
                let slot = (primary << 11 | low) as usize;
                assert!(t[slot] == NONE, "two instructions share an encoding");
                t[slot] = i as u16;
            }
            low += 1;
        }
        i += 1;
    }
    t
};

pub fn decode(insn: Insn) -> Option<Op> {
    let i = LOOKUP[((insn.0 >> 26) << 11 | insn.0 & 0x7ff) as usize];
    if i == NONE { None } else { Some(TABLE[i as usize].0) }
}

/// Every table row that would accept an encoding, for tests.
pub fn table() -> impl Iterator<Item = (Op, &'static str, u32, u32, u32)> {
    TABLE.iter().copied()
}

/// An instruction word and its fields, named as in the architecture manuals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Insn(pub u32);

impl Insn {
    const fn field(self, shift: u32, bits: u32) -> usize {
        (self.0 >> shift & ((1 << bits) - 1)) as usize
    }
    /// Target register; also the source of stores and the BO field of branches.
    pub const fn rt(self) -> usize {
        self.field(21, 5)
    }
    pub const fn ra(self) -> usize {
        self.field(16, 5)
    }
    pub const fn rb(self) -> usize {
        self.field(11, 5)
    }
    /// The fourth register, of A- and VA-form instructions.
    pub const fn rc(self) -> usize {
        self.field(6, 5)
    }
    /// The record bit.
    pub const fn record(self) -> bool {
        self.0 & 1 != 0
    }
    /// The record bit of vector compares.
    pub const fn vrecord(self) -> bool {
        self.0 & 0x400 != 0
    }
    pub const fn oe(self) -> bool {
        self.0 & 0x400 != 0
    }
    pub const fn si(self) -> i64 {
        self.0 as i16 as i64
    }
    pub const fn ui(self) -> u64 {
        (self.0 & 0xffff) as u64
    }
    pub const fn ds(self) -> i64 {
        (self.0 & 0xfffc) as i16 as i64
    }
    pub const fn crfd(self) -> usize {
        self.field(23, 3)
    }
    pub const fn crfs(self) -> usize {
        self.field(18, 3)
    }
    /// The L bit of compares: 64-bit when set.
    pub const fn l(self) -> bool {
        self.0 & 1 << 21 != 0
    }
    pub const fn lk(self) -> bool {
        self.0 & 1 != 0
    }
    pub const fn sh(self) -> u32 {
        self.field(11, 5) as u32
    }
    pub const fn sh6(self) -> u32 {
        (self.field(11, 5) | self.field(1, 1) << 5) as u32
    }
    pub const fn mb(self) -> u32 {
        self.field(6, 5) as u32
    }
    pub const fn me(self) -> u32 {
        self.field(1, 5) as u32
    }
    /// The six-bit mask bound of 64-bit rotates.
    pub const fn mb6(self) -> u32 {
        (self.field(6, 5) | self.field(5, 1) << 5) as u32
    }
    pub const fn spr(self) -> usize {
        self.field(16, 5) | self.field(11, 5) << 5
    }
    pub const fn crm(self) -> usize {
        self.field(12, 8)
    }

    /// Target of `b` or `bc` at `pc`.
    pub const fn branch_target(self, pc: u32) -> u32 {
        let d = if self.0 >> 26 == 18 {
            ((self.0 & 0x03ff_fffc) << 6) as i32 >> 6
        } else {
            (self.0 & 0xfffc) as i16 as i32
        };
        if self.0 & 2 != 0 { d as u32 } else { pc.wrapping_add(d as u32) }
    }

    /// Whether a conditional branch's BO field means "always".
    pub const fn bo_always(self) -> bool {
        self.rt() & 0x14 == 0x14
    }
}

/// The mask of 32-bit rotates, wrapping when `mb > me`, as the 64-bit value the architecture defines.
pub const fn mask32(mb: u32, me: u32) -> u64 {
    mask64(mb + 32, me + 32)
}

pub const fn mask64(mb: u32, me: u32) -> u64 {
    let from = u64::MAX >> mb;
    let to = u64::MAX << (63 - me);
    if mb <= me { from & to } else { from | to }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_encodings() {
        // Encodings from the PowerPC manuals' examples and from common compiler output.
        for (word, name) in [
            (0x7c08_02a6u32, "mfspr"),
            (0x4e80_0020, "bclr"),
            (0x4e80_0420, "bcctr"),
            (0x3860_0000, "addi"),
            (0xf821_ff91, "stdu"),
            (0x7c00_04ac, "sync"),
            (0x7863_0020, "rldicl"),
            (0x1021_0c84, "vor"),
        ] {
            assert_eq!(decode(Insn(word)).map(Op::mnemonic), Some(name), "{word:#010x}");
        }
        assert_eq!(decode(Insn(0)), None);
    }

    #[test]
    fn branch_targets() {
        assert_eq!(Insn(0x4bff_fff1).branch_target(0x1000), 0xff0);
        assert_eq!(Insn(0x419e_000c).branch_target(0x1000), 0x100c);
        assert_eq!(Insn(0x4800_0102).branch_target(0x1000), 0x100);
    }

    #[test]
    fn masks() {
        assert_eq!(mask32(0, 31), 0xffff_ffff);
        assert_eq!(mask32(24, 31), 0xff);
        assert_eq!(mask32(31, 0), 0xffff_ffff_8000_0001);
        assert_eq!(mask64(32, 63), 0xffff_ffff);
        assert_eq!(mask64(0, 0), 1 << 63);
    }
}
