//! The sound device of a desktop.

use super::{RATE, Shared, WANTED};
pub use cpal::Stream;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample};
use std::sync::atomic::Ordering::Relaxed;

pub fn open() -> anyhow::Result<(Stream, Shared)> {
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
) -> anyhow::Result<Stream> {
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
