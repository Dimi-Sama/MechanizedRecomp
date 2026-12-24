//! How the launcher looks: in the manner of the game's own menus, but drawn here. The picture and the logo come from the
//! user's disc each time, and nothing of them is kept.

use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{
    self, Align2, Color32, ColorImage, FontData, FontDefinitions, FontFamily, FontId, Mesh, Painter, Pos2,
};
use eframe::egui::{Rect, Shape, Stroke, StrokeKind, Vec2, pos2, vec2};
use eframe::epaint::text::VariationCoords;
use mech_disc::Disc;
use std::f32::consts::{PI, TAU};
use std::path::Path;
use std::sync::Arc;

pub const LIGHT: Color32 = Color32::from_rgb(0xe6, 0xec, 0xea);
pub const DIM: Color32 = Color32::from_rgb(0x98, 0xa4, 0xa4);
pub const ORANGE: Color32 = Color32::from_rgb(0xff, 0x86, 0x50);
pub const YELLOW: Color32 = Color32::from_rgb(0xf0, 0xb4, 0x3c);
pub const GREEN: Color32 = Color32::from_rgb(0x4c, 0xe0, 0xb4);
pub const RED: Color32 = Color32::from_rgb(0xff, 0x5a, 0x48);
pub const BLUE: Color32 = Color32::from_rgb(0x2e, 0x92, 0xff);
pub const TEAL: Color32 = Color32::from_rgb(0x2c, 0xa8, 0xb8);

/// The size that everything is given in. The window can have any other.
pub const SIZE: Vec2 = vec2(1280.0, 720.0);

#[derive(Default)]
pub struct Art {
    pub back: Option<ColorImage>,
    pub logo: Option<ColorImage>,
}
impl Art {
    pub fn load(disc: &Path) -> Art {
        let Ok(d) = Disc::open(disc) else { return Art::default() };
        let read = |name: &str| d.find(name).and_then(|e| d.read(e).ok()).and_then(|b| picture(&b));
        let back = read("/PS3_GAME/PIC1.PNG").map(|(size, p)| ColorImage::from_rgba_unmultiplied(size, &p));
        // The logo lies on black, with a grey line around it. Without opacity, light is added and black leaves no trace.
        let logo = read("/PS3_GAME/ICON0.PNG").map(|(size, mut p)| {
            let [w, h] = size;
            for (n, p) in p.chunks_exact_mut(4).enumerate() {
                let edge = n % w < 3 || n % w >= w - 3 || n / w < 3 || n / w >= h - 3;
                if edge { p.fill(0) } else { p[3] = 0 }
            }
            ColorImage::from_rgba_premultiplied(size, &p)
        });
        Art { back, logo }
    }
}

/// Width and height, and red, green, blue and opacity of each pixel.
fn picture(bytes: &[u8]) -> Option<([usize; 2], Vec<u8>)> {
    let mut d = png::Decoder::new(std::io::Cursor::new(bytes));
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = d.read_info().ok()?;
    let mut data = vec![0; r.output_buffer_size()?];
    let i = r.next_frame(&mut data).ok()?;
    data.truncate(i.buffer_size());
    let data = match i.color_type {
        png::ColorType::Rgb => data.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Rgba => data,
        _ => return None,
    };
    Some(([i.width as usize, i.height as usize], data))
}

const WIDE: &str = "wide";
pub fn fonts() -> FontDefinitions {
    let mut f = FontDefinitions::default();
    let wide = FontFamily::Name(WIDE.into());
    let own: [(&str, &[u8]); 2] =
        [("Michroma", include_bytes!("../fonts/Michroma.ttf")), ("Jura", include_bytes!("../fonts/Jura.ttf"))];
    for (name, data) in own {
        f.font_data.insert(name.into(), Arc::new(FontData::from_static(data)));
    }
    // The fonts of egui stay behind them, for letters that they do not have.
    let rest = f.families[&FontFamily::Proportional].clone();
    for (family, name) in [(wide, "Michroma"), (FontFamily::Proportional, "Jura")] {
        f.families.insert(family, [name.to_string()].into_iter().chain(rest.clone()).collect());
    }
    f
}

