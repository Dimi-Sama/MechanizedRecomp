//! The movies on the disc: MPEG-2 video and uncompressed sound in a program stream, behind a header that starts with
//! `PAMF`.

mod bits;
mod color;
mod tables;
pub mod video;

use anyhow::{Context, Result, bail, ensure};
pub use color::Matrix;
use std::collections::VecDeque;
use std::io::Read;
use std::sync::Arc;
pub use video::Picture;

/// Channels and samples per second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sound {
    pub channels: usize,
    pub rate: u32,
}

pub struct Movie {
    from: Box<dyn Read + Send>,
    decoder: video::Decoder,
    /// Width and height.
    pub size: [usize; 2],
    pub matrix: Matrix,
    pub sound: Option<Sound>,
    /// Samples that nobody took yet, channel after channel.
    samples: VecDeque<i16>,
    /// The half of a sample at the end of a packet.
    odd: Vec<u8>,
    /// Time of the first picture and the first sample, in 1/90000 s.
    starts: [Option<u64>; 2],
    ended: bool,
}

fn time(d: &[u8]) -> u64 {
    let [a, b, c, d, e] = [0, 1, 2, 3, 4].map(|n| d[n] as u64);
    (a >> 1 & 7) << 30 | b << 22 | (c >> 1) << 15 | d << 7 | e >> 1
}

/// The list of streams in the header: one of video, and at most one of sound.
fn streams(head: &[u8]) -> Result<([usize; 2], Matrix, Option<Sound>)> {
    let (mut video, mut sound) = (None, None);
    let count = u16::from_be_bytes([head[0x86], head[0x87]]) as usize;
    let half = |s: &[u8], n: usize| u16::from_be_bytes([s[n], s[n + 1]]) as usize;
    for s in head[0x88..].chunks_exact(0x30).take(count) {
        match s[0] {
            2 => {
                ensure!(video.is_none(), "two video streams");
                video = Some(([half(s, 0x1c), half(s, 0x1e)], Matrix::new(s[0x27])?));
            }
            0x80 => {
                ensure!(sound.is_none(), "two sound streams");
                ensure!(s[0x13] == 1 && s[0x14] == 0x40, "sound with rate {} and size {:#x}", s[0x13], s[0x14]);
                sound = Some(Sound { channels: s[0x12] as usize, rate: 48000 });
            }
            n => bail!("a stream of kind {n:#x}"),
        }
    }
    let (size, matrix) = video.context("a movie without video")?;
    Ok((size, matrix, sound))
}

impl Movie {
    pub fn open(mut from: Box<dyn Read + Send>) -> Result<Movie> {
        let mut head = vec![0; 2048];
        from.read_exact(&mut head).context("reading the header")?;
        ensure!(head[..4] == *b"PAMF", "not a movie: it starts with {:x?}", &head[..4]);
        // The size of the header is given in blocks of 2048 bytes.
        let blocks = u32::from_be_bytes(head[8..12].try_into().unwrap()) as u64;
        ensure!((1..=64).contains(&blocks), "a header of {blocks} blocks");
        std::io::copy(&mut (&mut from).take((blocks - 1) * 2048), &mut std::io::sink())?;
        let (size, matrix, sound) = streams(&head)?;
        Ok(Movie {
            from,
            decoder: Default::default(),
            size,
            matrix,
            sound,
            samples: VecDeque::new(),
            odd: Vec::new(),
            starts: [None; 2],
            ended: false,
        })
    }

    /// Reads one packet. False at the end.
    fn packet(&mut self) -> Result<bool> {
        let mut start = [0; 4];
        let mut have = 0;
        while have < 4 {
            match self.from.read(&mut start[have..])? {
                0 => break,
                n => have += n,
            }
        }
        if have < 4 || start == [0, 0, 1, 0xb9] {
            self.decoder.end();
            self.ended = true;
            return Ok(false);
        }
        ensure!(start[..3] == [0, 0, 1], "no packet where one should be: {start:x?}");
        if start[3] == 0xba {
            let mut rest = [0; 10];
            self.from.read_exact(&mut rest)?;
            std::io::copy(&mut (&mut self.from).take(rest[9] as u64 & 7), &mut std::io::sink())?;
            return Ok(true);
        }
        let mut len = [0; 2];
        self.from.read_exact(&mut len)?;
        let mut d = vec![0; u16::from_be_bytes(len) as usize];
        self.from.read_exact(&mut d)?;
        let kind = match start[3] {
            0xe0..=0xef => 0,
            0xbd => 1,
            _ => return Ok(true),
        };
        let data = 3 + *d.get(2).context("a short packet")? as usize;
        if d[1] & 0x80 != 0 && self.starts[kind].is_none() {
            self.starts[kind] = Some(time(d.get(3..8).context("a short packet")?));
        }
        let d = d.get(data..).context("a short packet")?;
        if kind == 0 {
            self.decoder.push(d);
        } else {
            self.sound(d)?;
        }
        Ok(true)
    }

    fn sound(&mut self, d: &[u8]) -> Result<()> {
        let [stream, format, bits, _] = *d.first_chunk().context("a short sound packet")?;
        ensure!(stream == 0x40, "sound of kind {stream:#x}");
        ensure!(bits >> 6 == 1, "sound that has not 16 bits");
        let channels = match format >> 4 {
            1 => 1,
            3 => 2,
            9 => 6,
            11 => 8,
            n => bail!("arrangement {n} of loudspeakers"),
        };
        ensure!(format & 15 == 1, "sound with rate {}", format & 15);
        let now = Sound { channels, rate: 48000 };
        ensure!(self.sound == Some(now), "{now:?}, but the header says {:?}", self.sound);
        self.odd.extend_from_slice(&d[4..]);
        let whole = self.odd.len() & !1;
        self.samples.extend(self.odd[..whole].chunks_exact(2).map(|b| i16::from_be_bytes([b[0], b[1]])));
        self.odd.drain(..whole);
        Ok(())
    }

    /// The next picture, or `None` at the end.
    pub fn picture(&mut self) -> Result<Option<Arc<Picture>>> {
        loop {
            if let Some(p) = self.decoder.picture()? {
                return Ok(Some(p));
            }
            if self.ended {
                return Ok(None);
            }
            self.packet()?;
        }
    }
    /// Reads on until there are `n` samples of all channels, or to the end.
    pub fn need_samples(&mut self, n: usize) -> Result<()> {
        while !self.ended && self.sound.is_some_and(|s| self.samples.len() < n * s.channels) {
            self.packet()?;
        }
        Ok(())
    }
    /// Takes up to `n` samples of all channels, from those that were read with the pictures.
    pub fn samples(&mut self, n: usize) -> Vec<i16> {
        let channels = self.sound.map_or(1, |s| s.channels);
        let n = (n * channels).min(self.samples.len()) / channels * channels;
        self.samples.drain(..n).collect()
    }
    /// See [`video::Decoder::format`].
    pub fn format(&self) -> Option<([usize; 2], (u32, u32))> {
        self.decoder.format()
    }
    /// Times of the first picture and the first sample, in 1/90000 s.
    pub fn starts(&self) -> [Option<u64>; 2] {
        self.starts
    }
}
