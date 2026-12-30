//! Our own versions of the console's SPU task system, which come from two firmware modules otherwise.
//!
//! The game's own programs on the SPUs work directly with the structures of event flags and queues, so their layout is the
//! console's. It was found out by watching what the module changes ([`super::watch`]).
//!
//! `MECH_FIRMWARE` runs the firmware's modules instead.

use super::Call;
use crate::spu::{jobs, kernel, kernel::system};
use crate::{lv2, mem, stop, thread};
use mech_elf::nid;
use std::sync::OnceLock;

type Function = fn(&mut Call) -> u64;
pub struct Own {
    pub name: &'static str,
    pub run: Function,
    /// Changes nothing but memory near its arguments, so it may run twice, and next to the firmware's others.
    pub pure: bool,
}
impl Own {
    /// What programs find it by. Of some only that is known.
    pub fn nid(&self) -> u32 {
        match self.name.strip_prefix("0x") {
            Some(n) => u32::from_str_radix(n, 16).unwrap(),
            None => nid::hash(self.name),
        }
    }
}
const fn pure(name: &'static str, run: Function) -> Own {
    Own { name, run, pure: true }
}
const fn once(name: &'static str, run: Function) -> Own {
    Own { name, run, pure: false }
}
pub const FUNCTIONS: &[Own] = &[
    pure("_cellSpursAttributeInitialize", attribute),
    pure("cellSpursAttributeSetNamePrefix", attribute_name),
    pure("_cellSpursTasksetAttributeInitialize", taskset_attribute),
    pure("cellSpursTasksetAttributeSetName", taskset_attribute_name),
    pure("cellSpursTasksetAttributeSetTasksetSize", taskset_attribute_size),
    pure("_cellSpursTaskAttributeInitialize", task_attribute),
    pure("cellSpursTaskAttributeSetExitCodeContainer", task_attribute_exit_code),
    pure("cellSpursTaskExitCodeInitialize", exit_code),
    pure("cellSpursJobQueueAttributeInitialize", job_queue_attribute),
    pure("cellSpursJobQueueAttributeSetSubmitWithEntryLock", job_queue_attribute_lock),
    pure("_cellSpursEventFlagInitialize", flag_initialize),
    once("cellSpursInitialize", instance_initialize),
    once("cellSpursInitializeWithAttribute", instance_initialize_with_attribute),
    once("cellSpursFinalize", instance_finalize),
    once("cellSpursAttachLv2EventQueue", instance_attach),
    once("cellSpursDetachLv2EventQueue", instance_detach),
    once("cellSpursEventFlagClear", flag_clear),
    once("cellSpursEventFlagAttachLv2EventQueue", flag_attach),
    once("cellSpursEventFlagDetachLv2EventQueue", flag_detach),
    once("cellSpursEventFlagSet", flag_set),
    once("cellSpursEventFlagWait", flag_wait),
    once("cellSpursCreateTasksetWithAttribute", taskset_create),
    once("cellSpursShutdownTaskset", |c| shut_down(c.arg(0), TASKSET_OWNER)),
    once("cellSpursJoinTaskset", |c| join(c.arg(0), TASKSET_OWNER)),
    once("cellSpursCreateTask", task_create),
    once("cellSpursCreateTaskWithAttribute", task_create_with_attribute),
    pure("_cellSpursJobChainAttributeInitialize", chain_attribute),
    once("cellSpursCreateJobChainWithAttribute", chain_create),
    once("cellSpursRunJobChain", chain_run),
    once("cellSpursShutdownJobChain", |c| shut_down(c.arg(0), CHAIN_OWNER)),
    once("cellSpursJoinJobChain", |c| join(c.arg(0), CHAIN_OWNER)),
    pure("cellSpursJobGuardInitialize", guard_initialize),
    once("cellSpursJobGuardNotify", guard_notify),
    once("_cellSpursCreateJobQueue", |c| job_queue_create(c, false)),
    once("0x983be7fc", |c| job_queue_create(c, true)),
    once("cellSpursShutdownJobQueue", |c| shut_down(c.arg(0), QUEUE_OWNER)),
    once("cellSpursJoinJobQueue", |c| join(c.arg(0), QUEUE_OWNER)),
    once("cellSpursJobQueuePort2Create", port_create),
    once("0xf5de6363", port_create_with_descriptions),
    once("cellSpursJobQueuePort2Destroy", port_destroy),
    once("_cellSpursJobQueuePort2PushJobListBody", push_list),
    once("_cellSpursJobQueuePort2CopyPushJobBody", push_copy),
    once("cellSpursJobQueuePort2Sync", port_sync),
    pure("_cellSpursLFQueueInitialize", queue_initialize),
    once("cellSpursLFQueueAttachLv2EventQueue", queue_attach),
    once("cellSpursLFQueueDetachLv2EventQueue", queue_detach),
    once("_cellSpursLFQueuePushBody", queue_push),
    pure("cellSyncLFQueueGetDirection", queue_direction),
];

/// Ours for something that the game imports.
pub fn function(i: &mech_elf::Import) -> Option<&'static Own> {
    let ours = i.module.starts_with("cellSpurs") || i.module.starts_with("cellSync");
    FUNCTIONS.iter().find(|f| ours && f.nid() == i.nid)
}
pub fn compares() -> bool {
    static COMPARES: OnceLock<bool> = OnceLock::new();
    *COMPARES.get_or_init(|| std::env::var_os("MECH_COMPARE").is_some())
}

mod error {
    pub const AGAIN: u32 = 0x8041_0901;
    pub const JOB_AGAIN: u32 = 0x8041_0a01;
    pub const JOB_BUSY: u32 = 0x8041_0a0a;
    pub const SRCH: u32 = 0x8041_0905;
    pub const BUSY: u32 = 0x8041_090a;
    pub const INVAL: u32 = 0x8041_0902;
    pub const PERM: u32 = 0x8041_0909;
    pub const STAT: u32 = 0x8041_090f;
    pub const ALIGN: u32 = 0x8041_0910;
    pub const NULL: u32 = 0x8041_0911;
}
/// Returns with an error for addresses that are 0 or not a multiple of the alignment.
macro_rules! check {
    ($at:expr) => {
        if $at == 0 {
            return error::NULL as u64;
        }
    };
    ($at:expr, $align:expr) => {
        check!($at);
        if !u32::is_multiple_of($at, $align) {
            return error::ALIGN as u64;
        }
    };
}

