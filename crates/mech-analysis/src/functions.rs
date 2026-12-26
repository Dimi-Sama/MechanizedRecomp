//! Function discovery and control-flow recovery.
//!
//! Functions start at the entry point, at every function descriptor, and at every direct call target. Each is walked
//! from its start up to where the next one begins. A plain jump out of that range starts a function of its own.
//! Whatever is left over is reported, never dropped.

use mech_elf::{Elf, Import};
use mech_ppu::{Insn, Op, decode};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// A second word seen this often after code addresses is a TOC base and not a coincidence.
const MIN_TOC_USES: usize = 32;
const MAX_TABLE: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    /// `bcctr` through a jump table: (address of the branch, address of the table, targets).
    Table(u32, u32, Vec<u32>),
    /// The stub of an imported function; the value indexes the import list.
    Import(u32, usize),
    /// A jump through a function descriptor: a virtual or callback tail call.
    Descriptor(u32),
    /// An indirect jump that was not understood.
    Unknown(u32),
}
impl Exit {
    /// The address of the jump.
    pub fn at(&self) -> u32 {
        let (Exit::Table(at, ..) | Exit::Import(at, _) | Exit::Descriptor(at) | Exit::Unknown(at)) = self;
        *at
    }
}

#[derive(Debug, Clone, Default)]
pub struct Function {
    pub start: u32,
    /// Where the next function begins; the walk never goes past it.
    pub limit: u32,
    /// Reached instruction addresses, as maximal runs of (start, end).
    pub ranges: Vec<(u32, u32)>,
    /// Starts of basic blocks.
    pub blocks: BTreeSet<u32>,
    pub calls: BTreeSet<u32>,
    pub tail_calls: BTreeSet<u32>,
    pub indirect_calls: u32,
    pub exits: Vec<Exit>,
    /// Addresses whose words are not known instructions.
    pub undecodable: Vec<u32>,
}

impl Function {
    pub fn instructions(&self) -> usize {
        self.ranges.iter().map(|r| (r.1 - r.0) as usize / 4).sum()
    }
}

pub struct Analysis {
    pub code: Vec<(u32, u32)>,
    pub tocs: Vec<(u32, usize)>,
    pub descriptors: BTreeMap<u32, u32>,
    pub functions: BTreeMap<u32, Function>,
    /// Non-zero, non-nop words that are neither reached code nor jump tables, as runs of (start, end).
    pub unreached: Vec<(u32, u32)>,
    pub padding_words: usize,
}

struct Text {
    base: u32,
    words: Vec<u32>,
}

/// The code of an executable as host words.
pub struct Code(Vec<Text>);

impl Code {
    pub fn new(elf: &Elf) -> Code {
        let texts = elf.code_ranges().into_iter().filter_map(|(a, z)| {
            let bytes = elf.at(a)?.get(..(z - a) as usize)?;
            let words = bytes.chunks_exact(4).map(|c| u32::from_be_bytes(c.try_into().unwrap())).collect();
            Some(Text { base: a, words })
        });
        Code(texts.collect())
    }
    /// Code that does not come from an executable, for tests.
    pub fn from_words(base: u32, words: Vec<u32>) -> Code {
        Code(vec![Text { base, words }])
    }
    /// Lowest and one past the highest address.
    pub fn span(&self) -> (u32, u32) {
        let low = self.0.iter().map(|t| t.base).min().unwrap_or(0);
        (low, self.0.iter().map(|t| t.base + t.words.len() as u32 * 4).max().unwrap_or(0))
    }
    pub fn get(&self, addr: u32) -> Option<Insn> {
        if addr & 3 != 0 {
            return None;
        }
        self.0.iter().find_map(|t| t.words.get((addr.checked_sub(t.base)? / 4) as usize)).map(|w| Insn(*w))
    }
    pub fn iter(&self) -> impl Iterator<Item = (u32, Insn)> {
        self.0.iter().flat_map(|t| t.words.iter().enumerate().map(|(i, w)| (t.base + i as u32 * 4, Insn(*w))))
    }
}

