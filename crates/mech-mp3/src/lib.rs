//! Decodes MP3 frames, one at a time, with the same samples as the console's own decoder.
//!
//! The game's sound library loads a decoder from the console's firmware. This is another one for the same job, so that
//! nobody needs that file. Compared with it over thousands of frames of the game, in all formats that the game has, see
//! `docs/journal.md`.

mod layer3;

pub use layer3::State;

/// The most samples of one frame, all channels together.
pub const MOST: usize = 2304;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    /// With its header.
    pub bytes: usize,
    pub channels: usize,
    /// Of each channel.
    pub samples: usize,
}

/// What a frame holds, going by its first four bytes.
pub fn look(header: [u8; 4]) -> Option<Frame> {
    let h = layer3::Header(header);
    let channels = if h.is_mono() { 1 } else { 2 };
    h.valid().then(|| Frame { bytes: h.frame_bytes(), channels, samples: h.frame_samples() })
}

/// Decodes the frame at the start of `from`. The samples of two channels come in turns.
pub fn decode(state: &mut State, from: &[u8], to: &mut [i16; MOST]) -> Option<Frame> {
    let f = look(*from.first_chunk()?)?;
    layer3::decode_frame(state, from.get(..f.bytes)?, &mut to[..])?;
    Some(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_formats_of_the_game() {
        let of = |h| look(h).map(|f| (f.bytes, f.channels, f.samples));
        assert_eq!(of([0xff, 0xfb, 0x92, 0xc0]), Some((418, 1, 1152)));
        assert_eq!(of([0xff, 0xfb, 0x90, 0x60]), Some((417, 2, 1152)));
        // 22.05 kHz.
        assert_eq!(of([0xff, 0xf3, 0x40, 0xc0]), Some((104, 1, 576)));
        // Another layer, a length that is not given, and no frame.
        assert_eq!([[0xff, 0xfd, 0x90, 0], [0xff, 0xfb, 0, 0], [0; 4]].map(of), [None; 3]);
    }

    /// Whatever is in a frame, decoding it ends, and in the same samples each time.
    #[test]
    fn any_bytes_can_be_decoded() {
        let mut seed = 1u32;
        let mut next = || {
            seed = seed.wrapping_mul(0x0019_660d).wrapping_add(0x3c6e_f35f);
            (seed >> 24) as u8
        };
        let (mut state, mut good) = (State::default(), 0);
        for n in 0..20_000 {
            let mut frame = [0; 1500];
            // Zeros behind some point make it more likely that the beginning is taken for good.
            let end = if n % 2 == 0 { 1500 } else { 8 + next() as usize };
            frame[4..end].iter_mut().for_each(|b| *b = next());
            let version = [0xfb, 0xf3, 0xe3, 0xfa][n % 4];
            frame[..4].copy_from_slice(&[0xff, version, (next() % 14 + 1) << 4 | next() % 3 << 2, next()]);
            let (mut again, mut a, mut b) = (state.clone(), [0; MOST], [0; MOST]);
            let f = decode(&mut state, &frame, &mut a);
            assert_eq!((decode(&mut again, &frame, &mut b), a), (f, b));
            good += f.is_some() as u32;
            // Too short.
            assert_eq!(decode(&mut again, &frame[..20], &mut b), None);
        }
        assert!(good > 1000, "{good}");
    }
}