fn unknown(what: &str) -> ! {
    stop(&format!("our own SPURS functions do not know {what} yet"))
}
fn clear(at: u32, size: u32) {
    mem::bytes(at, size).fill(0);
}
fn r16(b: &[u8; 128], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}
fn w16(b: &mut [u8; 128], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_be_bytes());
}

// Attributes --------------------------------------------------------------------------------------------------------

/// (attributes, revision, SDK version, SPUs, their priority, priority of the helper, whether SPUs leave without work)
fn attribute(c: &mut Call) -> u64 {
    let at = c.arg(0);
    check!(at, 8);
    clear(at, 0x200);
    for n in 0..5 {
        mem::w32(at + n * 4, c.arg(1 + n as usize));
    }
    mem::w8(at + 0x14, c.arg(6) as u8);
    0
}
/// (attributes, text, length)
fn attribute_name(c: &mut Call) -> u64 {
    let (at, text, length) = (c.arg(0), c.arg(1), c.arg(2));
    check!(at, 8);
    check!(text);
    if length > 15 {
        return error::INVAL as u64;
    }
    let text = mem::bytes(text, length).to_vec();
    mem::bytes(at + 0x15, length).copy_from_slice(&text);
    mem::w32(at + 0x24, length);
    0
}
/// (attributes, revision, SDK version, argument, eight priorities, most SPUs)
fn taskset_attribute(c: &mut Call) -> u64 {
    let (at, priorities) = (c.arg(0), c.arg(4));
    check!(at, 8);
    check!(priorities);
    let priorities = mem::r64(priorities);
    clear(at, 0x200);
    mem::w32(at, c.arg(1));
    mem::w32(at + 4, c.arg(2));
    mem::w64(at + 8, c.long(3));
    mem::w64(at + 0x10, priorities);
    mem::w32(at + 0x18, c.arg(5));
    mem::w32(at + 0x20, 0x1900);
    0
}
fn taskset_attribute_name(c: &mut Call) -> u64 {
    check!(c.arg(0), 8);
    check!(c.arg(1));
    mem::w32(c.arg(0) + 0x1c, c.arg(1));
    0
}
fn taskset_attribute_size(c: &mut Call) -> u64 {
    check!(c.arg(0), 8);
    mem::w32(c.arg(0) + 0x20, c.arg(1));
    0
}
/// (attributes, revision, SDK version, program, where to save the local store, 16 bytes of argument)
fn task_attribute(c: &mut Call) -> u64 {
    let (at, save, argument) = (c.arg(0), c.arg(4), c.arg(5));
    check!(at, 16);
    if save != 0 {
        unknown("tasks with attributes that save their local store");
    }
    let argument = if argument == 0 { [0; 2] } else { [mem::r64(argument), mem::r64(argument + 8)] };
    clear(at, 0x100);
    mem::w32(at, c.arg(1));
    mem::w32(at + 4, c.arg(2));
    mem::w64(at + 8, c.arg(3) as u64);
    mem::w64(at + 0x30, argument[0]);
    mem::w64(at + 0x38, argument[1]);
    0
}
fn task_attribute_exit_code(c: &mut Call) -> u64 {
    check!(c.arg(0), 16);
    check!(c.arg(1), 128);
    mem::w64(c.arg(0) + 0x40, c.arg(1) as u64);
    0
}
fn exit_code(c: &mut Call) -> u64 {
    check!(c.arg(0), 128);
    clear(c.arg(0), 128);
    0
}
fn job_queue_attribute(c: &mut Call) -> u64 {
    let at = c.arg(0);
    mem::w32(at + 4, 4);
    mem::w32(at + 8, 0x100);
    mem::w32(at + 0xc, 0);
    mem::w32(at + 0x10, 0xff);
    0
}
fn job_queue_attribute_lock(c: &mut Call) -> u64 {
    mem::w8(c.arg(0) + 0xc, c.arg(1) as u8);
    0
}

// Instances ---------------------------------------------------------------------------------------------------------

/// (instance, SPUs, their priority, priority of the helper, whether SPUs leave without work)
fn instance_initialize(c: &mut Call) -> u64 {
    initialize(c.arg(0), c.arg(1), "")
}
/// (instance, attributes)
fn instance_initialize_with_attribute(c: &mut Call) -> u64 {
    let at = c.arg(1);
    check!(at, 8);
    let name = String::from_utf8_lossy(mem::bytes(at + 0x15, mem::r32(at + 0x24).min(15))).into_owned();
    initialize(c.arg(0), mem::r32(at + 8), &name)
}
/// Starts the SPUs. There is no thread that looks after them, and they stay when there is nothing to do: that costs the
/// host nothing.
fn initialize(at: u32, spus: u32, name: &str) -> u64 {
    check!(at, 128);
    if !(1..=8).contains(&spus) {
        return error::INVAL as u64;
    }
    clear(at, 0x1000);
    mem::w32(at + 0x6c, !0);
    mem::w32(at + 0x74, spus << 8 | 0xff);
    mem::w32(at + 0xb0, 0xffff);
    let name = format!("{name}CellSpursKernel");
    match crate::spu::start_kernel(&name, spus, at) {
        Ok(group) => {
            mem::w32(at + system::GROUP, group);
            0
        }
        Err(e) => e as u64,
    }
}
fn instance_finalize(c: &mut Call) -> u64 {
    check!(c.arg(0), 128);
    let states = mem::bytes(c.arg(0) + system::STATES, kernel::MOST_WORKLOADS);
    if states.iter().any(|s| *s != system::FREE) {
        return error::STAT as u64;
    }
    super::done(crate::spu::end_kernel(mem::r32(c.arg(0) + system::GROUP)))
}
/// (instance, queue, port, whether the port may be any free one)
fn instance_attach(c: &mut Call) -> u64 {
    let (at, port) = (c.arg(0), c.arg(2));
    check!(at, 128);
    check!(port);
    let allowed = if c.arg(3) & 0xff != 0 { !0xffff } else { 1 << (mem::r8(port) & 63) };
    match crate::spu::connect_group(mem::r32(at + system::GROUP), c.arg(1), allowed) {
        Ok(got) => {
            mem::w8(port, got);
            0
        }
        Err(e) => e as u64,
    }
}
fn instance_detach(c: &mut Call) -> u64 {
    check!(c.arg(0), 128);
    super::done(crate::spu::disconnect_group(mem::r32(c.arg(0) + system::GROUP), c.arg(1) as u8))
}

