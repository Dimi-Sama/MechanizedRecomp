//! The movie player: its objects, states and events. What plays is in `play.rs`.
//!
//! The program follows the player only by its events, so every call answers with the events of the library, in the same
//! order. The guest is never called while the lock is held.

mod play;

use super::{Call, Library};
use crate::{mem, thread};
use mech_ppu::interp::Cpu;
use play::{Playing, Setup, TICKS};
use std::collections::HashMap;
use std::sync::{Condvar, Mutex, OnceLock, mpsc};
use std::time::Duration;

const INVALID_ARGUMENT: u64 = 0x8061_0701;
const INVALID_STATE: u64 = 0x8061_0702;
const UNSUPPORTED_STREAM: u64 = 0x8061_0703;
const EMPTY: u64 = 0x8061_0705;
const CANCEL: u64 = 0x8061_0709;
const MEMORY: u64 = 0x8061_07f0;

// Events, in the upper half of their word; the lower half says which call was completed.
const ERROR_OCCURRED: u64 = 1;
const CALL_COMPLETED: u64 = 2;
const STATE_CHANGED: u64 = 3;
const STREAM_OPENED: u64 = 4;
const STREAM_CLOSED: u64 = 5;
const SESSION_STARTED: u64 = 6;
const PAUSE_CHANGED: u64 = 7;
const SOURCE_ENDED: u64 = 8;
const PART_OPENED: u64 = 9;

const CALL_BOOT: u64 = 1;
const CALL_OPEN: u64 = 2;
const CALL_CLOSE: u64 = 3;
const CALL_OPEN_SOUND: u64 = 4;
const CALL_OPEN_VIDEO: u64 = 5;
const CALL_START: u64 = 10;
const CALL_STOP: u64 = 11;

/// Parts of a stream, as `PART_OPENED` names them.
const SOUND: u64 = 0;
const VIDEO: u64 = 1;

/// Pictures the program is asked to keep memory for.
const BUFFERS: u32 = 6;
/// The program may give more buffers than were asked for.
const MOST_BUFFERS: u32 = 64;
/// Sound is handed out in buffers that are used in turn.
const SOUND_BUFFERS: u32 = 8;

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Initialized = 0,
    Boot = 1,
    Closed = 2,
    Open = 3,
    Opened = 4,
    Start = 5,
    Running = 6,
    Stop = 7,
    Close = 8,
}

/// What the program gives for taking pictures or sound: functions of its own and their argument.
#[derive(Clone, Copy, Default)]
struct Adapter {
    player: u32,
    /// Makeup, cleanup, format changed; for pictures also take memory and give it back.
    functions: [u32; 5],
    argument: u32,
}

/// What is known about the movie of an open stream.
#[derive(Clone)]
struct Stream {
    descriptor: u32,
    uri: String,
    size: [usize; 2],
    channels: usize,
}

struct Player {
    handler: u32,
    argument: u32,
    state: State,
    descriptors: Vec<u32>,
    repeat: u64,
    graphics: u32,
    sound: u32,
    stream: Option<Stream>,
    /// Where pictures go, once the video is open.
    buffers: Vec<u32>,
    sound_open: bool,
    muted: bool,
    paused: bool,
    /// Counts the streams that were opened, so that the program sees when the format may be another one.
    session: u32,
    playing: Option<Playing>,
    /// Which start `playing` belongs to.
    starts: u32,
    /// Buffers for sound and the next one's number.
    heard: (u32, u32, u32),
}

struct Descriptor {
    kind: u32,
    uri: String,
    /// The movie's size and channels, once it was opened.
    stream: Option<Stream>,
}

#[derive(Default)]
struct All {
    players: HashMap<u32, Player>,
    adapters: HashMap<u32, Adapter>,
    descriptors: HashMap<u32, Descriptor>,
}
static ALL: Mutex<Option<All>> = Mutex::new(None);