/// Function descriptors: pairs of (code address, TOC base) anywhere in the data.
fn descriptors(elf: &Elf, code: &Code) -> (Vec<(u32, usize)>, BTreeMap<u32, u32>) {
    let mut pairs = Vec::new();
    for s in elf.segments.iter().filter(|s| s.kind == mech_elf::PT_LOAD && s.flags & 1 == 0) {
        let d = &elf.data[s.offset as usize..(s.offset + s.file_size) as usize];
        for w in d.windows(8).step_by(4) {
            let f = u32::from_be_bytes(w[..4].try_into().unwrap());
            let toc = u32::from_be_bytes(w[4..].try_into().unwrap());
            // A TOC base points 0x8000 into its table, which for a small module is past the end of its memory.
            let is_toc = elf.tocs.contains(&toc) || toc & 3 == 0 && elf.is_mapped(toc) && code.get(toc).is_none();
            if is_toc && code.get(f).is_some_and(|i| i.0 != 0) {
                pairs.push((f, toc));
            }
        }
    }
    let mut uses: HashMap<u32, usize> = HashMap::new();
    for (_, t) in &pairs {
        *uses.entry(*t).or_default() += 1;
    }
    let mut tocs: Vec<_> = uses.into_iter().filter(|(t, n)| *n >= MIN_TOC_USES || elf.tocs.contains(t)).collect();
    tocs.sort();
    let known: BTreeSet<u32> = tocs.iter().map(|t| t.0).collect();
    (tocs, pairs.into_iter().filter(|(_, t)| known.contains(t)).collect())
}

/// Straight-line facts gathered backwards from an indirect jump.
struct Origin<'a> {
    code: &'a Code,
    from: u32,
    floor: u32,
}

impl Origin<'_> {
    /// The closest earlier instruction that writes a general register, within `span` instructions.
    fn def(&self, reg: usize, before: u32, span: u32) -> Option<(u32, Insn, Op)> {
        let mut at = before;
        for _ in 0..span {
            at = at.checked_sub(4).filter(|a| *a >= self.floor)?;
            let i = self.code.get(at)?;
            let op = decode(i)?;
            if writes_gpr(op, i) == Some(reg) {
                return Some((at, i, op));
            }
        }
        None
    }

    /// The largest value a preceding `cmplwi`/`cmpldi` lets the index take.
    fn bound(&self) -> Option<usize> {
        let mut at = self.from;
        for _ in 0..24 {
            at = at.checked_sub(4).filter(|a| *a >= self.floor)?;
            let i = self.code.get(at)?;
            if decode(i) == Some(Op::Cmpli) {
                return Some(i.ui() as usize);
            }
        }
        None
    }
}

/// The general register an instruction writes, when there is exactly one that matters here.
fn writes_gpr(op: Op, i: Insn) -> Option<usize> {
    use Op::*;
    let word = i.0 >> 26;
    match op {
        Rlwimi | Rlwinm | Rlwnm | Ori | Oris | Xori | Xoris | Andi | Andis | Rldicl | Rldicr | Rldic | Rldimi
        | Rldcl | Rldcr | And | Andc | Or | Orc | Xor | Nor | Nand | Eqv | Slw | Srw | Sraw | Srawi | Sld | Srd
        | Srad | Sradi | Extsb | Extsh | Extsw | Cntlzw | Cntlzd => Some(i.ra()),
        Lwz | Lbz | Lhz | Lha | Ld | Lwa | Lwzx | Lbzx | Lhzx | Lhax | Lwax | Ldx | Addi | Addis | Mulli | Subfic
        | Addic | AddicRc | Mfspr | Mfcr | Lwzu | Lbzu | Lhzu | Ldu | Lwzux | Lbzux | Lhzux | Ldux => Some(i.rt()),
        _ if word == 31 && TABLE_XO.contains(&op) => Some(i.rt()),
        _ => None,
    }
}

const TABLE_XO: [Op; 21] = [
    Op::Add,
    Op::Addc,
    Op::Adde,
    Op::Addme,
    Op::Addze,
    Op::Subf,
    Op::Subfc,
    Op::Subfe,
    Op::Subfme,
    Op::Subfze,
    Op::Neg,
    Op::Mullw,
    Op::Mulld,
    Op::Mulhw,
    Op::Mulhwu,
    Op::Mulhd,
    Op::Mulhdu,
    Op::Divw,
    Op::Divwu,
    Op::Divd,
    Op::Divdu,
];

struct Context<'a> {
    elf: &'a Elf,
    code: &'a Code,
    slots: HashMap<u32, usize>,
}

