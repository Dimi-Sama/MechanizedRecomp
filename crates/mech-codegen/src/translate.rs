//! One guest function in Cranelift's form.
//!
//! Guest registers are values. They are written to the shared [`Cpu`](mech_ppu::interp::Cpu) only where someone else
//! can see them (a call, a return, an instruction left to the interpreter), and only those that changed. They are read
//! back only if they are used again before being written. The sets come from [`crate::effects`].

use crate::effects::{
    CA, CR, CTR, Effects, FLAGS, FPR, LR, OV, REGS, SO, Set, VR, effects, interpreted, records, saves_flags,
};
use crate::needs::{self, Needs};
use crate::run::{Callbacks, Thread};
use cranelift_codegen::binemit::Reloc;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types::{F32, F32X4, F64, I8, I8X16, I16, I32, I32X4, I64};
use cranelift_codegen::ir::{
    self, AbiParam, Block, ConstantData, Endianness, ExtFuncData, ExternalName, InstBuilder, MemFlagsData, Signature,
    TrapCode, Type, UserExternalName, Value,
};
use cranelift_codegen::isa::{CallConv, TargetIsa};
use cranelift_codegen::{Context, RelocTarget, control::ControlPlane};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch, Variable};
use mech_analysis::functions::Code;
use mech_analysis::{Exit, Function};
use mech_ppu::interp::Cpu;
use mech_ppu::{Insn, Op, decode, mask32, mask64};
use std::collections::{BTreeMap, HashMap};
use std::mem::offset_of;

pub const ENTER: u32 = u32::MAX;

pub struct Relocation {
    pub at: u32,
    /// Guest address of the function that is called.
    pub target: u32,
    pub addend: i64,
}

pub struct Compiled {
    pub code: Vec<u8>,
    pub relocations: Vec<Relocation>,
    pub interpreted: BTreeMap<&'static str, usize>,
}

pub struct Translator<'a> {
    isa: &'a dyn TargetIsa,
    ctx: Context,
    builder: FunctionBuilderContext,
}

/// Accesses to the thread block: always valid.
const STATE: MemFlagsData = MemFlagsData::trusted();
/// Accesses to guest memory: any address, and they may fault.
const GUEST: MemFlagsData = MemFlagsData::new();
const LANES: MemFlagsData = MemFlagsData::new().with_endianness(Endianness::Little);

fn guest_signature() -> Signature {
    let mut s = Signature::new(CallConv::Tail);
    s.params.extend([AbiParam::new(I64); 2]);
    s
}

fn host_signature(isa: &dyn TargetIsa, params: &[Type]) -> Signature {
    let mut s = Signature::new(isa.default_call_conv());
    s.params.extend(params.iter().map(|t| AbiParam::new(*t)));
    s
}

fn kind(r: usize) -> Type {
    match r {
        0..FPR => I64,
        FPR..VR => F64,
        VR..CR => I8X16,
        LR | CTR => I64,
        _ => I8,
    }
}

fn offset(r: usize) -> i32 {
    let at = match r {
        0..FPR => offset_of!(Cpu, gpr) + r * 8,
        FPR..VR => offset_of!(Cpu, fpr) + (r - FPR) * 8,
        VR..CR => offset_of!(Cpu, vr) + (r - VR) * 16,
        CR..LR => offset_of!(Cpu, cr) + (r - CR),
        LR => offset_of!(Cpu, lr),
        CTR => offset_of!(Cpu, ctr),
        CA => offset_of!(Cpu, ca),
        OV => offset_of!(Cpu, ov),
        SO => offset_of!(Cpu, so),
        _ => unreachable!(),
    };
    (offset_of!(Thread, cpu) + at) as i32
}

struct Step {
    pc: u32,
    insn: Insn,
    op: Op,
    fx: Effects,
    dirty_before: Set,
    /// What is written to the shared state before it.
    flush: Set,
    /// What has a meaning there when it runs. Contains all of `flush`.
    meant: Set,
    live_after: Set,
}

struct GuestBlock {
    steps: Vec<Step>,
    /// Successors inside the function.
    next: Vec<u32>,
    /// Address after the last instruction, when control simply runs on.
    falls_to: Option<u32>,
    /// Whether control can leave the function at the end of this block.
    leaves: bool,
    dirty_in: Set,
    dirty_out: Set,
    live_in: Set,
    /// What has a meaning at the start, here or in the shared state: read later, or by someone after this function.
    wanted_in: Set,
}

/// What has to be in the shared state when control goes somewhere else. Without `Needs` that is all.
#[derive(Clone, Copy)]
struct Rules<'a> {
    needs: Option<&'a Needs>,
    function: u32,
}
impl Rules<'_> {
    fn call(&self, target: Option<u32>) -> Set {
        self.needs.map_or(Set::ALL, |n| n.at_call(target))
    }
    /// For any function, or one of the runtime, that returns to the caller of this one.
    fn jump(&self) -> Set {
        self.call(None) | self.done()
    }
    fn done(&self) -> Set {
        self.needs.map_or(Set::ALL, |n| n.at_return(self.function))
    }
    /// For the interpreter or the runtime, which return to this function.
    fn host(&self) -> Set {
        self.needs.map_or(Set::ALL, |_| needs::host())
    }
    /// For the runtime, which returns to the caller of this function.
    fn import(&self) -> Set {
        self.host() | self.done()
    }
}

/// Splits a function into blocks and computes the dirty and live sets.
fn plan(f: &Function, code: &Code, rules: Rules) -> Result<BTreeMap<u32, GuestBlock>, String> {
    let mut blocks = BTreeMap::new();
    for &start in &f.blocks {
        if start >= f.limit {
            continue;
        }
        let mut b = GuestBlock {
            steps: Vec::new(),
            next: Vec::new(),
            falls_to: None,
            leaves: false,
            dirty_in: Set::EMPTY,
            dirty_out: Set::EMPTY,
            live_in: Set::EMPTY,
            wanted_in: Set::EMPTY,
        };
        let mut pc = start;
        loop {
            if pc != start && (f.blocks.contains(&pc) || pc >= f.limit) {
                b.falls_to = Some(pc);
                break;
            }
            let insn = code.get(pc).ok_or("runs out of the code")?;
            let op = decode(insn).ok_or("not an instruction")?;
            let fx = effects(op, insn).ok_or_else(|| format!("no translation for {}", op.mnemonic()))?;
            b.steps.push(Step {
                pc,
                insn,
                op,
                fx,
                dirty_before: Set::EMPTY,
                flush: Set::EMPTY,
                meant: Set::ALL,
                live_after: Set::EMPTY,
            });
            let jumps = matches!(op, Op::B | Op::Bc | Op::Bclr | Op::Bcctr) && !insn.lk();
            pc += 4;
            if !jumps {
                continue;
            }
            let always = op == Op::B || insn.bo_always();
            match op {
                Op::B | Op::Bc => b.next.push(insn.branch_target(pc - 4)),
                Op::Bcctr => {
                    for e in &f.exits {
                        if let Exit::Table(at, _, targets) = e
                            && *at == pc - 4
                        {
                            b.next.extend(targets);
                        }
                    }
                    b.leaves = true;
                }
                _ => b.leaves = true,
            }
            if !always {
                b.falls_to = Some(pc);
            }
            break;
        }
        b.next.extend(b.falls_to);
        b.leaves |= b.next.iter().any(|t| !f.blocks.contains(t) || *t >= f.limit);
        b.next.retain(|t| f.blocks.contains(t) && *t < f.limit);
        b.next.sort();
        b.next.dedup();
        blocks.insert(start, b);
    }

    let order: Vec<u32> = blocks.keys().copied().collect();
    let mut changed = true;
    while changed {
        changed = false;
        for a in &order {
            let b = blocks.get_mut(a).unwrap();
            let mut d = b.dirty_in;
            for s in &mut b.steps {
                s.dirty_before = d;
                d = d | s.fx.writes;
                if s.fx.barrier {
                    d = Set::EMPTY;
                }
            }
            b.dirty_out = d;
            for t in b.next.clone() {
                let n = blocks.get_mut(&t).unwrap();
                if n.dirty_in | d != n.dirty_in {
                    n.dirty_in = n.dirty_in | d;
                    changed = true;
                }
            }
        }
    }
    changed = true;
    while changed {
        changed = false;
        for a in order.iter().rev() {
            let b = &blocks[a];
            let mut live = b.next.iter().fold(Set::EMPTY, |l, t| l | blocks[t].live_in);
            let mut wanted = b.next.iter().fold(Set::EMPTY, |l, t| l | blocks[t].wanted_in);
            if b.leaves {
                let leaving = leaving(b, f, rules);
                live = live | b.dirty_out & leaving;
                wanted = wanted | leaving;
            }
            let b = blocks.get_mut(a).unwrap();
            for s in b.steps.iter_mut().rev() {
                s.live_after = live;
                if s.fx.barrier {
                    // What changed and is of use is stored before the barrier, and everything needed later is read back.
                    let to = match s.op {
                        Op::B | Op::Bc => rules.call(Some(s.insn.branch_target(s.pc))),
                        Op::Bclr | Op::Bcctr => rules.call(None),
                        _ => rules.host(),
                    };
                    let writes = if s.insn.lk() && jumps(s.op) { s.fx.writes } else { Set::EMPTY };
                    // Not only what is read back: after the barrier it no longer counts as changed, so this is the last
                    // chance to store what is wanted when the function returns.
                    s.meant = to | wanted;
                    s.flush = (s.dirty_before | writes) & s.meant;
                    live = (s.flush & !s.fx.writes) | s.fx.reads;
                    wanted = (wanted | to) & !s.fx.writes | s.fx.reads;
                } else if saves_flags(s.op, s.insn) {
                    s.flush = s.dirty_before & FLAGS;
                    live = (live & !s.fx.writes) | s.flush;
                    wanted = wanted & !s.fx.writes | needs::flags_read(code, s.pc);
                } else {
                    live = (live & !s.fx.writes) | s.fx.reads;
                    wanted = (wanted & !s.fx.writes) | s.fx.reads;
                }
            }
            if live != b.live_in || wanted != b.wanted_in {
                (b.live_in, b.wanted_in) = (live, wanted);
                changed = true;
            }
        }
    }
    Ok(blocks)
}

