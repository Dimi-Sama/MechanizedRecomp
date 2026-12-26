//! Which registers a function may find of use when it is called, and which its callers may read after it returned.
//!
//! Generated code keeps registers in the host's, and writes what changed to the shared state before other code runs. By
//! the console's conventions much of that is never read again: the flags of the last comparison, for example, mean nothing
//! to a function that is called. That is not taken for granted here. All code of the program is known, so for each
//! function it can be seen what is read before it is written, there and in all that it may call.
//!
//! One thing is taken from the conventions: a function that saves the whole condition register on its stack does it for
//! the fields it has to preserve. The others may hold something old in the saved word.
//!
//! No more than that. It is tempting to say that after a call through a pointer no register counts but results and preserved
//! ones, as any function may change the others. This game breaks that rule: a method is called with two arguments, reads
//! a third, and finds what the call before it left there.
//!
//! Whether all that is true can be tried: `MECH_SPOIL=1` plays with nonsense in every register that is said to be of no use,
//! and `mech check` always compares that way.

use crate::effects::{CR, FLAGS, FPR, LR, Set, VR, effects, interpreted, saves_flags};
use mech_analysis::functions::{Code, Exit};
use mech_analysis::{Analysis, Function};
use mech_ppu::{Insn, Op, decode, mask32, mask64};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

/// The flags that matter to an instruction that reads all of them at `pc`: those that are looked at afterwards, and none
/// if the word is only saved.
pub fn flags_read(code: &Code, pc: u32) -> Set {
    let Some(rt) = code.get(pc).map(Insn::rt) else { return FLAGS };
    let (mut read, mut seen, mut left) = (Set::EMPTY, BTreeSet::new(), vec![pc + 4]);
    while let Some(pc) = left.pop() {
        if !seen.insert(pc) {
            continue;
        }
        let known = code.get(pc).and_then(|i| Some((i, decode(i)?)));
        let Some((i, op, fx)) = known.and_then(|(i, op)| Some((i, op, effects(op, i)?))) else { return FLAGS };
        let saved = match op {
            // The place for it in the frame of the caller, by the stack pointer or an earlier copy of it.
            Op::Stw => matches!(i.ra(), 1 | 12) && i.0 & 15 == 8,
            // `setjmp`, which saves what functions preserve.
            Op::Std => i.ra() == 3,
            _ => false,
        };
        if saved && i.rt() == rt {
            continue;
        }
        let word = match op {
            Op::Rlwinm => (mask32(i.mb(), i.me()) as u32).rotate_right(i.sh()),
            Op::Rldicl => mask64(i.mb6(), 63).rotate_right(i.sh6()) as u32,
            _ => 0,
        };
        if op == Op::Xori && i.rt() == rt && i.ra() == rt {
            // Still the same flags, some of them turned around.
            left.push(pc + 4);
            continue;
        }
        if matches!(op, Op::Rlwinm | Op::Rldicl) && i.rt() == rt {
            read = read | Set::of((0..32).filter(|n| word << n >> 31 != 0).map(|n| CR + n));
        } else if fx.reads.has(rt) {
            return FLAGS;
        }
        if fx.writes.has(rt) {
            continue;
        }
        match op {
            Op::B | Op::Bc if !i.lk() => {
                left.push(i.branch_target(pc));
                if op == Op::Bc && !i.bo_always() {
                    left.push(pc + 4);
                }
            }
            // Register 0 is neither a parameter nor a result.
            Op::B | Op::Bc | Op::Bclr | Op::Bcctr if rt == 0 => {
                if !i.lk() && !i.bo_always() {
                    left.push(pc + 4);
                }
            }
            Op::B | Op::Bc | Op::Bclr | Op::Bcctr => return FLAGS,
            _ if fx.barrier => return FLAGS,
            _ => left.push(pc + 4),
        }
        if seen.len() > 200 {
            return FLAGS;
        }
    }
    read
}

enum Part {
    Plain {
        reads: Set,
        writes: Set,
    },
    /// Code that is not generated here.
    Host,
    /// A call, of a known function or any.
    Call(Option<u32>),
    /// Leaves for another function, which returns to the caller of this one.
    Leave(Option<u32>),
    Return,
}
struct Block {
    parts: Vec<Part>,
    next: Vec<u32>,
}
type Blocks = BTreeMap<u32, Block>;