fn all<T>(f: impl FnOnce(&mut All) -> T) -> T {
    f(ALL.lock().unwrap().get_or_insert_default())
}
fn with(at: u32, f: impl FnOnce(&mut Player) -> u64) -> u64 {
    all(|a| a.players.get_mut(&at).map_or(INVALID_STATE, f))
}

/// Longer work and calls into the program happen on a thread of the library, in order.
type Job = Box<dyn FnOnce(&mut Cpu) + Send>;
fn later(job: impl FnOnce(&mut Cpu) + Send + 'static) {
    static QUEUE: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (send, receive) = mpsc::channel::<Job>();
        let t = thread::create("movie events".into(), 1001, 0x1_0000, false);
        let t = t.unwrap_or_else(|| crate::stop("no stack left"));
        thread::start_host(t, thread::new_tls(), move |cpu| {
            for job in receive {
                job(cpu);
            }
        });
        send
    });
    let _ = queue.send(Box::new(job));
}
/// Calls one of the program's functions, if it gave one.
fn guest(cpu: &mut Cpu, function: u32, args: &[u64]) -> u64 {
    if function == 0 { 0 } else { thread::call(cpu, function, args) }
}

impl Player {
    fn tell(&self, event: u64, detail: u64, value: [u64; 2]) {
        let (handler, argument) = (self.handler, self.argument as u64);
        later(move |cpu| {
            guest(cpu, handler, &[argument, event << 32 | detail, value[0], value[1]]);
        });
    }
    /// `parameter` is what the program gave with the call.
    fn completed(&self, call: u64, result: u64, parameter: u64) {
        self.tell(CALL_COMPLETED, call, [result, parameter]);
    }
    fn go(&mut self, to: State) {
        self.state = to;
        self.tell(STATE_CHANGED, 0, [to as u64, 0]);
    }
}

fn initialize(c: &mut Call) -> u64 {
    let (at, handler, argument) = (c.arg(0), c.arg(2), c.arg(3));
    if at == 0 {
        return INVALID_ARGUMENT;
    }
    let p = Player {
        handler,
        argument,
        state: State::Initialized,
        descriptors: Vec::new(),
        repeat: 0,
        graphics: 0,
        sound: 0,
        stream: None,
        buffers: Vec::new(),
        sound_open: false,
        muted: false,
        paused: false,
        session: 0,
        playing: None,
        starts: 0,
        heard: (0, 0, 0),
    };
    all(|a| a.players.insert(at, p));
    0
}
fn finalize(c: &mut Call) -> u64 {
    let at = c.arg(0);
    let Some((p, own)) = all(|a| {
        let p = a.players.remove(&at)?;
        let own = [p.graphics, p.sound].map(|n| a.adapters.get(&n).copied().unwrap_or_default());
        Some((p, own))
    }) else {
        return INVALID_STATE;
    };
    if p.heard.0 != 0 {
        mem::SYSTEM.lock().unwrap().give(p.heard.0);
    }
    let buffers = p.buffers.clone();
    // Its thread has to end before the buffers go.
    drop(p);
    give_back(c.cpu, own[0], &buffers);
    for a in own {
        guest(c.cpu, a.functions[1], &[a.argument as u64]);
    }
    0
}

fn initialize_adapter(c: &mut Call, functions: usize) -> u64 {
    let (at, table, argument) = (c.arg(0), c.arg(1), c.arg(2));
    if at == 0 || table == 0 {
        return INVALID_ARGUMENT;
    }
    let mut a = Adapter { argument, ..Default::default() };
    for (n, f) in a.functions[..functions].iter_mut().enumerate() {
        *f = mem::r32(table + 4 * n as u32);
    }
    all(|all| all.adapters.insert(at, a));
    0
}
fn finalize_adapter(c: &mut Call) -> u64 {
    let at = c.arg(0);
    all(|a| a.adapters.remove(&at)).map_or(INVALID_STATE, |_| 0)
}
fn set_adapter(c: &mut Call, sound: bool) -> u64 {
    let (at, adapter) = (c.arg(0), c.arg(2));
    all(|all| {
        let (Some(p), Some(a)) = (all.players.get_mut(&at), all.adapters.get_mut(&adapter)) else {
            return INVALID_ARGUMENT;
        };
        a.player = at;
        *(if sound { &mut p.sound } else { &mut p.graphics }) = adapter;
        0
    })
}

