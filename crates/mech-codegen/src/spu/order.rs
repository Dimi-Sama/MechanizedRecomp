//! Loads as late as possible.
//!
//! Cranelift computes a value where something with an effect first needs it, but leaves loads where they were. SPU code
//! loads far ahead and has 128 registers for that. Taken as it is, a block would load everything first, and the host
//! with its 16 registers would put nearly all of it on the stack, only to fetch it from there again.

use cranelift_codegen::ir::{Block, Function, Inst, InstructionData, Opcode, Value, ValueDef};
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// An SPU register.
    Register(i32),
    /// Memory that nobody writes.
    Fixed,
    Other,
}
enum Kind {
    Load(Place),
    Store(Place),
    /// Values from values.
    Pure,
    /// Anything that may read or write all memory, or that ends the block.
    Wall,
}

/// Moves every load down to the first instruction with an effect that needs it, but never past a store that may write
/// what it reads. `registers` is the address of the registers, which nothing else points into.
pub fn arrange(f: &mut Function, registers: Value) {
    let blocks: Vec<Block> = f.layout.blocks().collect();
    for block in blocks {
        let old: Vec<Inst> = f.layout.block_insts(block).collect();
        let new = order(f, &old, registers);
        debug_assert_eq!(old.len(), new.len());
        if old != new {
            for i in old {
                f.layout.remove_inst(i);
            }
            for i in new {
                f.layout.append_inst(i, block);
            }
        }
    }
}

fn kind(f: &Function, i: Inst, registers: Value) -> Kind {
    let place = |at: Value, offset: i32| {
        if f.dfg.resolve_aliases(at) == registers { Place::Register(offset & !15) } else { Place::Other }
    };
    match f.dfg.insts[i] {
        InstructionData::Load { opcode: Opcode::Load, arg, flags, offset } if f.dfg.mem_flags[flags].notrap() => {
            Kind::Load(if f.dfg.mem_flags[flags].readonly() { Place::Fixed } else { place(arg, offset.into()) })
        }
        InstructionData::Store { opcode: Opcode::Store, args, flags, offset } if f.dfg.mem_flags[flags].notrap() => {
            Kind::Store(place(args[1], offset.into()))
        }
        ref d => {
            let o = d.opcode();
            let effect = o.can_load() || o.can_store() || o.can_trap() || o.other_side_effects();
            if effect || o.is_call() || o.is_terminator() || o.is_branch() { Kind::Wall } else { Kind::Pure }
        }
    }
}

fn order(f: &Function, old: &[Inst], registers: Value) -> Vec<Inst> {
    let mut left: BTreeSet<Inst> = old.iter().copied().collect();
    let mut new = Vec::with_capacity(old.len());
    let mut waiting: Vec<(Inst, Place)> = Vec::new();
    for (n, i) in old.iter().enumerate() {
        let kind = kind(f, *i, registers);
        match kind {
            Kind::Pure => continue,
            Kind::Load(p) => {
                waiting.push((*i, p));
                continue;
            }
            Kind::Store(to) => waiting.retain(|(load, from)| {
                if *from == to {
                    with_operands(f, *load, &mut left, &mut new);
                }
                *from != to
            }),
            Kind::Wall => {
                for (load, _) in waiting.extract_if(.., |w| w.1 != Place::Fixed) {
                    with_operands(f, load, &mut left, &mut new);
                }
            }
        }
        if n + 1 == old.len() {
            // What only other blocks use.
            for i in &old[..n] {
                with_operands(f, *i, &mut left, &mut new);
            }
        }
        with_operands(f, *i, &mut left, &mut new);
    }
    new
}

/// Appends an instruction after those of this block that it needs, unless it is there already.
fn with_operands(f: &Function, i: Inst, left: &mut BTreeSet<Inst>, new: &mut Vec<Inst>) {
    let mut open = vec![i];
    while let Some(i) = open.last().copied() {
        let needs = f.dfg.inst_values(i).find_map(|v| match f.dfg.value_def(f.dfg.resolve_aliases(v)) {
            ValueDef::Result(from, _) if left.contains(&from) => Some(from),
            _ => None,
        });
        match needs {
            Some(from) => open.push(from),
            None => {
                open.pop();
                if left.remove(&i) {
                    new.push(i);
                }
            }
        }
    }
}
