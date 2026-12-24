//! One movie while it plays: a thread decodes ahead, the program takes pictures and sound when it needs them.

use crate::mem;
use anyhow::{Context, Result, ensure};
use mech_movie::Movie;
use std::collections::VecDeque;
use std::io::{BufReader, Read};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Times of the streams are counted in 1/90000 s.
pub const TICKS: u64 = 90_000;

/// Opens a file the way the program names it.
pub fn open(uri: &str) -> Result<Movie> {
    struct File(crate::vfs::Handle);
    impl Read for File {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(out)
        }
    }
    let path = uri.strip_prefix("x-cell-fs://").unwrap_or(uri);
    let file = crate::hle::fs::open_to_read(path).ok().with_context(|| format!("no file {uri}"))?;
    Movie::open(Box::new(BufReader::with_capacity(0x4_0000, File(file)))).with_context(|| uri.to_string())
}

/// Pictures wait in the program's buffers, which are used in turn. This many stay as they are behind the newest one the
/// program took, because the graphics processor may still read them.
const BEHIND: usize = 3;
/// How much sound is kept ready beyond the newest decoded picture, in samples.
const SOUND_AHEAD: usize = 4800;

pub struct Frame {
    pub buffer: u32,
    /// Counts from 1 over all repetitions.
    pub number: u32,
    /// In the stream, in 1/90000 s.
    pub pts: u64,
    /// When to show it, in samples of 1/48000 s since the start.
    due: u64,
}

struct Inside {
    stop: bool,
    paused: bool,
    /// The first picture and its sound are there. Time does not run before.
    begun: bool,
    /// Begin again after the last picture.
    repeat: bool,
    ready: VecDeque<Frame>,
    sound: VecDeque<i16>,
    /// Samples that the program took, silence included.
    taken: u64,
    /// Numbers of all channels that came too late, so silence went in their place. They are left out when they come, or all
    /// that follows would be late too.
    owed: usize,
    /// How many there were in all.
    missed: usize,
    /// Without sound the time comes from here: what passed before the last pause, and since when it runs.
    passed: Duration,
    since: Option<Instant>,
    /// When the last picture ends, once it is known.
    end: Option<u64>,
}

struct Shared {
    inside: Mutex<Inside>,
    changed: Condvar,
    /// Sound is played, so it gives the time.
    by_sound: bool,
    channels: usize,
}

impl Inside {
    /// Starts or stops the time after a change.
    fn run(&mut self) {
        let run = self.begun && !self.paused;
        if let (false, Some(s)) = (run, self.since) {
            self.passed += s.elapsed();
            self.since = None;
        } else if run && self.since.is_none() {
            self.since = Some(Instant::now());
        }
    }
    fn leave_out_late(&mut self) {
        let n = self.owed.min(self.sound.len());
        self.sound.drain(..n);
        self.owed -= n;
    }
    fn now(&self, by_sound: bool) -> u64 {
        if by_sound {
            return self.taken;
        }
        let passed = self.passed + self.since.map_or(Duration::ZERO, |s| s.elapsed());
        (passed.as_micros() * 48 / 1000) as u64
    }
}

/// Dropping it stops the thread and waits for it; nothing writes into the buffers afterwards.
pub struct Playing {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

pub struct Setup {
    pub uri: String,
    pub buffers: Vec<u32>,
    pub by_sound: bool,
    pub channels: usize,
    pub repeat: bool,
    pub paused: bool,
}

impl Playing {
    /// `over` is called once from the decoding thread, when the last picture has been shown or decoding failed.
    pub fn start(s: Setup, over: impl FnOnce(Result<()>) + Send + 'static) -> Playing {
        let inside = Inside {
            stop: false,
            paused: s.paused,
            begun: false,
            repeat: s.repeat,
            ready: VecDeque::new(),
            sound: VecDeque::new(),
            taken: 0,
            owed: 0,
            missed: 0,
            passed: Duration::ZERO,
            since: None,
            end: None,
        };
        let shared = Arc::new(Shared {
            inside: Mutex::new(inside),
            changed: Condvar::new(),
            by_sound: s.by_sound,
            channels: s.channels,
        });
        let mine = shared.clone();
        let thread = std::thread::Builder::new().name("movie".into()).spawn(move || {
            let r = decode(&mine, &s).map(|()| {
                let mut i = mine.inside.lock().unwrap();
                // Nobody wakes this up when time passes.
                while !i.stop && i.end.is_some_and(|end| i.now(mine.by_sound) < end) {
                    i = mine.changed.wait_timeout(i, Duration::from_millis(5)).unwrap().0;
                }
            });
            if !mine.inside.lock().unwrap().stop {
                over(r);
            }
        });
        Playing { shared, thread: Some(thread.expect("a thread for the movie")) }
    }

    pub fn pause(&self, pause: bool) {
        let mut i = self.shared.inside.lock().unwrap();
        i.paused = pause;
        i.run();
    }

    /// Counts at the last picture. The program sets this right after it starts the movie.
    pub fn repeat(&self, repeat: bool) {
        self.shared.inside.lock().unwrap().repeat = repeat;
    }

    /// The newest picture whose time has come, if the program does not have it yet. Older ones are left out.
    pub fn frame(&self) -> Option<Frame> {
        let mut i = self.shared.inside.lock().unwrap();
        let now = i.now(self.shared.by_sound);
        let mut last = None;
        while i.ready.front().is_some_and(|f| f.due <= now) {
            last = i.ready.pop_front();
        }
        if last.is_some() {
            self.shared.changed.notify_all();
        }
        last
    }

