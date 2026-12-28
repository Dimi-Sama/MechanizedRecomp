//! What the screen shows until the program draws: how far the preparation is, which takes a while at the first start.
//!
//! The drawing thread starts early for it, and goes on with the program's pictures later. Only where nothing else has the
//! screen: on a PC, the launcher does this in its own window.

use crate::canvas::{CHOSEN, Canvas, DIM, Hold, KEY, LIGHT, WHITE};
use crate::hle::sysutil::{Speech, speech};
use crate::{rsx, window};
use mech_codegen::program::PROGRESS;
use mech_video::Panel;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// Ends the pictures of this module when the program sets up its graphics.
static GO: OnceLock<Sender<()>> = OnceLock::new();

/// Call it before the preparation. `MECH_STARTING=1` does it on a PC as well, in runs without a window, for tests.
pub fn begin() {
    let test = window::headless() && std::env::var_os("MECH_STARTING").is_some();
    if !cfg!(mech_ps5) && !test {
        return;
    }
    let (send, receive) = channel();
    let thread = std::thread::Builder::new().name("rsx".into()).spawn(move || show(receive));
    match thread {
        Ok(_) => drop(GO.set(send)),
        Err(e) => eprintln!("note: nothing is shown during the preparation: {e}"),
    }
}

/// The program sets up its graphics. False if no drawing thread is there yet.
pub fn over() -> bool {
    static DONE: AtomicBool = AtomicBool::new(false);
    !DONE.swap(true, Relaxed) && GO.get().is_some_and(|g| g.send(()).is_ok())
}

fn show(go: Receiver<()>) {
    let mut renderer = rsx::renderer();
    let begin = Instant::now();
    let mut first = true;
    loop {
        let [done, all] = [&PROGRESS[0], &PROGRESS[1]].map(|n| n.load(Relaxed));
        if let Err(e) = renderer.still(&draw(done, all, begin.elapsed())) {
            crate::stop(&format!("graphics: {e:#}"));
        }
        if std::mem::take(&mut first) {
            #[cfg(mech_ps5)]
            window::ready();
        }
        match go.recv_timeout(Duration::from_millis(50)) {
            Err(RecvTimeoutError::Timeout) => {}
            _ => break,
        }
    }
    rsx::follow(renderer);
}

const WIDTH: u32 = 640;
const LEFT: u32 = (1280 - WIDTH) / 2;

/// `all` functions have to be compiled, or none if they are there from an earlier start.
fn draw(done: u32, all: u32, time: Duration) -> Panel {
    let [prepares, once, starts] = match speech() {
        Speech::English => ["Preparing the game", "This happens only at the first start.", "Starting the game"],
        Speech::French => ["Préparation du jeu", "Seulement au premier lancement.", "Lancement du jeu"],
        Speech::Spanish => ["Preparando el juego", "Solo ocurre la primera vez.", "Iniciando el juego"],
        Speech::German => ["Das Spiel wird vorbereitet", "Nur beim ersten Start.", "Das Spiel startet"],
        Speech::Italian => ["Preparazione del gioco", "Solo al primo avvio.", "Avvio del gioco"],
    };
    // Sharp on a television, and little work next to the compiler.
    let mut c = Canvas::scaled([1280, 720], 1.5);
    c.fill([LEFT, 262], [14, 14], CHOSEN);
    c.write([LEFT + 30, 269], Hold::Left, 44, "MechanizedRecomp", WHITE);
    c.write([LEFT + 30, 308], Hold::Left, 20, "Armored Core: Verdict Day", DIM);
    c.fill([LEFT, 380], [WIDTH, 8], KEY);
    if done < all {
        c.fill([LEFT, 380], [(WIDTH as u64 * done as u64 / all as u64) as u32, 8], CHOSEN);
        c.write([LEFT, 412], Hold::Left, 22, prepares, LIGHT);
        c.write([LEFT + WIDTH, 412], Hold::Right, 22, &format!("{} %", done as u64 * 100 / all as u64), LIGHT);
        c.write([LEFT, 442], Hold::Left, 18, once, DIM);
    } else {
        // Nobody knows how long this takes, so a piece runs along.
        let at = (time.as_millis() % 1600) as u32 * (WIDTH - 120) / 1600;
        c.fill([LEFT + at, 380], [120, 8], CHOSEN);
        c.write([LEFT, 412], Hold::Left, 22, starts, LIGHT);
    }
    c.panel()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_can_be_drawn() {
        let lit = |p: &Panel| p.pixels.iter().filter(|p| **p == CHOSEN).count();
        let at = |done, all| draw(done, all, Duration::from_millis(1599));
        assert_eq!(at(0, 0).size, [1920, 1080]);
        let [none, half, most] = [at(0, 90_000), at(45_000, 90_000), at(89_999, 90_000)].map(|p| lit(&p));
        assert!(none < half && half < most);
        // Nothing to compile, or all done.
        assert_eq!(at(0, 0).pixels, at(7, 7).pixels);
    }
}