/// How a kind of workload keeps where it belongs to.
struct Owner {
    kind: u32,
    /// Where the address of its instance is, and its number there. Queues have both in one word.
    instance: u32,
    number: u32,
}
const TASKSET_OWNER: Owner = Owner { kind: kernel::TASKS, instance: 0x64, number: 0x74 };
const CHAIN_OWNER: Owner = Owner { kind: kernel::CHAIN, instance: 0x7c, number: 0x74 };
const QUEUE_OWNER: Owner = Owner { kind: kernel::QUEUE, instance: jobs::queue::WORKLOAD as u32, number: 0 };
/// Workloads that are no longer there have this number.
const GONE: u32 = 0x20;
impl Owner {
    fn of(&self, at: u32) -> (u32, u32) {
        let instance = mem::r32(at + self.instance);
        let number = if self.number == 0 { instance & 127 } else { mem::r32(at + self.number) };
        (instance & !127, number)
    }
    fn set(&self, at: u32, instance: u32, number: u32) {
        if self.number == 0 {
            mem::w32(at + self.instance, instance | number);
        } else {
            mem::w32(at + self.instance, instance);
            mem::w32(at + self.number, number);
        }
    }
    fn signal(&self, at: u32) -> u64 {
        let (instance, number) = self.of(at);
        kernel::signal(instance, number);
        0
    }
}
/// Gives an instance something new to do: a set, a chain, or a queue at an address.
fn add_workload(instance: u32, owner: Owner, at: u32, priorities: u64, least: u32, most: u32) -> u64 {
    let states = system::STATES as usize % 128;
    let number = mem::try_change(instance + system::STATES, |l| {
        let free = (0..kernel::MOST_WORKLOADS as usize).find(|n| l[states + n] == system::FREE);
        let n = free.ok_or(error::AGAIN)?;
        l[states + n] = system::BEING_MADE;
        Ok(n as u32)
    });
    let number = match number {
        Ok(number) => number,
        Err(e) => return e as u64,
    };
    owner.set(at, instance, number);
    let about = instance + system::WORKLOADS + number * 32;
    clear(about, 32);
    mem::w32(about + system::KIND, owner.kind);
    mem::w64(about + system::ARGUMENT, at as u64);
    mem::w64(about + system::PRIORITIES, priorities);
    mem::change(instance, |l| {
        let n = number as usize;
        (l[system::READY + n], l[system::BUSY + n]) = (0, 0);
        (l[system::LEAST + n], l[system::MOST + n]) = (least.min(8) as u8, most.min(8) as u8);
        l[system::SIGNALS + n / 8] &= !(0x80 >> (n % 8));
    });
    set_state(instance, number, system::RUNS);
    0
}
fn set_state(instance: u32, number: u32, state: u8) {
    mem::change(instance + system::STATES, |l| {
        l[number as usize] = state;
        let bit = 0x80 >> (number % 8);
        let enabled = &mut l[0x30 + number as usize / 8];
        *enabled = if state == system::FREE { *enabled & !bit } else { *enabled | bit };
    });
}
/// From now on a workload only does what it has already.
fn shut_down(at: u32, owner: Owner) -> u64 {
    check!(at, 128);
    let (instance, number) = owner.of(at);
    if number >= kernel::MOST_WORKLOADS {
        return error::STAT as u64;
    }
    set_state(instance, number, system::ENDS);
    0
}
/// Waits until no SPU works on it any more.
fn join(at: u32, owner: Owner) -> u64 {
    check!(at, 128);
    let (instance, number) = owner.of(at);
    if number >= kernel::MOST_WORKLOADS || mem::r8(instance + system::STATES + number) != system::ENDS {
        return error::STAT as u64;
    }
    let n = number as usize;
    until(instance, || {
        let l = mem::bytes(instance, 128);
        let nothing = l[system::BUSY + n] == 0 && l[system::READY + n] == 0;
        (nothing && l[system::SIGNALS + n / 8] & 0x80 >> (n % 8) == 0).then_some(())
    });
    set_state(instance, number, system::FREE);
    owner.set(at, instance, GONE);
    0
}
/// Waits until something can be done: first awake, then until this line of memory changes.
fn until<T>(at: u32, mut ready: impl FnMut() -> Option<T>) -> T {
    let begin = thread::nanoseconds();
    loop {
        let mut seen = [0; 128];
        seen.copy_from_slice(mem::bytes(at & !127, 128));
        if let Some(v) = ready() {
            return v;
        }
        if thread::nanoseconds() - begin < 10_000 {
            std::hint::spin_loop();
        } else {
            mem::wait_for_change(at & !127, &seen, std::time::Duration::from_millis(5));
        }
    }
}

// Sets of tasks -----------------------------------------------------------------------------------------------------

/// (instance, set, attributes)
fn taskset_create(c: &mut Call) -> u64 {
    let (instance, set, attributes) = (c.arg(0), c.arg(1), c.arg(2));
    check!(instance, 128);
    check!(set, 128);
    check!(attributes, 8);
    clear(set, mem::r32(attributes + 0x20));
    mem::w64(set + 0x60, instance as u64);
    mem::w64(set + 0x68, mem::r64(attributes + 8));
    mem::w8(set + 0x72, 0x80);
    let priorities = mem::r64(attributes + 0x10);
    // Sets of tasks get as many SPUs as they can use before others get more.
    add_workload(instance, TASKSET_OWNER, set, priorities, 8, mem::r32(attributes + 0x18))
}
/// A set has room for this many.
const TASKS: u32 = 128;
/// In the larger kind of sets: 16 bytes for each task, the second half says where its exit code goes.
const EXIT_CODES: u32 = 0x1980 + 8;
/// Registers of a task that waits, and then parts of its local store.
const SAVE_HEAD: u32 = 0x400;
const SAVE_BLOCK: u32 = 0x800;

