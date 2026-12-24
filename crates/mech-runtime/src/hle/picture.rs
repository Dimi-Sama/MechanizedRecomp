//! PNG pictures: `cellPngEnc` for photos and `cellPngDec` to show them again. The console does the work on SPUs beside the
//! program; here a picture is done when the call returns.

use super::{Call, Library, sysutil::error};
use crate::{mem, stop};
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Mutex;

// The game only looks at the sign of these.
const BAD_ARGUMENT: u32 = 0x8061_1191;
const NO_ROOM: u32 = 0x8061_1195;
const NO_PICTURE: u32 = 0x8061_1201;

// Kinds of pixels.
const GRAY: u32 = 1;
const RGB: u32 = 2;
const PALETTE: u32 = 4;
const GRAY_ALPHA: u32 = 9;
const RGBA: u32 = 10;
const ARGB: u32 = 0x14;

fn channels(kind: u32) -> usize {
    match kind {
        GRAY => 1,
        RGB => 3,
        RGBA | ARGB => 4,
        _ => stop(&format!("pictures with pixels of kind {kind:#x}")),
    }
}
/// One pixel as red, green, blue, alpha.
fn split(kind: u32, p: &[u8]) -> [u8; 4] {
    match kind {
        GRAY => [p[0], p[0], p[0], 255],
        RGB => [p[0], p[1], p[2], 255],
        RGBA => [p[0], p[1], p[2], p[3]],
        _ => [p[1], p[2], p[3], p[0]],
    }
}

/// Makes a PNG file with or without alpha of rows that are `pitch` bytes apart.
fn encode(
    [w, h]: [u32; 2],
    pitch: usize,
    kind: u32,
    alpha: bool,
    pixels: &[u8],
) -> Result<Vec<u8>, png::EncodingError> {
    let size = channels(kind);
    let mut data = Vec::with_capacity(w as usize * h as usize * 4);
    for row in pixels.chunks(pitch).take(h as usize) {
        for p in row[..w as usize * size].chunks_exact(size) {
            data.extend_from_slice(&split(kind, p)[..if alpha { 4 } else { 3 }]);
        }
    }
    let mut file = Vec::new();
    let mut e = png::Encoder::new(&mut file, w, h);
    e.set_color(if alpha { png::ColorType::Rgba } else { png::ColorType::Rgb });
    e.set_depth(png::BitDepth::Eight);
    e.write_header()?.write_image_data(&data)?;
    Ok(file)
}

struct Head {
    size: [u32; 2],
    kind: u32,
    depth: u32,
    interlaced: bool,
}
fn head(file: &[u8]) -> Result<Head, png::DecodingError> {
    let r = png::Decoder::new(Cursor::new(file)).read_info()?;
    let i = r.info();
    let kind = match i.color_type {
        png::ColorType::Grayscale => GRAY,
        png::ColorType::Rgb => RGB,
        png::ColorType::Indexed => PALETTE,
        png::ColorType::GrayscaleAlpha => GRAY_ALPHA,
        png::ColorType::Rgba => RGBA,
    };
    Ok(Head { size: [i.width, i.height], kind, depth: i.bit_depth as u32, interlaced: i.interlaced })
}
/// The pixels as red, green, blue, alpha. `alpha` takes the place of the picture's own.
fn decode(file: &[u8], alpha: Option<u8>) -> Result<Vec<[u8; 4]>, png::DecodingError> {
    let mut d = png::Decoder::new(Cursor::new(file));
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = d.read_info()?;
    let size = r.output_buffer_size().ok_or(png::DecodingError::LimitsExceeded)?;
    let mut data = vec![0; size];
    let i = r.next_frame(&mut data)?;
    let one = |p: &[u8]| {
        let [r, g, b, a] = match i.color_type {
            png::ColorType::Grayscale => [p[0], p[0], p[0], 255],
            png::ColorType::GrayscaleAlpha => [p[0], p[0], p[0], p[1]],
            png::ColorType::Rgba => [p[0], p[1], p[2], p[3]],
            _ => [p[0], p[1], p[2], 255],
        };
        [r, g, b, alpha.unwrap_or(a)]
    };
    Ok(data[..i.buffer_size()].chunks_exact(i.color_type.samples()).map(one).collect())
}

/// Finished files that wait to be asked for, by encoder: where, room, size, and a number of the program's.
struct Encoder {
    done: Vec<(u32, u32, u32, u64, u32)>,
}
static ENCODERS: Mutex<Option<HashMap<u32, Encoder>>> = Mutex::new(None);
fn encoder<T>(handle: u32, f: impl FnOnce(&mut Encoder) -> Result<T, u32>) -> Result<T, u32> {
    ENCODERS.lock().unwrap().as_mut().and_then(|e| e.get_mut(&handle)).ok_or(BAD_ARGUMENT).and_then(f)
}
fn status(r: Result<(), u32>) -> u64 {
    r.map_or_else(error, |()| 0)
}

