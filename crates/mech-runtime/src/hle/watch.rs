//! Stands between the game and the modules of the firmware, when `MECH_FIRMWARE` has them run. `MECH_COMPARE=1` calls our own
//! function after theirs where that is possible, and tells where the two differ.
//!
//! `MECH_WATCH=file` lists the calls, with what they answered and which memory near their arguments changed. For writing
//! our own functions.

use super::Call;
use super::spurs::{self, Own};
use crate::{mem, thread};
use mech_elf::Import;
use std::io::Write;
use std::sync::{Mutex, OnceLock};

struct Joined {
    name: String,
    /// The firmware's function.
    descriptor: u32,
    /// Ours, to compare.
    own: Option<&'static Own>,
}
static JOINED: OnceLock<(u32, Vec<Joined>)> = OnceLock::new();
static FILE: Mutex<Option<std::io::BufWriter<std::fs::File>>> = Mutex::new(None);
/// How much is compared behind each address.
const NEAR: u32 = 0x200;
const ARGUMENTS: usize = 16;

pub fn install(joined: Vec<(Import, u32)>) {
    if joined.is_empty() {
        return;
    }
    let mut watching = false;
    if let Some(path) = std::env::var_os("MECH_WATCH") {
        match std::fs::File::create(&path) {
            Ok(f) => {
                *FILE.lock().unwrap() = Some(std::io::BufWriter::new(f));
                watching = true;
            }
            Err(e) => eprintln!("MECH_WATCH: {e}"),
        }
    }
    if !watching && !spurs::compares() {
        return;
    }
    let block = mem::system(joined.len() as u32 * 8);
    let mut all = Vec::new();
    for (n, (import, descriptor)) in joined.into_iter().enumerate() {
        let own = spurs::function(&import).filter(|o| spurs::compares() && o.pure);
        if own.is_some() || watching {
            let at = block + n as u32 * 8;
            mem::w32(at, at);
            mem::w32(import.slot, at);
        }
        all.push(Joined { name: super::label(&import), descriptor, own });
    }
    assert!(JOINED.set((block, all)).is_ok());
}

/// The memory near the arguments that point to some.
struct Areas(Vec<(u32, Vec<u8>)>);
impl Areas {
    fn of(args: &[u64]) -> Areas {
        let mut at: Vec<u32> = args.iter().map(|a| *a as u32 & !15).filter(|a| *a >= 0x1_0000).collect();
        at.retain(|a| mem::is_mapped(*a, NEAR));
        at.dedup();
        Areas(at.into_iter().map(|a| (a, mem::bytes(a, NEAR).to_vec())).collect())
    }
    fn restore(&self) {
        // Those that overlap hold the same.
        for (at, bytes) in &self.0 {
            mem::bytes(*at, NEAR).copy_from_slice(bytes);
        }
    }
    /// A line for each quadword that is different from the one in the other.
    fn differences(&self, after: &Areas, floor: u32) -> String {
        let mut text = String::new();
        for ((at, before), (_, after)) in self.0.iter().zip(&after.0) {
            for o in (0..NEAR as usize).step_by(16).filter(|o| before[*o..o + 16] != after[*o..o + 16]) {
                // What a function left on its own part of the stack does not count.
                if (floor.saturating_sub(0x1000)..floor).contains(&(at + o as u32)) {
                    continue;
                }
                let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
                let line = format!("    {at:x}+{o:x} {} > {}\n", hex(&before[o..o + 16]), hex(&after[o..o + 16]));
                text.push_str(&line);
            }
        }
        text
    }
    fn again(&self) -> Areas {
        Areas(self.0.iter().map(|(at, _)| (*at, mem::bytes(*at, NEAR).to_vec())).collect())
    }
}

/// Runs the function that belongs to this address, if there is one.
pub fn call(c: &mut Call, target: u32) -> Option<u64> {
    let (block, all) = JOINED.get()?;
    let f = all.get(target.checked_sub(*block)? as usize / 8)?;
    let watching = FILE.lock().unwrap().is_some();
    let args: [u64; ARGUMENTS] = std::array::from_fn(|n| c.long(n));
    let (begin, areas) = (thread::since_boot(), Areas::of(&args[..8]));
    let floor = c.cpu.gpr[1] as u32;
    let mut r = c.guest_with(f.descriptor, &args);
    if let Some(own) = f.own {
        let theirs = areas.again();
        areas.restore();
        c.cpu.gpr[3..11].copy_from_slice(&args[..8]);
        let ours = (own.run)(c);
        let differences = theirs.differences(&areas.again(), floor);
        if ours as u32 != r as u32 || !differences.is_empty() {
            eprintln!("{}({args:x?}): {:x}, but ours {:x}\n{differences}", f.name, r as u32, ours as u32);
        }
        r = ours;
    }
    if watching {
        let took = thread::since_boot() - begin;
        let id = thread::try_current().map_or(0, |t| t.id);
        let list: Vec<_> = args.iter().map(|a| format!("{a:x}")).collect();
        let text = format!(
            "{:.6} {id:x} {}({}) = {:x} after {:.1} us\n{}",
            begin.as_secs_f64(),
            f.name,
            list.join(", "),
            r as u32,
            took.as_secs_f64() * 1e6,
            areas.differences(&areas.again(), 0)
        );
        if let Some(f) = &mut *FILE.lock().unwrap() {
            let _ = f.write_all(text.as_bytes()).and_then(|()| f.flush());
        }
    }
    Some(r)
}