    /// Fills `out` with the next samples of all channels, as 32-bit numbers from -1 to 1. Returns the time of the first
    /// one in 1/90000 s, or `None` during a pause and before the start.
    pub fn sound(&self, out: &mut [u8]) -> Option<u64> {
        let mut i = self.shared.inside.lock().unwrap();
        i.since?;
        i.leave_out_late();
        let channels = self.shared.channels;
        let at = i.taken;
        i.taken += (out.len() / 4 / channels) as u64;
        let have = i.sound.len().min(out.len() / 4);
        if i.end.is_none() {
            i.owed += out.len() / 4 - have;
            i.missed += out.len() / 4 - have;
        }
        let (now, silent) = out.split_at_mut(have * 4);
        for (out, all) in now.chunks_exact_mut(4 * channels).zip(i.sound.make_contiguous().chunks_exact(channels)) {
            for (n, out) in out.chunks_exact_mut(4).enumerate() {
                // Left, right, middle, left and right behind, low tones; the program wants the low tones fourth.
                let from = if channels == 6 { [0, 1, 2, 5, 3, 4][n] } else { n };
                out.copy_from_slice(&(all[from] as f32 / 32768.0).to_be_bytes());
            }
        }
        silent.fill(0);
        i.sound.drain(..have);
        self.shared.changed.notify_all();
        Some(at * TICKS / 48000)
    }
}
impl Drop for Playing {
    fn drop(&mut self) {
        let mut i = self.shared.inside.lock().unwrap();
        i.stop = true;
        if i.missed > 0 {
            eprintln!("note: {} ms of a movie's sound came too late", i.missed / self.shared.channels / 48);
        }
        drop(i);
        self.shared.changed.notify_all();
        let t = self.thread.take().unwrap();
        // The thread itself may be what ends the player.
        if t.thread().id() != std::thread::current().id() {
            let _ = t.join();
        }
    }
}

fn decode(shared: &Shared, s: &Setup) -> Result<()> {
    let room = s.buffers.len() - BEHIND;
    let (mut number, mut begin) = (0, 0);
    loop {
        let mut m = open(&s.uri)?;
        let bytes = (m.size[0] * m.size[1] * 4) as u32;
        let (mut n, mut heard) = (0, 0);
        let mut listen = |m: &mut Movie| {
            let new = m.samples(usize::MAX / 16);
            heard += new.len() / s.channels;
            if shared.by_sound {
                shared.inside.lock().unwrap().sound.extend(new);
            }
            heard
        };
        while let Some(p) = m.picture()? {
            ensure!([p.width, p.height] == m.size, "a picture of {}x{} in {:?}", p.width, p.height, m.size);
            let (_, (rate, per)) = m.format().context("a picture without a format")?;
            // Pictures and samples begin at the same time in all movies there are.
            let at = |n: u64, unit: u64| n * unit * per as u64 / rate as u64;
            // The sound of a picture can come well after it in the file.
            let want = at(n + 1, 48000) as usize + SOUND_AHEAD;
            let have = listen(&mut m);
            m.need_samples(want.saturating_sub(have))?;
            listen(&mut m);
            // The one that is written now also needs a buffer.
            let full = |i: &mut Inside| !i.stop && i.ready.len() + 1 > room;
            if shared.changed.wait_while(shared.inside.lock().unwrap(), full).unwrap().stop {
                return Ok(());
            }
            let buffer = s.buffers[number % s.buffers.len()];
            p.rgba(m.matrix, mem::bytes(buffer, bytes));
            number += 1;
            let pts = m.starts()[0].unwrap_or(TICKS) + at(n, TICKS);
            let due = begin + at(n, 48000);
            let mut i = shared.inside.lock().unwrap();
            i.ready.push_back(Frame { buffer, number: number as u32, pts, due });
            i.begun = true;
            i.run();
            n += 1;
        }
        listen(&mut m);
        let (_, (rate, per)) = m.format().context("a movie without a picture")?;
        begin += n * 48000 * per as u64 / rate as u64;
        let mut i = shared.inside.lock().unwrap();
        if !i.repeat {
            i.end = Some(begin);
            return Ok(());
        }
        // The sound of the next repetition has to start with its first picture.
        let left = begin.saturating_sub(i.taken) as usize * s.channels;
        if shared.by_sound {
            i.leave_out_late();
            i.sound.resize(left, 0);
            i.owed = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_sound_does_not_delay_what_follows() {
        let inside = Inside {
            stop: false,
            paused: false,
            begun: true,
            repeat: false,
            ready: VecDeque::new(),
            sound: VecDeque::from([0x4000]),
            taken: 0,
            owed: 0,
            missed: 0,
            passed: Duration::ZERO,
            since: Some(Instant::now()),
            end: None,
        };
        let shared = Shared { inside: Mutex::new(inside), changed: Condvar::new(), by_sound: true, channels: 1 };
        let p = Playing { shared: Arc::new(shared), thread: Some(std::thread::spawn(|| ())) };
        let take = || {
            let mut out = [0; 12];
            p.sound(&mut out).unwrap();
            [0, 4, 8].map(|n| (f32::from_be_bytes(out[n..n + 4].try_into().unwrap()) * 32768.0) as i16)
        };
        let come = |s: &[i16]| p.shared.inside.lock().unwrap().sound.extend(s);
        assert_eq!(take(), [0x4000, 0, 0]);
        // The second and third come now, and one of the next three.
        come(&[2, 3, 4]);
        assert_eq!(take(), [4, 0, 0]);
        come(&[5, 6, 7, 8, 9]);
        assert_eq!(take(), [7, 8, 9]);
    }
}