/// (encoder, picture, how to encode, where to put it)
fn encode_picture(c: &mut Call) -> u64 {
    let (handle, picture, how, out) = (c.arg(0), c.arg(1), c.arg(2), c.arg(3));
    let [w, h, pitch, kind, depth] = std::array::from_fn(|n| mem::r32(picture + 4 * n as u32));
    let (pixels, user) = (mem::r32(picture + 24), mem::r64(picture + 32));
    let (alpha, place, to, room) = (mem::r32(how + 4) != RGB, mem::r32(out), mem::r32(out + 8), mem::r32(out + 12));
    if depth != 8 || place != 1 {
        stop(&format!("a PNG picture with {depth} bits in place {place}"));
    }
    if w == 0 || h == 0 || (pitch as usize) < w as usize * channels(kind) {
        return error(BAD_ARGUMENT);
    }
    let r = encode([w, h], pitch as usize, kind, alpha, mem::bytes(pixels, pitch * h)).map_err(|e| {
        eprintln!("note: a PNG picture could not be made: {e}");
        BAD_ARGUMENT
    });
    status(r.and_then(|file| {
        if file.len() > room as usize {
            eprintln!("note: a PNG picture of {} bytes has only room for {room}", file.len());
            return Err(NO_ROOM);
        }
        mem::bytes(to, file.len() as u32).copy_from_slice(&file);
        encoder(handle, |e| {
            e.done.push((to, room, file.len() as u32, user, h));
            Ok(())
        })
    }))
}

pub const ENCODER: Library = &[
    ("cellPngEncQueryAttr", |c| {
        // Memory that the encoder wants (it needs none here), pictures that can wait, version.
        for (n, v) in [0x1_0000, 1 << 24, 0, 0].into_iter().enumerate() {
            mem::w32(c.arg(1) + 4 * n as u32, v);
        }
        0
    }),
    ("cellPngEncOpen", |c| {
        // The memory that the program brings is not used, but its address is a number no other encoder has.
        let handle = mem::r32(c.arg(1));
        ENCODERS.lock().unwrap().get_or_insert_default().insert(handle, Encoder { done: Vec::new() });
        mem::w32(c.arg(2), handle);
        0
    }),
    ("cellPngEncClose", |c| {
        let handle = c.arg(0);
        let known = ENCODERS.lock().unwrap().as_mut().is_some_and(|e| e.remove(&handle).is_some());
        if known { 0 } else { error(BAD_ARGUMENT) }
    }),
    ("cellPngEncWaitForInput", |c| status(encoder(c.arg(0), |_| Ok(())))),
    ("cellPngEncEncodePicture", encode_picture),
    ("cellPngEncWaitForOutput", |c| {
        status(encoder(c.arg(0), |e| {
            mem::w32(c.arg(1), e.done.len() as u32);
            if e.done.is_empty() { Err(NO_PICTURE) } else { Ok(()) }
        }))
    }),
    ("cellPngEncGetStreamInfo", |c| {
        let at = c.arg(1);
        status(encoder(c.arg(0), |e| {
            if e.done.is_empty() {
                return Err(NO_PICTURE);
            }
            let (to, room, size, user, lines) = e.done.remove(0);
            for (n, v) in [0, 1, 0, to, room, size, lines].into_iter().enumerate() {
                mem::w32(at + 4 * n as u32, v);
            }
            mem::w64(at + 32, user);
            Ok(())
        }))
    }),
];

/// A picture that is being read, and what the program wants of it.
struct Decoder {
    file: Vec<u8>,
    head: Head,
    kind: u32,
    upside_down: bool,
    alpha: Option<u8>,
}
static DECODERS: Mutex<Option<HashMap<u32, Decoder>>> = Mutex::new(None);
fn decoder(handle: u32, f: impl FnOnce(&mut Decoder) -> Result<(), u32>) -> u64 {
    status(DECODERS.lock().unwrap().as_mut().and_then(|d| d.get_mut(&handle)).ok_or(BAD_ARGUMENT).and_then(f))
}