struct NewTask {
    program: u32,
    save: u32,
    save_size: u32,
    pattern: u128,
    argument: u128,
    exit_code: u32,
}
fn quad(at: u32) -> u128 {
    if at == 0 { 0 } else { (mem::r64(at) as u128) << 64 | mem::r64(at + 8) as u128 }
}
fn add_task(set: u32, number: u32, t: NewTask) -> u64 {
    check!(set, 128);
    check!(t.program, 128);
    let blocks = t.pattern.count_ones();
    if !t.save.is_multiple_of(128) {
        return error::ALIGN as u64;
    }
    if t.save != 0 && (t.save_size < SAVE_HEAD + blocks * SAVE_BLOCK || blocks >= 128) {
        return error::INVAL as u64;
    }
    // First only its place, because an SPU may take it as soon as it is among the new ones.
    let task = mem::try_change(set, |l| {
        let existing = u128::from_be_bytes(l[0x30..0x40].try_into().unwrap());
        let task = (!existing).leading_zeros();
        if task >= TASKS {
            return Err(error::AGAIN);
        }
        l[0x30..0x40].copy_from_slice(&(existing | 1 << (127 - task)).to_be_bytes());
        Ok(task)
    });
    let task = match task {
        Ok(task) => task,
        Err(e) => return e as u64,
    };
    let entry = set + 0x80 + task * 48;
    let longs = [
        (t.argument >> 64) as u64,
        t.argument as u64,
        (t.program | (t.exit_code != 0) as u32) as u64,
        if t.save == 0 { 0 } else { (t.save | blocks) as u64 },
        (t.pattern >> 64) as u64,
        t.pattern as u64,
    ];
    longs.iter().zip(0..).for_each(|(v, n)| mem::w64(entry + n * 8, *v));
    if t.exit_code != 0 {
        mem::w64(set + EXIT_CODES + task * 16, t.exit_code as u64);
    }
    if number != 0 {
        mem::w32(number, task);
    }
    mem::change(set, |l| l[0x20 + task as usize / 8] |= 0x80 >> (task % 8));
    TASKSET_OWNER.signal(set)
}
/// (set, number of the new task, program, where to save it while it waits, size of that, parts to save, argument)
fn task_create(c: &mut Call) -> u64 {
    let t = NewTask {
        program: c.arg(2),
        save: c.arg(3),
        save_size: c.arg(4),
        pattern: if c.arg(3) == 0 { 0 } else { quad(c.arg(5)) },
        argument: quad(c.arg(6)),
        exit_code: 0,
    };
    add_task(c.arg(0), c.arg(1), t)
}
/// (set, number of the new task, attributes)
fn task_create_with_attribute(c: &mut Call) -> u64 {
    let at = c.arg(2);
    check!(at, 16);
    let t = NewTask {
        program: mem::r64(at + 8) as u32,
        save: 0,
        save_size: 0,
        pattern: 0,
        argument: quad(at + 0x30),
        exit_code: mem::r64(at + 0x40) as u32,
    };
    add_task(c.arg(0), c.arg(1), t)
}
fn task_signal(set: u32, task: u32) -> u64 {
    check!(set, 128);
    if task >= TASKS {
        return error::INVAL as u64;
    }
    let (byte, bit) = (task as usize / 8, 0x80 >> (task % 8));
    let waits = mem::try_change(set, |l| {
        if l[0x30 + byte] & bit == 0 {
            return Err(error::SRCH);
        }
        l[0x40 + byte] |= bit;
        Ok(l[0x50 + byte] & bit != 0)
    });
    match waits {
        Ok(true) => TASKSET_OWNER.signal(set),
        Ok(false) => 0,
        Err(e) => e as u64,
    }
}

// Chains of jobs ----------------------------------------------------------------------------------------------------

/// (revision, SDK version, attributes, first command, size of a job's description, how many an SPU takes at once,
/// eight priorities, most SPUs, whether the number of SPUs follows the jobs, two tags, whether memory is laid out by the
/// game, largest description, SPUs at the beginning)
fn chain_attribute(c: &mut Call) -> u64 {
    let (at, priorities) = (c.arg(2), c.arg(6));
    check!(at, 8);
    check!(priorities);
    let priorities = mem::r64(priorities);
    clear(at, 0x200);
    for (o, v) in [
        (0, c.arg(0)),
        (4, c.arg(1)),
        (8, c.arg(3)),
        (0xc, c.arg(4) << 16 | c.arg(5) & 0xffff),
        (0x18, c.arg(7)),
        (0x1c, (c.arg(8) & 0xff) << 24),
        (0x20, c.arg(9)),
        (0x24, c.arg(10)),
        (0x28, (c.arg(11) & 0xff) << 24),
        (0x2c, c.arg(12)),
        (0x30, c.arg(13)),
    ] {
        mem::w32(at + o, v);
    }
    mem::w64(at + 0x10, priorities);
    0
}
/// (instance, chain, attributes)
fn chain_create(c: &mut Call) -> u64 {
    let (instance, chain, attributes) = (c.arg(0), c.arg(1), c.arg(2));
    check!(instance, 128);
    check!(chain, 128);
    check!(attributes, 8);
    if mem::r16(attributes + 0xc) as u32 != jobs::JOB_SIZE || mem::r8(attributes + 0x28) != 0 {
        unknown("job chains of this kind");
    }
    clear(chain, 0x100);
    mem::w64(chain, mem::r32(attributes + 8) as u64);
    let priorities = mem::r64(attributes + 0x10);
    add_workload(instance, CHAIN_OWNER, chain, priorities, 1, mem::r32(attributes + 0x18))
}
fn chain_run(c: &mut Call) -> u64 {
    check!(c.arg(0), 128);
    CHAIN_OWNER.signal(c.arg(0))
}
/// (chain, guard, notifications until it opens, SPUs, whether it closes again)
fn guard_initialize(c: &mut Call) -> u64 {
    use jobs::guard;
    let (chain, at) = (c.arg(0), c.arg(1));
    check!(chain, 128);
    check!(at, 128);
    clear(at, 128);
    let word = |o: usize, v: u32| mem::w32(at + o as u32, v);
    word(guard::LEFT, c.arg(2));
    word(guard::AGAIN, c.arg(2));
    mem::w64(at + guard::CHAIN as u32, chain as u64);
    word(guard::SPUS, c.arg(3));
    word(guard::RESETS, c.arg(4) & 0xff);
    0
}
fn guard_notify(c: &mut Call) -> u64 {
    let at = c.arg(0);
    check!(at, 128);
    let opened = mem::try_change(at, |l| {
        let left = u32::from_be_bytes(l[..4].try_into().unwrap());
        if left == 0 {
            return Err(error::STAT);
        }
        l[..4].copy_from_slice(&(left - 1).to_be_bytes());
        Ok(left == 1)
    });
    match opened {
        Ok(true) => CHAIN_OWNER.signal(mem::r64(at + 8) as u32),
        Ok(false) => 0,
        Err(e) => e as u64,
    }
}