fn boot(c: &mut Call) -> u64 {
    let (at, parameter) = (c.arg(0), c.long(1));
    all(|all| {
        let Some(p) = all.players.get_mut(&at).filter(|p| p.state == State::Initialized) else { return INVALID_STATE };
        p.go(State::Boot);
        for a in [p.graphics, p.sound].map(|n| all.adapters.get(&n).copied().unwrap_or_default()) {
            later(move |cpu| {
                guest(cpu, a.functions[0], &[a.argument as u64]);
            });
        }
        p.go(State::Closed);
        p.completed(CALL_BOOT, 0, parameter);
        0
    })
}

fn open(c: &mut Call) -> u64 {
    let at = c.arg(0);
    all(|all| {
        let Some(p) = all.players.get_mut(&at).filter(|p| p.state == State::Closed) else { return INVALID_STATE };
        let Some(&descriptor) = p.descriptors.first() else { return INVALID_STATE };
        let Some(uri) = all.descriptors.get(&descriptor).map(|d| d.uri.clone()) else { return INVALID_STATE };
        p.go(State::Open);
        later(move |_| {
            let r = play::open(&uri);
            all_opened(at, descriptor, uri, r);
        });
        0
    })
}
fn all_opened(at: u32, descriptor: u32, uri: String, r: anyhow::Result<mech_movie::Movie>) {
    all(|all| {
        let Some(p) = all.players.get_mut(&at) else { return };
        match r {
            Ok(m) => {
                let s = Stream { descriptor, uri, size: m.size, channels: m.sound.map_or(0, |s| s.channels) };
                if let Some(d) = all.descriptors.get_mut(&descriptor) {
                    d.stream = Some(s.clone());
                }
                p.stream = Some(s);
                p.session += 1;
                p.go(State::Opened);
                p.tell(STREAM_OPENED, 0, [descriptor as u64, 0]);
                p.completed(CALL_OPEN, 0, 0);
            }
            Err(e) => {
                eprintln!("movie: {e:#}");
                p.tell(ERROR_OCCURRED, 0, [UNSUPPORTED_STREAM, 0]);
                p.go(State::Closed);
                p.completed(CALL_OPEN, UNSUPPORTED_STREAM, 0);
            }
        }
    });
}