fn jumps(op: Op) -> bool {
    matches!(op, Op::B | Op::Bc | Op::Bclr | Op::Bcctr)
}

/// What the ways out of the function at the end of a block need.
fn leaving(b: &GuestBlock, f: &Function, rules: Rules) -> Set {
    let outside = |t: u32| if f.blocks.contains(&t) && t < f.limit { Set::EMPTY } else { rules.call(Some(t)) };
    let next = b.falls_to.map_or(Set::EMPTY, outside);
    let last = b.steps.last().unwrap();
    next | match last.op {
        _ if last.insn.lk() => Set::EMPTY,
        Op::B | Op::Bc => outside(last.insn.branch_target(last.pc)),
        Op::Bclr => rules.done(),
        Op::Bcctr => match f.exits.iter().find(|e| e.at() == last.pc) {
            Some(Exit::Table(_, _, targets)) => targets.iter().fold(Set::EMPTY, |s, t| s | outside(*t)),
            Some(Exit::Import(..)) => rules.import(),
            _ => rules.jump(),
        },
        _ => Set::EMPTY,
    }
}

struct Body<'b, 'f> {
    b: FunctionBuilder<'f>,
    isa: &'b dyn TargetIsa,
    f: &'b Function,
    rules: Rules<'b>,
    vars: Vec<Variable>,
    thread: Value,
    memory: Value,
    blocks: HashMap<u32, Block>,
    /// Effects of the instruction being translated, to catch a wrong table entry at once.
    declared: Effects,
    interpreted: BTreeMap<&'static str, usize>,
}

impl<'a> Translator<'a> {
    pub fn new(isa: &'a dyn TargetIsa) -> Self {
        Translator { isa, ctx: Context::new(), builder: FunctionBuilderContext::new() }
    }

    pub fn function(&mut self, f: &Function, code: &Code, needs: Option<&Needs>) -> Result<Compiled, String> {
        if !f.undecodable.is_empty() {
            return Err("holds words that are not instructions".into());
        }
        let rules = Rules { needs, function: f.start };
        let plan = plan(f, code, rules)?;
        self.ctx.clear();
        self.ctx.func.signature = guest_signature();
        let mut b = FunctionBuilder::new(&mut self.ctx.func, &mut self.builder);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let (thread, memory) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let vars = (0..REGS).map(|r| b.declare_var(kind(r))).collect();
        let blocks = plan.keys().map(|a| (*a, b.create_block())).collect();
        let mut body = Body {
            b,
            isa: self.isa,
            f,
            rules,
            vars,
            thread,
            memory,
            blocks,
            declared: Effects::default(),
            interpreted: BTreeMap::new(),
        };
        body.reload(plan[&f.start].live_in);
        let first = body.blocks[&f.start];
        body.b.ins().jump(first, &[]);
        for (a, g) in &plan {
            let block = body.blocks[a];
            body.b.switch_to_block(block);
            body.block(g);
        }
        body.b.seal_all_blocks();
        let interpreted = body.interpreted;
        body.b.finalize(self.isa.frontend_config());
        finish(&mut self.ctx, self.isa, interpreted)
    }
}

fn finish(
    ctx: &mut Context,
    isa: &dyn TargetIsa,
    interpreted: BTreeMap<&'static str, usize>,
) -> Result<Compiled, String> {
    ctx.compile(isa, &mut ControlPlane::default()).map_err(|e| format!("Cranelift: {:?}", e.inner))?;
    let c = ctx.compiled_code().unwrap();
    let mut relocations = Vec::new();
    for r in c.buffer.relocs() {
        let RelocTarget::ExternalName(ExternalName::User(n)) = &r.target else {
            return Err(format!("needs {:?}", r.target));
        };
        if !matches!(r.kind, Reloc::X86CallPCRel4 | Reloc::X86PCRel4) {
            return Err(format!("unexpected relocation {:?}", r.kind));
        }
        let target = ctx.func.params.user_named_funcs()[*n].index;
        relocations.push(Relocation { at: r.offset, target, addend: r.addend });
    }
    Ok(Compiled { code: c.code_buffer().to_vec(), relocations, interpreted })
}

fn small(
    isa: &dyn TargetIsa,
    sig: Signature,
    build: impl FnOnce(&mut FunctionBuilder, &[Value]),
) -> anyhow::Result<Compiled> {
    let mut ctx = Context::new();
    let mut fb = FunctionBuilderContext::new();
    ctx.func.signature = sig;
    let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb);
    let e = b.create_block();
    b.append_block_params_for_function_params(e);
    b.switch_to_block(e);
    let p = b.block_params(e).to_vec();
    build(&mut b, &p);
    b.ins().return_(&[]);
    b.seal_all_blocks();
    b.finalize(isa.frontend_config());
    finish(&mut ctx, isa, BTreeMap::new()).map_err(anyhow::Error::msg)
}

/// `extern "C" fn(thread, memory, code)`: the way from the runtime into compiled code.
pub fn enter_stub(isa: &dyn TargetIsa) -> anyhow::Result<Compiled> {
    small(isa, host_signature(isa, &[I64; 3]), |b, p| {
        let sig = b.import_signature(guest_signature());
        b.ins().call_indirect(sig, p[2], &p[..2]);
    })
}