/// (decoder, where the picture's handle goes, source, information about the opening)
fn open(c: &mut Call) -> u64 {
    let (source, info) = (c.arg(2), c.arg(3));
    if mem::r32(source) != 1 {
        stop("a PNG picture is read from a file by the library");
    }
    let file = mem::bytes(mem::r32(source + 20), mem::r32(source + 24)).to_vec();
    let head = match head(&file) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("note: a PNG picture cannot be read: {e}");
            return error(NO_PICTURE);
        }
    };
    let mut d = DECODERS.lock().unwrap();
    let d = d.get_or_insert_default();
    let handle = (1..).find(|n| !d.contains_key(n)).unwrap();
    d.insert(handle, Decoder { file, head, kind: ARGB, upside_down: false, alpha: None });
    mem::w32(c.arg(1), handle);
    if info != 0 {
        mem::w32(info, 0);
    }
    0
}

pub const DECODER: Library = &[
    ("cellPngDecCreate", |c| {
        mem::w32(c.arg(0), 1);
        mem::w32(c.arg(2), 0);
        0
    }),
    ("cellPngDecDestroy", |_| 0),
    ("cellPngDecOpen", open),
    ("cellPngDecClose", |c| {
        let handle = c.arg(1);
        let known = DECODERS.lock().unwrap().as_mut().is_some_and(|d| d.remove(&handle).is_some());
        if known { 0 } else { error(BAD_ARGUMENT) }
    }),
    ("cellPngDecReadHeader", |c| {
        let at = c.arg(2);
        decoder(c.arg(1), |d| {
            let parts = match d.head.kind {
                RGB => 3,
                RGBA => 4,
                GRAY_ALPHA => 2,
                _ => 1,
            };
            let [w, h] = d.head.size;
            let all = [w, h, parts, d.head.kind, d.head.depth, d.head.interlaced as u32, 0];
            for (n, v) in all.into_iter().enumerate() {
                mem::w32(at + 4 * n as u32, v);
            }
            Ok(())
        })
    }),
    ("cellPngDecSetParameter", |c| {
        let (wanted, out) = (c.arg(2), c.arg(3));
        let [_, order, kind, depth, _, fixed, alpha] = std::array::from_fn(|n| mem::r32(wanted + 4 * n as u32));
        if depth != 8 {
            stop(&format!("a PNG picture is wanted with {depth} bits"));
        }
        decoder(c.arg(1), |d| {
            (d.kind, d.upside_down) = (kind, order == 1);
            d.alpha = (fixed == 1).then_some(alpha as u8);
            let ([w, h], parts) = (d.head.size, channels(kind) as u32);
            mem::w64(out, w as u64 * parts as u64);
            for (n, v) in [w, h, parts, depth, order, kind, 0].into_iter().enumerate() {
                mem::w32(out + 8 + 4 * n as u32, v);
            }
            Ok(())
        })
    }),
    // (decoder, picture, where to, bytes from line to line, what was done)
    ("cellPngDecDecodeData", |c| {
        let (to, pitch, info) = (c.arg(2), mem::r64(c.arg(3)) as u32, c.arg(4));
        decoder(c.arg(1), |d| {
            let pixels = decode(&d.file, d.alpha).map_err(|e| {
                eprintln!("note: a PNG picture cannot be read: {e}");
                NO_PICTURE
            })?;
            let ([w, h], size) = (d.head.size, channels(d.kind));
            if (pitch as usize) < w as usize * size {
                return Err(BAD_ARGUMENT);
            }
            for (y, row) in pixels.chunks_exact(w as usize).enumerate() {
                let y = if d.upside_down { h - 1 - y as u32 } else { y as u32 };
                let line = mem::bytes(to + y * pitch, w * size as u32);
                for (out, [r, g, b, a]) in line.chunks_exact_mut(size).zip(row) {
                    let all = match d.kind {
                        ARGB => [*a, *r, *g, *b],
                        _ => [*r, *g, *b, *a],
                    };
                    out.copy_from_slice(&all[..size]);
                }
            }
            for n in 0..4 {
                mem::w32(info + 4 * n, 0);
            }
            Ok(())
        })
    }),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_photo_comes_back() {
        // Three pixels wide, two high, with four bytes of nothing after each row.
        let mut memory = Vec::new();
        for y in 0..2u8 {
            (0..3u8).for_each(|x| memory.extend([200 + x, 10 * x, 100 + y, x ^ y]));
            memory.extend([0xee; 4]);
        }
        for alpha in [true, false] {
            let file = encode([3, 2], 16, ARGB, alpha, &memory).unwrap();
            let h = head(&file).unwrap();
            assert_eq!((h.size, h.kind, h.depth), ([3, 2], if alpha { RGBA } else { RGB }, 8));
            let back = decode(&file, None).unwrap();
            assert_eq!(back.len(), 6);
            assert_eq!(back[5], [20, 101, 3, if alpha { 202 } else { 255 }]);
            assert_eq!(decode(&file, Some(7)).unwrap()[1], [10, 100, 1, 7]);
        }
        assert!(head(&memory).is_err());
    }
}
