//! Host sound output.
//!
//! The program's blocks are added up to one block of stereo at 48 kHz, which goes through a short queue to the host's
//! device. The queue also sets the pace: the device's clock is the one that is heard, so blocks are taken from the
//! program a little faster or slower to follow it.
//!
//! `MECH_SOUND=file.wav` writes the sound to a file. With `MECH_HEADLESS` nothing is played.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RATE: u32 = 48_000;
/// Stereo frames that should wait for the device: 40 ms.
const WANTED: usize = 1920;
const MOST: usize = 3 * WANTED;
/// How long to wait before looking for a device again, when there is none.
const LOOK: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Queue {
    frames: VecDeque<[f32; 2]>,
    /// False until the queue has filled up, at the start and after it ran empty.
    going: bool,
    /// How often it ran empty.
    empty: u32,
}
/// The queue, and whether the device is gone.
type Shared = Arc<(Mutex<Queue>, AtomicBool)>;

pub struct Output {
    mix: Vec<[f32; 2]>,
    limiter: Limiter,
    device: Option<(cpal::Stream, Shared)>,
    /// When to look for a device again. `None` if nothing should be played.
    look: Option<Instant>,
    file: Option<(File, u32)>,
}

impl Output {
    pub fn new() -> Output {
        let file = std::env::var_os("MECH_SOUND").and_then(|p| {
            let f = File::create(&p).and_then(|mut f| f.write_all(&wav_head(0)).map(|()| f));
            f.map_err(|e| eprintln!("{}: {e}", p.display())).ok()
        });
        let silent = std::env::var_os("MECH_HEADLESS").is_some();
        let device = if silent { None } else { open().map_err(|e| eprintln!("no sound: {e}")).ok() };
        let look = (!silent).then(Instant::now);
        Output { mix: Vec::new(), limiter: Limiter::new(), device, look, file: file.map(|f| (f, 0)) }
    }

    /// Headphones can be pulled out, and the system's sound can start later than the program.
    fn look_again(&mut self) {
        let lost = self.device.as_ref().is_none_or(|d| d.1.1.load(Relaxed));
        if !lost || self.look.is_none_or(|l| l.elapsed() < LOOK) {
            return;
        }
        self.device = None;
        if let Ok(d) = open() {
            eprintln!("note: there is a sound output again");
            self.device = Some(d);
        }
        self.look = Some(Instant::now());
    }

    /// Frames that wait for the device, and how often it had none. `None` without a device.
    pub fn level(&self) -> Option<(usize, u32)> {
        self.device.as_ref().map(|d| d.1.0.lock().unwrap()).map(|q| (q.frames.len(), q.empty))
    }

    /// Frames that the device can do without for a moment, if some have to stay.
    pub fn spare(&self, stay: usize) -> usize {
        self.level().map_or(0, |l| l.0.saturating_sub(stay))
    }

    /// Adds one block of big-endian 32-bit float samples, interleaved.
    pub fn add(&mut self, samples: &[u8], channels: u32) {
        let width = channels as usize * 4;
        self.mix.resize(self.mix.len().max(samples.len() / width), [0.0; 2]);
        for (to, frame) in self.mix.iter_mut().zip(samples.chunks_exact(width)) {
            let at = |n: usize| f32::from_be_bytes(frame[n * 4..n * 4 + 4].try_into().unwrap());
            let v = to_stereo(channels, at);
            (to[0], to[1]) = (to[0] + v[0], to[1] + v[1]);
        }
    }