/// Stands in for a function that was not compiled.
pub fn missing_stub(isa: &dyn TargetIsa, target: u32) -> anyhow::Result<Compiled> {
    let host = host_signature(isa, &[I64, I64, I32]);
    small(isa, guest_signature(), |b, p| {
        let sig = b.import_signature(host);
        let at = (offset_of!(Thread, calls) + offset_of!(Callbacks, missing)) as i32;
        let f = b.ins().load(I64, STATE, p[0], at);
        let t = b.ins().iconst(I32, target as i64);
        b.ins().call_indirect(sig, f, &[p[0], p[1], t]);
    })
}

impl Body<'_, '_> {
    fn get(&mut self, r: usize) -> Value {
        debug_assert!(self.declared.reads.has(r), "undeclared read of register {r}");
        self.b.use_var(self.vars[r])
    }
    fn set(&mut self, r: usize, v: Value) {
        debug_assert!(self.declared.writes.has(r), "undeclared write of register {r}");
        self.b.def_var(self.vars[r], v);
    }
    fn flush(&mut self, dirty: Set) {
        for r in dirty.iter() {
            let v = self.b.use_var(self.vars[r]);
            self.b.ins().store(STATE, v, self.thread, offset(r));
        }
    }
    fn leave_with(&mut self, dirty: Set, meant: Set) {
        self.flush(dirty & meant);
        self.spoil(meant);
    }
    /// For tests: gives registers that are said to have no meaning a value that nobody can take for the right one.
    fn spoil(&mut self, meant: Set) {
        if !self.rules.needs.is_some_and(|n| n.spoil) {
            return;
        }
        for r in (!meant).iter() {
            let v = match kind(r) {
                I8 => self.b.ins().iconst(I8, 1),
                I8X16 => {
                    let byte = self.b.ins().iconst(I8, 0x5a);
                    self.b.ins().splat(I8X16, byte)
                }
                _ => self.int(0x5a5a_5a5a_5a5a_5a5a),
            };
            self.b.ins().store(STATE, v, self.thread, offset(r));
        }
    }
    fn reload(&mut self, live: Set) {
        for r in live.iter() {
            let v = self.b.ins().load(kind(r), STATE, self.thread, offset(r));
            self.b.def_var(self.vars[r], v);
        }
    }
    fn int(&mut self, v: i64) -> Value {
        self.b.ins().iconst(I64, v)
    }

    // Calls ------------------------------------------------------------------------------------------------------

    fn callback(&mut self, at: usize, args: &[u32]) {
        let mut params = vec![I64, I64];
        params.resize(2 + args.len(), I32);
        let sig = self.b.import_signature(host_signature(self.isa, &params));
        let f = self.b.ins().load(I64, STATE, self.thread, (offset_of!(Thread, calls) + at) as i32);
        let mut v = vec![self.thread, self.memory];
        v.extend(args.iter().map(|a| self.b.ins().iconst(I32, *a as i64)));
        self.b.ins().call_indirect(sig, f, &v);
    }

    fn callee(&mut self, target: u32) -> ir::FuncRef {
        let name = self.b.func.declare_imported_user_function(UserExternalName::new(0, target));
        let signature = self.b.import_signature(guest_signature());
        let data = ExtFuncData { name: ExternalName::user(name), signature, colocated: true, patchable: false };
        self.b.import_function(data)
    }

    /// The native address of a guest code address, from the dispatch table. An address without a function goes to the
    /// runtime, which has to run it or stop; control then continues as if it had been called.
    fn indirect(&mut self, target: Value, tail: bool) {
        let t = self.b.ins().ireduce(I32, target);
        let base =
            self.b.ins().load(I32, STATE.with_readonly(true), self.thread, offset_of!(Thread, dispatch_base) as i32);
        let len =
            self.b.ins().load(I32, STATE.with_readonly(true), self.thread, offset_of!(Thread, dispatch_len) as i32);
        let d = self.b.ins().isub(t, base);
        let n = self.b.ins().ushr_imm_s(d, 2);
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, n, len);
        let [look, hit, miss, done] = std::array::from_fn(|_| self.b.create_block());
        self.b.set_cold_block(miss);
        self.b.ins().brif(inside, look, &[], miss, &[]);

        self.b.switch_to_block(look);
        let table = self.b.ins().load(I64, STATE.with_readonly(true), self.thread, offset_of!(Thread, dispatch) as i32);
        let n = self.b.ins().uextend(I64, n);
        let n = self.b.ins().ishl_imm_s(n, 2);
        let at = self.b.ins().iadd(table, n);
        let off = self.b.ins().uload32(STATE.with_readonly(true), at, 0);
        self.b.ins().brif(off, hit, &[], miss, &[]);

        self.b.switch_to_block(hit);
        let code = self.b.ins().load(I64, STATE.with_readonly(true), self.thread, offset_of!(Thread, code) as i32);
        let f = self.b.ins().iadd(code, off);
        let sig = self.b.import_signature(guest_signature());
        let args = [self.thread, self.memory];
        if tail {
            self.b.ins().return_call_indirect(sig, f, &args);
        } else {
            self.b.ins().call_indirect(sig, f, &args);
            self.b.ins().jump(done, &[]);
        }