/// Asks the program for memory for the pictures, off its own threads as the library does.
fn open_video(c: &mut Call) -> u64 {
    let (at, index) = (c.arg(0), c.long(1));
    all(|all| {
        let Some(p) = all.players.get_mut(&at) else { return INVALID_STATE };
        let Some(s) = p.stream.clone().filter(|_| p.state == State::Opened && p.buffers.is_empty()) else {
            return INVALID_STATE;
        };
        let (a, session) = (all.adapters.get(&p.graphics).copied().unwrap_or_default(), p.session);
        later(move |cpu| {
            let list = mem::SYSTEM.lock().unwrap().take(MOST_BUFFERS * 4 + 0x20, 16);
            let list = list.unwrap_or_else(|| crate::stop("no memory for the list of a movie's pictures"));
            let bytes = (s.size[0] * s.size[1] * 4) as u64;
            let n = guest(cpu, a.functions[3], &[a.argument as u64, bytes, BUFFERS as u64, list as u64]) as u32;
            let buffers: Vec<u32> = (0..n.min(MOST_BUFFERS)).map(|n| mem::r32(list + 4 * n)).collect();
            let format = list + MOST_BUFFERS * 4;
            put_video_format(format, s.size);
            guest(cpu, a.functions[2], &[a.argument as u64, format as u64, session as u64]);
            mem::SYSTEM.lock().unwrap().give(list);
            let bad = !(BUFFERS..=MOST_BUFFERS).contains(&n) || buffers.contains(&0);
            with(at, |p| {
                p.buffers = buffers;
                if bad {
                    eprintln!("movie: the program gave {n} buffers for pictures: {:x?}", p.buffers);
                    p.tell(ERROR_OCCURRED, 0, [MEMORY, 0]);
                } else {
                    p.tell(PART_OPENED, 0, [VIDEO, index]);
                }
                p.completed(CALL_OPEN_VIDEO, if bad { MEMORY } else { 0 }, index);
                0
            });
        });
        0
    })
}
fn open_sound(c: &mut Call) -> u64 {
    let (at, index) = (c.arg(0), c.long(1));
    all(|all| {
        let Some(p) = all.players.get_mut(&at) else { return INVALID_STATE };
        let Some(s) = p.stream.as_ref().filter(|s| p.state == State::Opened && s.channels != 0) else {
            return INVALID_STATE;
        };
        let (a, session) = (all.adapters.get(&p.sound).copied().unwrap_or_default(), p.session);
        let channels = s.channels;
        p.sound_open = true;
        later(move |cpu| {
            let format = mem::SYSTEM.lock().unwrap().take(0x20, 16);
            let format = format.unwrap_or_else(|| crate::stop("no memory for the format of a movie's sound"));
            put_sound_format(format, channels);
            guest(cpu, a.functions[2], &[a.argument as u64, format as u64, session as u64]);
            mem::SYSTEM.lock().unwrap().give(format);
        });
        p.tell(PART_OPENED, 0, [SOUND, index]);
        p.completed(CALL_OPEN_SOUND, 0, index);
        0
    })
}

/// The command is five words of 8 bytes: how to start and to seek, both 1 for "play from the time given", and the time.
fn start(c: &mut Call) -> u64 {
    let (at, command) = (c.arg(0), c.arg(1));
    if command != 0 && (mem::r64(command) != 1 << 32 | 1 || (1..5).any(|n| mem::r64(command + 8 * n) != 0)) {
        let words: Vec<_> = (0..5).map(|n| mem::r64(command + 8 * n)).collect();
        crate::stop(&format!("a movie started in a way that is not written: {words:x?}"));
    }
    with(at, |p| {
        let Some(s) = p.stream.as_ref().filter(|_| p.state == State::Opened && !p.buffers.is_empty()) else {
            return INVALID_STATE;
        };
        p.starts += 1;
        let number = p.starts;
        let setup = Setup {
            uri: s.uri.clone(),
            buffers: p.buffers.clone(),
            by_sound: p.sound_open,
            channels: s.channels.max(1),
            repeat: p.repeat != 0,
            paused: p.paused,
        };
        p.go(State::Start);
        let playing = Playing::start(setup, move |r| later(move |_| ended(at, number, r)));
        p.playing = Some(playing);
        p.go(State::Running);
        p.tell(SESSION_STARTED, 0, [p.session as u64, 0]);
        p.completed(CALL_START, 0, 0);
        0
    })
}
/// The movie of that start is over.
fn ended(at: u32, number: u32, r: anyhow::Result<()>) {
    let mut old = None;
    with(at, |p| {
        if p.starts != number || p.playing.is_none() {
            return 0;
        }
        old = p.playing.take();
        if let Err(e) = r {
            eprintln!("movie: {e:#}");
            p.tell(ERROR_OCCURRED, 0, [UNSUPPORTED_STREAM, 0]);
        }
        p.tell(SOURCE_ENDED, 0, [0, 0]);
        p.go(State::Stop);
        p.go(State::Opened);
        0
    });
    drop(old);
}
fn stop(c: &mut Call) -> u64 {
    let mut old = None;
    let r = with(c.arg(0), |p| {
        if p.state != State::Running {
            return INVALID_STATE;
        }
        old = p.playing.take();
        p.go(State::Stop);
        p.go(State::Opened);
        p.completed(CALL_STOP, 0, 0);
        0
    });
    drop(old);
    r
}
fn pause(c: &mut Call) -> u64 {
    let pause = c.arg(1) as u8 != 0;
    with(c.arg(0), |p| {
        if let Some(playing) = &p.playing {
            playing.pause(pause);
        }
        if std::mem::replace(&mut p.paused, pause) != pause {
            p.tell(PAUSE_CHANGED, 0, [pause as u64, 0]);
        }
        0
    })
}

