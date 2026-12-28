//! Leaving the program with a controller. The console does this with a button of its own, which a program never sees.
//! Here Select and Start together, held for a moment, ask whether to leave.

use crate::canvas::{Canvas, DIM, Hold, LIGHT};
use crate::hle::sysutil::{Speech, speech};
use crate::hle::{choose, gcm, osk};
use crate::{input, menu};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

const SELECT_START: u16 = 1 << 8 | 1 << 11;
const CROSS: u16 = 1 << 6;
const CIRCLE: u16 = 1 << 5;
static ASKING: AtomicBool = AtomicBool::new(false);

/// True while the question is on the screen, so that buttons answer it.
pub fn asking() -> bool {
    ASKING.load(Relaxed)
}

pub fn pressed(buttons: u16) {
    if buttons & CROSS != 0 {
        crate::exit_process(0);
    }
    if buttons & CIRCLE != 0 {
        ASKING.store(false, Relaxed);
        mech_video::show_panel(None);
    }
}

/// Looks per second.
const LOOKS: u32 = 10;
/// How long the buttons are held.
const HOLD: u32 = LOOKS;
/// How long the player is told about them when the game starts.
const TELL: u32 = LOOKS * 6;

fn question() -> Canvas {
    let [asks, warns, leave, stay] = match speech() {
        Speech::English => ["Leave the game?", "What is not saved is lost.", "Leave", "Go on"],
        Speech::French => ["Quitter le jeu ?", "Ce qui n'est pas sauvegardé sera perdu.", "Quitter", "Continuer"],
        Speech::Spanish => ["¿Salir del juego?", "Lo que no se haya guardado se perderá.", "Salir", "Seguir"],
        Speech::German => ["Spiel beenden?", "Nicht Gespeichertes geht verloren.", "Beenden", "Weiter"],
        Speech::Italian => ["Uscire dal gioco?", "Ciò che non è stato salvato andrà perso.", "Esci", "Continua"],
    };
    let mut c = Canvas::new([560, 130]);
    c.write([24, 30], Hold::Left, 28, asks, LIGHT);
    c.write([24, 62], Hold::Left, 18, warns, DIM);
    c.button([36, 100], 2, LIGHT);
    c.write([56, 100], Hold::Left, 20, leave, LIGHT);
    c.button([216, 100], 1, LIGHT);
    c.write([236, 100], Hold::Left, 20, stay, LIGHT);
    c
}
fn hint() -> Canvas {
    let [says, menu] = match speech() {
        Speech::English => ["Hold Select + Start to leave the game", "Select + L3 changes the resolution"],
        Speech::French => ["Maintiens Select + Start pour quitter le jeu", "Select + L3 pour changer la résolution"],
        Speech::Spanish => ["Mantén Select + Start para salir del juego", "Select + L3 para cambiar la resolución"],
        Speech::German => ["Select + Start halten, um das Spiel zu beenden", "Select + L3 ändert die Auflösung"],
        Speech::Italian => {
            ["Tieni premuto Select + Start per uscire dal gioco", "Select + L3 per cambiare la risoluzione"]
        }
    };
    let mut c = Canvas::new([Canvas::width(20, says) + 48, 72]);
    let middle = Canvas::width(20, says) / 2 + 24;
    c.write([middle, 22], Hold::Middle, 20, says, LIGHT);
    c.write([middle, 50], Hold::Middle, 18, menu, DIM);
    c
}

pub fn watch() {
    let (mut held, mut told) = (0, 0);
    loop {
        std::thread::sleep(Duration::from_secs(1) / LOOKS);
        // Text entry and lists have the panel.
        let system = osk::open() || choose::open();
        if system && menu::open() {
            menu::yield_panel();
        }
        let taken = system || menu::open();
        if told <= TELL && gcm::FLIPS.load(Relaxed) > 0 && !asking() {
            told = if taken { TELL + 1 } else { told + 1 };
            match told {
                1 => mech_video::show_panel(Some(hint().panel())),
                TELL => mech_video::show_panel(None),
                _ => {}
            }
        }
        held = if input::down() & SELECT_START == SELECT_START { held + 1 } else { 0 };
        if held == HOLD && !taken && !ASKING.swap(true, Relaxed) {
            told = TELL + 1;
            mech_video::show_panel(Some(question().panel()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panels_can_be_drawn() {
        for p in [question().panel(), hint().panel()] {
            assert_eq!(p.pixels.len(), (p.size[0] * p.size[1]) as usize);
        }
    }
}
