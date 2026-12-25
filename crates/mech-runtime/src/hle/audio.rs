//! `cellAudio`: ports the program mixes into, read block by block at the pace of the hardware.

use super::{Library, sysutil::error};
use crate::{lv2, mem, thread};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PORTS: usize = 8;
const SAMPLES: u32 = 256;
const RATE: u64 = 48_000;
const PARAM: u32 = 0x8031_0704;
const PORT_FULL: u32 = 0x8031_0705;
const NOT_OPEN: u32 = 0x8031_0707;
const NOT_RUNNING: u32 = 0x8031_0708;
const EVENT_SOURCE: u64 = 0x0101_0300_0e01_0e07;

#[derive(Clone, Copy, Default)]
struct Port {
    open: bool,
    running: bool,
    channels: u32,
    blocks: u32,
    buffer: u32,
    /// Blocks played since the port started.
    played: u64,
    stamp: u64,
}
static STATE: Mutex<[Port; PORTS]> =
    Mutex::new([Port { open: false, running: false, channels: 0, blocks: 0, buffer: 0, played: 0, stamp: 0 }; PORTS]);
static QUEUES: Mutex<Vec<(u64, Arc<lv2::EventQueue>)>> = Mutex::new(Vec::new());
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Counts the starts, so that a thread from before ends even if the next one is already there.
static STARTS: AtomicU32 = AtomicU32::new(0);
/// Guest memory: one 64-bit read index per port, then the buffers.
static INDICES: Mutex<u32> = Mutex::new(0);

fn indices() -> u32 {
    let mut i = INDICES.lock().unwrap();
    if *i == 0 {
        *i = mem::system(PORTS as u32 * 8);
    }
    *i
}

/// Advances every running port by one block each 256 samples and tells the program.
fn pump(start: u32) {
    let mut out = crate::sound::Output::new();
    let block = Duration::from_nanos(SAMPLES as u64 * 1_000_000_000 / RATE);
    let mut due = Instant::now();
    let mut pace = 1.0;
    while RUNNING.load(Ordering::Relaxed) && STARTS.load(Ordering::Relaxed) == start {
        due += block.mul_f64(pace);
        // The computer slept, or something held everything up. What was missed is not played in a rush.
        let now = Instant::now();
        if now.saturating_duration_since(due) > Duration::from_millis(500) {
            due = now;
        }
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let at = indices();
        for (i, p) in STATE.lock().unwrap().iter_mut().enumerate().filter(|p| p.1.running) {
            let block = (p.played % p.blocks as u64) as u32;
            let size = p.channels * SAMPLES * 4;
            out.add(mem::bytes(p.buffer + block * size, size), p.channels);
            // The console clears what it has played, so a program that stops mixing goes silent.
            mem::bytes(p.buffer + block * size, size).fill(0);
            p.played += 1;
            p.stamp = thread::since_boot().as_micros() as u64;
            mem::w64(at + i as u32 * 8, p.played % p.blocks as u64);
        }
        pace = out.finish(SAMPLES as usize);
        for (_, q) in QUEUES.lock().unwrap().iter() {
            // A full queue means the program is behind; it catches up from the read index.
            let _ = q.send([EVENT_SOURCE, 0, 0, 0]);
        }
    }
}
/// The queue with a key. The mixer library starts a thread of high priority that creates the queue, and names it here
/// right after. On the console that thread has run by then; here it may need a moment.
fn queue(key: u64) -> Option<Arc<lv2::EventQueue>> {
    let start = Instant::now();
    loop {
        let q = lv2::queue_by_key(key);
        if q.is_some() || start.elapsed() > Duration::from_millis(50) {
            return q;
        }
        std::thread::sleep(Duration::from_micros(100));
    }
}
fn port(n: u32) -> Option<Port> {
    STATE.lock().unwrap().get(n as usize).copied().filter(|p| p.open)
}