/// Draws in units of `SIZE`, in the middle of a window of any size.
pub struct Look<'a> {
    pub p: &'a Painter,
    pub all: Rect,
    scale: f32,
    origin: Pos2,
}
impl<'a> Look<'a> {
    pub fn new(p: &'a Painter, all: Rect) -> Look<'a> {
        let scale = (all.width() / SIZE.x).min(all.height() / SIZE.y);
        Look { p, all, scale, origin: all.center() - SIZE * scale / 2.0 }
    }
    pub fn at(&self, x: f32, y: f32) -> Pos2 {
        self.origin + vec2(x, y) * self.scale
    }
    pub fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(self.at(x, y), vec2(w, h) * self.scale)
    }
    pub fn fill(&self, r: Rect, color: Color32) {
        self.p.rect_filled(r, 0.0, color);
    }
    fn stroke(&self, width: f32, color: Color32) -> Stroke {
        Stroke::new((width * self.scale).max(1.0), color)
    }

    /// From one color on the left to another on the right.
    pub fn fade(&self, r: Rect, left: Color32, right: Color32) {
        let mut m = Mesh::default();
        for (at, color) in
            [(r.left_top(), left), (r.right_top(), right), (r.right_bottom(), right), (r.left_bottom(), left)]
        {
            m.colored_vertex(at, color);
        }
        m.add_triangle(0, 1, 2);
        m.add_triangle(0, 2, 3);
        self.p.add(Shape::mesh(m));
    }

    fn format(&self, wide: bool, size: f32, color: Color32) -> TextFormat {
        let family = if wide { FontFamily::Name(WIDE.into()) } else { FontFamily::Proportional };
        let mut coords = VariationCoords::default();
        if !wide {
            coords.push(b"wght", 600.0);
        }
        let space = size * self.scale * if wide { 0.05 } else { 0.06 };
        TextFormat {
            font_id: FontId::new(size * self.scale, family),
            extra_letter_spacing: space,
            color,
            coords,
            ..Default::default()
        }
    }
    fn write(&self, at: Pos2, align: Align2, text: &str, format: TextFormat, width: f32) -> Rect {
        let color = format.color;
        let mut job = LayoutJob::single_section(text.into(), format);
        job.wrap.max_width = width;
        let g = self.p.layout_job(job);
        let r = align.anchor_size(at, g.size());
        self.p.galley(r.min, g, color);
        r
    }
    pub fn text(&self, at: Pos2, align: Align2, text: &str, size: f32, color: Color32) -> Rect {
        self.write(at, align, text, self.format(false, size, color), f32::INFINITY)
    }
    /// In lines of at most this width.
    pub fn lines(&self, at: Pos2, text: &str, size: f32, color: Color32, width: f32) -> Rect {
        self.write(at, Align2::LEFT_CENTER, text, self.format(false, size, color), width * self.scale)
    }
    pub fn wide(&self, at: Pos2, align: Align2, text: &str, size: f32, color: Color32) -> Rect {
        self.write(at, align, text, self.format(true, size, color), f32::INFINITY)
    }
    pub fn square(&self, center: Pos2, size: f32, color: Color32) {
        self.fill(Rect::from_center_size(center, Vec2::splat(size * self.scale)), color);
    }
    pub fn cursor(&self, tip: Pos2, color: Color32) {
        let v = |x: f32, y: f32| tip + vec2(x, y) * self.scale;
        self.p.add(Shape::line(vec![v(-7.0, -8.0), tip, v(-7.0, 8.0)], self.stroke(2.0, color)));
    }
    /// Points to the left for -1, to the right for 1.
    pub fn arrow(&self, center: Pos2, way: f32, color: Color32) {
        let v = |x: f32, y: f32| center + vec2(x * way, y) * self.scale;
        self.p.add(Shape::convex_polygon(vec![v(5.0, 0.0), v(-4.0, -5.5), v(-4.0, 5.5)], color, Stroke::NONE));
    }

