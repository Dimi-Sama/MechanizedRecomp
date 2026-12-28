//! Imported functions, written for the host. One that is not written stops the program and says its name.

mod audio;
pub mod choose;
mod fs;
mod game;
pub mod gcm;
pub mod io;
mod net;
pub mod osk;
mod picture;
mod rtc;
mod sail;
mod save;
mod spurs;
mod sysprx;
mod system;
pub mod sysutil;
mod trophy;
mod watch;

pub use rtc::{ZONE, now_text};
pub use watch::install as join;

use crate::lv2::{self, R};
use crate::{mem, stop, thread};
use mech_elf::Import;
use mech_ppu::interp::Cpu;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// The arguments and registers of a call from the guest.
pub struct Call<'a> {
    pub cpu: &'a mut Cpu,
}
impl Call<'_> {
    pub fn long(&self, n: usize) -> u64 {
        if n < 8 { self.cpu.gpr[3 + n] } else { mem::r64(self.cpu.gpr[1] as u32 + 0x30 + 8 * n as u32) }
    }
    pub fn arg(&self, n: usize) -> u32 {
        self.long(n) as u32
    }
    pub fn int(&self, n: usize) -> i32 {
        self.long(n) as i32
    }
    pub fn text(&self, n: usize) -> String {
        mem::cstr(self.arg(n))
    }
    /// Calls back into the guest.
    pub fn guest(&mut self, descriptor: u32, args: &[u64]) -> u64 {
        thread::call(self.cpu, descriptor, args)
    }
    /// The same with more than eight arguments.
    pub fn guest_with(&mut self, descriptor: u32, args: &[u64]) -> u64 {
        // Those behind the eighth are on the stack, and `thread::call` makes a new frame.
        let frame = self.cpu.gpr[1] as u32 - 0x100;
        for (n, a) in args.iter().enumerate().skip(8) {
            mem::w64(frame + 0x30 + 8 * n as u32, *a);
        }
        self.guest(descriptor, &args[..args.len().min(8)])
    }
}

pub type Hle = fn(&mut Call) -> u64;
/// (name, function) pairs of one library.
pub type Library = &'static [(&'static str, Hle)];

/// Turns the usual "nothing or an error code" into a result register.
pub fn done(r: R) -> u64 {
    lv2::status(r)
}

struct Entry {
    import: Import,
    run: Option<Hle>,
}
static ENTRIES: OnceLock<Vec<Entry>> = OnceLock::new();
/// Guest address of the first import's descriptor; they are 8 bytes apart, and each one's code address is its own.
static DESCRIPTORS: OnceLock<u32> = OnceLock::new();

const LIBRARIES: &[(&str, Library)] = &[
    ("sysPrxForUser", sysprx::LIBRARY),
    ("sys_fs", fs::LIBRARY),
    ("cellSysutil", sysutil::LIBRARY),
    ("cellGame", game::LIBRARY),
    ("cellGcmSys", gcm::LIBRARY),
    ("sys_io", io::LIBRARY),
    ("cellAudio", audio::LIBRARY),
    ("cellNetCtl", net::NETCTL),
    ("sys_net", net::NET),
    ("sceNp", net::NP),
    ("sceNp2", net::NP2),
    ("sceNpCommerce2", net::COMMERCE),
    ("cellSsl", net::SSL),
    ("cellHttp", net::HTTP),
    ("cellUserInfo", net::USER),
    ("cellSysmodule", system::SYSMODULE),
    ("sceNpTrophy", trophy::LIBRARY),
    ("cellRtc", rtc::LIBRARY),
    ("cellPngEnc", picture::ENCODER),
    ("cellPngDec", picture::DECODER),
    ("cellSail", sail::LIBRARY),
    ("cellPamf", sail::PAMF),
    ("cellLibprof", system::LIBPROF),
    ("cellFiber", system::FIBER),
];