pub const LIBRARY: Library = &[
    ("cellAudioInit", |_| {
        if !RUNNING.swap(true, Ordering::SeqCst) {
            let start = STARTS.fetch_add(1, Ordering::SeqCst) + 1;
            std::thread::Builder::new().name("audio".into()).spawn(move || pump(start)).expect("audio thread");
        }
        0
    }),
    ("cellAudioQuit", |_| {
        RUNNING.store(false, Ordering::SeqCst);
        0
    }),
    ("cellAudioPortOpen", |c| {
        let p = c.arg(0);
        let (channels, blocks) = (mem::r64(p) as u32, mem::r64(p + 8) as u32);
        if !matches!(channels, 2 | 8) || !matches!(blocks, 8 | 16 | 32) {
            return error(PARAM);
        }
        let mut s = STATE.lock().unwrap();
        let Some(n) = s.iter().position(|p| !p.open) else { return error(PORT_FULL) };
        let buffer = mem::system(channels * blocks * SAMPLES * 4);
        s[n] = Port { open: true, channels, blocks, buffer, ..Default::default() };
        mem::w32(c.arg(1), n as u32);
        0
    }),
    ("cellAudioPortClose", |c| {
        let mut s = STATE.lock().unwrap();
        let Some(p) = s.get_mut(c.arg(0) as usize).filter(|p| p.open) else { return error(NOT_OPEN) };
        mem::SYSTEM.lock().unwrap().give(p.buffer);
        *p = Port::default();
        0
    }),
    ("cellAudioPortStart", |c| {
        let mut s = STATE.lock().unwrap();
        let Some(p) = s.get_mut(c.arg(0) as usize).filter(|p| p.open) else { return error(NOT_OPEN) };
        p.running = true;
        0
    }),
    ("cellAudioPortStop", |c| {
        let mut s = STATE.lock().unwrap();
        let Some(p) = s.get_mut(c.arg(0) as usize).filter(|p| p.open) else { return error(NOT_OPEN) };
        p.running = false;
        0
    }),
    ("cellAudioGetPortConfig", |c| {
        let Some(p) = port(c.arg(0)) else { return error(NOT_OPEN) };
        let o = c.arg(1);
        mem::w32(o, indices() + c.arg(0) * 8);
        mem::w32(o + 4, if p.running { 2 } else { 1 });
        mem::w64(o + 8, p.channels as u64);
        mem::w64(o + 16, p.blocks as u64);
        mem::w32(o + 24, p.channels * p.blocks * SAMPLES * 4);
        mem::w32(o + 28, p.buffer);
        0
    }),
    ("cellAudioGetPortTimestamp", |c| {
        let Some(p) = port(c.arg(0)).filter(|p| p.running) else { return error(NOT_RUNNING) };
        // The time at which the block with this tag was or will be read.
        let ahead = c.long(1) as i64 - p.played as i64;
        let t = p.stamp as i64 + ahead * SAMPLES as i64 * 1_000_000 / RATE as i64;
        mem::w64(c.arg(2), t.max(0) as u64);
        0
    }),
    ("cellAudioGetPortBlockTag", |c| {
        let Some(p) = port(c.arg(0)).filter(|p| p.running) else { return error(NOT_RUNNING) };
        let (now, block) = (p.played % p.blocks as u64, c.long(1));
        mem::w64(c.arg(2), p.played - now + block + if block < now { p.blocks as u64 } else { 0 });
        0
    }),
    ("cellAudioCreateNotifyEventQueue", |c| {
        let key = 0x8000_4d49_4f32_3221 + thread::timebase();
        let id = lv2::EventQueue::create(8, 1, key);
        lv2::name_queue(key, id);
        mem::w32(c.arg(0), id);
        mem::w64(c.arg(1), key);
        0
    }),
    ("cellAudioSetNotifyEventQueue", |c| match queue(c.long(0)) {
        Some(q) => {
            QUEUES.lock().unwrap().push((c.long(0), q));
            0
        }
        None => error(PARAM),
    }),
    ("cellAudioRemoveNotifyEventQueue", |c| {
        QUEUES.lock().unwrap().retain(|q| q.0 != c.long(0));
        0
    }),
];