fn give_back(cpu: &mut Cpu, a: Adapter, buffers: &[u32]) {
    if buffers.is_empty() {
        return;
    }
    let bytes = buffers.len() as u32 * 4;
    let Some(list) = mem::SYSTEM.lock().unwrap().take(bytes, 16) else { crate::stop("no memory for a list") };
    for (n, b) in buffers.iter().enumerate() {
        mem::w32(list + 4 * n as u32, *b);
    }
    guest(cpu, a.functions[4], &[a.argument as u64, buffers.len() as u64, list as u64]);
    mem::SYSTEM.lock().unwrap().give(list);
}
fn close(c: &mut Call) -> u64 {
    let at = c.arg(0);
    let mut old = None;
    let r = all(|all| {
        let Some(p) = all.players.get_mut(&at) else { return INVALID_STATE };
        if !matches!(p.state, State::Closed | State::Opened | State::Running) {
            return INVALID_STATE;
        }
        old = p.playing.take();
        p.go(State::Close);
        let a = all.adapters.get(&p.graphics).copied().unwrap_or_default();
        let descriptor = match p.stream.take() {
            Some(s) => s.descriptor,
            None => p.descriptors.first().copied().unwrap_or(0),
        };
        p.descriptors.clear();
        (p.sound_open, p.muted) = (false, false);
        let buffers = std::mem::take(&mut p.buffers);
        later(move |cpu| {
            give_back(cpu, a, &buffers);
        });
        p.tell(STREAM_CLOSED, 0, [descriptor as u64, 0]);
        p.go(State::Closed);
        p.completed(CALL_CLOSE, 0, 0);
        0
    });
    drop(old);
    r
}

/// Runs something with the player of an adapter.
fn for_adapter(c: &Call, f: impl FnOnce(&mut Player) -> u64) -> u64 {
    let at = c.arg(0);
    all(|all| {
        let Some(a) = all.adapters.get(&at) else { return INVALID_STATE };
        all.players.get_mut(&a.player).map_or(INVALID_STATE, f)
    })
}

/// Red, green, blue and one more byte for each point, no gaps, 30000/1001 pictures per second, whole pictures.
fn put_video_format(at: u32, size: [usize; 2]) {
    let [width, height] = size;
    mem::bytes(at, 0x20).fill(0);
    mem::bytes(at, 4).copy_from_slice(&[1, 0, 8, 4]);
    mem::w16(at + 4, width as u16);
    mem::w16(at + 6, height as u16);
    mem::w32(at + 8, width as u32 * 4);
    mem::w32(at + 0xc, 0xff);
    // Points as wide as high.
    mem::w8(at + 0x11, 1);
}
/// 32-bit floating point, all channels of a sample together, 48000 per second.
fn put_sound_format(at: u32, channels: usize) {
    mem::bytes(at, 0x18).fill(0);
    mem::w8(at, 1);
    mem::w8(at + 1, channels as u8);
    mem::w16(at + 2, 256);
    mem::w32(at + 4, 48000);
}

