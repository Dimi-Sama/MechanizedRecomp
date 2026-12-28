//! Compiles all functions side by side and joins them into one block.

use crate::needs::Needs;
use crate::translate::{self, Compiled, ENTER, Translator};
use anyhow::{Result, ensure};
use cranelift_codegen::isa::OwnedTargetIsa;
use cranelift_codegen::settings::{self, Configurable};
use mech_analysis::functions::Code;
use mech_analysis::{Analysis, Function};
use mech_elf::Elf;
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub functions: usize,
    /// Every instruction of these became native code or an explicit call into the runtime.
    pub compiled: usize,
    pub guest_instructions: usize,
    /// Instructions left to the interpreter, by mnemonic.
    pub interpreted: BTreeMap<&'static str, usize>,
    /// Functions that were not compiled, by reason.
    pub failed: BTreeMap<String, usize>,
    pub code_bytes: usize,
}

#[derive(Clone)]
pub struct Image {
    pub code: Vec<u8>,
    pub enter: u32,
    pub dispatch: Vec<u32>,
    pub dispatch_base: u32,
    pub stats: Stats,
}

/// The oldest CPU the code runs on: Zen 2 has all of these, and so has the Steam Deck. AVX-512 is never used.
const FEATURES: [&str; 11] = [
    "has_sse3",
    "has_ssse3",
    "has_sse41",
    "has_sse42",
    "has_popcnt",
    "has_avx",
    "has_avx2",
    "has_fma",
    "has_bmi1",
    "has_bmi2",
    "has_lzcnt",
];

pub fn target(optimize: bool) -> Result<OwnedTargetIsa> {
    let mut flags = settings::builder();
    flags.set("opt_level", if optimize { "speed" } else { "none" })?;
    flags.set("enable_verifier", if cfg!(debug_assertions) { "true" } else { "false" })?;
    flags.set("enable_probestack", "true")?;
    flags.set("probestack_strategy", "inline")?;
    flags.set("unwind_info", "false")?;
    // Cranelift needs them for guaranteed tail calls.
    flags.set("preserve_frame_pointers", "true")?;
    let mut isa = cranelift_codegen::isa::lookup(target_lexicon::Triple::host())?;
    for f in FEATURES {
        isa.enable(f)?;
    }
    Ok(isa.finish(settings::Flags::new(flags))?)
}

/// Compiles the functions `select` accepts, or all of them.
pub fn compile(elf: &Elf, analysis: &Analysis, optimize: bool, select: impl Fn(u32) -> bool + Sync) -> Result<Image> {
    let list: Vec<_> = analysis.functions.values().filter(|f| select(f.start)).collect();
    let code = Code::new(elf);
    let mut needs = Needs::new(analysis, &code);
    needs.spoil = spoil();
    compile_functions(&code, &list, optimize, Some(&needs))
}

/// `MECH_SPOIL=1` plays with nonsense in all registers that are said to have no meaning, to see whether that is true.
pub fn spoil() -> bool {
    std::env::var_os("MECH_SPOIL").is_some()
}

/// How many functions of [`compile_functions`] are done, and of how many, for whoever shows it.
pub static PROGRESS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// With `needs`, only registers that something may read again are kept up to date in the shared state.
pub fn compile_functions(code: &Code, list: &[&Function], optimize: bool, needs: Option<&Needs>) -> Result<Image> {
    let isa = target(optimize)?;
    let (base, end) = code.span();
    PROGRESS[0].store(0, Relaxed);
    PROGRESS[1].store(list.len() as u32, Relaxed);
    let one = |t: &mut Translator, f: &&Function| {
        let r = t.function(f, code, needs);
        PROGRESS[0].fetch_add(1, Relaxed);
        r
    };
    let results: Vec<Result<Compiled, String>> = list.par_iter().map_init(|| Translator::new(&*isa), one).collect();

    let mut stats = Stats { functions: list.len(), ..Default::default() };
    let mut out: Vec<u8> = Vec::new();
    let mut dispatch = vec![0u32; ((end - base) / 4) as usize];
    let mut relocations = Vec::new();
    let mut place = |c: &Compiled, out: &mut Vec<u8>| {
        out.resize(out.len().next_multiple_of(16), 0xcc);
        let at = out.len();
        out.extend(&c.code);
        relocations.extend(c.relocations.iter().map(|r| (at + r.at as usize, r.target, r.addend)));
        at as u32
    };
    // The entry stub comes first, so offset 0 is never a function and can mean "none" in the dispatch table.
    let enter = place(&translate::enter_stub(&*isa)?, &mut out);
    let mut stubs = BTreeMap::new();
    for (f, r) in list.iter().zip(&results) {
        match r {
            Ok(c) => {
                stats.compiled += 1;
                stats.guest_instructions += f.instructions();
                for (op, n) in &c.interpreted {
                    *stats.interpreted.entry(op).or_default() += n;
                }
                dispatch[((f.start - base) / 4) as usize] = place(c, &mut out);
            }
            Err(e) => *stats.failed.entry(e.clone()).or_default() += 1,
        }
    }
    // Direct calls to something that was not compiled go to a stub that asks the runtime.
    let missing: std::collections::BTreeSet<u32> = results
        .iter()
        .flatten()
        .flat_map(|c| c.relocations.iter().map(|r| r.target))
        .filter(|t| dispatch.get((t.wrapping_sub(base) / 4) as usize).is_none_or(|d| *d == 0))
        .collect();
    for t in missing {
        stubs.insert(t, place(&translate::missing_stub(&*isa, t)?, &mut out));
    }
    ensure!(out.len() < i32::MAX as usize, "more code than a near call can span");
    for (at, target, addend) in relocations {
        debug_assert_ne!(target, ENTER);
        let to = match stubs.get(&target) {
            Some(s) => *s,
            None => dispatch[((target - base) / 4) as usize],
        };
        let v = to as i64 + addend - at as i64;
        out[at..at + 4].copy_from_slice(&i32::try_from(v)?.to_le_bytes());
    }
    stats.code_bytes = out.len();
    Ok(Image { code: out, enter, dispatch, dispatch_base: base, stats })
}
