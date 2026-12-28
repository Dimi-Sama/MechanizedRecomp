//! An optional HUD based on intervals between RSX flips, including the frame cap.

use crate::canvas::{CHOSEN, Canvas, DIM, Hold, LIGHT, WHITE};
use mech_video::{Panel, Renderer};
use std::collections::VecDeque;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum FpsOverlay {
    #[default]
    Off,
    Simple,
    Detailed,
}

impl FpsOverlay {
    pub const ALL: [Self; 3] = [Self::Off, Self::Simple, Self::Detailed];

    pub fn from_setting(text: &str) -> Option<Self> {
        match text {
            "off" | "0" => Some(Self::Off),
            "simple" | "1" => Some(Self::Simple),
            "detailed" | "2" => Some(Self::Detailed),
            _ => None,
        }
    }

    pub fn setting(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Simple => "simple",
            Self::Detailed => "detailed",
        }
    }
}

static MODE: LazyLock<AtomicU8> = LazyLock::new(|| {
    let default = crate::options().fps_overlay;
    let mode = std::env::var("MECH_FPS").ok().map_or(default, |value| {
        FpsOverlay::from_setting(&value).unwrap_or_else(|| {
            eprintln!("note: MECH_FPS={value} is invalid, use off, simple or detailed");
            default
        })
    });
    AtomicU8::new(mode as u8)
});

pub fn mode() -> FpsOverlay {
    FpsOverlay::ALL[MODE.load(Relaxed) as usize % 3]
}
pub fn choose(mode: FpsOverlay) {
    MODE.store(mode as u8, Relaxed);
}
pub fn cycle() {
    let _ = MODE.try_update(Relaxed, Relaxed, |mode| Some((mode + 1) % 3));
}

pub fn set(text: &str) {
    if let Some(mode) = FpsOverlay::from_setting(text) {
        MODE.store(mode as u8, Relaxed);
    } else {
        eprintln!("MECH_CONTROL: fps needs off, simple or detailed");
    }
}

#[derive(Clone, Copy)]
struct Frame {
    at: Instant,
    ms: f64,
    draws: u64,
}

#[derive(Default)]
pub struct Meter {
    mode: FpsOverlay,
    previous: Option<(Instant, u64)>,
    updated: Option<Instant>,
    frames: VecDeque<Frame>,
}

const HISTORY: Duration = Duration::from_secs(1);
const REFRESH: Duration = Duration::from_millis(250);

impl Meter {
    pub fn flip(&mut self, renderer: &mut Renderer) {
        let mode = mode();
        let changed = mode != self.mode;
        self.mode = mode;
        if mode == FpsOverlay::Off {
            if changed {
                self.previous = None;
                self.frames.clear();
                renderer.set_fps_panel(None);
            }
            return;
        }
        let now = Instant::now();
        self.record(now, crate::rsx::DRAWS.load(Relaxed));
        if changed || self.updated.is_none_or(|t| now.duration_since(t) >= REFRESH) {
            self.updated = Some(now);
            renderer.set_fps_panel(Some(draw(mode, &self.frames)));
        }
    }

    fn record(&mut self, now: Instant, draws: u64) {
        if let Some((before, previous_draws)) = self.previous.replace((now, draws)) {
            let ms = now.duration_since(before).as_secs_f64() * 1_000.0;
            if ms > 0.0 {
                self.frames.push_back(Frame { at: now, ms, draws: draws.saturating_sub(previous_draws) });
            }
        }
        while self.frames.front().is_some_and(|f| now.duration_since(f.at) >= HISTORY) || self.frames.len() > 2_048 {
            self.frames.pop_front();
        }
    }
}

fn summary(frames: &VecDeque<Frame>) -> Option<(f64, f64)> {
    let worst = frames.iter().map(|f| f.ms).reduce(f64::max)?;
    let mean = frames.iter().map(|f| f.ms).sum::<f64>() / frames.len() as f64;
    Some((mean, worst))
}