    /// Sends off what was added since the last time. Returns how much longer or shorter the next block should take.
    pub fn finish(&mut self, frames: usize) -> f64 {
        self.mix.resize(frames, [0.0; 2]);
        self.limiter.pass(&mut self.mix);
        if let Some((f, n)) = &mut self.file {
            let raw = |v: f32| ((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes();
            let data: Vec<u8> = self.mix.iter().flatten().flat_map(|v| raw(*v)).collect();
            *n += data.len() as u32;
            let done = f.write_all(&data).and_then(|()| {
                f.seek(SeekFrom::Start(0))?;
                f.write_all(&wav_head(*n))?;
                f.seek(SeekFrom::End(0))
            });
            if let Err(e) = done {
                eprintln!("MECH_SOUND: {e}");
                self.file = None;
            }
        }
        self.look_again();
        let mut pace = 1.0;
        if let Some((_, q)) = &self.device {
            let mut q = q.0.lock().unwrap();
            let loud = (100 - crate::options().quieter.min(100)) as f32 / 100.0;
            q.frames.extend(self.mix.iter().map(|f| f.map(|v| v * loud)));
            let level = q.frames.len();
            if level > MOST {
                q.frames.drain(..level - WANTED);
            }
            pace = 1.0 + (level as f64 / WANTED as f64 - 1.0).clamp(-1.0, 1.0) * 0.005;
        }
        self.mix.clear();
        pace
    }
}

/// Joining eight channels in two can be louder than the output allows. All of it becomes 3 dB quieter, which is about the
/// level that RPCS3 plays the same music at, and what still stands out is turned down for a moment instead of being cut off, which would crackle.
/// The sound comes one block later for it.
struct Limiter {
    held: Vec<[f32; 2]>,
    /// The highest gain that the held block can take, and the one that it starts with, below full.
    room: f32,
    start: f32,
}
impl Limiter {
    const LOUDEST: f32 = 0.99;
    /// How much the gain may rise from one block to the next, which last 5 ms.
    const RISE: f32 = 0.005;
    fn new() -> Limiter {
        Limiter { held: Vec::new(), room: 1.0, start: 1.0 }
    }
    fn pass(&mut self, mix: &mut Vec<[f32; 2]>) {
        let mut peak = 0.0f32;
        for v in mix.iter_mut().flatten() {
            *v *= std::f32::consts::FRAC_1_SQRT_2;
            peak = peak.max(v.abs());
        }
        let room = (Self::LOUDEST / peak.max(Self::LOUDEST)).min(1.0);
        // Neither this block nor the next is too loud where they meet, so neither is in between.
        let end = self.room.min(room).min(self.start + Self::RISE);
        std::mem::swap(mix, &mut self.held);
        let n = mix.len() as f32;
        for (k, f) in mix.iter_mut().enumerate() {
            let gain = self.start + (end - self.start) * k as f32 / n;
            *f = f.map(|v| v * gain);
        }
        mix.resize(self.held.len(), [0.0; 2]);
        (self.room, self.start) = (room, end);
    }
}

/// Left and right of one frame. More than two channels are: left, right, centre, bass, rear pair, side pair.
fn to_stereo(channels: u32, at: impl Fn(usize) -> f32) -> [f32; 2] {
    const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let mut v = [at(0), if channels > 1 { at(1) } else { at(0) }];
    if channels >= 6 {
        for (side, v) in v.iter_mut().enumerate() {
            *v += HALF * at(2);
            for pair in (4..channels as usize).step_by(2) {
                *v += HALF * at(pair + side);
            }
        }
    }
    v
}

fn wav_head(bytes: u32) -> Vec<u8> {
    let mut h = b"RIFF".to_vec();
    h.extend((36 + bytes).to_le_bytes());
    h.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    h.extend(RATE.to_le_bytes());
    h.extend((RATE * 4).to_le_bytes());
    h.extend(b"\x04\0\x10\0data");
    h.extend(bytes.to_le_bytes());
    h
}

fn open() -> anyhow::Result<(cpal::Stream, Shared)> {
    let d = cpal::default_host().default_output_device().ok_or_else(|| anyhow::anyhow!("the system has no output"))?;
    let c = d.default_output_config()?;
    let q = Shared::default();
    let (config, to) = (c.config(), q.clone());
    let stream = match c.sample_format() {
        SampleFormat::F32 => start::<f32>(&d, config, to),
        SampleFormat::I16 => start::<i16>(&d, config, to),
        SampleFormat::I32 => start::<i32>(&d, config, to),
        SampleFormat::U16 => start::<u16>(&d, config, to),
        f => anyhow::bail!("the device wants samples as {f}"),
    }?;
    stream.play()?;
    Ok((stream, q))
}

fn start<T: SizedSample + FromSample<f32>>(
    d: &cpal::Device,
    c: cpal::StreamConfig,
    q: Shared,
) -> anyhow::Result<cpal::Stream> {
    let channels = c.channels as usize;
    let step = RATE as f64 / c.sample_rate as f64;
    // Position between the two frames that are being played.
    let (mut last, mut next, mut at) = ([0.0f32; 2], [0.0f32; 2], 0.0f64);
    let state = q.clone();
    let fill = move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
        let mut q = q.0.lock().unwrap();
        q.going |= q.frames.len() >= WANTED;
        for frame in out.chunks_exact_mut(channels) {
            at += step;
            while at >= 1.0 {
                at -= 1.0;
                last = next;
                let new = if q.going { q.frames.pop_front() } else { None };
                q.empty += (q.going && new.is_none()) as u32;
                q.going &= new.is_some();
                next = new.unwrap_or([0.0; 2]);
            }
            let v = [0, 1].map(|n| last[n] + (next[n] - last[n]) * at as f32);
            for (n, to) in frame.iter_mut().enumerate() {
                *to = T::from_sample(match (channels, n) {
                    (1, _) => (v[0] + v[1]) / 2.0,
                    (_, 0 | 1) => v[n],
                    _ => 0.0,
                });
            }
        }
    };
    let failed = move |e: cpal::Error| match e.kind() {
        // It goes on by itself.
        ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied | ErrorKind::Xrun => {}
        _ => {
            if !state.1.swap(true, Relaxed) {
                eprintln!("note: sound output: {e}");
            }
        }
    };
    Ok(d.build_output_stream(c, fill, failed, None)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surround_folds_into_stereo() {
        let frame = [1.0, 2.0, 0.0, 9.0, 0.0, 0.0, 0.0, 1.0];
        let v = to_stereo(8, |n| frame[n]);
        assert_eq!(v[0], 1.0);
        assert!((v[1] - 2.707).abs() < 0.001);
        assert_eq!(to_stereo(2, |n| frame[n]), [1.0, 2.0]);
    }

    #[test]
    fn loud_moments_are_turned_down_and_not_cut_off() {
        let mut l = Limiter::new();
        // Quiet blocks with one far too loud value in the seventh.
        let block = |n: usize| -> Vec<[f32; 2]> {
            (0..256).map(|k| if n == 6 && k == 100 { [5.0, -0.1] } else { [0.5, -0.1] }).collect()
        };
        let mut out: Vec<[f32; 2]> = Vec::new();
        for n in 0..300 {
            let mut b = block(n);
            l.pass(&mut b);
            assert_eq!(b.len(), 256);
            out.extend(b);
        }
        let quiet = 0.5 * std::f32::consts::FRAC_1_SQRT_2;
        // One block late, and unchanged until the block before the loud one.
        assert_eq!(out[255], [0.0; 2]);
        assert!(out[256..6 * 256].iter().all(|f| f[0] == quiet));
        let loud = 7 * 256 + 100;
        assert!((out[loud][0] - 0.99).abs() < 1e-4, "{:?}", out[loud]);
        assert!(out.iter().flatten().all(|v| v.abs() < 0.9901));
        // Both sides and all neighbours change alike, without a step.
        let gain = |n: usize| out[n][1] / (-0.1 * std::f32::consts::FRAC_1_SQRT_2);
        assert!((gain(loud) - 0.99 / 5.0 * std::f32::consts::SQRT_2).abs() < 1e-3);
        assert!((257..out.len()).all(|n| (gain(n) - gain(n - 1)).abs() < 0.005));
        // Full again within a second.
        assert_eq!(out[250 * 256][0], quiet);
    }

    #[test]
    fn a_wav_head_has_44_bytes() {
        assert_eq!(wav_head(8).len(), 44);
    }
}
