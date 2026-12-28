//! The MP3 decoder that the game's sound library loads from the console's firmware, `flashMP3.pic`.
//!
//! The library loads that file, puts it into the local store, and calls it for each frame. Here it gets [`file`] instead:
//! of the same form, but with nothing in it except a request to this side, where `mech-mp3` decodes the frame.
//!
//! The call, as seen from outside: register 3 has the address of a frame, 4 and 5 where to write how many bytes it had and
//! how many bytes of samples each channel got, 6 a work area, 7 and 8 what the decoder keeps for each channel between
//! frames (0x900 bytes), 9 and 10 more of that (0x880 bytes), 11 the last 512 bytes of earlier frames. All of it is zero
//! before the first frame of a sound. The answer is the address of the samples of the first channel, with those of the
//! second [`APART`] behind. A frame that is none has no bytes and no samples.

use mech_spu::interp::{LocalStore, Registers};
use std::sync::atomic::{AtomicU32, Ordering};

/// The number of the stop that asks for a frame. The console's system knows none like it.
pub const DECODE: u32 = 0x2d33;
/// Stops with that number, and goes back to the caller.
const CODE: [u32; 2] = [DECODE, 0x3500_0000];

/// Where the samples are in the work area, and how far those of the second channel are behind the first.
const SAMPLES: u32 = 0x900;
const APART: u32 = 0x1000;

/// A program file for the SPU as the sound library expects it: code, data, and memory without content behind them, with
/// the lists of parts and of sections. The library works out from the last one how much it has to load.
pub fn file() -> &'static [u8] {
    static FILE: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
        const ENTRY: u32 = 0x80;
        const NAMES: &[u8; 32] = b"\0.text\0.data\0.bss\0.shstrtab\0\0\0\0\0";
        // Name, kind, access, address, offset, size, and four about links, alignment and entries.
        const SECTIONS: [[u32; 10]; 5] = [
            [0; 10],
            [1, 1, 6, ENTRY, 0x100, 0x80, 0, 0, 0x80, 0],
            [7, 1, 3, 0x100, 0x180, 0x10, 0, 0, 0x10, 0],
            [13, 8, 3, 0x110, 0x190, 0x70, 0, 0, 0x10, 0],
            [18, 3, 0, 0, 0x190, 32, 0, 0, 1, 0],
        ];
        let words = |all: &[u32]| all.iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<u8>>();
        let mut f = b"\x7fELF\x01\x02\x01".to_vec();
        f.resize(16, 0);
        // Kind of file and processor, version, entry, where the two lists are, and their sizes.
        f.extend([0, 2, 0, 23]);
        f.extend(words(&[1, ENTRY, 52, 0x1b0, 0]));
        f.extend([52, 32, 2, 40, 5, 4].iter().flat_map(|v: &u16| v.to_be_bytes()));
        // Kind, offset, address twice, size in the file and in memory, access, alignment.
        f.extend(words(&[1, 0x100, ENTRY, ENTRY, 0x80, 0x80, 5, 0x80]));
        f.extend(words(&[1, 0x180, 0x100, 0x100, 0x10, 0x80, 6, 0x80]));
        f.resize(0x100, 0);
        f.extend(words(&CODE));
        f.resize(0x190, 0);
        f.extend(NAMES);
        f.extend(SECTIONS.iter().flat_map(|s| words(s)));
        f
    });
    &FILE
}

/// Does what the call asks for.
pub fn decode(s: &mut Registers, ls: &mut LocalStore) {
    let [from, used, size, work] = [3, 4, 5, 6].map(|r| s.preferred(r));
    let kept = [7, 8, 9, 10, 11].map(|r| s.preferred(r));
    let mut state = read(ls, kept);
    let mut samples = [0i16; mech_mp3::MOST];
    let frame = ls.bytes(from, 2048).to_vec();
    let head = frame.first_chunk().and_then(|h| mech_mp3::look(*h));
    let to = work.wrapping_add(SAMPLES);
    if let Some(f) = head {
        if mech_mp3::decode(&mut state, &frame, &mut samples).is_none() {
            // The samples stay silent.
            static TIMES: AtomicU32 = AtomicU32::new(0);
            if TIMES.fetch_add(1, Ordering::Relaxed) < 5 {
                eprintln!("note: a damaged frame of sound: {:02x?}", &frame[..16]);
            }
        }
        write(ls, kept, &state);
        for c in 0..f.channels {
            let at = to.wrapping_add(c as u32 * APART);
            let out = ls.bytes(at, f.samples as u32 * 2);
            for (o, v) in out.chunks_exact_mut(2).zip(samples.iter().skip(c).step_by(f.channels)) {
                o.copy_from_slice(&v.to_be_bytes());
            }
            ls.note(at, f.samples as u32 * 2);
        }
    }
    for (at, v) in [(used, head.map_or(0, |f| f.bytes)), (size, head.map_or(0, |f| f.samples * 2))] {
        ls.bytes(at, 4).copy_from_slice(&(v as u32).to_be_bytes());
        ls.note(at, 4);
    }
    s.set_preferred(3, to);
}