impl Context<'_> {
    fn indirect(&self, pc: u32, start: u32, limit: u32, toc: u32) -> Exit {
        let o = Origin { code: self.code, from: pc, floor: start };
        self.table(&o, pc, start, limit, toc).or_else(|| self.pointer(&o, pc)).unwrap_or(Exit::Unknown(pc))
    }

    /// `mtctr` source register and address.
    fn ctr(&self, o: &Origin, pc: u32) -> Option<(u32, usize)> {
        let mut at = pc;
        for _ in 0..12 {
            at = at.checked_sub(4).filter(|a| *a >= o.floor)?;
            let i = self.code.get(at)?;
            if decode(i) == Some(Op::Mtspr) && i.spr() == 9 {
                return Some((at, i.rt()));
            }
        }
        None
    }

    /// `lwz rX,off(r2)`, possibly through one more pointer loaded from the TOC.
    fn loaded_address(&self, o: &Origin, reg: usize, before: u32, toc: u32, depth: u32) -> Option<u32> {
        let (at, i, op) = o.def(reg, before, 4096)?;
        match op {
            Op::Lwz if i.ra() == 2 => self.elf.u32_at(toc.wrapping_add(i.si() as u32)),
            Op::Lwz if depth < 2 => {
                let p = self.loaded_address(o, i.ra(), at, toc, depth + 1)?;
                self.elf.u32_at(p.wrapping_add(i.si() as u32))
            }
            Op::Addi if i.ra() != 0 && depth < 2 => {
                Some(self.loaded_address(o, i.ra(), at, toc, depth + 1)?.wrapping_add(i.si() as u32))
            }
            Op::Or if i.rt() == i.rb() && depth < 2 => self.loaded_address(o, i.rb(), at, toc, depth + 1),
            Op::Rldicl if i.sh6() == 0 && i.mb6() == 32 && depth < 2 => {
                self.loaded_address(o, i.rt(), at, toc, depth + 1)
            }
            _ => None,
        }
    }

    /// The SDK compiler's switch: `target = table + (i32)table[index]`.
    fn table(&self, o: &Origin, pc: u32, start: u32, limit: u32, toc: u32) -> Option<Exit> {
        let (at, ctr) = self.ctr(o, pc)?;
        let (at, add, op) = o.def(ctr, at, 12)?;
        if op != Op::Add {
            return None;
        }
        let read = |base: u32, max: usize| -> Vec<u32> {
            (0..max as u32)
                .map_while(|n| Some(base.wrapping_add(self.elf.u32_at(base + n * 4)?)))
                .take_while(|t| t & 3 == 0 && (start..limit).contains(t))
                .collect()
        };
        let bound = o.bound().map(|b| (b + 1).min(MAX_TABLE));
        let (base, targets) = [(add.ra(), add.rb()), (add.rb(), add.ra())].into_iter().find_map(|(offset, base)| {
            // The offset must itself be an indexed load, sign-extended or not.
            let (mut at2, mut i, mut op) = o.def(offset, at, 16)?;
            if op == Op::Extsw {
                (at2, i, op) = o.def(i.rt(), at2, 16)?;
            }
            matches!(op, Op::Lwzx | Op::Lwax).then_some(())?;
            let _ = (at2, i);
            if let Some(b) = self.loaded_address(o, base, at, toc, 0).filter(|b| *b != pc + 4) {
                let t = read(b, bound.unwrap_or(MAX_TABLE));
                if !t.is_empty() {
                    return Some((b, t));
                }
            }
            // The compiler puts tables right behind the jump. There the layout gives the size: the table ends before the
            // first code one of its entries names. The comparison found above may belong to something else, and a
            // table cut short sends the game to code that was never compiled, so it can only add entries.
            let compared = read(pc + 4, bound.unwrap_or(0));
            let mut end = u32::MAX;
            let t: Vec<u32> = read(pc + 4, MAX_TABLE)
                .into_iter()
                .zip((pc + 4..).step_by(4))
                .take_while(|(target, at)| {
                    // Entries may also point back, to code before the jump; those say nothing about the end.
                    if *target > pc {
                        end = end.min(*target);
                    }
                    *at < end
                })
                .map(|x| x.0)
                .collect();
            if bound.is_some_and(|n| compared.len() == n) && compared.len() > t.len() {
                return Some((pc + 4, compared));
            }
            (t.len() >= 2).then_some((pc + 4, t))
        })?;
        Some(Exit::Table(pc, base, targets))
    }

    /// `lwz r0,0(rD); lwz r2,4(rD); mtctr r0; bctr`, where rD may be an import slot.
    fn pointer(&self, o: &Origin, pc: u32) -> Option<Exit> {
        let (at, ctr) = self.ctr(o, pc)?;
        let (at, load, op) = o.def(ctr, at, 16)?;
        if op != Op::Lwz || load.si() != 0 {
            return None;
        }
        // Import stub: li r12,0; oris r12,r12,hi; lwz r12,lo(r12).
        if let Some((at, slot, Op::Lwz)) = o.def(load.ra(), at, 8)
            && let Some((_, hi, Op::Oris)) = o.def(slot.ra(), at, 4)
            && let Some(n) = self.slots.get(&((hi.ui() as u32) << 16).wrapping_add(slot.si() as u32))
        {
            return Some(Exit::Import(pc, *n));
        }
        Some(Exit::Descriptor(pc))
    }

    /// Walks one function. Returns it and the plain-jump targets outside its range.
    fn walk(&self, start: u32, limit: u32, toc: u32) -> Function {
        let mut f = Function { start, limit, ..Default::default() };
        let mut seen = BTreeSet::new();
        let mut work = vec![start];
        while let Some(block) = work.pop() {
            if !f.blocks.insert(block) {
                continue;
            }
            let mut pc = block;
            loop {
                if pc >= limit {
                    // Falls through into the next function.
                    f.tail_calls.insert(pc);
                    break;
                }
                if !seen.insert(pc) {
                    break;
                }
                let Some(i) = self.code.get(pc) else { break };
                let Some(op) = decode(i) else {
                    f.undecodable.push(pc);
                    break;
                };
                let next = pc + 4;
                match op {
                    Op::B | Op::Bc => {
                        let t = i.branch_target(pc);
                        if i.lk() {
                            f.calls.insert(t);
                        } else if (start..limit).contains(&t) {
                            work.push(t);
                        } else {
                            f.tail_calls.insert(t);
                        }
                        if !i.lk() && (op == Op::B || i.bo_always()) {
                            break;
                        }
                        if !i.lk() {
                            work.push(next);
                            break;
                        }
                    }
                    Op::Bclr | Op::Bcctr if i.lk() => f.indirect_calls += 1,
                    Op::Bclr | Op::Bcctr => {
                        if op == Op::Bcctr {
                            let e = self.indirect(pc, start, limit, toc);
                            if let Exit::Table(.., targets) = &e {
                                work.extend(targets);
                            }
                            f.exits.push(e);
                        }
                        if !i.bo_always() {
                            work.push(next);
                        }
                        break;
                    }
                    _ => {}
                }
                pc = next;
            }
        }
        for a in seen {
            match f.ranges.last_mut() {
                Some(r) if r.1 == a => r.1 = a + 4,
                _ => f.ranges.push((a, a + 4)),
            }
        }
        f
    }
}