    /// A thin frame with marks at its corners.
    pub fn frame(&self, r: Rect, color: Color32) {
        self.p.rect_stroke(r, 0.0, self.stroke(1.0, color.gamma_multiply(0.45)), StrokeKind::Inside);
        let long = 16.0 * self.scale;
        for (c, x, y) in [
            (r.left_top(), 1.0, 1.0),
            (r.right_top(), -1.0, 1.0),
            (r.left_bottom(), 1.0, -1.0),
            (r.right_bottom(), -1.0, -1.0),
        ] {
            let line = vec![c + vec2(x * long, 0.0), c, c + vec2(0.0, y * long)];
            self.p.add(Shape::line(line, self.stroke(2.0, color)));
            self.square(c + vec2(x * long * 1.5, 0.0), 3.0, color);
        }
    }

    fn arc(&self, center: Pos2, radius: f32, [from, to]: [f32; 2], stroke: Stroke) {
        let n = ((to - from).abs() / TAU * 120.0).ceil().max(2.0) as usize;
        let point = |k: usize| center + Vec2::angled(from + (to - from) * k as f32 / n as f32) * radius * self.scale;
        self.p.add(Shape::line((0..=n).map(point).collect(), stroke));
    }

    /// The picture of the disc over the whole window, and where a point of it lies. Without one, a map without land.
    pub fn back(&self, picture: Option<&egui::TextureHandle>, point: Vec2) -> Pos2 {
        let Some(t) = picture else {
            self.fill(self.all, Color32::from_rgb(0x07, 0x10, 0x18));
            let step = 80.0 * self.scale;
            let color = Color32::from_rgb(0x20, 0x3c, 0x46);
            for (x, y) in (0..=(self.all.width() / step) as i32)
                .flat_map(|x| (0..=(self.all.height() / step) as i32).map(move |y| (x as f32, y as f32)))
            {
                let c = self.all.min + vec2(x + 0.5, y + 0.5) * step;
                let d = 5.0 * self.scale;
                self.p.line_segment([c - vec2(d, 0.0), c + vec2(d, 0.0)], self.stroke(1.0, color));
                self.p.line_segment([c - vec2(0.0, d), c + vec2(0.0, d)], self.stroke(1.0, color));
            }
            return self.at(point.x * SIZE.x, point.y * SIZE.y);
        };
        let size = t.resolution_vec2();
        let size = size * (self.all.width() / size.x).max(self.all.height() / size.y);
        let r = Rect::from_center_size(self.all.center(), size);
        self.p.image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        r.min + point * size
    }