        self.b.switch_to_block(miss);
        let sig = self.b.import_signature(host_signature(self.isa, &[I64, I64, I32]));
        let at = (offset_of!(Thread, calls) + offset_of!(Callbacks, missing)) as i32;
        let f = self.b.ins().load(I64, STATE, self.thread, at);
        self.b.ins().call_indirect(sig, f, &[self.thread, self.memory, t]);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        if tail {
            self.b.ins().return_(&[]);
        }
    }

    /// Leaves the function for a guest address known now. The state must have been written back.
    fn leave_to(&mut self, target: u32) {
        let f = self.callee(target);
        let args = [self.thread, self.memory];
        self.b.ins().return_call(f, &args);
    }

    /// A block that continues at `target`, which may be another function.
    fn edge(&mut self, target: u32, dirty: Set) -> Block {
        if let Some(b) = self.blocks.get(&target) {
            return *b;
        }
        let here = self.b.current_block().unwrap();
        let out = self.b.create_block();
        self.b.switch_to_block(out);
        self.leave_with(dirty, self.rules.call(Some(target)));
        self.leave_to(target);
        self.b.switch_to_block(here);
        out
    }

    // Blocks -----------------------------------------------------------------------------------------------------

    fn block(&mut self, g: &GuestBlock) {
        for s in &g.steps {
            self.declared = s.fx;
            let ends = jumps(s.op);
            if ends && !s.insn.lk() {
                return self.jump(s, g);
            }
            if !s.fx.barrier {
                self.flush(s.flush);
                self.simple(s.op, s.insn);
                continue;
            }
            if !ends {
                // Left to the interpreter.
                debug_assert!(interpreted(s.op) || matches!(s.op, Op::Mfspr | Op::Mtspr));
                *self.interpreted.entry(s.op.mnemonic()).or_default() += 1;
                self.flush(s.flush);
                self.spoil(s.meant);
                self.callback(offset_of!(Callbacks, step), &[s.pc, s.insn.0]);
                self.reload(s.live_after);
                continue;
            }
            self.call(s);
        }
        let to = g.falls_to.expect("a block without a jump runs on");
        let e = self.edge(to, g.dirty_out);
        self.b.ins().jump(e, &[]);
    }

    fn call(&mut self, s: &Step) {
        let target = match s.op {
            Op::Bcctr => Some(self.get(CTR)),
            Op::Bclr => Some(self.b.use_var(self.vars[LR])),
            _ => None,
        };
        let cond = self.condition(s.op, s.insn);
        let back = self.int(s.pc as i64 + 4);
        self.set(LR, back);
        self.flush(s.flush);
        let after = self.b.create_block();
        if let Some(c) = cond {
            let yes = self.b.create_block();
            self.b.ins().brif(c, yes, &[], after, &[]);
            self.b.switch_to_block(yes);
        }
        self.spoil(s.meant);
        match target {
            Some(t) => self.indirect(t, false),
            // `bcl 20,31,$+4` only reads the program counter.
            None if s.insn.branch_target(s.pc) == s.pc + 4 => {}
            None => {
                let f = self.callee(s.insn.branch_target(s.pc));
                let args = [self.thread, self.memory];
                self.b.ins().call(f, &args);
            }
        }
        self.b.ins().jump(after, &[]);
        self.b.switch_to_block(after);
        self.reload(s.live_after);
    }

    /// The condition of a branch, or `None` when it is always taken. Counts CTR down if the instruction does.
    fn condition(&mut self, op: Op, i: Insn) -> Option<Value> {
        if op == Op::B {
            return None;
        }
        let bo = i.rt();
        let mut c = None;
        if bo & 4 == 0 {
            let v = self.get(CTR);
            let v = self.b.ins().iadd_imm_s(v, -1);
            self.set(CTR, v);
            let cc = if bo & 2 != 0 { IntCC::Equal } else { IntCC::NotEqual };
            c = Some(self.b.ins().icmp_imm_s(cc, v, 0));
        }
        if bo & 0x10 == 0 {
            let bit = self.get(CR + i.ra());
            let bit = if bo & 8 != 0 { bit } else { self.b.ins().icmp_imm_s(IntCC::Equal, bit, 0) };
            c = Some(match c {
                Some(c) => {
                    let bit = self.b.ins().icmp_imm_s(IntCC::NotEqual, bit, 0);
                    self.b.ins().band(c, bit)
                }
                None => bit,
            });
        }
        c
    }

    fn jump(&mut self, s: &Step, g: &GuestBlock) {
        let i = s.insn;
        let cond = self.condition(s.op, i);
        let dirty = g.dirty_out;
        if matches!(s.op, Op::B | Op::Bc) {
            let yes = self.edge(i.branch_target(s.pc), dirty);
            match cond {
                None => self.b.ins().jump(yes, &[]),
                Some(c) => {
                    let no = self.edge(s.pc + 4, dirty);
                    self.b.ins().brif(c, yes, &[], no, &[])
                }
            };
            return;
        }
        if let Some(c) = cond {
            let no = self.edge(s.pc + 4, dirty);
            let yes = self.b.create_block();
            self.b.ins().brif(c, yes, &[], no, &[]);
            self.b.switch_to_block(yes);
        }
        if s.op == Op::Bclr {
            self.leave_with(dirty, self.rules.done());
            self.b.ins().return_(&[]);
            return;
        }
        let exit = self.f.exits.iter().find(|e| e.at() == s.pc);
        let t = self.get(CTR);
        match exit {
            Some(Exit::Table(_, _, targets)) => {
                let other = self.b.create_block();
                let mut sw = Switch::new();
                let first = targets.iter().min().copied().unwrap_or(0);
                let mut seen = std::collections::BTreeSet::new();
                for a in targets.iter().filter(|a| seen.insert(**a)) {
                    sw.set_entry(((a - first) / 4) as u128, self.blocks[a]);
                }
                let t32 = self.b.ins().ireduce(I32, t);
                let d = self.b.ins().iadd_imm_s(t32, -(first as i64));
                let n = self.b.ins().rotr_imm_s(d, 2);
                sw.emit(&mut self.b, n, other);
                // An index beyond the table that was found: go through the dispatcher, which knows or stops.
                self.b.set_cold_block(other);
                self.b.switch_to_block(other);
                self.flush(dirty);
                self.indirect(t, true);
            }
            Some(Exit::Import(_, n)) => {
                self.leave_with(dirty, self.rules.import());
                self.callback(offset_of!(Callbacks, import), &[*n as u32]);
                self.b.ins().return_(&[]);
            }
            _ => {
                self.leave_with(dirty, self.rules.jump());
                self.indirect(t, true);
            }
        }
    }

    // Instructions -----------------------------------------------------------------------------------------------

    fn compare(&mut self, f: usize, signed: bool, a: Value, b: Value) {
        let cc = if signed {
            [IntCC::SignedLessThan, IntCC::SignedGreaterThan, IntCC::Equal]
        } else {
            [IntCC::UnsignedLessThan, IntCC::UnsignedGreaterThan, IntCC::Equal]
        };
        for (n, cc) in cc.into_iter().enumerate() {
            let v = self.b.ins().icmp(cc, a, b);
            self.set(CR + f * 4 + n, v);
        }
        let so = self.get(SO);
        self.set(CR + f * 4 + 3, so);
    }

    /// Host address of a 32-bit guest address, possibly aligned down.
    fn host(&mut self, ea: Value, align: u32) -> Value {
        let ea = self.b.ins().ireduce(I32, ea);
        let ea = if align > 1 { self.b.ins().band_imm_s(ea, -(align as i64)) } else { ea };
        let ea = self.b.ins().uextend(I64, ea);
        self.b.ins().iadd(self.memory, ea)
    }
    fn ra0(&mut self, i: Insn) -> Option<Value> {
        (i.ra() != 0).then(|| self.get(i.ra()))
    }
    fn ea_d(&mut self, i: Insn, d: i64) -> Value {
        match self.ra0(i) {
            Some(a) => self.b.ins().iadd_imm_s(a, d),
            None => self.int(d),
        }
    }
    fn ea_x(&mut self, i: Insn) -> Value {
        let a = self.ra0(i);
        let b = self.get(i.rb());
        a.map_or(b, |a| self.b.ins().iadd(a, b))
    }

    fn load_int(&mut self, ea: Value, ty: Type, signed: bool, swap: bool) -> Value {
        let at = self.host(ea, 1);
        let v = self.b.ins().load(ty, GUEST, at, 0);
        let v = if ty != I8 && swap { self.b.ins().bswap(v) } else { v };
        match (ty, signed) {
            (I64, _) => v,
            (_, true) => self.b.ins().sextend(I64, v),
            _ => self.b.ins().uextend(I64, v),
        }
    }
    fn store_int(&mut self, ea: Value, v: Value, ty: Type) {
        let v = if ty == I64 { v } else { self.b.ins().ireduce(ty, v) };
        let v = if ty == I8 { v } else { self.b.ins().bswap(v) };
        let at = self.host(ea, 1);
        self.b.ins().store(GUEST, v, at, 0);
    }
    fn load_float(&mut self, ea: Value, single: bool) -> Value {
        let at = self.host(ea, 1);
        if single {
            let v = self.b.ins().load(I32, GUEST, at, 0);
            let v = self.b.ins().bswap(v);
            let v = self.b.ins().bitcast(F32, LANES, v);
            self.b.ins().fpromote(F64, v)
        } else {
            let v = self.b.ins().load(I64, GUEST, at, 0);
            let v = self.b.ins().bswap(v);
            self.b.ins().bitcast(F64, LANES, v)
        }
    }
    fn store_float(&mut self, ea: Value, v: Value, single: bool) {
        let v = if single {
            let v = self.b.ins().fdemote(F32, v);
            self.b.ins().bitcast(I32, LANES, v)
        } else {
            self.b.ins().bitcast(I64, LANES, v)
        };
        let v = self.b.ins().bswap(v);
        let at = self.host(ea, 1);
        self.b.ins().store(GUEST, v, at, 0);
    }
    fn bytes(&mut self, v: [u8; 16]) -> Value {
        let c = self.b.func.dfg.constants.insert(ConstantData::from(&v[..]));
        self.b.ins().vconst(I8X16, c)
    }
    fn shuffle(&mut self, a: Value, b: Value, lanes: [u8; 16]) -> Value {
        let m = self.b.func.dfg.immediates.push(ConstantData::from(&lanes[..]));
        self.b.ins().shuffle(a, b, m)
    }
    fn reverse(&mut self, v: Value) -> Value {
        self.shuffle(v, v, std::array::from_fn(|n| 15 - n as u8))
    }
    fn cast(&mut self, ty: Type, v: Value) -> Value {
        self.b.ins().bitcast(ty, LANES, v)
    }
    fn vec(&mut self, r: usize, ty: Type) -> Value {
        let v = self.get(VR + r);
        if ty == I8X16 { v } else { self.cast(ty, v) }
    }
    fn set_vec(&mut self, r: usize, v: Value) {
        let v = if self.b.func.dfg.value_type(v) == I8X16 { v } else { self.cast(I8X16, v) };
        self.set(VR + r, v);
    }
    fn not(&mut self, v: Value) -> Value {
        self.b.ins().bnot(v)
    }
    /// Sum with carry in and out, both one byte.
    fn add_carry(&mut self, a: Value, b: Value, c: Option<Value>) -> Value {
        let s = self.b.ins().iadd(a, b);
        let mut out = self.b.ins().icmp(IntCC::UnsignedLessThan, s, a);
        let mut r = s;
        if let Some(c) = c {
            let c = self.b.ins().uextend(I64, c);
            r = self.b.ins().iadd(s, c);
            let more = self.b.ins().icmp(IntCC::UnsignedLessThan, r, s);
            out = self.b.ins().bor(out, more);
        }
        self.set(CA, out);
        r
    }
    fn divide(&mut self, a: Value, b: Value, signed: bool) -> Value {
        let ty = self.b.func.dfg.value_type(a);
        let mut bad = self.b.ins().icmp_imm_s(IntCC::Equal, b, 0);
        if signed {
            let min = self.b.ins().iconst(ty, if ty == I32 { i32::MIN as u32 as i64 } else { i64::MIN });
            let m = self.b.ins().icmp(IntCC::Equal, a, min);
            let n = self.b.ins().icmp_imm_s(IntCC::Equal, b, -1);
            let m = self.b.ins().band(m, n);
            bad = self.b.ins().bor(bad, m);
        }
        let one = self.b.ins().iconst(ty, 1);
        let zero = self.b.ins().iconst(ty, 0);
        let b = self.b.ins().select(bad, one, b);
        let q = if signed { self.b.ins().sdiv(a, b) } else { self.b.ins().udiv(a, b) };
        self.b.ins().select(bad, zero, q)
    }
    /// Shift by a variable amount that gives zero (or the sign) from `limit` on.
    fn shift(&mut self, op: Op, s: Value, n: Value) -> Value {
        let wide = matches!(op, Op::Sld | Op::Srd);
        let s = if wide { s } else { self.b.ins().ireduce(I32, s) };
        let k = self.b.ins().band_imm_s(n, if wide { 63 } else { 31 });
        let v = match op {
            Op::Sld | Op::Slw => self.b.ins().ishl(s, k),
            _ => self.b.ins().ushr(s, k),
        };
        let v = if wide { v } else { self.b.ins().uextend(I64, v) };
        let over = self.b.ins().band_imm_s(n, if wide { 64 } else { 32 });
        let zero = self.int(0);
        self.b.ins().select(over, zero, v)
    }

    fn simple(&mut self, op: Op, i: Insn) {
        use Op::*;
        let (rt, ra, rb, rc) = (i.rt(), i.ra(), i.rb(), i.rc());
        match op {
            Twi => {
                let a = self.get(ra);
                let a = self.b.ins().ireduce(I32, a);
                let ccs = [
                    IntCC::SignedLessThan,
                    IntCC::SignedGreaterThan,
                    IntCC::Equal,
                    IntCC::UnsignedLessThan,
                    IntCC::UnsignedGreaterThan,
                ];
                for (n, cc) in ccs.into_iter().enumerate().filter(|(n, _)| rt >> (4 - n) & 1 != 0) {
                    let _ = n;
                    let imm = self.b.ins().iconst(I32, i.si() as u32 as i64);
                    let c = self.b.ins().icmp(cc, a, imm);
                    self.b.ins().trapnz(c, TrapCode::unwrap_user(1));
                }
            }
            Sync | Eieio => {
                self.b.ins().fence();
            }
            Isync | Dcbt | Dcbtst | Dcbst | Dcbf => {}

            Cmpi | Cmpli | Cmp | Cmpl => {
                let signed = matches!(op, Cmpi | Cmp);
                let mut a = self.get(ra);
                let ty = if i.l() { I64 } else { I32 };
                if ty == I32 {
                    a = self.b.ins().ireduce(I32, a);
                }
                let b = match op {
                    Cmpi | Cmpli => {
                        let v = if signed { i.si() } else { i.ui() as i64 };
                        self.b.ins().iconst(ty, if ty == I32 { v as u32 as i64 } else { v })
                    }
                    _ => {
                        let b = self.get(rb);
                        if ty == I32 { self.b.ins().ireduce(I32, b) } else { b }
                    }
                };
                self.compare(i.crfd(), signed, a, b);
            }
            Cror => {
                let (x, y) = (self.get(CR + ra), self.get(CR + rb));
                let v = self.b.ins().bor(x, y);
                self.set(CR + rt, v);
            }
            Mcrf => {
                let v: [Value; 4] = std::array::from_fn(|n| self.get(CR + i.crfs() * 4 + n));
                for (n, v) in v.into_iter().enumerate() {
                    self.set(CR + i.crfd() * 4 + n, v);
                }
            }
            _ if saves_flags(op, i) => {
                // One byte for each flag, the first of which becomes the highest bit.
                let mut v = self.int(0);
                for n in 0..2 {
                    let at = offset(CR) + n * 16;
                    let part = self.b.ins().load(I8X16, STATE, self.thread, at);
                    let part = self.reverse(part);
                    let part = self.b.ins().ineg(part);
                    let bits = self.b.ins().vhigh_bits(I64, part);
                    let before = self.b.ins().ishl_imm_s(v, 16);
                    v = self.b.ins().bor(before, bits);
                }
                self.set(rt, v);
            }
            Mfcr => {
                let mut v = self.int(0);
                for n in (0..32).filter(|n| i.crm() & 0x80 >> (n / 4) != 0) {
                    let bit = self.get(CR + n);
                    let bit = self.b.ins().uextend(I64, bit);
                    let bit = self.b.ins().ishl_imm_s(bit, 31 - n as i64);
                    v = self.b.ins().bor(v, bit);
                }
                self.set(rt, v);
            }
            Mtcrf => {
                let s = self.get(rt);
                for n in (0..32).filter(|n| i.crm() & 0x80 >> (n / 4) != 0) {
                    let bit = self.b.ins().ushr_imm_s(s, 31 - n as i64);
                    let bit = self.b.ins().ireduce(I8, bit);
                    let bit = self.b.ins().band_imm_s(bit, 1);
                    self.set(CR + n, bit);
                }
            }
            Mfspr => {
                let v = self.get(if i.spr() == 8 { LR } else { CTR });
                self.set(rt, v);
            }
            Mtspr => {
                let v = self.get(rt);
                self.set(if i.spr() == 8 { LR } else { CTR }, v);
            }
            _ if (32..=47).contains(&(i.0 >> 26)) || matches!(op, Ld | Lwa | Ldu | Std | Stdu) => {
                self.int_memory(op, i)
            }
            Lwzx | Lbzx | Lhzx | Lhax | Lwax | Ldx | Lwbrx | Lhbrx | Stwx | Stbx | Sthx | Stdx | Stdux => {
                self.int_memory(op, i)
            }
            Lfs | Lfsx | Lfsu | Lfd | Lfdx => {
                let ea = if matches!(op, Lfsx | Lfdx) { self.ea_x(i) } else { self.ea_d(i, i.si()) };
                let v = self.load_float(ea, !matches!(op, Lfd | Lfdx));
                self.set(FPR + rt, v);
                if op == Lfsu {
                    self.set(ra, ea);
                }
            }
            Stfs | Stfsx | Stfsu | Stfd | Stfdu => {
                let ea = if op == Stfsx { self.ea_x(i) } else { self.ea_d(i, i.si()) };
                let v = self.get(FPR + rt);
                self.store_float(ea, v, !matches!(op, Stfd | Stfdu));
                if matches!(op, Stfsu | Stfdu) {
                    self.set(ra, ea);
                }
            }
            Stfiwx => {
                let ea = self.ea_x(i);
                let v = self.get(FPR + rt);
                let v = self.b.ins().bitcast(I64, LANES, v);
                self.store_int(ea, v, I32);
            }
            _ if op.is_vector() => self.vector(op, i),
            _ if op.is_float() => self.float(op, i),
            _ => {
                let (r, v) = self.integer(op, i);
                self.set(r, v);
                if records(op, i) || matches!(op, Andi | Andis | AddicRc) {
                    let zero = self.int(0);
                    self.compare(0, true, v, zero);
                }
            }
        }
        let _ = rc;
    }

    fn int_memory(&mut self, op: Op, i: Insn) {
        use Op::*;
        let indexed =
            matches!(op, Lwzx | Lbzx | Lhzx | Lhax | Lwax | Ldx | Lwbrx | Lhbrx | Stwx | Stbx | Sthx | Stdx | Stdux);
        let ds = matches!(op, Ld | Lwa | Ldu | Std | Stdu);
        let ea = if indexed { self.ea_x(i) } else { self.ea_d(i, if ds { i.ds() } else { i.si() }) };
        let ty = match op {
            Lbz | Lbzu | Lbzx | Stb | Stbu | Stbx => I8,
            Lhz | Lhzu | Lhzx | Lha | Lhax | Lhbrx | Sth | Sthu | Sthx => I16,
            Ld | Ldu | Ldx | Std | Stdu | Stdx | Stdux => I64,
            _ => I32,
        };
        if matches!(op, Stw | Stwu | Stwx | Stb | Stbu | Stbx | Sth | Sthu | Sthx | Std | Stdu | Stdx | Stdux) {
            let v = self.get(i.rt());
            self.store_int(ea, v, ty);
        } else {
            let v = self.load_int(ea, ty, matches!(op, Lha | Lhax | Lwa | Lwax), !matches!(op, Lwbrx | Lhbrx));
            self.set(i.rt(), v);
        }
        if matches!(op, Lwzu | Lbzu | Lhzu | Ldu | Stwu | Stbu | Sthu | Stdu | Stdux) {
            self.set(i.ra(), ea);
        }
    }

    /// The destination register and the value of an integer instruction.
    fn integer(&mut self, op: Op, i: Insn) -> (usize, Value) {
        use Op::*;
        let (rt, ra, rb) = (i.rt(), i.ra(), i.rb());
        let arithmetic = |v| (rt, v);
        let logical = |v| (ra, v);
        match op {
            Addi => arithmetic(self.ea_d(i, i.si())),
            Addis => arithmetic(self.ea_d(i, i.si() << 16)),
            Mulli => {
                let a = self.get(ra);
                arithmetic(self.b.ins().imul_imm_s(a, i.si()))
            }
            Addic | AddicRc => {
                let (a, b) = (self.get(ra), self.int(i.si()));
                arithmetic(self.add_carry(a, b, None))
            }
            Subfic => {
                let (a, b) = (self.get(ra), self.int(i.si()));
                let ca = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, b, a);
                self.set(CA, ca);
                arithmetic(self.b.ins().isub(b, a))
            }
            Neg => {
                let a = self.get(ra);
                arithmetic(self.b.ins().ineg(a))
            }
            Addze => {
                let (a, c, zero) = (self.get(ra), self.get(CA), self.int(0));
                arithmetic(self.add_carry(a, zero, Some(c)))
            }
            Add | Subf | Addc | Subfc | Adde | Subfe | Mullw | Mulld | Mulhw | Mulhwu | Divw | Divwu | Divd | Divdu => {
                let (a, b) = (self.get(ra), self.get(rb));
                let v = match op {
                    Add => self.b.ins().iadd(a, b),
                    Subf => self.b.ins().isub(b, a),
                    Addc => self.add_carry(a, b, None),
                    Subfc => {
                        let ca = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, b, a);
                        self.set(CA, ca);
                        self.b.ins().isub(b, a)
                    }
                    Adde => {
                        let c = self.get(CA);
                        self.add_carry(a, b, Some(c))
                    }
                    Subfe => {
                        let (a, c) = (self.not(a), self.get(CA));
                        self.add_carry(a, b, Some(c))
                    }
                    Mulld => self.b.ins().imul(a, b),
                    Divd => self.divide(a, b, true),
                    Divdu => self.divide(a, b, false),
                    _ => {
                        let (a, b) = (self.b.ins().ireduce(I32, a), self.b.ins().ireduce(I32, b));
                        match op {
                            Divw | Divwu => {
                                let q = self.divide(a, b, op == Divw);
                                self.b.ins().uextend(I64, q)
                            }
                            Mulhwu => {
                                let (a, b) = (self.b.ins().uextend(I64, a), self.b.ins().uextend(I64, b));
                                let p = self.b.ins().imul(a, b);
                                self.b.ins().ushr_imm_s(p, 32)
                            }
                            _ => {
                                let (a, b) = (self.b.ins().sextend(I64, a), self.b.ins().sextend(I64, b));
                                let p = self.b.ins().imul(a, b);
                                if op == Mulhw { self.b.ins().ushr_imm_s(p, 32) } else { p }
                            }
                        }
                    }
                };
                arithmetic(v)
            }
            Ori | Oris | Xori | Xoris | Andi | Andis => {
                let s = self.get(rt);
                let k = if matches!(op, Oris | Xoris | Andis) { i.ui() << 16 } else { i.ui() } as i64;
                logical(match op {
                    Ori | Oris if k == 0 => s,
                    Ori | Oris => self.b.ins().bor_imm_s(s, k),
                    Xori | Xoris => self.b.ins().bxor_imm_s(s, k),
                    _ => self.b.ins().band_imm_s(s, k),
                })
            }
            And | Andc | Or | Orc | Xor | Nor | Nand | Eqv => {
                let (s, b) = (self.get(rt), self.get(rb));
                logical(match op {
                    And => self.b.ins().band(s, b),
                    Andc => self.b.ins().band_not(s, b),
                    Or if rt == rb => s,
                    Or => self.b.ins().bor(s, b),
                    Orc => self.b.ins().bor_not(s, b),
                    Xor => self.b.ins().bxor(s, b),
                    Nor => {
                        let v = self.b.ins().bor(s, b);
                        self.not(v)
                    }
                    Nand => {
                        let v = self.b.ins().band(s, b);
                        self.not(v)
                    }
                    _ => {
                        let v = self.b.ins().bxor(s, b);
                        self.not(v)
                    }
                })
            }
            Extsb | Extsh | Extsw => {
                let s = self.get(rt);
                let ty = [I8, I16, I32][(op == Extsh) as usize + 2 * (op == Extsw) as usize];
                let v = self.b.ins().ireduce(ty, s);
                logical(self.b.ins().sextend(I64, v))
            }
            Cntlzw => {
                let s = self.get(rt);
                let v = self.b.ins().ireduce(I32, s);
                let v = self.b.ins().clz(v);
                logical(self.b.ins().uextend(I64, v))
            }
            Cntlzd => {
                let s = self.get(rt);
                logical(self.b.ins().clz(s))
            }
            Slw | Srw | Sld | Srd => {
                let (s, n) = (self.get(rt), self.get(rb));
                logical(self.shift(op, s, n))
            }
            Srawi | Sraw => {
                let s = self.get(rt);
                let v = self.b.ins().ireduce(I32, s);
                let v = self.b.ins().sextend(I64, v);
                let n = if op == Srawi {
                    self.int(i.sh() as i64)
                } else {
                    let n = self.get(rb);
                    let n = self.b.ins().band_imm_s(n, 63);
                    let most = self.int(32);
                    self.b.ins().umin(n, most)
                };
                let r = self.b.ins().sshr(v, n);
                let back = self.b.ins().ishl(r, n);
                let lost = self.b.ins().icmp(IntCC::NotEqual, back, v);
                let negative = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, v, 0);
                let ca = self.b.ins().band(lost, negative);
                self.set(CA, ca);
                logical(r)
            }
            Sradi => {
                let s = self.get(rt);
                let r = self.b.ins().sshr_imm_s(s, i.sh6() as i64);
                let back = self.b.ins().ishl_imm_s(r, i.sh6() as i64);
                let lost = self.b.ins().icmp(IntCC::NotEqual, back, s);
                let negative = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, s, 0);
                let ca = self.b.ins().band(lost, negative);
                self.set(CA, ca);
                logical(r)
            }
            Rlwinm | Rlwnm | Rlwimi => {
                let s = self.get(rt);
                let w = self.b.ins().ireduce(I32, s);
                let w = if op == Rlwnm {
                    let n = self.get(rb);
                    let n = self.b.ins().band_imm_s(n, 31);
                    self.b.ins().rotl(w, n)
                } else {
                    self.b.ins().rotl_imm_s(w, i.sh() as i64)
                };
                let k = mask32(i.mb(), i.me());
                let mut v = self.b.ins().uextend(I64, w);
                if k >> 32 != 0 {
                    let high = self.b.ins().ishl_imm_s(v, 32);
                    v = self.b.ins().bor(v, high);
                }
                if k != 0xffff_ffff {
                    v = self.b.ins().band_imm_s(v, k as i64);
                }
                if op == Rlwimi {
                    let a = self.get(ra);
                    let a = self.b.ins().band_imm_s(a, !k as i64);
                    v = self.b.ins().bor(v, a);
                }
                logical(v)
            }
            Rldicl | Rldicr | Rldic | Rldimi => {
                let n = i.sh6();
                let k = match op {
                    Rldicl => mask64(i.mb6(), 63),
                    Rldicr => mask64(0, i.mb6()),
                    _ => mask64(i.mb6(), 63 - n),
                };
                let s = self.get(rt);
                let v = if n == 0 { s } else { self.b.ins().rotl_imm_s(s, n as i64) };
                let mut v = self.b.ins().band_imm_s(v, k as i64);
                if op == Rldimi {
                    let a = self.get(ra);
                    let a = self.b.ins().band_imm_s(a, !k as i64);
                    v = self.b.ins().bor(v, a);
                }
                logical(v)
            }
            _ => unreachable!("{} has effects but no translation", op.mnemonic()),
        }
    }

    fn float(&mut self, op: Op, i: Insn) {
        use Op::*;
        let (rt, ra, rb, rc) = (i.rt(), FPR + i.ra(), FPR + i.rb(), FPR + i.rc());
        let v = match op {
            Fcmpu => {
                let (a, b) = (self.get(ra), self.get(rb));
                for (n, cc) in [FloatCC::LessThan, FloatCC::GreaterThan, FloatCC::Equal, FloatCC::Unordered]
                    .into_iter()
                    .enumerate()
                {
                    let c = self.b.ins().fcmp(cc, a, b);
                    self.set(CR + i.crfd() * 4 + n, c);
                }
                return;
            }
            Fadd | Fadds | Fsub | Fsubs | Fdiv | Fdivs => {
                let (a, b) = (self.get(ra), self.get(rb));
                match op {
                    Fadd | Fadds => self.b.ins().fadd(a, b),
                    Fsub | Fsubs => self.b.ins().fsub(a, b),
                    _ => self.b.ins().fdiv(a, b),
                }
            }
            Fmul | Fmuls => {
                let (a, c) = (self.get(ra), self.get(rc));
                self.b.ins().fmul(a, c)
            }
            Fmadd | Fmadds | Fnmadds | Fmsub | Fmsubs | Fnmsubs => {
                let (a, b, c) = (self.get(ra), self.get(rb), self.get(rc));
                let b = if matches!(op, Fmsub | Fmsubs | Fnmsubs) { self.b.ins().fneg(b) } else { b };
                self.b.ins().fma(a, c, b)
            }
            Fsel => {
                let (a, b, c) = (self.get(ra), self.get(rb), self.get(rc));
                let zero = self.b.ins().f64const(0.0);
                let t = self.b.ins().fcmp(FloatCC::GreaterThanOrEqual, a, zero);
                self.b.ins().select(t, c, b)
            }
            _ => {
                let b = self.get(rb);
                match op {
                    Fsqrt | Fsqrts => self.b.ins().sqrt(b),
                    Frsp | Fmr => b,
                    Fneg => self.b.ins().fneg(b),
                    Fabs => self.b.ins().fabs(b),
                    Fcfid => {
                        let v = self.b.ins().bitcast(I64, LANES, b);
                        self.b.ins().fcvt_from_sint(F64, v)
                    }
                    Fctidz | Fctiwz => {
                        let ty = if op == Fctidz { I64 } else { I32 };
                        let v = self.b.ins().fcvt_to_sint_sat(ty, b);
                        let min = self.b.ins().iconst(ty, if ty == I32 { i32::MIN as u32 as i64 } else { i64::MIN });
                        let nan = self.b.ins().fcmp(FloatCC::Unordered, b, b);
                        let v = self.b.ins().select(nan, min, v);
                        let v = if ty == I32 { self.b.ins().uextend(I64, v) } else { v };
                        self.b.ins().bitcast(F64, LANES, v)
                    }
                    _ => unreachable!("{} has effects but no translation", op.mnemonic()),
                }
            }
        };
        let single = matches!(op, Fadds | Fsubs | Fdivs | Fmuls | Fmadds | Fmsubs | Fnmadds | Fnmsubs | Fsqrts | Frsp);
        let mut v = v;
        if single {
            v = self.b.ins().fdemote(F32, v);
            v = self.b.ins().fpromote(F64, v);
        }
        if matches!(op, Fnmadds | Fnmsubs) {
            v = self.b.ins().fneg(v);
        }
        self.set(FPR + rt, v);
    }

    /// Lanes are little-endian here, so guest word `n` is lane `3 - n` and guest byte `n` is lane `15 - n`.
    fn vector(&mut self, op: Op, i: Insn) {
        use Op::*;
        let (rt, ra, rb, rc) = (i.rt(), i.ra(), i.rb(), i.rc());
        let v = match op {
            Lvx | Lvewx => {
                let ea = self.ea_x(i);
                let at = self.host(ea, 16);
                let v = self.b.ins().load(I8X16, GUEST, at, 0);
                self.reverse(v)
            }
            Stvx => {
                let ea = self.ea_x(i);
                let at = self.host(ea, 16);
                let v = self.vec(rt, I8X16);
                let v = self.reverse(v);
                self.b.ins().store(GUEST, v, at, 0);
                return;
            }
            Stvewx => {
                let ea = self.ea_x(i);
                let at = self.host(ea, 4);
                // Bring the addressed word to lane 0: a variable byte shift.
                let v = self.vec(rt, I8X16);
                let n = self.b.ins().ireduce(I8, ea);
                let n = self.b.ins().band_imm_s(n, 12);
                let twelve = self.b.ins().iconst(I8, 12);
                let n = self.b.ins().isub(twelve, n);
                let n = self.b.ins().splat(I8X16, n);
                let k = self.bytes(std::array::from_fn(|l| (l & 3) as u8));
                let k = self.b.ins().iadd(k, n);
                let v = self.b.ins().x86_pshufb(v, k);
                let v = self.cast(I32X4, v);
                let v = self.b.ins().extractlane(v, 0);
                let v = self.b.ins().bswap(v);
                self.b.ins().store(GUEST, v, at, 0);
                return;
            }
            Lvsl | Lvsr => {
                let ea = self.ea_x(i);
                let n = self.b.ins().ireduce(I8, ea);
                let n = self.b.ins().band_imm_s(n, 15);
                let n = self.b.ins().splat(I8X16, n);
                if op == Lvsl {
                    let k = self.bytes(std::array::from_fn(|l| 15 - l as u8));
                    self.b.ins().iadd(k, n)
                } else {
                    let k = self.bytes(std::array::from_fn(|l| 31 - l as u8));
                    self.b.ins().isub(k, n)
                }
            }
            Vaddfp | Vsubfp | Vmaxfp | Vminfp => {
                let (a, b) = (self.vec(ra, F32X4), self.vec(rb, F32X4));
                match op {
                    Vaddfp => self.b.ins().fadd(a, b),
                    Vsubfp => self.b.ins().fsub(a, b),
                    _ => {
                        let max = op == Vmaxfp;
                        let cc = if max { FloatCC::GreaterThan } else { FloatCC::LessThan };
                        let first = self.b.ins().fcmp(cc, a, b);
                        let nan = self.b.ins().fcmp(FloatCC::Unordered, a, a);
                        let first = self.b.ins().bor(first, nan);
                        let same = self.b.ins().fcmp(FloatCC::Equal, a, b);
                        let (a, b) = (self.cast(I32X4, a), self.cast(I32X4, b));
                        let r = self.b.ins().bitselect(first, a, b);
                        // Equal operands can only differ in the sign of zero.
                        let e = if max { self.b.ins().band(a, b) } else { self.b.ins().bor(a, b) };
                        self.b.ins().bitselect(same, e, r)
                    }
                }
            }
            Vmaddfp | Vnmsubfp => {
                let (a, b, c) = (self.vec(ra, F32X4), self.vec(rb, F32X4), self.vec(rc, F32X4));
                if op == Vmaddfp {
                    self.b.ins().fma(a, c, b)
                } else {
                    let b = self.b.ins().fneg(b);
                    let v = self.b.ins().fma(a, c, b);
                    self.b.ins().fneg(v)
                }
            }
            Vrefp | Vrsqrtefp => {
                let b = self.vec(rb, F32X4);
                let b = if op == Vrefp { b } else { self.b.ins().sqrt(b) };
                let one = self.b.ins().f32const(1.0);
                let one = self.b.ins().splat(F32X4, one);
                self.b.ins().fdiv(one, b)
            }
            Vcfsx => {
                let b = self.vec(rb, I32X4);
                let v = self.b.ins().fcvt_from_sint(F32X4, b);
                if ra == 0 {
                    v
                } else {
                    let k = self.b.ins().f32const(1.0 / (1u64 << ra) as f32);
                    let k = self.b.ins().splat(F32X4, k);
                    self.b.ins().fmul(v, k)
                }
            }
            Vadduwm | Vsubuwm => {
                let (a, b) = (self.vec(ra, I32X4), self.vec(rb, I32X4));
                if op == Vadduwm { self.b.ins().iadd(a, b) } else { self.b.ins().isub(a, b) }
            }
            Vslw | Vsrw | Vrlw => {
                let (a, b) = (self.vec(ra, I32X4), self.vec(rb, I32X4));
                let mut v = a;
                for l in 0..4u8 {
                    let (x, n) = (self.b.ins().extractlane(a, l), self.b.ins().extractlane(b, l));
                    let n = self.b.ins().band_imm_s(n, 31);
                    let x = match op {
                        Vslw => self.b.ins().ishl(x, n),
                        Vsrw => self.b.ins().ushr(x, n),
                        _ => self.b.ins().rotl(x, n),
                    };
                    v = self.b.ins().insertlane(v, x, l);
                }
                v
            }
            Vand | Vandc | Vor | Vnor | Vxor => {
                let (a, b) = (self.vec(ra, I8X16), self.vec(rb, I8X16));
                match op {
                    Vand => self.b.ins().band(a, b),
                    Vandc => self.b.ins().band_not(a, b),
                    Vor if ra == rb => a,
                    Vor => self.b.ins().bor(a, b),
                    Vxor if ra == rb => self.bytes([0; 16]),
                    Vxor => self.b.ins().bxor(a, b),
                    _ => {
                        let v = self.b.ins().bor(a, b);
                        self.not(v)
                    }
                }
            }
            Vsel => {
                let (a, b, c) = (self.vec(ra, I8X16), self.vec(rb, I8X16), self.vec(rc, I8X16));
                self.b.ins().bitselect(c, b, a)
            }
            Vperm => {
                let (a, b, c) = (self.vec(ra, I8X16), self.vec(rb, I8X16), self.vec(rc, I8X16));
                let low = self.bytes([31; 16]);
                let c = self.b.ins().band(c, low);
                let flip = self.bytes([15; 16]);
                let n = self.b.ins().bxor(c, flip);
                let x = self.b.ins().x86_pshufb(a, n);
                if ra == rb {
                    x
                } else {
                    let y = self.b.ins().x86_pshufb(b, n);
                    let fifteen = self.bytes([15; 16]);
                    let second = self.b.ins().icmp(IntCC::SignedGreaterThan, c, fifteen);
                    self.b.ins().bitselect(second, y, x)
                }
            }
            Vsldoi => {
                let (a, b) = (self.vec(ra, I8X16), self.vec(rb, I8X16));
                let n = rc & 15;
                // Guest byte g of the result is byte g + n of a||b.
                self.shuffle(
                    a,
                    b,
                    std::array::from_fn(|l| {
                        let g = 15 - l + n;
                        if g < 16 { 15 - g as u8 } else { 16 + (31 - g) as u8 }
                    }),
                )
            }
            Vmrghw | Vmrglw | Vspltw | Vspltb => {
                let b = self.vec(rb, I8X16);
                let a = if matches!(op, Vmrghw | Vmrglw) { self.vec(ra, I8X16) } else { b };
                // Guest words of the result: (operand, word).
                let words: [(u8, u8); 4] = match op {
                    Vmrghw => [(0, 0), (1, 0), (0, 1), (1, 1)],
                    Vmrglw => [(0, 2), (1, 2), (0, 3), (1, 3)],
                    _ => [(0, (ra & 3) as u8); 4],
                };
                if op == Vspltb {
                    self.shuffle(b, b, [15 - (ra & 15) as u8; 16])
                } else {
                    self.shuffle(
                        a,
                        b,
                        std::array::from_fn(|l| {
                            let (operand, word) = words[3 - l / 4];
                            operand * 16 + (3 - word) * 4 + (l % 4) as u8
                        }),
                    )
                }
            }
            Vspltisw => {
                let v = (ra as i32) << 27 >> 27;
                self.bytes(std::array::from_fn(|l| v.to_le_bytes()[l % 4]))
            }
            Vcmpequw | Vcmpeqfp | Vcmpgefp | Vcmpgtfp => {
                let m = if op == Vcmpequw {
                    let (a, b) = (self.vec(ra, I32X4), self.vec(rb, I32X4));
                    self.b.ins().icmp(IntCC::Equal, a, b)
                } else {
                    let (a, b) = (self.vec(ra, F32X4), self.vec(rb, F32X4));
                    let cc = match op {
                        Vcmpeqfp => FloatCC::Equal,
                        Vcmpgefp => FloatCC::GreaterThanOrEqual,
                        _ => FloatCC::GreaterThan,
                    };
                    self.b.ins().fcmp(cc, a, b)
                };
                if i.vrecord() {
                    let all = self.b.ins().vall_true(m);
                    let any = self.b.ins().vany_true(m);
                    let none = self.b.ins().icmp_imm_s(IntCC::Equal, any, 0);
                    let zero = self.b.ins().iconst(I8, 0);
                    for (n, v) in [all, zero, none, zero].into_iter().enumerate() {
                        self.set(CR + 24 + n, v);
                    }
                }
                m
            }
            _ => unreachable!("{} has effects but no translation", op.mnemonic()),
        };
        self.set_vec(rt, v);
    }
}