// Queues of jobs ----------------------------------------------------------------------------------------------------

/// (revision, SDK version, instance, queue, attributes, then perhaps memory for the queue's own descriptions and how many
/// of each size, name, ring, its entries, most SPUs, eight priorities)
fn job_queue_create(c: &mut Call, own_descriptions: bool) -> u64 {
    use jobs::*;
    let (instance, at) = (c.arg(2), c.arg(3));
    let behind = if own_descriptions { 8 } else { 6 };
    let (ring, entries, most, priorities) = (c.arg(behind), c.arg(behind + 1), c.arg(behind + 2), c.arg(behind + 3));
    check!(instance, 128);
    check!(at, 128);
    check!(ring, 128);
    check!(priorities);
    if !(2..=0x8000).contains(&entries) {
        return error::INVAL as u64;
    }
    clear(at, 0x1000);
    clear(ring, entries * 8);
    // The game's programs on the SPUs read some of this, so it is all as the firmware leaves it.
    for (o, v) in [
        (4, 0x60),
        (0xc, 0x10100),
        (queue::RING as u32, ring),
        (queue::ENTRIES as u32, entries << 16 | JOB_SIZE),
        (0x64, 0x40800),
        (0x78, 0x1ff),
        (0x9c, 2),
        (0x1c4, 1),
        (0x580, if own_descriptions { 0xc000_0000 } else { 0x8000_0000 }),
    ] {
        mem::w32(at + o, v);
    }
    if own_descriptions {
        let (pool, counts) = (c.arg(5), c.arg(6));
        check!(pool, 128);
        check!(counts);
        let w = [0, 4, 8, 12].map(|o| mem::r32(counts + o));
        let n = w[2];
        if w[0] | w[1] | w[3] != 0 || n == 0 {
            unknown(&format!("queues with these sizes of descriptions: {w:x?}"));
        }
        for d in 0..n {
            mem::w32(pool + d * JOB_SIZE, if d + 1 < n { pool + (d + 1) * JOB_SIZE } else { 0 });
        }
        mem::w32(at + queue::POOL, pool);
    }
    add_workload(instance, QUEUE_OWNER, at, mem::r64(priorities), 1, most)
}
/// Queues count their ports.
fn count_port(queue: u32, by: i32) -> u16 {
    mem::change(queue, |l| {
        let n = r16(l, 0x70);
        w16(l, 0x70, (n as i32 + by) as u16);
        n
    })
}
/// (port, queue)
fn port_create(c: &mut Call) -> u64 {
    let (at, queue) = (c.arg(0), c.arg(1));
    check!(at, 128);
    check!(queue, 128);
    clear(at, 128);
    mem::w32(at + 8, queue);
    mem::w32(at + 0x18, queue);
    mem::w32(at + 0x1c, count_port(queue, 1) as u32);
    mem::w8(at + 0x20, 1);
    0
}
/// (port, queue, memory for descriptions, how long one is, how many, ...)
fn port_create_with_descriptions(c: &mut Call) -> u64 {
    let (at, queue, memory) = (c.arg(0), c.arg(1), c.arg(2));
    check!(at, 128);
    check!(queue, 128);
    check!(memory, 128);
    clear(at, 128);
    mem::w32(at + 8, queue);
    mem::w32(at + 0x18, memory);
    mem::w32(at + 0x1c, c.arg(4) << 16 | c.arg(3) & 0xffff);
    mem::w32(at + 0x20, queue);
    mem::w8(at + 0x28, 1);
    count_port(queue, 1);
    0
}
fn port_destroy(c: &mut Call) -> u64 {
    let at = c.arg(0);
    check!(at, 128);
    if mem::r32(at + jobs::port::ENDED as u32) != mem::r32(at + jobs::port::PUT_IN as u32) {
        return error::JOB_BUSY as u64;
    }
    count_port(mem::r32(at + 8), -1);
    clear(at, 128);
    0
}
/// Puts an entry into a queue and counts its jobs at the port.
fn push_jobs(port: u32, what: u32, kind: u32, jobs: u32) -> u64 {
    use jobs::*;
    let at = mem::r32(port + 8);
    mem::change(port, |l| {
        let n = word(l, port::PUT_IN);
        set_word(l, port::PUT_IN, n.wrapping_add(jobs));
    });
    let (entry, turn) = until(at, || {
        mem::change(at, |l| {
            if waiting(l) == half(l, queue::ENTRIES) as u32 {
                return None;
            }
            let (index, turn) = (half(l, queue::WRITE), l[queue::TURNS] & queue::WRITE_TURN != 0);
            let (next, again) = behind(l, index);
            set_half(l, queue::WRITE, next);
            l[queue::TURNS] ^= if again { queue::WRITE_TURN } else { 0 };
            Some((word(l, queue::RING) + index as u32 * 8, turn))
        })
    });
    // Both words at once: an SPU may be looking at the entry already.
    mem::w64(entry, ((port | kind) as u64) << 32 | (what | turn as u32) as u64);
    QUEUE_OWNER.signal(at)
}
/// (port, list, group, ...)
fn push_list(c: &mut Call) -> u64 {
    let (port, list) = (c.arg(0), c.arg(1));
    check!(port, 128);
    check!(list, 16);
    if c.arg(2) != 0 || c.arg(5) != 0 {
        unknown("lists of jobs with these options");
    }
    let count = mem::r32(list);
    if count == 0 {
        return 0;
    }
    push_jobs(port, list, jobs::queue::LIST, count)
}
/// (port, job, size of its description, room for it, group, ...)
fn push_copy(c: &mut Call) -> u64 {
    use jobs::*;
    let (port, job) = (c.arg(0), c.arg(1));
    check!(port, 128);
    check!(job, 16);
    if c.arg(2) != JOB_SIZE || c.arg(3) != JOB_SIZE || c.arg(4) != 0 || c.arg(6) != 0 {
        unknown("copies of jobs with these options");
    }
    let pool = mem::r32(port + 8) + queue::POOL;
    let own = until(pool, || {
        mem::change(pool, |l| {
            let first = word(l, 0);
            if first == 0 {
                return None;
            }
            set_word(l, 0, mem::r32(first));
            Some(first)
        })
    });
    let copy = mem::bytes(job, JOB_SIZE).to_vec();
    mem::bytes(own, JOB_SIZE).copy_from_slice(&copy);
    push_jobs(port, own | queue::FROM_POOL, 0, 1)
}
/// (port, whether only to look: 4)
fn port_sync(c: &mut Call) -> u64 {
    use jobs::*;
    let (at, how) = (c.arg(0), c.arg(1));
    check!(at, 128);
    let done = || (mem::r32(at + port::ENDED as u32) == mem::r32(at + port::PUT_IN as u32)).then_some(0);
    match how {
        0 => until(at, done),
        4 => done().unwrap_or(error::JOB_AGAIN as u64),
        _ => unknown("this way to wait for a queue"),
    }
}