/// Buffer, session, number, status, time.
fn put_frame(at: u32, buffer: u32, session: u32, number: u32, pts: u64) {
    mem::w32(at, buffer);
    mem::w32(at + 4, session);
    mem::w32(at + 8, number);
    mem::w32(at + 0xc, 0);
    mem::w64(at + 0x10, pts);
}
fn picture(c: &mut Call) -> u64 {
    let out = c.arg(1);
    for_adapter(c, |p| {
        let Some(f) = p.playing.as_ref().and_then(|p| p.frame()) else { return EMPTY };
        put_frame(out, f.buffer, p.session, f.number, f.pts);
        0
    })
}
fn sound(c: &mut Call) -> u64 {
    let (samples, out) = (c.arg(1), c.arg(2));
    for_adapter(c, |p| {
        let (Some(playing), Some(s)) = (&p.playing, &p.stream) else { return EMPTY };
        if !p.sound_open || samples == 0 {
            return EMPTY;
        }
        let bytes = samples * s.channels as u32 * 4;
        if p.heard.1 < bytes {
            let mut heap = mem::SYSTEM.lock().unwrap();
            if p.heard.0 != 0 {
                heap.give(p.heard.0);
            }
            let at = heap.take(bytes * SOUND_BUFFERS, 128);
            p.heard = (at.unwrap_or_else(|| crate::stop("no memory for a movie's sound")), bytes, 0);
        }
        let at = p.heard.0 + p.heard.2 % SOUND_BUFFERS * p.heard.1;
        let to = mem::bytes(at, bytes);
        let Some(pts) = playing.sound(to) else { return EMPTY };
        if p.muted {
            to.fill(0);
        }
        p.heard.2 += 1;
        put_frame(out, at, p.session, p.heard.2, pts + TICKS);
        0
    })
}

fn create_descriptor(c: &mut Call) -> u64 {
    let (kind, uri, out) = (c.arg(1), c.text(3), c.arg(4));
    if out == 0 {
        return INVALID_ARGUMENT;
    }
    let Some(at) = mem::SYSTEM.lock().unwrap().take(0x100, 16) else { return MEMORY };
    all(|a| a.descriptors.insert(at, Descriptor { kind, uri, stream: None }));
    mem::w32(out, at);
    0
}
fn destroy_descriptor(c: &mut Call) -> u64 {
    let at = c.arg(1);
    if all(|a| a.descriptors.remove(&at)).is_none() {
        return INVALID_ARGUMENT;
    }
    mem::SYSTEM.lock().unwrap().give(at);
    0
}
/// The database is an object of `cellPamf` in memory of the program: here the descriptor and the chosen stream.
fn create_database(c: &mut Call) -> u64 {
    let (at, database, size) = (c.arg(0), c.arg(1), c.arg(2));
    if database == 0 || size < 0x80 {
        return INVALID_ARGUMENT;
    }
    if !all(|a| a.descriptors.get(&at).is_some_and(|d| d.stream.is_some())) {
        return INVALID_STATE;
    }
    mem::bytes(database, size).fill(0);
    mem::w32(database, at);
    0
}

// A result that one thread sets and others wait for: flag at 8, result at 12.
static FUTURES: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

fn set_future(at: u32, set: bool, result: u32) -> u64 {
    if at == 0 {
        return INVALID_ARGUMENT;
    }
    let _g = FUTURES.0.lock().unwrap();
    mem::w32(at + 8, set as u32);
    mem::w32(at + 12, result);
    FUTURES.1.notify_all();
    0
}
fn get_future(c: &mut Call) -> u64 {
    let (at, time, out) = (c.arg(0), c.long(1), c.arg(2));
    if at == 0 {
        return INVALID_ARGUMENT;
    }
    let g = FUTURES.0.lock().unwrap();
    let unset = |_: &mut ()| mem::r32(at + 8) == 0;
    if time == 0 {
        drop(FUTURES.1.wait_while(g, unset).unwrap());
    } else if FUTURES.1.wait_timeout_while(g, Duration::from_micros(time), unset).unwrap().1.timed_out() {
        return CANCEL;
    }
    if out != 0 {
        mem::w32(out, mem::r32(at + 12));
    }
    0
}

