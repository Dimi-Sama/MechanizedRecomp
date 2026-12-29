//! A small menu over the game for what can be changed while it runs: Select and the left stick pressed together, or F9.
//! The game goes on below it and sees no buttons, so the player sees at once what a change does and what it costs.

use crate::canvas::{CHOSEN, Canvas, DIM, Hold, KEY, LIGHT, WHITE};
use crate::fps::{self, FpsOverlay};
use crate::hle::sysutil::{Speech, speech};
use crate::hle::{choose, osk};
use crate::{aim, leave, screen, vfs};
use std::sync::Mutex;

const CIRCLE: u16 = 1 << 5;
const CROSS: u16 = 1 << 6;
const UP: u16 = 1 << 12;
const RIGHT: u16 = 1 << 13;
const DOWN: u16 = 1 << 14;
const LEFT: u16 = 1 << 15;
/// Select and L3.
pub const CHORD: u16 = 1 << 8 | 1 << 9;

const SHADOWS: [u32; 5] = [50, 100, 150, 200, 300];
/// The mouse is the last one, and a console has none.
const ROWS: usize = if cfg!(feature = "desktop") { 7 } else { 6 };
/// How far a move turns, in percent.
const TURNS: [u32; 9] = [0, 25, 50, 75, 100, 150, 200, 300, 400];
/// What the next start will speak, if the player chose it. The program asks for its language only once.
static LATER: Mutex<Option<Speech>> = Mutex::new(None);

/// What the player chose here, for whoever keeps the settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chosen {
    pub picture: [u32; 2],
    pub shadows: u32,
    pub fps_overlay: FpsOverlay,
    pub gyro: u32,
    pub upscaling: bool,
    pub mouse: u32,
    language: Speech,
}
impl Chosen {
    fn now() -> Chosen {
        let q = mech_video::quality();
        let language = LATER.lock().unwrap().unwrap_or_else(speech);
        Chosen {
            picture: q.picture,
            shadows: q.shadows,
            fps_overlay: fps::mode(),
            gyro: aim::gyro(),
            upscaling: mech_video::upscaling(),
            mouse: aim::mouse(),
            language,
        }
    }
    /// As in `Options::language`, for the next start.
    pub fn language(&self) -> &'static str {
        self.language.word()
    }
    /// The next value of a row in one direction. The ends are ends: nobody wants to get from the smallest picture to the
    /// largest one with one push.
    fn step(self, row: usize, up: bool, sizes: &[[u32; 2]]) -> Chosen {
        match row {
            0 => Chosen { picture: next(sizes, self.picture, up, |s| s[1]), ..self },
            1 => Chosen { shadows: next(&SHADOWS, self.shadows, up, |s| *s), ..self },
            2 => Chosen { fps_overlay: next(&FpsOverlay::ALL, self.fps_overlay, up, |m| *m as u32), ..self },
            4 => Chosen { gyro: next(&TURNS, self.gyro, up, |n| *n), ..self },
            5 => Chosen { upscaling: up, ..self },
            6 => Chosen { mouse: next(&TURNS, self.mouse, up, |n| *n), ..self },
            _ => Chosen { language: next(languages(), self.language, up, |l| *l as u32), ..self },
        }
    }
}
fn languages() -> &'static [Speech] {
    &Speech::ALL[..if vfs::usa() { 3 } else { 5 }]
}
/// The nearest one of `all` above or below `now`, which may lie between two of them.
fn next<T: Copy>(all: &[T], now: T, up: bool, key: impl Fn(&T) -> u32) -> T {
    let n = key(&now);
    let found = if up { all.iter().find(|s| key(s) > n) } else { all.iter().rev().find(|s| key(s) < n) };
    found.copied().unwrap_or(now)
}

struct Menu {
    row: usize,
    /// What it was when the menu opened.
    before: Chosen,
}
static MENU: Mutex<Option<Menu>> = Mutex::new(None);

/// True while it has the buttons.
pub fn open() -> bool {
    MENU.lock().unwrap().is_some()
}

/// Opens or closes it. What the console's own system shows comes first.
pub fn toggle() {
    let mut m = MENU.lock().unwrap();
    if m.is_some() {
        return close(&mut m);
    }
    if osk::open() || choose::open() || leave::asking() {
        return;
    }
    let now = Chosen::now();
    *m = Some(Menu { row: 0, before: now });
    mech_video::show_panel(Some(draw(0, &now).panel()));
}
fn close(m: &mut Option<Menu>) {
    let Some(old) = m.take() else { return };
    mech_video::show_panel(None);
    let now = Chosen::now();
    if now != old.before
        && let Some(keep) = &crate::options().keep
    {
        keep(now);
    }
}
/// Something else has taken the panel, and gives it back empty.
pub fn yield_panel() {
    *MENU.lock().unwrap() = None;
}

