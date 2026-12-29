//! The game's pictures of controller buttons, drawn for what the player holds: a keyboard and a mouse, or another controller.
//!
//! The game has all of them in one small texture. Its places are kept, and everything on it is drawn anew, sharper.

use crate::canvas::FONT;
use crate::input::NAMES;
use ab_glyph::{Font, PxScale, ScaleFont, point};
use mech_video::Swap;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// The digest of the game's texture.
const GAME: u64 = 0x9f2b_0509_54a0_24c3;
/// Its size, in which all places here are.
const SIZE: [usize; 2] = [256, 128];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// As the game has them.
    PlayStation,
    Xbox,
    Nintendo,
    Deck,
    Keyboard,
}
/// Names in the settings, after `auto`.
pub const LOOKS: [(&str, Look); 5] = [
    ("playstation", Look::PlayStation),
    ("xbox", Look::Xbox),
    ("nintendo", Look::Nintendo),
    ("deck", Look::Deck),
    ("keyboard", Look::Keyboard),
];

/// 0 follows what the player touches, others are one more than a place in [`LOOKS`].
static CHOSEN: AtomicU32 = AtomicU32::new(0);
/// And how sharp it was drawn.
static SHOWN: Mutex<(Look, usize)> = Mutex::new((Look::PlayStation, 0));
/// By a name of [`LOOKS`], or `auto`.
pub fn choose(name: &str) {
    let n = LOOKS.iter().position(|l| l.0 == name).map_or(0, |n| n + 1);
    CHOSEN.store(n as u32, Relaxed);
    if let Some(n) = n.checked_sub(1) {
        show(LOOKS[n].1);
    }
}
/// The player touched something of this kind.
pub fn touched(look: Look) {
    if CHOSEN.load(Relaxed) == 0 {
        show(look);
    }
}
/// By the maker's number in USB. Steam's own controllers have the letters of an Xbox one.
pub fn of_maker(maker: Option<u16>) -> Look {
    match maker {
        Some(0x054c) => Look::PlayStation,
        Some(0x057e) => Look::Nintendo,
        Some(0x28de) if std::env::var_os("SteamDeck").is_some_and(|v| v == "1") => Look::Deck,
        _ => Look::Xbox,
    }
}
/// Keys got other names.
#[cfg(not(windows))]
pub fn renamed() {
    let mut shown = SHOWN.lock().unwrap();
    if shown.0 == Look::Keyboard {
        draw(&mut shown);
    }
}
/// Pictures have another size now.
pub fn resized() {
    let look = SHOWN.lock().unwrap().0;
    show(look);
}
fn show(look: Look) {
    let mut shown = SHOWN.lock().unwrap();
    // As many pixels as the picture has, or a little more: letters are too small to lose any.
    let sharp = (mech_video::quality().picture[1] as f32 / 720.0 - 0.2).ceil().clamp(1.0, 4.0) as usize;
    if *shown != (look, sharp) {
        *shown = (look, sharp);
        draw(&mut shown);
    }
}
fn draw(&mut (look, sharp): &mut (Look, usize)) {
    let picture = (look != Look::PlayStation).then(|| {
        let pixels = Sheet::all(look, sharp, &|name| crate::input::key_of(name)).pixels;
        Arc::new(Swap { digest: GAME, size: SIZE.map(|n| (n * sharp) as u32), pixels })
    });
    mech_video::swap_texture(picture);
}

type Color = [f32; 3];
const LIGHT: Color = [205.0, 222.0, 226.0];
const DARK: Color = [24.0, 24.0, 27.0];
const GREY: Color = [62.0, 63.0, 67.0];
const RIM: Color = [118.0, 122.0, 126.0];

struct Sheet {
    /// How many pixels are one of the game's, to each side.
    sharp: usize,
    pixels: Vec<u8>,
}