/// Settings for the decoder and for how pictures and sound stay together, which the player does by itself.
fn setting(_: &mut Call) -> u64 {
    0
}
/// Pictures always have the size and the colours the program asks for in the known cases.
fn prefer(c: &mut Call) -> u64 {
    let want = c.arg(1);
    let (coding, bits) = (mem::r8(want), mem::r8(want + 2));
    if coding != 1 || bits != 8 {
        crate::stop(&format!("movie pictures of kind {coding} with {bits} bits are not written"));
    }
    if std::env::var_os("MECH_FILES").is_some() {
        eprintln!("movie pictures wanted: {:x?}", mem::bytes(want, 0x20));
    }
    0
}

pub const LIBRARY: Library = &[
    ("cellSailMemAllocatorInitialize", setting),
    ("cellSailFutureInitialize", |c| set_future(c.arg(0), false, 0)),
    ("cellSailFutureFinalize", setting),
    ("cellSailFutureSet", |c| set_future(c.arg(0), true, c.arg(1))),
    ("cellSailFutureGet", get_future),
    ("cellSailPlayerInitialize2", initialize),
    ("cellSailPlayerFinalize", finalize),
    ("cellSailPlayerBoot", boot),
    ("cellSailPlayerCreateDescriptor", create_descriptor),
    ("cellSailPlayerDestroyDescriptor", destroy_descriptor),
    ("cellSailPlayerAddDescriptor", |c| {
        let d = c.arg(1);
        with(c.arg(0), |p| {
            p.descriptors.push(d);
            0
        })
    }),
    ("cellSailPlayerOpenStream", open),
    ("cellSailPlayerCloseStream", close),
    ("cellSailPlayerReplaceEventHandler", |c| {
        let (handler, argument) = (c.arg(1), c.arg(2));
        with(c.arg(0), |p| {
            (p.handler, p.argument) = (handler, argument);
            0
        })
    }),
    ("cellSailPlayerSetRepeatMode", |c| {
        let mode = c.arg(1) as u64;
        with(c.arg(0), |p| {
            if let Some(playing) = &p.playing {
                playing.repeat(mode != 0);
            }
            std::mem::replace(&mut p.repeat, mode)
        })
    }),
    ("cellSailPlayerSetParameter", setting),
    ("cellSailPlayerSetSoundAdapter", |c| set_adapter(c, true)),
    ("cellSailPlayerSetGraphicsAdapter", |c| set_adapter(c, false)),
    ("cellSailPlayerUnsubscribeEvent", setting),
    ("cellSailPlayerOpenEsAudio", open_sound),
    ("cellSailPlayerOpenEsVideo", open_video),
    ("cellSailPlayerSetEsAudioMuted", |c| {
        // There is one stream of sound at most.
        let (index, muted) = (c.arg(1), c.arg(2) != 0);
        with(c.arg(0), |p| {
            if index != 0 || !p.sound_open {
                return INVALID_STATE;
            }
            p.muted = muted;
            0
        })
    }),
    ("cellSailPlayerSetPaused", pause),
    ("cellSailPlayerStart", start),
    ("cellSailPlayerStop", stop),
    ("cellSailDescriptorSetAutoSelection", setting),
    ("cellSailDescriptorCreateDatabase", create_database),
    ("cellSailDescriptorDestroyDatabase", setting),
    ("cellSailDescriptorGetStreamType", |c| {
        let at = c.arg(0);
        all(|a| a.descriptors.get(&at).map_or(INVALID_ARGUMENT, |d| d.kind as u64))
    }),
    ("cellSailSoundAdapterInitialize", |c| initialize_adapter(c, 3)),
    ("cellSailSoundAdapterFinalize", finalize_adapter),
    ("cellSailSoundAdapterGetFormat", |c| {
        let out = c.arg(1);
        for_adapter(c, |p| {
            let Some(s) = &p.stream else { return EMPTY };
            put_sound_format(out, s.channels);
            0
        })
    }),
    ("cellSailSoundAdapterGetFrame", sound),
    ("cellSailSoundAdapterUpdateAvSync", setting),
    ("cellSailGraphicsAdapterInitialize", |c| initialize_adapter(c, 5)),
    ("cellSailGraphicsAdapterFinalize", finalize_adapter),
    ("cellSailGraphicsAdapterSetPreferredFormat", prefer),
    ("cellSailGraphicsAdapterGetFormat", |c| {
        let out = c.arg(1);
        for_adapter(c, |p| {
            let Some(s) = &p.stream else { return EMPTY };
            put_video_format(out, s.size);
            0
        })
    }),
    ("cellSailGraphicsAdapterGetFrame", picture),
    ("cellSailGraphicsAdapterPtsToTimePosition", |c| {
        let (pts, out) = (c.long(1), c.arg(2));
        // The program's mark for "no picture yet".
        if out == 0 || pts == u32::MAX as u64 || pts < TICKS {
            return INVALID_ARGUMENT;
        }
        // The streams begin at one second; the answer is in microseconds.
        mem::w64(out, (pts - TICKS) * 100 / 9);
        0
    }),
    ("cellSailGraphicsAdapterUpdateAvSync", setting),
];

