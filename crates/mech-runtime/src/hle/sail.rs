//! The movie player: its objects, states and events. Decoding is not written yet, so opening a stream ends with the
//! error the library has for streams it does not support, sent the way the library sends it.

use super::{Call, Library};
use crate::{mem, once, thread};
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
const STREAM_CLOSED: u64 = 5;

const CALL_BOOT: u64 = 1;
const CALL_OPEN: u64 = 2;
const CALL_CLOSE: u64 = 3;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Initialized = 0,
    Boot = 1,
    Closed = 2,
    Open = 3,
    Close = 8,
}

struct Player {
    handler: u32,
    argument: u32,
    state: State,
    streams: Vec<u32>,
    repeat: u64,
}
static PLAYERS: Mutex<Option<HashMap<u32, Player>>> = Mutex::new(None);

/// Something to tell a program: its function, its argument, the event, and two values.
type Event = (u32, u32, u64, [u64; 2]);

/// Events are sent from a thread of the library, in order.
fn send(e: Event) {
    static QUEUE: OnceLock<mpsc::Sender<Event>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (send, receive) = mpsc::channel::<Event>();
        let t = thread::create("movie events".into(), 1001, 0x1_0000, false);
        let t = t.unwrap_or_else(|| crate::stop("no stack left"));
        thread::start_host(t, thread::new_tls(), move |cpu| {
            for (handler, argument, event, value) in receive {
                thread::call(cpu, handler, &[argument as u64, event, value[0], value[1]]);
            }
        });
        send
    });
    let _ = queue.send(e);
}

fn with(c: &Call, f: impl FnOnce(&mut Player) -> u64) -> u64 {
    match PLAYERS.lock().unwrap().get_or_insert_default().get_mut(&c.arg(0)) {
        Some(p) => f(p),
        None => INVALID_STATE,
    }
}

impl Player {
    fn tell(&self, event: u64, detail: u64, value: u64) {
        if self.handler != 0 {
            send((self.handler, self.argument, event << 32 | detail, [value, 0]));
        }
    }
    /// `parameter` is what the program gave with the call.
    fn completed(&self, call: u64, result: u64, parameter: u64) {
        if self.handler != 0 {
            send((self.handler, self.argument, CALL_COMPLETED << 32 | call, [result, parameter]));
        }
    }
    fn go(&mut self, to: State) {
        self.state = to;
        self.tell(STATE_CHANGED, 0, to as u64);
    }
}

fn initialize(c: &mut Call) -> u64 {
    let (at, handler, argument) = (c.arg(0), c.arg(2), c.arg(3));
    if at == 0 {
        return INVALID_ARGUMENT;
    }
    let p = Player { handler, argument, state: State::Initialized, streams: Vec::new(), repeat: 0 };
    PLAYERS.lock().unwrap().get_or_insert_default().insert(at, p);
    0
}
fn finalize(c: &mut Call) -> u64 {
    match PLAYERS.lock().unwrap().get_or_insert_default().remove(&c.arg(0)) {
        Some(_) => 0,
        None => INVALID_STATE,
    }
}

fn boot(c: &mut Call) -> u64 {
    let parameter = c.long(1);
    with(c, |p| {
        if p.state != State::Initialized {
            return INVALID_STATE;
        }
        p.go(State::Boot);
        p.go(State::Closed);
        p.completed(CALL_BOOT, 0, parameter);
        0
    })
}
fn open(c: &mut Call) -> u64 {
    with(c, |p| {
        if p.state != State::Closed || p.streams.is_empty() {
            return INVALID_STATE;
        }
        once!("movies are not written: opening one ends with \"unsupported stream\"");
        p.go(State::Open);
        p.tell(ERROR_OCCURRED, 0, UNSUPPORTED_STREAM);
        p.go(State::Closed);
        p.completed(CALL_OPEN, UNSUPPORTED_STREAM, 0);
        0
    })
}
fn close(c: &mut Call) -> u64 {
    with(c, |p| {
        if p.state != State::Closed {
            return INVALID_STATE;
        }
        p.go(State::Close);
        let streams = std::mem::take(&mut p.streams);
        p.tell(STREAM_CLOSED, 0, streams.first().copied().unwrap_or(0) as u64);
        p.go(State::Closed);
        p.completed(CALL_CLOSE, 0, 0);
        0
    })
}