/// The history of the filters has both channels in turns, and their places in the local store are apart.
fn read(ls: &LocalStore, kept: [u32; 5]) -> mech_mp3::State {
    let mut s = mech_mp3::State::default();
    let numbers = |at: u32, n: usize| {
        ls.bytes(at, n as u32 * 4).chunks_exact(4).map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
    };
    for c in 0..2 {
        s.mdct_overlap[c].iter_mut().zip(numbers(kept[c], 288)).for_each(|(to, v)| *to = v);
        s.qmf_state.iter_mut().skip(c).step_by(2).zip(numbers(kept[2 + c], 480)).for_each(|(to, v)| *to = v);
    }
    let last = ls.bytes(kept[4], 511);
    s.reserv_buf[..last.len()].copy_from_slice(last);
    s
}
fn write(ls: &LocalStore, kept: [u32; 5], s: &mech_mp3::State) {
    let put = |at: u32, all: &mut dyn Iterator<Item = f32>, n: u32| {
        ls.bytes(at, n * 4).chunks_exact_mut(4).zip(all).for_each(|(to, v)| to.copy_from_slice(&v.to_ne_bytes()));
        ls.note(at, n * 4);
    };
    for c in 0..2 {
        put(kept[c], &mut s.mdct_overlap[c].iter().copied(), 288);
        put(kept[2 + c], &mut s.qmf_state.iter().skip(c).step_by(2).copied(), 480);
    }
    let last = ls.bytes(kept[4], 511);
    let n = last.len();
    last.copy_from_slice(&s.reserv_buf[..n]);
    ls.note(kept[4], 511);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mech_spu::interp::LS_ROOM;

    #[test]
    fn answers_as_the_firmware_does() {
        assert_eq!(file()[0x100..0x108], [0, 0, 0x2d, 0x33, 0x35, 0, 0, 0]);
        let mut room = vec![0u128; LS_ROOM as usize / 16 + 8];
        let at = room.as_mut_ptr().cast::<u8>();
        // SAFETY: there is room for a local store after moving to the next multiple of 128, used only here.
        let mut ls = unsafe { LocalStore::new(at.add(at.align_offset(128))) };
        let mut s = Registers::default();
        for (r, v) in [0x1000, 0, 0, 0x3000, 0x2000, 0x2010, 0x4000, 0x8000, 0x9000, 0xa000, 0xb000, 0xc000]
            .into_iter()
            .enumerate()
        {
            s.set_preferred(r, v);
        }
        // No frame.
        ls.bytes(0x2000, 32).fill(7);
        decode(&mut s, &mut ls);
        assert_eq!((s.preferred(3), ls.word(0x2000), ls.word(0x2010)), (0x4900, 0, 0));
        // 1152 samples of silence in two channels, 128 kbit/s at 48 kHz.
        s.set_preferred(3, 0x3000);
        ls.bytes(0x3000, 4).copy_from_slice(&[0xff, 0xfb, 0x94, 0x00]);
        ls.bytes(0x4900, 0x2000).fill(7);
        decode(&mut s, &mut ls);
        assert_eq!((ls.word(0x2000), ls.word(0x2010)), (384, 0x900));
        assert!([0x4900, 0x5900].iter().all(|at| ls.bytes(*at, 0x900).iter().all(|b| *b == 0)));
        assert_eq!(ls.word(0x5200), 0x0707_0707);
        // What is kept comes back as it was.
        let mut state = mech_mp3::State::default();
        state.qmf_state.iter_mut().enumerate().for_each(|(n, v)| *v = n as f32);
        state.mdct_overlap[1][287] = 5.0;
        state.reserv_buf[510] = 9;
        let kept = [0x8000, 0x9000, 0xa000, 0xb000, 0xc000];
        write(&ls, kept, &state);
        let back = read(&ls, kept);
        assert_eq!(
            (back.qmf_state, back.mdct_overlap, back.reserv_buf),
            (state.qmf_state, state.mdct_overlap, state.reserv_buf)
        );
    }
}