/// Fills the slots of all imports. Returns how many have a function behind them.
pub fn install(imports: Vec<Import>) -> usize {
    let known: HashMap<(&str, u32), Hle> = LIBRARIES
        .iter()
        .flat_map(|(l, f)| f.iter().map(move |(name, f)| ((*l, mech_elf::nid::hash(name)), *f)))
        .collect();
    let block = mem::system(imports.len() as u32 * 8);
    let entries: Vec<_> = imports
        .into_iter()
        .enumerate()
        .map(|(n, import)| {
            let at = block + n as u32 * 8;
            mem::w32(at, at);
            mem::w32(import.slot, at);
            let run = known.get(&(import.module.as_str(), import.nid)).copied();
            Entry { run: run.or_else(|| spurs::function(&import).map(|f| f.run)), import }
        })
        .collect();
    let n = entries.iter().filter(|e| e.run.is_some()).count();
    if std::env::var_os("MECH_MISSING").is_some() {
        for e in entries.iter().filter(|e| e.run.is_none()) {
            eprintln!("missing: {} {}", e.import.module, label(&e.import));
        }
    }
    assert!(ENTRIES.set(entries).is_ok() && DESCRIPTORS.set(block).is_ok());
    n
}
/// Functions of ours that the guest gets a pointer to without importing them.
static OWN: Mutex<Vec<(u32, &'static str, Hle)>> = Mutex::new(Vec::new());
pub fn own_descriptor(name: &'static str, f: Hle) -> u32 {
    let at = mem::system(16);
    mem::w32(at, at);
    OWN.lock().unwrap().push((at, name, f));
    at
}
/// Runs what a jump to an address outside the compiled code means. False if it means nothing.
pub fn jump(cpu: &mut Cpu, target: u32) -> bool {
    if let Some(n) = import_at(target) {
        call(cpu, n);
        return true;
    }
    if let Some(r) = watch::call(&mut Call { cpu }, target) {
        cpu.gpr[3] = r;
        return true;
    }
    let own = OWN.lock().unwrap().iter().find(|o| o.0 == target).copied();
    let Some((_, _, f)) = own else { return false };
    let mut c = Call { cpu };
    let r = f(&mut c);
    c.cpu.gpr[3] = r;
    true
}
/// The import whose descriptor names this address as its code.
pub fn import_at(addr: u32) -> Option<usize> {
    let n = addr.checked_sub(*DESCRIPTORS.get()?)? as usize / 8;
    (n < ENTRIES.get()?.len()).then_some(n)
}

const SYSCALL: u32 = 1 << 31;

fn tracing() -> bool {
    static T: OnceLock<bool> = OnceLock::new();
    *T.get_or_init(|| std::env::var_os("MECH_TRACE").is_some())
}
fn note(what: u32, args: [u64; 5]) {
    thread::log(what, args);
    if tracing() {
        let id = thread::try_current().map_or(0, |t| t.id);
        let text = line(id, what, &args);
        // `MECH_TRACE=name` says where calls with that in their line come from; `MECH_TRACE=1` only lists calls.
        let want = std::env::var("MECH_TRACE").unwrap_or_default();
        if want != "1" && text.contains(&want) {
            let b: Vec<_> = crate::fault::backtrace().iter().map(|a| format!("{a:x}")).collect();
            eprintln!("{:9.4} {text} from {}", thread::since_boot().as_secs_f64(), b.join(" "));
        } else if want == "1" {
            eprintln!("{:9.4} {text}", thread::since_boot().as_secs_f64());
        }
    }
}
/// The name of a logged call.
pub fn name(what: u32) -> String {
    if what & SYSCALL != 0 {
        format!("system call {}", what & !SYSCALL)
    } else {
        label(&ENTRIES.get().unwrap()[what as usize].import)
    }
}
fn line(id: u32, what: u32, args: &[u64; 5]) -> String {
    let name = name(what);
    let args: Vec<_> = args.iter().map(|a| format!("{a:x}")).collect();
    format!("{id:x} {name}({})", args.join(", "))
}
pub fn note_syscall(n: u32, a: &[u64; 8]) {
    note(SYSCALL | n, a[..5].try_into().unwrap());
}
/// The last calls of every thread, and where the threads that are in one came from. The calling thread is last.
pub fn describe() {
    let own = thread::try_current().map(|t| t.id);
    let mut all = thread::all();
    all.sort_by_key(|t| (Some(t.id) == own, t.id));
    for t in all {
        let lines = t.log.lines();
        let state = if t.log.inside() { "in the last of these calls" } else { "running guest code" };
        eprintln!(
            "thread {:x} {:?}, priority {}, {state}:",
            t.id,
            t.name,
            t.priority.load(std::sync::atomic::Ordering::Relaxed)
        );
        let few = if Some(t.id) == own { 16 } else { 3 };
        for (what, args) in &lines[lines.len().saturating_sub(few)..] {
            eprintln!("  {}", line(t.id, *what, args));
        }
        let (sp, lr) = t.log.place();
        let b: Vec<_> = crate::fault::walk(sp, lr).iter().map(|a| format!("{a:x}")).collect();
        eprintln!("  from {}", b.join(" "));
    }
    crate::spu::describe();
}
fn label(i: &Import) -> String {
    i.name.map_or_else(|| format!("{}:{:#010x}", i.module, i.nid), str::to_string)
}

pub fn call(cpu: &mut Cpu, n: usize) {
    let e = &ENTRIES.get().unwrap()[n];
    note(n as u32, std::array::from_fn(|i| cpu.gpr[3 + i]));
    let Some(run) = e.run else {
        stop(&format!("{} ({}) is not implemented", label(&e.import), e.import.module));
    };
    let mut call = Call { cpu };
    let r = run(&mut call);
    call.cpu.gpr[3] = r;
}

/// Says once that something is only partly there.
#[macro_export]
macro_rules! once {
    ($($t:tt)*) => {{
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| eprintln!("note: {}", format!($($t)*)));
    }};
}