fn blocks(f: &Function, code: &Code) -> Blocks {
    let mut all = BTreeMap::new();
    let inside = |t: u32| f.blocks.contains(&t) && t < f.limit;
    for &start in f.blocks.iter().filter(|s| **s < f.limit) {
        let (mut parts, mut next) = (Vec::new(), Vec::new());
        let mut pc = start;
        let mut to =
            |t: u32, parts: &mut Vec<Part>| if inside(t) { next.push(t) } else { parts.push(Part::Leave(Some(t))) };
        loop {
            if pc != start && (f.blocks.contains(&pc) || pc >= f.limit) {
                to(pc, &mut parts);
                break;
            }
            let known = code.get(pc).and_then(|i| Some((i, decode(i)?)));
            let Some((i, op, fx)) = known.and_then(|(i, op)| Some((i, op, effects(op, i)?))) else {
                // The function is not compiled then, and what leads here could need anything.
                parts.push(Part::Plain { reads: Set::ALL, writes: Set::EMPTY });
                break;
            };
            pc += 4;
            let ends = matches!(op, Op::B | Op::Bc | Op::Bclr | Op::Bcctr);
            if !ends && (fx.barrier || interpreted(op)) {
                let field = match op {
                    Op::Stwcx | Op::Stdcx => Some(0),
                    Op::Vcmpbfp => Some(6),
                    _ => None,
                };
                let writes = Set::of(field.into_iter().flat_map(|f| (0..4).map(move |n| CR + f * 4 + n)));
                parts.push(Part::Host);
                parts.push(Part::Plain { reads: Set::EMPTY, writes });
                continue;
            }
            let read = if saves_flags(op, i) { flags_read(code, pc - 4) } else { Set::EMPTY };
            let calls = ends && i.lk();
            let writes = if calls { Set::EMPTY.with(LR) } else { fx.writes };
            parts.push(Part::Plain { reads: fx.reads | read, writes });
            if !ends {
                continue;
            }
            let target = matches!(op, Op::B | Op::Bc).then(|| i.branch_target(pc - 4));
            if calls {
                // `bcl 20,31,$+4` only reads the program counter.
                if target != Some(pc) {
                    parts.push(Part::Call(target));
                }
                continue;
            }
            if op != Op::B && !i.bo_always() {
                to(pc, &mut parts);
            }
            if let Some(t) = target {
                to(t, &mut parts);
            } else if op == Op::Bclr {
                parts.push(Part::Return);
            } else {
                match f.exits.iter().find(|e| e.at() == pc - 4) {
                    Some(Exit::Table(_, _, targets)) => targets.iter().for_each(|t| to(*t, &mut parts)),
                    Some(Exit::Import(..)) => parts.extend([Part::Host, Part::Return]),
                    _ => parts.push(Part::Leave(None)),
                }
            }
            break;
        }
        all.insert(start, Block { parts, next });
    }
    all
}

/// For each function what it may read before writing it, and what may be read after it.
#[derive(Default, PartialEq)]
pub struct Needs {
    first: BTreeMap<u32, Set>,
    after: BTreeMap<u32, Set>,
    /// The same for a function that is called through a pointer.
    any: (Set, Set),
    /// Functions that nobody calls directly, or that have a descriptor for calls through pointers.
    pointed: BTreeSet<u32>,
    /// Whether code writes nonsense to everything else, so that a mistake here cannot stay unseen.
    pub spoil: bool,
}

/// What the runtime and the conventions rely on, whatever the program seems to read: stack, tables, results, and
/// registers that functions preserve.
fn always() -> Set {
    let general = (1..=4).chain(13..32);
    let floats = (1..=4).chain(14..32).map(|n| FPR + n);
    let vectors = std::iter::once(2).chain(20..32).map(|n| VR + n);
    let flags = CR + 2 * 4..CR + 5 * 4;
    Set::of(general.chain(floats).chain(vectors).chain(flags).chain([LR]))
}
/// What the interpreter and the runtime may read for an instruction that is left to them: all but the flags. The runtime puts
/// system calls of its own into the program, and those read registers that the program itself has no use for any more.
pub fn host() -> Set {
    Set::ALL & !FLAGS
}

impl Needs {
    /// What has to be in the shared state when this function, or any, is called.
    pub fn at_call(&self, target: Option<u32>) -> Set {
        always() | self.first(target)
    }
    /// What has to be there when this function returns.
    pub fn at_return(&self, function: u32) -> Set {
        always() | self.after(function)
    }
    fn first(&self, target: Option<u32>) -> Set {
        match target {
            Some(t) => self.first.get(&t).copied().unwrap_or(Set::ALL),
            None => self.any.0,
        }
    }
    fn after(&self, function: u32) -> Set {
        let direct = self.after.get(&function).copied().unwrap_or_default();
        if self.pointed.contains(&function) { direct | self.any.1 } else { direct }
    }

    pub fn new(a: &Analysis, code: &Code) -> Needs {
        let all: Vec<_> = a.functions.values().collect::<Vec<_>>().par_iter().map(|f| (*f, blocks(f, code))).collect();
        let parts = all.iter().flat_map(|(_, b)| b.values().flat_map(|b| &b.parts));
        let direct: BTreeSet<u32> =
            parts.filter_map(|p| if let Part::Call(t) | Part::Leave(t) = p { *t } else { None }).collect();
        let pointed: BTreeSet<u32> =
            a.functions.keys().copied().filter(|f| a.descriptors.contains_key(f) || !direct.contains(f)).collect();
        // Nothing is needed at first, and each round finds what follows from the round before, until nothing is new.
        let first = a.functions.keys().map(|f| (*f, Set::EMPTY)).collect();
        let mut n = Needs { pointed, first, ..Default::default() };
        loop {
            let found: Vec<_> = all.par_iter().map(|(f, b)| (f.start, look(f.start, b, &n))).collect();
            let mut new = Needs { pointed: std::mem::take(&mut n.pointed), ..Default::default() };
            for (f, (first, after)) in found {
                new.first.insert(f, first);
                if new.pointed.contains(&f) {
                    new.any.0 = new.any.0 | first;
                }
                for (t, set) in after {
                    let to = t.map_or(&mut new.any.1, |t| new.after.entry(t).or_default());
                    *to = *to | set;
                }
            }
            n.pointed.clone_from(&new.pointed);
            if n == new {
                return new;
            }
            n = new;
        }
    }
}