// Event flags -------------------------------------------------------------------------------------------------------

/// Where things are in an event flag, a line of 128 bytes. Lists have an entry for each of 16 waiting tasks; the first
/// belongs to the highest bit of the masks.
mod flag {
    pub const EVENTS: usize = 0;
    /// Tasks whose events came, and that have not looked yet.
    pub const RECEIVED: usize = 2;
    /// What a thread waits for.
    pub const THREAD_MASK: usize = 4;
    /// Its place in the list of received events, and in the low half whether it wants all.
    pub const THREAD_PLACE: usize = 6;
    pub const THREAD_RECEIVED: usize = 7;
    /// Tasks that wait, and which of them want all of their events.
    pub const TASKS: usize = 8;
    pub const TASKS_WANT_ALL: usize = 0xa;
    /// Where SPUs send the event that wakes the thread.
    pub const PORT: usize = 0xc;
    /// Whether it belongs to a whole instance instead of a taskset.
    pub const OF_INSTANCE: usize = 0xd;
    pub const DIRECTION: usize = 0xe;
    pub const KEEPS: usize = 0xf;
    pub const TASK_MASKS: usize = 0x10;
    pub const RECEIVED_EVENTS: usize = 0x30;
    pub const TASK_NUMBERS: usize = 0x50;
    pub const OWNER: usize = 0x70;
    pub const QUEUE: usize = 0x7c;

    pub const NO_PORT: u8 = 0xff;
    pub const FROM_SPU: u8 = 1;
    pub const TO_SPU: u8 = 2;
}
fn satisfied(events: u16, mask: u16, all: bool) -> bool {
    if all { events & mask == mask } else { events & mask != 0 }
}

/// (instance, taskset, flag, whether events stay, direction)
fn flag_initialize(c: &mut Call) -> u64 {
    let (instance, taskset, at) = (c.arg(0), c.arg(1), c.arg(2));
    check!(at, 128);
    let owner = if taskset != 0 { taskset } else { instance };
    check!(owner, 128);
    clear(at, 128);
    let at = at as usize;
    let byte = |o: usize, v: u32| mem::w8((at + o) as u32, v as u8);
    byte(flag::PORT, flag::NO_PORT as u32);
    byte(flag::OF_INSTANCE, (taskset == 0) as u32);
    byte(flag::KEEPS, c.arg(3));
    byte(flag::DIRECTION, c.arg(4));
    mem::w64((at + flag::OWNER) as u32, owner as u64);
    0
}
fn flag_clear(c: &mut Call) -> u64 {
    let (at, bits) = (c.arg(0), c.arg(1) as u16);
    check!(at, 128);
    mem::change(at, |l| {
        let events = r16(l, flag::EVENTS);
        w16(l, flag::EVENTS, events & !bits);
    });
    0
}

/// The thread group of the instance that a flag or a queue belongs to.
fn group(owner: u64, of_instance: bool) -> u32 {
    let instance = if of_instance { owner as u32 } else { mem::r64(owner as u32 + 0x60) as u32 };
    mem::r32((instance & !127) + system::GROUP)
}