pub fn pressed(buttons: u16) {
    let mut m = MENU.lock().unwrap();
    let Some(menu) = m.as_mut() else { return };
    if buttons & (CIRCLE | CROSS) != 0 || buttons & CHORD == CHORD {
        return close(&mut m);
    }
    if buttons & UP != 0 {
        menu.row = menu.row.saturating_sub(1);
    }
    if buttons & DOWN != 0 {
        menu.row = (menu.row + 1).min(ROWS - 1);
    }
    let old = Chosen::now();
    let mut new = old;
    if buttons & (LEFT | RIGHT) != 0 {
        new = old.step(menu.row, buttons & RIGHT != 0, &screen::sizes(screen::wanted().picture));
        let q = mech_video::quality();
        if (new.picture, new.shadows) != (old.picture, old.shadows) {
            mech_video::set_quality(mech_video::Quality { picture: new.picture, shadows: new.shadows, ..q });
            #[cfg(feature = "desktop")]
            crate::icons::resized();
        }
        aim::set(new.mouse, new.gyro);
        mech_video::set_upscaling(new.upscaling);
        fps::choose(new.fps_overlay);
        if new.language != old.language {
            *LATER.lock().unwrap() = Some(new.language);
        }
    }
    mech_video::show_panel(Some(draw(menu.row, &new).panel()));
}

fn draw(row: usize, now: &Chosen) -> Canvas {
    let (names, modes, [done, later]) = match speech() {
        Speech::English => (
            ["Resolution", "Shadows", "FPS overlay", "Language", "Motion aiming", "Upscaling", "Mouse"],
            ["Off", "Simple", "Detailed"],
            ["Done", "Language: at the next start"],
        ),
        Speech::French => (
            ["Résolution", "Ombres", "Compteur FPS", "Langue", "Visée gyro", "Agrandissement", "Souris"],
            ["Non", "Simple", "Détaillé"],
            ["Terminé", "Langue : au prochain lancement"],
        ),
        Speech::Spanish => (
            ["Resolución", "Sombras", "Contador FPS", "Idioma", "Giroscopio", "Ampliación", "Ratón"],
            ["No", "Simple", "Detallado"],
            ["Listo", "Idioma: en el próximo inicio"],
        ),
        Speech::German => (
            ["Auflösung", "Schatten", "FPS-Anzeige", "Sprache", "Bewegung", "Vergrößern", "Maus"],
            ["Aus", "Einfach", "Genau"],
            ["Fertig", "Sprache: beim nächsten Start"],
        ),
        Speech::Italian => (
            ["Risoluzione", "Ombre", "Contatore FPS", "Lingua", "Giroscopio", "Ingrandimento", "Mouse"],
            ["No", "Semplice", "Dettagliato"],
            ["Fatto", "Lingua: al prossimo avvio"],
        ),
    };
    let [w, h] = now.picture;
    let mode = modes[now.fps_overlay as usize].into();
    let turns = |n: u32| if n == 0 { modes[0].into() } else { format!("{n} %") };
    let language = now.language.own_name().into();
    let larger = if now.upscaling { "FSR 1".into() } else { modes[0].into() };
    let values =
        [format!("{w}x{h}"), format!("{} %", now.shadows), mode, language, turns(now.gyro), larger, turns(now.mouse)];
    let last = 32 + ROWS as u32 * 34;
    let mut c = Canvas::new([460, last + 24]);
    for (n, (name, value)) in names.into_iter().zip(&values).take(ROWS).enumerate() {
        let y = 26 + n as u32 * 34;
        let ink = if n == row { WHITE } else { DIM };
        if n == row {
            c.fill([10, y - 15], [440, 30], KEY);
            c.write([238, y], Hold::Middle, 22, "<", LIGHT);
            c.write([434, y], Hold::Middle, 22, ">", LIGHT);
        }
        c.write([22, y], Hold::Left, 20, name, ink);
        c.write([336, y], Hold::Middle, 20, value, ink);
    }
    c.button([30, last], 1, LIGHT);
    c.write([50, last], Hold::Left, 18, done, LIGHT);
    if now.language != speech() {
        c.write([446, last], Hold::Right, 16, later, CHOSEN);
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_change_one_by_one_and_stop_at_the_ends() {
        let sizes = screen::sizes([3840, 2160]);
        let language = Speech::English;
        let four_k = Chosen {
            picture: [3840, 2160],
            shadows: 100,
            fps_overlay: FpsOverlay::Off,
            gyro: 0,
            upscaling: false,
            mouse: 100,
            language,
        };
        assert_eq!(four_k.step(0, true, &sizes), four_k);
        let less = four_k.step(0, false, &sizes);
        assert_eq!(less.picture, [3200, 1800]);
        assert_eq!(less.step(0, true, &sizes), four_k);
        // A size from the settings file that is not in the list.
        let odd = Chosen { picture: [2000, 1125], ..four_k };
        assert_eq!(odd.step(0, true, &sizes).picture, [2240, 1260]);
        assert_eq!(odd.step(0, false, &sizes).picture, [1920, 1080]);
        assert_eq!(four_k.step(1, true, &sizes).shadows, 150);
        assert_eq!(four_k.step(2, true, &sizes).fps_overlay, FpsOverlay::Simple);
        assert_eq!(four_k.step(2, false, &sizes), four_k);
        assert_eq!((four_k.step(4, true, &sizes).gyro, four_k.step(6, false, &sizes).mouse), (25, 75));
        assert_eq!(four_k.step(3, true, &sizes).language(), "french");
    }

    #[test]
    fn it_fits_into_the_smallest_picture() {
        let c = Chosen {
            picture: [7680, 4320],
            shadows: 300,
            fps_overlay: FpsOverlay::Detailed,
            gyro: 400,
            upscaling: true,
            mouse: 0,
            language: Speech::Italian,
        };
        for row in 0..ROWS {
            let p = draw(row, &c).panel();
            assert!(p.size[0] <= 854 && p.size[1] <= 480);
        }
    }
}