/// How far a place is outside of a box with round corners.
fn block([x, y]: [f32; 2], [w, h]: [f32; 2], round: f32) -> f32 {
    let (a, b) = (x.abs() - w / 2.0 + round, y.abs() - h / 2.0 + round);
    a.max(0.0).hypot(b.max(0.0)) + a.max(b).min(0.0) - round
}
/// An arrow up with a shaft, as large as 1 to each side.
fn arrow([x, y]: [f32; 2]) -> f32 {
    let head = ((x.abs() - y - 1.0) * 0.707).max(y - 0.0);
    head.min(block([x, y - 0.4], [0.7, 1.2], 0.0))
}

impl Sheet {
    /// Fills what lies inside of a shape. `far` says how far a place is outside of it, and gets places from the middle.
    fn fill(&mut self, at: [f32; 2], reach: f32, far: impl Fn([f32; 2]) -> f32, color: impl Fn([f32; 2]) -> Color) {
        let sharp = self.sharp as f32;
        let range = |n: usize| {
            let end = |v: f32| (v * sharp).clamp(0.0, SIZE[n] as f32 * sharp) as usize;
            end(at[n] - reach)..end(at[n] + reach)
        };
        for y in range(1) {
            for x in range(0) {
                let p = [(x as f32 + 0.5) / sharp - at[0], (y as f32 + 0.5) / sharp - at[1]];
                self.mix(x, y, (0.5 - far(p) * sharp).clamp(0.0, 1.0), color(p));
            }
        }
    }
    fn mix(&mut self, x: usize, y: usize, much: f32, color: Color) {
        let p = &mut self.pixels[(y * SIZE[0] * self.sharp + x) * 4..][..4];
        let old = p[3] as f32 / 255.0;
        let all = much + old * (1.0 - much);
        if much > 0.0 {
            for (p, c) in p.iter_mut().zip(color) {
                *p = ((c * much + *p as f32 * old * (1.0 - much)) / all).round() as u8;
            }
            p[3] = (all * 255.0).round() as u8;
        }
    }
    /// Text with its middle there, as high as `size` or less, so that it is no wider than `most`.
    fn text(&mut self, at: [f32; 2], size: f32, most: f32, text: &str, color: Color) {
        let wide = |size: f32| {
            let f = FONT.as_scaled(PxScale::from(size));
            text.chars().map(|c| f.h_advance(f.glyph_id(c))).sum::<f32>()
        };
        let size = size * (most / wide(size)).min(1.0);
        let font = FONT.as_scaled(PxScale::from(size * self.sharp as f32));
        let mut x = (at[0] - wide(size) / 2.0) * self.sharp as f32;
        // Capital letters stand in the middle, and there are hardly any others.
        let capital = FONT.outline_glyph(font.scaled_glyph('H')).map_or(0.0, |g| g.px_bounds().height());
        let base = at[1] * self.sharp as f32 + capital / 2.0;
        for c in text.chars() {
            let id = font.glyph_id(c);
            let glyph = id.with_scale_and_position(font.scale(), point(x, base));
            x += font.h_advance(id);
            let Some(shape) = FONT.outline_glyph(glyph) else { continue };
            let from = shape.px_bounds().min;
            shape.draw(|dx, dy, much| {
                let (x, y) = (from.x + dx as f32, from.y + dy as f32);
                if x >= 0.0 && y >= 0.0 && x < (SIZE[0] * self.sharp) as f32 && y < (SIZE[1] * self.sharp) as f32 {
                    self.mix(x as usize, y as usize, much.min(1.0), color);
                }
            });
        }
    }
    fn ball(&mut self, at: [f32; 2]) {
        let shade =
            |[_, y]: [f32; 2]| [0, 1, 2].map(|n| GREY[n] + (DARK[n] - GREY[n]) * ((y + 11.0) / 16.0).clamp(0.0, 1.0));
        self.fill(at, 12.0, |[x, y]| x.hypot(y) - 11.0, |_| RIM);
        self.fill(at, 12.0, |[x, y]| x.hypot(y) - 10.2, shade);
    }
    fn plate(&mut self, at: [f32; 2], size: [f32; 2], round: f32) {
        let half = size[1] / 2.0;
        let shade = |[_, y]: [f32; 2]| {
            [0, 1, 2].map(|n| GREY[n] + (DARK[n] - GREY[n]) * ((y + half) / size[1]).clamp(0.0, 1.0))
        };
        self.fill(at, 24.0, |p| block(p, size, round), |_| RIM);
        self.fill(at, 24.0, |p| block(p, size.map(|n| n - 1.6), round - 0.8), shade);
    }
    /// A mouse with one part of it lit: 0 left, 1 right, 2 wheel, 3 all of it, with arrows for moving.
    fn mouse(&mut self, at: [f32; 2], part: usize) {
        let body = |p| block(p, [14.0, 20.0], 6.5);
        self.fill(at, 12.0, body, |_| LIGHT);
        self.fill(at, 12.0, |p| body(p) + 1.2, |_| DARK);
        let half = |[x, y]: [f32; 2], side: f32| (body([x, y]) + 1.2).max(y + 1.2).max(0.6 - x * side);
        match part {
            0 => self.fill(at, 12.0, |p| half(p, -1.0), |_| LIGHT),
            1 => self.fill(at, 12.0, |p| half(p, 1.0), |_| LIGHT),
            _ => {}
        }
        self.fill(at, 12.0, |[x, y]| (body([x, y]) + 0.6).max((y + 0.8).abs() - 0.4), |_| LIGHT);
        let (wide, color) = if part == 2 { (4.4, [255.0, 176.0, 72.0]) } else { (2.0, RIM) };
        self.fill(at, 12.0, |[x, y]| block([x, y + 5.2], [wide, 6.0], wide / 2.0), |_| color);
        if part == 3 {
            for side in [-1.0f32, 1.0] {
                let tip = |[x, y]: [f32; 2]| ((x * side - 12.5) + y.abs()).max(9.0 - x * side) * 0.8;
                self.fill(at, 14.0, tip, |_| LIGHT);
            }
        }
    }
    /// What the player calls a key, drawn as a key or a part of the mouse.
    fn key(&mut self, at: [f32; 2], wide: f32, name: &str) {
        let part = ["MouseLeft", "MouseRight", "MouseMiddle"].iter().position(|m| *m == name);
        let turn = ["Up", "Right", "Down", "Left"].iter().position(|m| *m == name);
        if let Some(part) = part {
            return self.mouse(at, part);
        }
        let short = match name {
            "MouseBack" => "M4",
            "MouseForward" => "M5",
            "Escape" => "Esc",
            "Backspace" => "Back",
            "CapsLock" => "Caps",
            "ShiftLeft" | "ShiftRight" => "Shift",
            "CtrlLeft" | "CtrlRight" => "Ctrl",
            "AltLeft" => "Alt",
            "AltRight" => "AltGr",
            "Insert" => "Ins",
            "Delete" => "Del",
            "PageUp" => "PgUp",
            "PageDown" => "PgDn",
            "WheelUp" => "Whl+",
            "WheelDown" => "Whl-",
            "Comma" => ",",
            "Period" => ".",
            "Slash" => "/",
            "Semicolon" => ";",
            "Quote" => "'",
            "Backquote" => "`",
            "IntlBackslash" => "\\",
            n => n,
        };
        let size = if short.chars().count() > 1 { wide } else { 21.0 };
        self.plate(at, [size, 21.0], 4.0);
        match turn {
            Some(n) => self.arrow(at, 6.5, n, |_| LIGHT),
            None => self.text(at, 17.0, size - 3.0, short, LIGHT),
        }
    }
    /// 0 is up, and then clockwise.
    fn arrow(&mut self, at: [f32; 2], size: f32, turn: usize, color: impl Fn([f32; 2]) -> Color) {
        let back = |[x, y]: [f32; 2]| [[x, y], [y, -x], [-x, -y], [-y, x]][turn];
        self.fill(at, size + 2.0, |p| arrow(back(p).map(|n| n / size)) * size, color);
    }
    fn cross_of_four(&mut self, at: [f32; 2], lit: usize) {
        for n in 0..4 {
            let way = [[0.0, -8.0], [8.0, 0.0], [0.0, 8.0], [-8.0, 0.0]][n];
            let size = if n % 2 == 0 { [7.0, 8.0] } else { [8.0, 7.0] };
            let middle = [at[0] + way[0], at[1] + way[1]];
            self.fill(middle, 6.0, |p| block(p, size, 1.5), |_| if n == lit { LIGHT } else { RIM });
            if n != lit {
                self.fill(middle, 6.0, |p| block(p, size.map(|n| n - 1.4), 1.0), |_| DARK);
            }
        }
    }

