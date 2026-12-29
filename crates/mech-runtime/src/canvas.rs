//! Draws the panels that lie over the picture.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont, VariableFont, point};
use mech_video::Panel;
use std::sync::LazyLock;

const BACK: u32 = 0x0a1a20;
pub const KEY: u32 = 0x12303a;
/// Keys that do something else than type.
pub const SPECIAL: u32 = 0x0e242c;
pub const LIGHT: u32 = 0xd8e8e8;
pub const DIM: u32 = 0x7fa0a4;
pub const CHOSEN: u32 = 0xc87830;
pub const WHITE: u32 = 0xffffff;

pub(crate) static FONT: LazyLock<FontRef> = LazyLock::new(|| {
    let font = include_bytes!("../../mech-launcher/fonts/Jura.ttf");
    let mut font = FontRef::try_from_slice(font).expect("the font is part of this program");
    // Bolder than usual, for small screens.
    font.set_variation(b"wght", 600.0);
    font
});

/// Where a text is held at the place that it is written to.
#[derive(Clone, Copy, PartialEq)]
pub enum Hold {
    Left,
    Middle,
    Right,
}

/// Places and sizes are in lines of a picture with 720 of them. It is drawn with as many pixels as the game's picture has,
/// so that letters are sharp.
pub struct Canvas {
    size: [usize; 2],
    /// Pixels per line.
    scale: f32,
    pixels: Vec<u32>,
}
impl Canvas {
    pub fn new(size: [u32; 2]) -> Canvas {
        Canvas::scaled(size, mech_video::quality().picture[1] as f32 / 720.0)
    }
    pub(crate) fn scaled(size: [u32; 2], scale: f32) -> Canvas {
        let [w, h] = size.map(|n| (n as f32 * scale).round().max(1.0) as usize);
        let mut c = Canvas { size: [w, h], scale, pixels: vec![BACK; w * h] };
        for y in [0, size[1] - 2] {
            c.fill([0, y], [size[0], 2], CHOSEN);
        }
        c
    }
    pub fn fill(&mut self, at: [u32; 2], size: [u32; 2], color: u32) {
        let edge = |n: u32, most: usize| ((n as f32 * self.scale).round() as usize).min(most);
        let [left, right] = [at[0], at[0] + size[0]].map(|x| edge(x, self.size[0]));
        let [top, bottom] = [at[1], at[1] + size[1]].map(|y| edge(y, self.size[1]));
        for row in self.pixels.chunks_exact_mut(self.size[0]).take(bottom).skip(top) {
            row[left..right].fill(color);
        }
    }
    /// How wide a text is, in lines.
    pub fn width(height: u32, text: &str) -> u32 {
        let font = FONT.as_scaled(PxScale::from(height as f32));
        text.chars().map(|c| font.h_advance(font.glyph_id(c))).sum::<f32>().ceil() as u32
    }
    /// Writes one line of text, `height` high, whose middle is at `y`.
    pub fn write(&mut self, [x, y]: [u32; 2], hold: Hold, height: u32, text: &str, color: u32) {
        let font = FONT.as_scaled(PxScale::from(height as f32 * self.scale));
        let width: f32 = text.chars().map(|c| font.h_advance(font.glyph_id(c))).sum();
        let mut x = x as f32 * self.scale - if hold == Hold::Left { 0.0 } else { width }
            + if hold == Hold::Middle { width / 2.0 } else { 0.0 };
        let base = y as f32 * self.scale + (font.ascent() + font.descent()) / 2.0;
        for c in text.chars() {
            let id = font.glyph_id(c);
            let glyph = id.with_scale_and_position(font.scale(), point(x.round(), base.round()));
            x += font.h_advance(id);
            let Some(shape) = FONT.outline_glyph(glyph) else { continue };
            let from = shape.px_bounds().min;
            shape.draw(|dx, dy, much| self.mix(from.x as i32 + dx as i32, from.y as i32 + dy as i32, color, much));
        }
    }
    fn mix(&mut self, x: i32, y: i32, color: u32, much: f32) {
        let [w, h] = self.size.map(|n| n as i32);
        if (0..w).contains(&x) && (0..h).contains(&y) {
            let p = &mut self.pixels[(y * w + x) as usize];
            let part = |s: u32| {
                let (old, new) = ((*p >> s & 255) as f32, (color >> s & 255) as f32);
                ((old + (new - old) * much.clamp(0.0, 1.0)).round() as u32) << s
            };
            *p = part(0) | part(8) | part(16);
        }
    }
    fn dot(&mut self, middle: [f32; 2], radius: f32, color: u32) {
        let ([x, y], r) = (middle.map(|n| n * self.scale), radius * self.scale);
        for py in (y - r) as i32 - 1..=(y + r) as i32 + 1 {
            for px in (x - r) as i32 - 1..=(x + r) as i32 + 1 {
                let far = (px as f32 + 0.5 - x).hypot(py as f32 + 0.5 - y);
                self.mix(px, py, color, r - far + 0.5);
            }
        }
    }
    /// One of the four buttons under the right thumb, by its place, because its name is different on every controller.
    /// 0 is the upper one, and then clockwise. Takes 24 by 24 lines around `at`.
    pub fn button(&mut self, at: [u32; 2], which: usize, color: u32) {
        for (n, [x, y]) in [[0.0, -7.0], [7.0, 0.0], [0.0, 7.0], [-7.0, 0.0]].into_iter().enumerate() {
            let middle = [at[0] as f32 + x, at[1] as f32 + y];
            self.dot(middle, if n == which { 4.5 } else { 2.0 }, color);
        }
    }
    pub fn panel(self) -> Panel {
        Panel { size: self.size.map(|n| n as u32), pixels: self.pixels, scale: self.scale }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_drawn_at_any_size() {
        for scale in [0.5, 1.0, 3.0] {
            let mut c = Canvas::scaled([200, 40], scale);
            c.write([190, 20], Hold::Right, 24, "Été, señor", WHITE);
            let p = c.panel();
            assert_eq!(p.size, [200, 40].map(|n| (n as f32 * scale) as u32));
            let lit = p.pixels.iter().filter(|p| **p & 255 > 120).count();
            assert!(lit > 0, "{scale}");
        }
        // Even what lies outside does no harm.
        let mut c = Canvas::scaled([20, 20], 1.0);
        c.write([0, 0], Hold::Middle, 60, "outside", WHITE);
        c.fill([10, 10], [100, 100], KEY);
        c.button([0, 20], 1, WHITE);
        assert!(Canvas::width(20, "ab") > Canvas::width(20, "a"));
    }
    #[test]
    fn the_font_has_all_letters_of_the_games_languages() {
        for c in "àâäçèéêëîïôöùûüÿœæñáíóúÀÂÇÈÉÊËÎÏÔÙÛÜŒÑÁÍÓÚ¿¡«»".chars()
        {
            assert_ne!(FONT.glyph_id(c).0, 0, "{c}");
        }
    }
}