/// What a function reads before it writes it, and what is read after each of the functions it calls.
fn look(start: u32, blocks: &Blocks, n: &Needs) -> (Set, Vec<(Option<u32>, Set)>) {
    let mut live: BTreeMap<u32, Set> = BTreeMap::new();
    let mine = n.after(start);
    loop {
        let (mut changed, mut after) = (false, Vec::new());
        for (a, b) in blocks.iter().rev() {
            let mut l = b.next.iter().fold(Set::EMPTY, |l, t| l | live.get(t).copied().unwrap_or_default());
            for p in b.parts.iter().rev() {
                l = match p {
                    Part::Plain { reads, writes } => l & !*writes | *reads,
                    Part::Host => l | host(),
                    Part::Call(t) => {
                        after.push((*t, l));
                        l | n.first(*t)
                    }
                    Part::Leave(t) => {
                        after.push((*t, mine));
                        l | n.first(*t)
                    }
                    Part::Return => l | mine,
                };
            }
            if live.insert(*a, l) != Some(l) {
                changed = true;
            }
        }
        if !changed {
            return (live.get(&start).copied().unwrap_or_default(), after);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn function(start: u32, limit: u32, blocks: &[u32]) -> (u32, Function) {
        let f = Function { start, limit, blocks: blocks.iter().copied().collect(), ..Default::default() };
        (start, f)
    }

    #[test]
    fn flags_as_one_word() {
        let read = |words: &[u32]| flags_read(&Code::from_words(0, words.to_vec()), 0);
        // mfcr r0; rlwinm r0, r0, 30, 31, 31: the second flag of the last field.
        assert_eq!(read(&[0x7c00_0026, 0x5400_f7fe, 0x4e80_0020]), Set::EMPTY.with(CR + 29));
        // mfcr r0; xori r0, r0, 0x20; rlwinm r3, r0, 27, 31, 31; blr
        assert_eq!(read(&[0x7c00_0026, 0x6800_0020, 0x5403_dffe, 0x4e80_0020]), Set::EMPTY.with(CR + 26));
        // mfcr r12; stw r12, 8(r1) saves; at 12(r1) it is a number like any other.
        assert_eq!(read(&[0x7d80_0026, 0x9181_0008, 0x4e80_0020]), Set::EMPTY);
        assert_eq!(read(&[0x7d80_0026, 0x9181_000c, 0x4e80_0020]), FLAGS);
        // mfcr r3; blr returns it.
        assert_eq!(read(&[0x7c60_0026, 0x4e80_0020]), FLAGS);
    }

    #[test]
    fn only_what_is_read_is_needed() {
        let words = vec![
            // At 0: compares, calls 0x14, and looks at the third flag of field 1 after that.
            0x2c03_0000, // cmpwi r3, 0
            0x2c84_0000, // cmpwi cr1, r4, 0
            0x4800_000d, // bl 0x14
            0x4d86_0020, // beqlr cr1
            0x4e80_0020, // blr
            // At 0x14: looks at the first flag of field 0, then writes it.
            0x4d80_0020, // bltlr
            0x2c05_0000, // cmpwi r5, 0
            0x4e80_0020, // blr
        ];
        let code = Code::from_words(0, words);
        let functions = [function(0, 0x14, &[0, 0x10]), function(0x14, 0x20, &[0x14, 0x18])].into_iter().collect();
        let a = Analysis {
            code: vec![(0, 0x20)],
            tocs: Vec::new(),
            descriptors: BTreeMap::new(),
            functions,
            unreached: Vec::new(),
            padding_words: 0,
        };
        let n = Needs::new(&a, &code);
        let flags = |s: Set| s.iter().filter(|r| (CR..LR).contains(r)).map(|r| r - CR).collect::<Vec<_>>();
        // The third flag of field 1 goes through it to the caller, which reads it.
        assert_eq!(flags(n.first(Some(0x14))), [0, 6]);
        assert_eq!(flags(n.first(Some(0))), []);
        assert_eq!(flags(n.after(0x14)), [6]);
        assert_eq!(flags(n.after(0)), []);
        assert!(n.first(Some(0x14)).has(5) && n.first(Some(0)).has(5) && !n.first(Some(0x14)).has(4));
        // Whoever is called through a pointer could be the first function only.
        assert_eq!((n.any.0, n.pointed.len()), (n.first(Some(0)), 1));
    }
}