    /// Everything that is on the game's texture. `keys` says which key stands for a button or a push of a stick.
    fn all(look: Look, sharp: usize, keys: &dyn Fn(&str) -> Option<String>) -> Sheet {
        // Nothing shines through, and what is mixed in at edges is as dark as they are.
        let mut s = Sheet { sharp, pixels: [20, 20, 23, 0].repeat(SIZE[0] * SIZE[1] * sharp * sharp) };
        // Where the game has them, and how much room there is.
        const PLACES: [(&str, [f32; 2], f32); 16] = [
            ("up", [14.5, 12.5], 27.0),
            ("down", [43.5, 12.5], 27.0),
            ("left", [72.5, 12.5], 27.0),
            ("right", [101.5, 12.5], 27.0),
            ("circle", [130.0, 12.0], 27.0),
            ("cross", [159.0, 12.0], 27.0),
            ("triangle", [188.0, 12.0], 27.0),
            ("square", [217.0, 12.0], 27.0),
            ("r1", [23.0, 37.0], 40.0),
            ("r2", [69.0, 37.0], 40.0),
            ("l1", [115.0, 37.0], 40.0),
            ("l2", [161.0, 37.0], 40.0),
            ("start", [22.0, 62.0], 40.0),
            ("select", [68.5, 62.0], 40.0),
            ("r3", [106.0, 62.0], 27.0),
            ("l3", [135.0, 62.0], 27.0),
        ];
        debug_assert!(PLACES.iter().all(|p| NAMES.iter().any(|n| n.0 == p.0)));
        const RIGHT: [f32; 2] = [198.0, 37.0];
        const LEFT: [f32; 2] = [227.0, 37.0];
        if look == Look::Keyboard {
            for (name, at, wide) in PLACES {
                match keys(name) {
                    Some(k) => s.key(at, wide, &k),
                    None => s.text(at, 17.0, wide, "-", LIGHT),
                }
            }
            s.mouse(RIGHT, 3);
            let four: Vec<_> = ["ly-", "lx-", "ly+", "lx+"].iter().filter_map(|n| keys(n)).collect();
            if four.iter().all(|k| k.chars().count() == 1) {
                s.key(LEFT, 27.0, &four.concat());
            } else {
                s.ball(LEFT);
                s.text(LEFT, 17.0, 18.0, "L", LIGHT);
            }
        } else {
            for (n, name) in ["up", "right", "down", "left"].iter().enumerate() {
                s.cross_of_four(PLACES.iter().find(|p| p.0 == *name).unwrap().1, n);
            }
            // By their places: the lower one is what the game calls Cross.
            const PLAIN: Color = LIGHT;
            let names: [(&str, &str, Color); 4] = match look {
                Look::Nintendo => {
                    [("cross", "B", PLAIN), ("circle", "A", PLAIN), ("square", "Y", PLAIN), ("triangle", "X", PLAIN)]
                }
                _ => [
                    ("cross", "A", [110.0, 214.0, 92.0]),
                    ("circle", "B", [240.0, 84.0, 76.0]),
                    ("square", "X", [84.0, 158.0, 250.0]),
                    ("triangle", "Y", [246.0, 196.0, 60.0]),
                ],
            };
            let others: [(&str, &str); 6] = match look {
                Look::Nintendo => [("r1", "R"), ("r2", "ZR"), ("l1", "L"), ("l2", "ZL"), ("r3", "R3"), ("l3", "L3")],
                Look::Deck => [("r1", "R1"), ("r2", "R2"), ("l1", "L1"), ("l2", "L2"), ("r3", "R3"), ("l3", "L3")],
                _ => [("r1", "RB"), ("r2", "RT"), ("l1", "LB"), ("l2", "LT"), ("r3", "RS"), ("l3", "LS")],
            };
            for (name, at, wide) in PLACES {
                if let Some(n) = names.iter().find(|n| n.0 == name) {
                    s.ball(at);
                    s.text(at, 20.0, 20.0, n.1, n.2);
                }
                if let Some(n) = others.iter().find(|n| n.0 == name) {
                    if wide > 30.0 {
                        s.plate(at, [40.0, 20.0], 5.0);
                    } else {
                        s.ball(at);
                    }
                    s.text(at, 18.0, if wide > 30.0 { 30.0 } else { 17.0 }, n.1, LIGHT);
                }
            }
            for (at, name) in [(RIGHT, "R"), (LEFT, "L")] {
                s.ball(at);
                s.text(at, 19.0, 18.0, name, LIGHT);
            }
            let [start, select] = [PLACES[12].1, PLACES[13].1];
            s.ball(start);
            s.ball(select);
            if look == Look::Nintendo {
                s.fill(
                    start,
                    8.0,
                    |[x, y]| block([x, y], [11.0, 2.4], 0.4).min(block([x, y], [2.4, 11.0], 0.4)),
                    |_| LIGHT,
                );
                s.fill(select, 8.0, |p| block(p, [11.0, 2.4], 0.4), |_| LIGHT);
            } else {
                // Three lines, and two windows.
                for y in [-3.6, 0.0, 3.6] {
                    s.fill(start, 8.0, |p| block([p[0], p[1] - y], [10.0, 1.6], 0.5), |_| LIGHT);
                }
                for (x, y) in [(-1.8, -1.6), (1.8, 1.6)] {
                    let at = [select[0] + x, select[1] + y];
                    s.fill(at, 8.0, |p| block(p, [8.6, 7.0], 1.0), |_| LIGHT);
                    s.fill(at, 8.0, |p| block(p, [5.8, 4.2], 0.4), |_| DARK);
                }
            }
        }
        // The same for all: what one does with a stick or a button.
        s.text([182.5, 62.5], 17.0, 44.0, "HOLD", [150.0, 170.0, 174.0]);
        for (at, turn) in [([229.5, 62.5], 0), ([72.0, 87.5], 1), ([14.5, 87.5], 2), ([43.0, 87.5], 3)] {
            s.arrow(at, 11.0, turn, |_| RIM);
            s.arrow(at, 9.4, turn, |_| GREY);
        }
        s.fill([101.0, 88.0], 14.0, |p| block(p, [24.0, 3.6], 0.4), |_| RIM);
        s.fill([130.0, 87.0], 9.0, |p| block(p, [14.0, 2.0], 0.2).min(block(p, [2.0, 14.0], 0.2)), |_| RIM);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHARP: usize = 4;

    #[test]
    fn every_button_is_drawn_and_stays_in_its_place() {
        let shown = |s: &Sheet, x: usize, y: usize| s.pixels[(y * SIZE[0] * SHARP + x) * 4 + 3];
        // Long names, as a player may choose them.
        for (n, (_, look)) in LOOKS.iter().enumerate().skip(1) {
            let s =
                Sheet::all(*look, SHARP, &|name| Some(if name.len() > 4 { "Backspace" } else { "PageDown" }.into()));
            // Between the rows there is nothing, and beside the pictures neither: neighbours would show there.
            for x in 0..SIZE[0] * SHARP {
                assert!([0, 25, 50, 75, 100].iter().all(|y| shown(&s, x, *y * SHARP) == 0), "{look:?} {x}");
            }
            for y in 1..25 * SHARP {
                assert!((1..8).all(|k| shown(&s, k * 29 * SHARP, y) == 0), "{look:?} {y}");
            }
            for (x, y) in [(14, 4), (159, 4), (23, 30), (227, 30), (68, 54), (106, 54)] {
                assert!((0..10 * SHARP).any(|d| shown(&s, x * SHARP, y * SHARP + d) > 100), "{look:?} {x} {y}");
            }
            if let Some(folder) = std::env::var_os("MECH_ICONS") {
                std::fs::write(std::path::Path::new(&folder).join(format!("{n}.rgba")), &s.pixels).unwrap();
            }
        }
    }
}