const DESCRIPTOR: u32 = 0x100;

fn create_descriptor(c: &mut Call) -> u64 {
    let (kind, out) = (c.arg(1), c.arg(4));
    if out == 0 {
        return INVALID_ARGUMENT;
    }
    let Some(at) = mem::SYSTEM.lock().unwrap().take(DESCRIPTOR, 16) else { return MEMORY };
    mem::w32(at, kind);
    mem::w32(out, at);
    0
}
fn destroy_descriptor(c: &mut Call) -> u64 {
    match c.arg(1) != 0 && mem::SYSTEM.lock().unwrap().give(c.arg(1)).is_some() {
        true => 0,
        false => INVALID_ARGUMENT,
    }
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

/// Playing and what belongs to it needs an open stream, which cannot be yet.
fn needs_stream(_: &mut Call) -> u64 {
    INVALID_STATE
}
/// No pictures or sounds arrive without a stream.
fn no_frame(_: &mut Call) -> u64 {
    EMPTY
}
/// Settings for the decoder.
fn setting(_: &mut Call) -> u64 {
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
        with(c, |p| {
            p.streams.push(d);
            0
        })
    }),
    ("cellSailPlayerOpenStream", open),
    ("cellSailPlayerCloseStream", close),
    ("cellSailPlayerReplaceEventHandler", |c| {
        let (handler, argument) = (c.arg(1), c.arg(2));
        with(c, |p| {
            (p.handler, p.argument) = (handler, argument);
            0
        })
    }),
    ("cellSailPlayerSetRepeatMode", |c| {
        let mode = c.arg(1) as u64;
        with(c, |p| std::mem::replace(&mut p.repeat, mode))
    }),
    ("cellSailPlayerSetParameter", setting),
    ("cellSailPlayerSetSoundAdapter", setting),
    ("cellSailPlayerSetGraphicsAdapter", setting),
    ("cellSailPlayerUnsubscribeEvent", setting),
    ("cellSailPlayerOpenEsAudio", needs_stream),
    ("cellSailPlayerOpenEsVideo", needs_stream),
    ("cellSailPlayerSetEsAudioMuted", needs_stream),
    ("cellSailPlayerSetPaused", needs_stream),
    ("cellSailPlayerStart", needs_stream),
    ("cellSailPlayerStop", needs_stream),
    ("cellSailDescriptorSetAutoSelection", setting),
    ("cellSailDescriptorCreateDatabase", needs_stream),
    ("cellSailDescriptorDestroyDatabase", needs_stream),
    ("cellSailDescriptorGetStreamType", |c| {
        mem::w32(c.arg(1), mem::r32(c.arg(0)));
        0
    }),
    ("cellSailSoundAdapterInitialize", setting),
    ("cellSailSoundAdapterFinalize", setting),
    ("cellSailSoundAdapterGetFormat", no_frame),
    ("cellSailSoundAdapterGetFrame", no_frame),
    ("cellSailSoundAdapterUpdateAvSync", setting),
    ("cellSailGraphicsAdapterInitialize", setting),
    ("cellSailGraphicsAdapterFinalize", setting),
    ("cellSailGraphicsAdapterSetPreferredFormat", setting),
    ("cellSailGraphicsAdapterGetFormat", no_frame),
    ("cellSailGraphicsAdapterGetFrame", no_frame),
    ("cellSailGraphicsAdapterPtsToTimePosition", needs_stream),
    ("cellSailGraphicsAdapterUpdateAvSync", setting),
];