pub fn analyze(elf: &Elf, imports: &[Import]) -> Analysis {
    use rayon::prelude::*;
    let code = Code::new(elf);
    let (tocs, descriptors) = descriptors(elf, &code);
    let mut starts: BTreeSet<u32> = descriptors.keys().copied().collect();
    starts.extend(elf.u32_at(elf.entry as u32).filter(|a| code.get(*a).is_some()));
    for (pc, i) in code.iter() {
        if matches!(decode(i), Some(Op::B | Op::Bc)) && i.lk() {
            let t = i.branch_target(pc);
            // `bcl 20,31,$+4` only reads the program counter.
            if t != pc + 4 && code.get(t).is_some_and(|w| w.0 != 0) {
                starts.insert(t);
            }
        }
    }
    let ctx = Context { elf, code: &code, slots: imports.iter().enumerate().map(|(n, i)| (i.slot, n)).collect() };
    let ranges = elf.code_ranges();
    let mut functions: BTreeMap<u32, Function> = BTreeMap::new();
    loop {
        let list: Vec<u32> = starts.iter().copied().collect();
        let walked: Vec<Function> = list
            .par_iter()
            .enumerate()
            .filter_map(|(n, &start)| {
                let end = ranges.iter().find(|r| (r.0..r.1).contains(&start))?.1;
                let limit = list.get(n + 1).copied().unwrap_or(end).min(end);
                if functions.get(&start).is_some_and(|f| f.limit == limit) {
                    return None;
                }
                // The linker groups objects by TOC, so a function without a descriptor shares its neighbour's.
                let toc = descriptors.range(..=start).next_back().or(descriptors.iter().next());
                Some(ctx.walk(start, limit, toc.map_or(0, |t| *t.1)))
            })
            .collect();
        if walked.is_empty() {
            break;
        }
        for f in walked {
            starts.extend(f.tail_calls.iter().filter(|t| code.get(**t).is_some()));
            functions.insert(f.start, f);
        }
    }

    let mut reached: Vec<(u32, u32)> = functions.values().flat_map(|f| f.ranges.iter().copied()).collect();
    let tables = functions.values().flat_map(|f| &f.exits).filter_map(|e| match e {
        Exit::Table(_, at, t) => Some((*at, at + t.len() as u32 * 4)),
        _ => None,
    });
    reached.extend(tables);
    reached.sort();
    let mut unreached: Vec<(u32, u32)> = Vec::new();
    let mut padding_words = 0;
    let mut r = reached.iter().peekable();
    for (pc, i) in code.iter() {
        while r.peek().is_some_and(|x| x.1 <= pc) {
            r.next();
        }
        if r.peek().is_some_and(|x| x.0 <= pc) {
            continue;
        }
        if matches!(i.0, 0 | 0x6000_0000) {
            padding_words += 1;
            continue;
        }
        match unreached.last_mut() {
            Some(u) if u.1 == pc => u.1 = pc + 4,
            _ => unreached.push((pc, pc + 4)),
        }
    }
    Analysis { code: ranges, tocs, descriptors, functions, unreached, padding_words }
}