/// Makes a queue for one event and connects it to a port of all SPUs of the group.
fn connect(group: u32) -> Result<(u32, u8), u32> {
    let queue = lv2::EventQueue::create(1, 2, 0);
    // The lower 16 ports are for the game to choose from.
    match crate::spu::connect_group(group, queue, !0xffff) {
        Ok(port) => Ok((queue, port)),
        Err(e) => {
            lv2::remove(queue);
            Err(e)
        }
    }
}
fn flag_attach(c: &mut Call) -> u64 {
    let at = c.arg(0);
    check!(at, 128);
    let byte = |o: usize| mem::r8(at + o as u32);
    if byte(flag::DIRECTION) != flag::FROM_SPU {
        unknown("event flags of this direction with a queue");
    }
    if byte(flag::PORT) != flag::NO_PORT {
        return error::STAT as u64;
    }
    match connect(group(mem::r64(at + flag::OWNER as u32), byte(flag::OF_INSTANCE) != 0)) {
        Ok((queue, port)) => {
            mem::w32(at + flag::QUEUE as u32, queue);
            mem::w8(at + flag::PORT as u32, port);
            0
        }
        Err(e) => e as u64,
    }
}
fn flag_detach(c: &mut Call) -> u64 {
    let at = c.arg(0);
    check!(at, 128);
    let port = mem::r8(at + flag::PORT as u32);
    if port == flag::NO_PORT {
        return error::STAT as u64;
    }
    if mem::r16(at + flag::THREAD_MASK as u32) != 0 || mem::r8(at + flag::THREAD_RECEIVED as u32) != 0 {
        return error::BUSY as u64;
    }
    mem::w8(at + flag::PORT as u32, flag::NO_PORT);
    let owner = group(mem::r64(at + flag::OWNER as u32), mem::r8(at + flag::OF_INSTANCE as u32) != 0);
    super::done(
        crate::spu::disconnect_group(owner, port).and_then(|()| lv2::destroy_queue(mem::r32(at + flag::QUEUE as u32))),
    )
}
/// Sets events and wakes the tasks that waited for them.
fn flag_set(c: &mut Call) -> u64 {
    let (at, bits) = (c.arg(0), c.arg(1) as u16);
    check!(at, 128);
    let woken = mem::try_change(at, |l| {
        if l[flag::DIRECTION] != flag::TO_SPU {
            return Err(error::PERM);
        }
        let events = r16(l, flag::EVENTS) | bits;
        let (waiting, all, received) = (r16(l, flag::TASKS), r16(l, flag::TASKS_WANT_ALL), r16(l, flag::RECEIVED));
        let (mut taken, mut woken) = (0, 0);
        for n in 0..16 {
            let bit = 0x8000 >> n;
            let mask = r16(l, flag::TASK_MASKS + n * 2);
            if waiting & !received & bit != 0 && satisfied(events, mask, all & bit != 0) {
                w16(l, flag::RECEIVED_EVENTS + n * 2, events & mask);
                taken |= events & mask;
                woken |= bit;
            }
        }
        w16(l, flag::EVENTS, if l[flag::KEEPS] == 0 { events & !taken } else { events });
        w16(l, flag::RECEIVED, received | woken);
        Ok(woken)
    });
    match woken {
        Ok(0) => 0,
        Ok(_) if mem::r8(at + flag::OF_INSTANCE as u32) != 0 => unknown("signals to tasks of other tasksets"),
        Ok(woken) => {
            let taskset = mem::r64(at + flag::OWNER as u32);
            for n in (0..16).filter(|n| woken & (0x8000 >> n) != 0) {
                let task = mem::r8(at + flag::TASK_NUMBERS as u32 + n);
                let r = task_signal(taskset as u32, task as u32);
                if r as u32 != 0 {
                    return r;
                }
            }
            0
        }
        Err(e) => e as u64,
    }
}
/// (flag, mask that also takes the result, whether all are wanted)
fn flag_wait(c: &mut Call) -> u64 {
    let (at, result, all) = (c.arg(0), c.arg(1), c.arg(2));
    check!(at, 128);
    check!(result, 2);
    let mask = mem::r16(result);
    let seen = mem::try_change(at, |l| {
        if l[flag::DIRECTION] != flag::FROM_SPU {
            return Err(error::PERM);
        }
        if l[flag::PORT] == flag::NO_PORT {
            return Err(error::STAT);
        }
        if r16(l, flag::THREAD_MASK) != 0 || l[flag::THREAD_RECEIVED] != 0 {
            return Err(error::BUSY);
        }
        let events = r16(l, flag::EVENTS);
        if satisfied(events, mask, all == 1) {
            if l[flag::KEEPS] == 0 {
                w16(l, flag::EVENTS, events & !mask);
            }
            return Ok(Some(events & mask));
        }
        w16(l, flag::THREAD_MASK, mask);
        l[flag::THREAD_PLACE] = all as u8;
        Ok(None)
    });
    let got = match seen {
        Err(e) => return e as u64,
        Ok(Some(got)) => got,
        Ok(None) => {
            let woken = lv2::get::<lv2::EventQueue>(mem::r32(at + flag::QUEUE as u32)).and_then(|q| q.receive(0, true));
            if let Err(e) = woken {
                return e as u64;
            }
            mem::change(at, |l| {
                l[flag::THREAD_RECEIVED] = 0;
                r16(l, flag::RECEIVED_EVENTS + (l[flag::THREAD_PLACE] >> 4) as usize * 2)
            })
        }
    };
    mem::w16(result, got);
    0
}

// Queues ------------------------------------------------------------------------------------------------------------

/// Where things are in a queue without locks, a line of 128 bytes.
mod queue {
    /// How far it is read, then written. They run up to twice the depth, so that a full queue differs from an empty one.
    /// A word with the number that readers have taken follows the first one. It is ahead of what is read, and even of what
    /// is written while readers wait, so it does not say where there is room.
    pub const READ_DONE: usize = 0;
    /// How far it is written, a half. Tasks look at this one alone: what it counts, they read at once.
    pub const WRITE_DONE: usize = 8;
    /// The places that writers have taken, a word. As with the readers, it is ahead of what is done.
    pub const WRITE_TAKEN: usize = 0xc;
    pub const SIZE: u32 = 0x10;
    pub const DEPTH: u32 = 0x14;
    pub const BUFFER: u32 = 0x18;
    pub const PORT: u32 = 0x20;
    pub const DIRECTION: u32 = 0x24;
    /// The same again; what for is unknown.
    pub const DIRECTION_TOO: u32 = 0x2c;
    /// Three numbers with 5 bits each: tasks that were woken, that have gone on since, and that lay down to sleep. Behind
    /// them for each place the workload and the task that sleeps there.
    pub const SLEEP: usize = 0x30;
    pub const SLEEPERS: usize = 0x32;
    pub const PLACES: u16 = 15;
    pub const OWNER: u32 = 0x70;
    pub const EVENTS: u32 = 0x7c;
}
/// (taskset, queue, buffer, size of an entry, entries, direction)
fn queue_initialize(c: &mut Call) -> u64 {
    let (owner, at) = (c.arg(0), c.arg(1));
    check!(at, 128);
    check!(owner, 128);
    if c.arg(5) != 2 {
        unknown("queues of this direction");
    }
    clear(at, 128);
    mem::w32(at + queue::SIZE, c.arg(3));
    mem::w32(at + queue::DEPTH, c.arg(4));
    mem::w64(at + queue::BUFFER, c.arg(2) as u64);
    mem::w32(at + queue::PORT, !0);
    mem::w32(at + queue::DIRECTION, c.arg(5));
    mem::w32(at + queue::DIRECTION_TOO, c.arg(5));
    mem::w64(at + queue::OWNER, owner as u64);
    0
}
/// (queue, where to put it)
fn queue_direction(c: &mut Call) -> u64 {
    check!(c.arg(0), 128);
    check!(c.arg(1));
    mem::w32(c.arg(1), mem::r32(c.arg(0) + queue::DIRECTION));
    0
}
fn queue_attach(c: &mut Call) -> u64 {
    let at = c.arg(0);
    check!(at, 128);
    if mem::r32(at + queue::PORT) != !0 {
        return error::STAT as u64;
    }
    match connect(group(mem::r64(at + queue::OWNER), false)) {
        Ok((events, port)) => {
            mem::w32(at + queue::EVENTS, events);
            mem::w32(at + queue::PORT, port as u32);
            0
        }
        Err(e) => e as u64,
    }
}