fn draw(mode: FpsOverlay, frames: &VecDeque<Frame>) -> Panel {
    let detailed = mode == FpsOverlay::Detailed;
    let values = summary(frames);
    let mut canvas = Canvas::scaled(if detailed { [252, 122] } else { [200, 32] }, 1.0);
    let fps = values.map(|(ms, _)| (1000.0 / ms).round().min(9999.0) as u32);
    let headline = fps.map_or_else(|| "--".into(), |fps| fps.to_string());
    for (index, c) in headline.chars().enumerate() {
        digit(&mut canvas, 9 + index as u32 * 13, c);
    }
    canvas.write([65, 16], Hold::Left, 15, "FPS", LIGHT);
    let worst = values.map_or_else(|| "MAX -- ms".into(), |(_, max)| format!("MAX {max:.1} ms"));
    canvas.write([if detailed { 242 } else { 190 }, 16], Hold::Right, 15, &worst, CHOSEN);
    if detailed {
        let text = values
            .map_or_else(|| "Collecting frame times".into(), |(mean, _)| format!("{mean:.1} ms avg    ·    LAST 1s"));
        canvas.write([9, 40], Hold::Left, 15, &text, LIGHT);
        canvas.fill([10, 52], [232, 41], 0x071215);
        canvas.fill([10, 80], [232, 1], DIM);
        if let Some(last) = frames.back() {
            // Bin by time and keep the worst frame when multiple samples share a column.
            let mut columns = [0.0_f64; 232];
            for frame in frames {
                let age = last.at.duration_since(frame.at).as_secs_f64();
                let x = 231 - ((age * 232.0) as usize).min(231);
                columns[x] = columns[x].max(frame.ms);
            }
            for (x, ms) in columns.into_iter().enumerate().filter(|(_, ms)| *ms > 0.0) {
                let h = (ms * 0.78).round().clamp(1.0, 40.0) as u32;
                let ink = if ms >= 25.0 { CHOSEN } else { 0x3caca7 };
                canvas.fill([10 + x as u32, 93 - h], [1, h], ink);
            }
        }
        canvas.write([9, 106], Hold::Left, 14, "Line 16.7 ms", DIM);
        if values.is_some() {
            let draws = frames.iter().map(|frame| frame.draws).sum::<u64>() / frames.len() as u64;
            canvas.write([242, 106], Hold::Right, 14, &format!("{draws} draws / frame"), DIM);
        }
    }
    canvas.panel()
}

/// Seven-segment numerals with cut corners, independent of the platform font renderer.
fn digit(canvas: &mut Canvas, x: u32, c: char) {
    const MASKS: [u8; 10] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f];
    let mask = c.to_digit(10).map_or(0x40, |n| MASKS[n as usize]);
    for (i, (dx, y, w, h)) in
        [(1, 7, 9, 2), (9, 8, 2, 8), (9, 16, 2, 8), (1, 23, 9, 2), (0, 16, 2, 8), (0, 8, 2, 8), (1, 15, 9, 2)]
            .into_iter()
            .enumerate()
    {
        if mask & (1 << i) != 0 {
            canvas.fill([x + dx, y], [w, h], WHITE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_history_keeps_a_slow_picture_until_it_leaves_the_window() {
        let start = Instant::now();
        let mut meter = Meter::default();
        meter.record(start, 0);
        meter.record(start + Duration::from_millis(10), 100);
        meter.record(start + Duration::from_millis(40), 300);
        assert_eq!(summary(&meter.frames), Some((20.0, 30.0)));
        for ms in (50..=1_030).step_by(10) {
            meter.record(start + Duration::from_millis(ms), 450);
        }
        assert_eq!(summary(&meter.frames).unwrap().1, 30.0);
        meter.record(start + Duration::from_millis(1_040), 450);
        assert_eq!(summary(&meter.frames), Some((10.0, 10.0)));
    }

    #[test]
    fn compact_and_detailed_panels_have_distinct_dimensions() {
        let frames = VecDeque::new();
        assert_eq!(draw(FpsOverlay::Simple, &frames).size, [200, 32]);
        assert_eq!(draw(FpsOverlay::Detailed, &frames).size, [252, 122]);
        assert_eq!(FpsOverlay::from_setting("on"), None);
    }
}