const PAMF_NOT_FOUND: u64 = 0x8061_0501;
const PAMF_INVALID: u64 = 0x8061_0502;
/// Kinds of streams: these two exist, and groups of kinds.
const MPEG2: u32 = 1;
const LPCM: u32 = 3;
const ANY_VIDEO: u32 = 20;
const ANY_SOUND: u32 = 21;
const ANY: u32 = 22;

/// Kinds of the streams of the movie a reader looks at, and the channels of its sound.
fn read(reader: u32, f: impl FnOnce(&[u32], usize) -> u64) -> u64 {
    let at = mem::r32(reader);
    let Some(channels) = all(|a| Some(a.descriptors.get(&at)?.stream.as_ref()?.channels)) else { return PAMF_INVALID };
    f(if channels == 0 { &[MPEG2] } else { &[MPEG2, LPCM] }, channels)
}
fn is(kind: u32, wanted: u32) -> bool {
    match wanted {
        ANY => true,
        ANY_VIDEO => kind == MPEG2,
        ANY_SOUND => kind == LPCM,
        w => kind == w,
    }
}

pub const PAMF: Library = &[
    ("cellPamfReaderGetNumberOfSpecificStreams", |c| {
        let want = c.arg(1) & 0xff;
        read(c.arg(0), |kinds, _| kinds.iter().filter(|k| is(**k, want)).count() as u64)
    }),
    ("cellPamfReaderSetStreamWithTypeAndIndex", |c| {
        let (reader, want, index) = (c.arg(0), c.arg(1) & 0xff, c.arg(2) as usize & 0xff);
        read(reader, |kinds, _| match kinds.iter().enumerate().filter(|k| is(*k.1, want)).nth(index) {
            Some((n, _)) => {
                mem::w32(reader + 4, n as u32);
                n as u64
            }
            None => PAMF_NOT_FOUND,
        })
    }),
    ("cellPamfReaderGetStreamTypeAndChannel", |c| {
        let (reader, kind, channel) = (c.arg(0), c.arg(1), c.arg(2));
        read(reader, |kinds, _| {
            mem::w8(kind, kinds[mem::r32(reader + 4) as usize] as u8);
            mem::w8(channel, 0);
            0
        })
    }),
    ("cellPamfReaderGetStreamInfo", |c| {
        let (reader, out, size) = (c.arg(0), c.arg(1), c.arg(2));
        read(reader, |kinds, channels| {
            if kinds[mem::r32(reader + 4) as usize] != LPCM || size < 8 {
                crate::stop("details of a movie's video are not written");
            }
            // 48000 samples per second, channels, 16 bits.
            mem::w32(out, 1);
            mem::w32(out + 4, (channels as u32) << 24 | 1);
            0
        })
    }),
];