    /// The sight of the game. `levels` from 0 to 1 fill its two halves; `closing` goes from 0, far open, to 1.
    pub fn sight(&self, center: Pos2, h: &Sight) {
        let open = 1.0 + (1.0 - h.closing).powi(3) * 0.9;
        let show = |c: Color32, a: f32| c.gamma_multiply(a * h.closing);
        let r = 150.0 * open;
        let gap = 0.05;
        for (side, level) in h.levels.into_iter().enumerate() {
            // Both begin at the bottom, one to the left and one to the right.
            let way = if side == 0 { 1.0 } else { -1.0 };
            let arc = |a: f32, b: f32| {
                [PI / 2.0 + way * (gap + a * (PI - 2.0 * gap)), PI / 2.0 + way * (gap + b * (PI - 2.0 * gap))]
            };
            self.arc(center, r, arc(0.0, 1.0), self.stroke(5.0, show(BLUE, 0.25)));
            if level > 0.0 {
                self.arc(center, r, arc(0.0, level), self.stroke(5.0, show(BLUE, 1.0)));
            }
            self.arc(center, r - 9.0, arc(0.0, 1.0), self.stroke(1.0, show(LIGHT, 0.35)));
            self.arc(center, r - 15.0, arc(0.06, 0.3), self.stroke(1.0, show(LIGHT, 0.6)));
        }
        let line = |a: f32, from: f32, to: f32, s: Stroke| {
            let d = Vec2::angled(a) * self.scale;
            self.p.line_segment([center + d * from, center + d * to], s);
        };
        for n in 0..4 {
            let a = n as f32 * PI / 2.0;
            line(a + PI / 4.0, r - 22.0, r - 8.0, self.stroke(2.0, show(ORANGE, 0.9)));
            line(a + PI / 4.0 + h.turn, 9.0, 18.0, self.stroke(1.5, show(ORANGE, 0.9)));
        }
        // A ring of short lines that turns slowly.
        for n in 0..48 {
            let a = n as f32 * TAU / 48.0 + h.turn;
            line(a, r + 9.0, r + if n % 12 == 0 { 18.0 } else { 12.0 }, self.stroke(1.0, show(LIGHT, 0.45)));
        }
        for (side, (value, name)) in h.values.iter().enumerate() {
            let x = if side == 0 { -1.0 } else { 1.0 } * (r + 2.0);
            let b = Rect::from_center_size(center + vec2(x, 0.0) * self.scale, vec2(74.0, 24.0) * self.scale);
            self.fill(b, show(Color32::from_rgb(4, 14, 26), 0.92));
            self.wide(b.center(), Align2::CENTER_CENTER, value, 14.0, show(BLUE, 1.0));
            self.text(
                b.center_bottom() + vec2(0.0, 10.0) * self.scale,
                Align2::CENTER_CENTER,
                name,
                11.0,
                show(LIGHT, 0.8),
            );
        }
        let below = center + vec2(0.0, r - 34.0) * self.scale;
        self.wide(below, Align2::CENTER_CENTER, h.state.0, 13.0, show(h.state.1, 1.0));
    }

    /// The band over the screen while the game starts. `shown` from 0 to 1 opens it.
    pub fn engaged(&self, shown: f32, time: f64) {
        self.fill(self.all, Color32::from_black_alpha((shown * 130.0) as u8));
        let h = 150.0 * self.scale * shown;
        let band = Rect::from_center_size(self.all.center(), vec2(self.all.width(), h));
        self.fill(band, Color32::from_rgba_premultiplied(2, 14, 20, 235));
        for y in [band.top(), band.bottom()] {
            self.p.hline(band.x_range(), y, self.stroke(1.0, TEAL));
        }
        if shown < 0.9 {
            return;
        }
        self.wide(self.at(640.0, 322.0), Align2::CENTER_CENTER, "MAIN SYSTEM", 22.0, TEAL.gamma_multiply(0.7));
        self.wide(self.at(640.0, 360.0), Align2::CENTER_CENTER, "ENGAGED", 46.0, TEAL);
        // How long it takes is not known, so the bars only say that it goes on.
        for n in 0..8 {
            let on = (time * 8.0) as i64 % 8 == n;
            let color = if on { Color32::from_rgb(0x9c, 0xec, 0xff) } else { TEAL.gamma_multiply(0.45) };
            self.fill(self.rect(593.0 + n as f32 * 12.0, 402.0, 7.0, 15.0), color);
        }
    }
}

pub struct Sight {
    pub closing: f32,
    pub turn: f32,
    pub levels: [f32; 2],
    pub values: [(String, &'static str); 2],
    pub state: (&'static str, Color32),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_pictures() {
        let mut file = Vec::new();
        let mut e = png::Encoder::new(&mut file, 2, 1);
        e.set_color(png::ColorType::Rgb);
        e.write_header().unwrap().write_image_data(&[255, 0, 0, 0, 0, 9]).unwrap();
        assert_eq!(picture(&file), Some(([2, 1], vec![255, 0, 0, 255, 0, 0, 9, 255])));
        assert!(picture(b"nothing").is_none());
        // The names of both fonts have to be known, or egui stops the program.
        assert!(fonts().families.values().flatten().all(|n| fonts().font_data.contains_key(n)));
    }
}