fn queue_detach(c: &mut Call) -> u64 {
    let at = c.arg(0);
    check!(at, 128);
    let port = mem::r32(at + queue::PORT);
    if port == !0 {
        return error::STAT as u64;
    }
    mem::w32(at + queue::PORT, !0);
    let owner = group(mem::r64(at + queue::OWNER), false);
    super::done(
        crate::spu::disconnect_group(owner, port as u8).and_then(|()| lv2::destroy_queue(mem::r32(at + queue::EVENTS))),
    )
}
/// Wakes the task that sleeps longest at a queue. Says which.
fn wake_at_queue(l: &mut [u8; 128]) -> Option<(u8, u8)> {
    let numbers = r16(l, queue::SLEEP);
    let (woken, asleep) = (numbers >> 10 & 31, numbers & 31);
    if woken == asleep {
        return None;
    }
    let place = queue::SLEEPERS + (woken % queue::PLACES) as usize * 2;
    let next = (woken + 1) % (2 * queue::PLACES);
    w16(l, queue::SLEEP, numbers & 0x83ff | next << 10);
    Some((l[place], l[place + 1]))
}
/// Where the next entry goes, unless the queue is full. Up to twice the depth.
fn free_place(l: &[u8; 128], depth: u32) -> Option<u32> {
    let (n, read) = (jobs::word(l, queue::WRITE_TAKEN), r16(l, queue::READ_DONE) as u32);
    ((n + 2 * depth - read) % (2 * depth) < depth).then_some(n)
}
/// (queue, entry, whether it may wait for room)
fn queue_push(c: &mut Call) -> u64 {
    let (at, from) = (c.arg(0), c.arg(1));
    check!(at, 128);
    check!(from);
    let (size, depth) = (mem::r32(at + queue::SIZE), mem::r32(at + queue::DEPTH));
    let after = |n: u32| (n + 1) % (2 * depth);
    let take = || {
        mem::change(at, |l| {
            let n = free_place(l, depth)?;
            jobs::set_word(l, queue::WRITE_TAKEN, after(n));
            Some(n)
        })
    };
    let n = match c.arg(2) {
        0 => match take() {
            Some(n) => n,
            None => return error::BUSY as u64,
        },
        _ => until(at, take),
    };
    let entry = mem::bytes(from, size).to_vec();
    mem::bytes(mem::r32(at + queue::BUFFER + 4) + n % depth * size, size).copy_from_slice(&entry);
    // Entries count in the order in which they were taken.
    let woken = until(at, || {
        mem::change(at, |l| {
            if r16(l, queue::WRITE_DONE) as u32 != n {
                return None;
            }
            w16(l, queue::WRITE_DONE, after(n) as u16);
            Some(wake_at_queue(l))
        })
    });
    let Some((workload, task)) = woken else { return 0 };
    let set = mem::r64(at + queue::OWNER) as u32;
    if mem::r32(set + TASKSET_OWNER.number) != workload as u32 {
        unknown("queues where tasks of other sets wait");
    }
    task_signal(set, task as u32)
}

#[test]
fn tasks_at_a_queue_wake_in_order() {
    let mut l = [0; 128];
    // As seen in the game: 29 woken, then again from the first place.
    l[0x30..0x40].copy_from_slice(&0x77a2_0903_0900_0900_0903_0901_0902_0901u128.to_be_bytes());
    l[0x4e..0x50].copy_from_slice(&[9, 7]);
    assert_eq!(wake_at_queue(&mut l), Some((9, 7)));
    assert_eq!(r16(&l, queue::SLEEP), 0x03a2);
    assert_eq!((wake_at_queue(&mut l), r16(&l, queue::SLEEP)), (Some((9, 3)), 0x07a2));
    assert_eq!((wake_at_queue(&mut l), wake_at_queue(&mut l)), (Some((9, 0)), None));
}

#[test]
fn an_entry_that_is_still_being_read_keeps_its_place() {
    // Read to 0x12, taken by readers to 0x13, written to `n`.
    let line = |n: u32| {
        let mut l = [0; 128];
        w16(&mut l, 0, 0x12);
        jobs::set_word(&mut l, 4, 0x13);
        jobs::set_word(&mut l, queue::WRITE_TAKEN, n);
        l
    };
    assert_eq!(free_place(&line(0x12), 16), Some(0x12));
    assert_eq!(free_place(&line(1), 16), Some(1));
    assert_eq!(free_place(&line(2), 16), None);
}

#[test]
fn a_flag_is_satisfied_by_any_or_all() {
    assert!(satisfied(0b0110, 0b0011, false));
    assert!(!satisfied(0b0110, 0b0011, true));
    assert!(satisfied(0b0111, 0b0011, true));
    assert!(!satisfied(0b0100, 0b0011, false));
}
