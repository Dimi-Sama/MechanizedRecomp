//! What the screen shows until the program draws: how far the preparation is, which takes a while at the first start. Before
//! that, if the game is not there, where to put it.
//!
//! The drawing thread starts early for it, and goes on with the program's pictures later. Only where nothing else has the
//! screen: on a PC, the launcher does this in its own window.

use crate::canvas::{CHOSEN, Canvas, DIM, Hold, KEY, LIGHT, WHITE};
use crate::hle::sysutil::{Speech, speech};
use crate::{rsx, window};
use mech_codegen::program::PROGRESS;
use mech_video::Panel;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Ends the pictures of this module when the program sets up its graphics.
static GO: OnceLock<Sender<()>> = OnceLock::new();

/// Call it before the preparation. `MECH_STARTING=1` does it on a PC as well, in runs without a window, for tests.
pub fn begin() {
    let test = window::headless() && std::env::var_os("MECH_STARTING").is_some();
    if !cfg!(mech_ps5) && !test || GO.get().is_some() {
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

/// Why the game cannot start yet.
#[derive(Clone, Debug, PartialEq)]
pub enum Missing {
    Nowhere,
    /// The name of a disc image without the decrypted files. A copy that still runs looks the same.
    Unfinished(String),
    /// Its name, and a sentence that says what is wrong.
    Wrong(String, String),
}
/// The folder that the screen names, and what is missing there.
static MISSING: Mutex<Option<(&str, Missing)>> = Mutex::new(None);

/// Calls `look` until it finds the game. Meanwhile, the screen says that it belongs into `folder` or on a USB drive.
/// [`crate::choose`] has to come before.
pub fn wait_for_game<T>(folder: &'static str, mut look: impl FnMut() -> Result<T, Missing>) -> T {
    let mut last = None;
    loop {
        let missing = match look() {
            Ok(found) => {
                *MISSING.lock().unwrap() = None;
                return found;
            }
            Err(m) => m,
        };
        if last.as_ref() != Some(&missing) {
            eprintln!("waiting for the game: {missing:?}");
            *MISSING.lock().unwrap() = Some((folder, missing.clone()));
            last = Some(missing);
        }
        begin();
        crate::input::start();
        for _ in 0..40 {
            if crate::input::down() & CROSS != 0 {
                crate::exit_process(0);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
const CROSS: u16 = 1 << 6;

/// What the screen shows of a game that is on a drive.
#[derive(Clone, Copy)]
enum Drive {
    /// Whether it is copied, as chosen until now.
    Ask(bool),
    /// How much is copied, of how much, and the minutes that are left.
    Copy(u64, u64, Option<u64>),
}
static DRIVE: Mutex<Option<Drive>> = Mutex::new(None);

/// Asks whether the game is copied from a drive, and does it. False if the player plays from the drive.
/// A console lets its programs write a few GB fast and then only about 2 MB per second, so nobody has to wait for that.
/// [`crate::choose`] has to come before.
pub fn bring(from: &Path, to: &Path) -> io::Result<bool> {
    const UP_DOWN: u16 = 1 << 12 | 1 << 14;
    begin();
    crate::input::start();
    // The button that started the title may still be down.
    let mut before = u16::MAX;
    let mut pressed = move || {
        let now = crate::input::down();
        now & !std::mem::replace(&mut before, now)
    };
    let mut chosen = false;
    loop {
        *DRIVE.lock().unwrap() = Some(Drive::Ask(chosen));
        std::thread::sleep(Duration::from_millis(20));
        match pressed() {
            b if b & CROSS != 0 => break,
            b if b & UP_DOWN != 0 => chosen = !chosen,
            _ => {}
        }
    }
    let start = Instant::now();
    let mut pace = Pace::default();
    let done = if chosen {
        copy(from, to, |done, all| {
            *DRIVE.lock().unwrap() = Some(Drive::Copy(done, all, pace.minutes(start.elapsed(), done, all)));
            pressed() & CROSS == 0
        })
    } else {
        // What an earlier start began to copy would only take room. Mostly there is nothing.
        let _ = std::fs::remove_file(to.with_extension("partial"));
        Ok(false)
    };
    *DRIVE.lock().unwrap() = None;
    eprintln!("{} to {}: copy {chosen}, {done:?}, {:.1?}", from.display(), to.display(), start.elapsed());
    done
}

/// How long a copy still takes, by its speed of late.
#[derive(Default)]
struct Pace(std::collections::VecDeque<(Duration, u64)>);
impl Pace {
    fn minutes(&mut self, now: Duration, done: u64, all: u64) -> Option<u64> {
        const LATE: Duration = Duration::from_secs(12);
        if self.0.back().is_none_or(|b| now - b.0 >= Duration::from_secs(1)) {
            self.0.push_back((now, done));
        }
        while self.0.len() > 2 && now - self.0[1].0 >= LATE {
            self.0.pop_front();
        }
        let (time, bytes) = (now - self.0[0].0, done - self.0[0].1);
        // The first moments say little.
        (time > LATE / 2 && bytes > 0)
            .then(|| (time.as_secs_f64() * (all - done) as f64 / bytes as f64 / 60.0).ceil() as u64)
    }
}

const PIECE: usize = 4 << 20;
/// `to` is not there before it is whole. Ends early, with false, when `go` says so. Goes on with a copy that was cut off, for
/// example because the console was switched off.
fn copy(from: &Path, to: &Path, mut go: impl FnMut(u64, u64) -> bool) -> io::Result<bool> {
    let begun = to.with_extension("partial");
    let mut work = || {
        let mut from = File::open(from)?;
        let all = from.metadata()?.len();
        let mut out = File::options().read(true).write(true).create(true).truncate(false).open(&begun)?;
        let [mut buffer, mut there] = [const { Vec::new() }; 2].map(|mut v: Vec<u8>| {
            v.resize(PIECE, 0);
            v
        });
        // Only what ends like the original is taken as its beginning.
        let mut done = out.metadata()?.len().min(all) / PIECE as u64 * PIECE as u64;
        if done > 0 {
            let last = SeekFrom::Start(done - PIECE as u64);
            from.seek(last)?;
            from.read_exact(&mut buffer)?;
            out.seek(last)?;
            out.read_exact(&mut there)?;
            if buffer != there {
                done = 0;
            }
        }
        out.set_len(done)?;
        for f in [&mut from, &mut out] {
            f.seek(SeekFrom::Start(done))?;
        }
        while done < all {
            if !go(done, all) {
                return Ok(false);
            }
            let n = (all - done).min(PIECE as u64) as usize;
            from.read_exact(&mut buffer[..n])?;
            out.write_all(&buffer[..n])?;
            done += n as u64;
        }
        out.sync_all()?;
        drop(out);
        std::fs::rename(&begun, to)?;
        Ok(true)
    };
    let result = work();
    if !matches!(result, Ok(true)) {
        // Not there if it could not even be made.
        let _ = std::fs::remove_file(&begun);
    }
    result
}

fn show(go: Receiver<()>) {
    let mut renderer = rsx::renderer();
    let begin = Instant::now();
    let mut first = true;
    loop {
        let [done, all] = [&PROGRESS[0], &PROGRESS[1]].map(|n| n.load(Relaxed));
        let missing = MISSING.lock().unwrap().clone();
        let drive = *DRIVE.lock().unwrap();
        let panel = match (&missing, drive) {
            (_, Some(Drive::Ask(copy))) => question(copy),
            (_, Some(Drive::Copy(done, all, left))) => bringing(done, all, left),
            (Some((folder, m)), None) => ask(folder, m),
            (None, None) => draw(done, all, begin.elapsed()),
        };
        if let Err(e) = renderer.still(&panel) {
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

/// Whether to copy the game from the drive.
fn question(copy: bool) -> Panel {
    let [title, play, stays, bring, slow, choose] = match speech() {
        Speech::English => [
            "The game is on the drive",
            "Play from the drive",
            "It has to stay plugged in.",
            "Copy to the console",
            "Once, but it can take more than half an hour: the console writes slowly.",
            "Choose",
        ],
        Speech::French => [
            "Le jeu est sur le disque USB",
            "Jouer depuis le disque",
            "Il doit rester branché.",
            "Copier sur la console",
            "Une seule fois, mais parfois plus d'une demi-heure : la console écrit lentement.",
            "Choisir",
        ],
        Speech::Spanish => [
            "El juego está en la unidad USB",
            "Jugar desde la unidad",
            "Tiene que quedar conectada.",
            "Copiar a la consola",
            "Solo una vez, pero puede tardar más de media hora: la consola escribe despacio.",
            "Elegir",
        ],
        Speech::German => [
            "Das Spiel ist auf dem USB-Laufwerk",
            "Vom Laufwerk spielen",
            "Es muss angeschlossen bleiben.",
            "Auf die Konsole kopieren",
            "Nur einmal, aber es kann über eine halbe Stunde dauern: die Konsole schreibt langsam.",
            "Auswählen",
        ],
        Speech::Italian => [
            "Il gioco è sull'unità USB",
            "Gioca dall'unità",
            "Deve restare collegata.",
            "Copia sulla console",
            "Una volta sola, ma può richiedere più di mezz'ora: la console scrive lentamente.",
            "Scegli",
        ],
    };
    const LEFT: u32 = 140;
    let mut c = Canvas::scaled([1280, 720], 1.5);
    c.fill([LEFT, 92], [14, 14], CHOSEN);
    c.write([LEFT + 30, 99], Hold::Left, 44, "MechanizedRecomp", WHITE);
    c.fill([LEFT, 142], [1280 - 2 * LEFT, 2], KEY);
    c.write([LEFT, 190], Hold::Left, 34, title, CHOSEN);
    for (n, (what, about)) in [(play, stays), (bring, slow)].into_iter().enumerate() {
        let (y, on) = (250 + 116 * n as u32, (n == 1) == copy);
        c.fill([LEFT, y], [1280 - 2 * LEFT, 96], KEY);
        if on {
            c.fill([LEFT, y], [8, 96], CHOSEN);
        }
        c.write([LEFT + 32, y + 32], Hold::Left, 28, what, if on { WHITE } else { DIM });
        c.write([LEFT + 32, y + 68], Hold::Left, 20, about, if on { LIGHT } else { DIM });
    }
    c.button([LEFT + 12, 640], 2, WHITE);
    c.write([LEFT + 38, 640], Hold::Left, 22, choose, DIM);
    c.panel()
}

fn bringing(done: u64, all: u64, minutes: Option<u64>) -> Panel {
    let [title, after, left, skip] = match speech() {
        Speech::English => [
            "Copying the game to the console",
            "Only this once. After that, the drive is not needed any more.",
            "min left",
            "Play from the drive, without copying",
        ],
        Speech::French => [
            "Copie du jeu sur la console",
            "Une seule fois. Ensuite, le disque ou la clé ne sert plus.",
            "min restantes",
            "Jouer depuis le disque, sans copier",
        ],
        Speech::Spanish => [
            "Copiando el juego a la consola",
            "Solo esta vez. Después, la unidad ya no hace falta.",
            "min restantes",
            "Jugar desde la unidad, sin copiar",
        ],
        Speech::German => [
            "Das Spiel wird auf die Konsole kopiert",
            "Nur dieses eine Mal. Danach wird das Laufwerk nicht mehr gebraucht.",
            "Min. übrig",
            "Vom Laufwerk spielen, ohne zu kopieren",
        ],
        Speech::Italian => [
            "Copia del gioco sulla console",
            "Solo questa volta. Poi l'unità non serve più.",
            "min rimanenti",
            "Gioca dall'unità, senza copiare",
        ],
    };
    let mut c = Canvas::scaled([1280, 720], 1.5);
    c.fill([LEFT, 262], [14, 14], CHOSEN);
    c.write([LEFT + 30, 269], Hold::Left, 44, "MechanizedRecomp", WHITE);
    c.write([LEFT, 340], Hold::Left, 24, title, LIGHT);
    c.fill([LEFT, 380], [WIDTH, 8], KEY);
    c.fill([LEFT, 380], [(WIDTH as u64 * done / all.max(1)) as u32, 8], CHOSEN);
    let much = |n: u64| n as f64 / 1e9;
    c.write([LEFT, 412], Hold::Left, 22, &format!("{:.1} / {:.1} GB", much(done), much(all)), LIGHT);
    if let Some(n) = minutes {
        c.write([LEFT + WIDTH, 412], Hold::Right, 22, &format!("{n} {left}"), LIGHT);
    }
    c.write([LEFT, 446], Hold::Left, 18, after, DIM);
    c.button([LEFT + 12, 540], 2, WHITE);
    c.write([LEFT + 38, 540], Hold::Left, 20, skip, DIM);
    c.panel()
}

/// Says what to do for the game to start.
fn ask(folder: &str, missing: &Missing) -> Panel {
    let [title, first, second, drive, then, unfinished, leave] = match speech() {
        Speech::English => [
            "Game file not found",
            "On your PC, open MechanizedRecomp and choose Tools > Prepare for PS5.",
            "Copy the file that it makes to one of these places:",
            "a USB drive (exFAT)",
            "The game starts by itself as soon as the file is there.",
            "is not complete. Is it still being copied? Or it was not made with Prepare for PS5.",
            "Close",
        ],
        Speech::French => [
            "Fichier du jeu introuvable",
            "Sur votre PC, ouvrez MechanizedRecomp et choisissez Tools > Prepare for PS5.",
            "Copiez le fichier obtenu à l'un de ces endroits :",
            "une clé ou un disque USB (exFAT)",
            "Le jeu se lance tout seul dès que le fichier est là.",
            "n'est pas complet. Copie en cours ? Sinon, il ne vient pas de Prepare for PS5.",
            "Quitter",
        ],
        Speech::Spanish => [
            "No se encuentra el archivo del juego",
            "En tu PC, abre MechanizedRecomp y elige Tools > Prepare for PS5.",
            "Copia el archivo creado a uno de estos lugares:",
            "una unidad USB (exFAT)",
            "El juego se inicia solo en cuanto el archivo esté ahí.",
            "no está completo. ¿Aún se está copiando? Si no, no se creó con Prepare for PS5.",
            "Salir",
        ],
        Speech::German => [
            "Spieldatei nicht gefunden",
            "Öffne auf deinem PC MechanizedRecomp und wähle Tools > Prepare for PS5.",
            "Kopiere die erzeugte Datei an einen dieser Orte:",
            "ein USB-Laufwerk (exFAT)",
            "Das Spiel startet von selbst, sobald die Datei da ist.",
            "ist nicht vollständig. Wird sie noch kopiert? Sonst ist sie nicht von Prepare for PS5.",
            "Beenden",
        ],
        Speech::Italian => [
            "File del gioco non trovato",
            "Sul PC, apri MechanizedRecomp e scegli Tools > Prepare for PS5.",
            "Copia il file creato in uno di questi posti:",
            "un'unità USB (exFAT)",
            "Il gioco si avvia da solo appena il file è presente.",
            "non è completo. Copia in corso? Altrimenti non è stato creato con Prepare for PS5.",
            "Esci",
        ],
    };
    const LEFT: u32 = 140;
    let mut c = Canvas::scaled([1280, 720], 1.5);
    c.fill([LEFT, 92], [14, 14], CHOSEN);
    c.write([LEFT + 30, 99], Hold::Left, 44, "MechanizedRecomp", WHITE);
    c.fill([LEFT, 142], [1280 - 2 * LEFT, 2], KEY);
    c.write([LEFT, 190], Hold::Left, 34, title, CHOSEN);
    for (n, text) in [first, second].into_iter().enumerate() {
        let y = 256 + 42 * n as u32;
        c.write([LEFT, y], Hold::Left, 24, &format!("{}.", n + 1), CHOSEN);
        c.write([LEFT + 34, y], Hold::Left, 24, text, LIGHT);
    }
    for (n, text) in [folder, drive].into_iter().enumerate() {
        let y = 346 + 52 * n as u32;
        c.fill([LEFT + 34, y - 20], [1280 - 2 * LEFT - 34, 42], KEY);
        c.write([LEFT + 54, y], Hold::Left, 24, text, WHITE);
    }
    c.write([LEFT, 466], Hold::Left, 24, then, LIGHT);
    let problem = match missing {
        Missing::Nowhere => None,
        Missing::Unfinished(name) => Some((name, unfinished)),
        Missing::Wrong(name, why) => Some((name, &why[..])),
    };
    if let Some((name, why)) = problem {
        for (y, text) in [(526, &name[..]), (556, why)] {
            // The width of the screen is all there is for names of any length.
            let mut high = 22;
            while high > 10 && Canvas::width(high, text) > 1280 - 2 * LEFT {
                high -= 1;
            }
            c.write([LEFT, y], Hold::Left, high, text, if y == 526 { CHOSEN } else { LIGHT });
        }
    }
    c.button([LEFT + 12, 640], 2, WHITE);
    c.write([LEFT + 38, 640], Hold::Left, 22, leave, DIM);
    c.panel()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_is_whole_or_not_there() {
        let top = std::env::temp_dir().join(format!("mech-bring-{}", std::process::id()));
        std::fs::create_dir_all(&top).unwrap();
        let (from, to) = (top.join("a.iso"), top.join("b.iso"));
        let bytes: Vec<u8> = (0..9_000_001u32).map(|n| (n / 7) as u8).collect();
        std::fs::write(&from, &bytes).unwrap();
        assert!(!copy(&from, &to, |done, _| done == 0).unwrap());
        assert_eq!(std::fs::read_dir(&top).unwrap().count(), 1);
        assert!(copy(&from, &to, |_, all| all == 9_000_001).unwrap());
        assert!(std::fs::read(&to).unwrap() == bytes);
        assert!(copy(&top.join("no.iso"), &to, |_, _| true).is_err());
        // Goes on behind what is there, but not behind something else.
        for (there, first) in [(bytes[..PIECE + 9].to_vec(), PIECE as u64), (vec![1; PIECE + 9], 0)] {
            std::fs::write(top.join("b.partial"), there).unwrap();
            let mut begin = None;
            assert!(copy(&from, &to, |done, _| *begin.get_or_insert(done) == first).unwrap());
            assert!(std::fs::read(&to).unwrap() == bytes);
        }
        assert_eq!(std::fs::read_dir(&top).unwrap().count(), 2);
        std::fs::remove_dir_all(&top).unwrap();
        let [a, b] = [1, 2].map(|n| bringing(n * 1_000_000_000, 6_000_000_000, Some(9)).pixels);
        assert!(a != b);
        assert!(question(true).pixels != question(false).pixels);
        // Fast, and then slow: what counts is the speed of late.
        let mut pace = Pace::default();
        let sizes = (0..60).map(|s| if s < 20 { s * 100 } else { 2000 + (s - 20) * 2 });
        let all: Vec<_> =
            sizes.enumerate().map(|(s, n)| pace.minutes(Duration::from_secs(s as u64), n, 6000)).collect();
        assert_eq!((all[2], all[19], all[59]), (None, Some(1), Some(33)));
    }
    #[test]
    fn every_state_can_be_drawn() {
        let lit = |p: &Panel| p.pixels.iter().filter(|p| **p == CHOSEN).count();
        let at = |done, all| draw(done, all, Duration::from_millis(1599));
        assert_eq!(at(0, 0).size, [1920, 1080]);
        let [none, half, most] = [at(0, 90_000), at(45_000, 90_000), at(89_999, 90_000)].map(|p| lit(&p));
        assert!(none < half && half < most);
        let missing =
            [Missing::Nowhere, Missing::Unfinished("a.iso".into()), Missing::Wrong("x".repeat(255), "y".into())];
        let [a, b, c] = missing.map(|m| ask("/data/mechanizedrecomp/", &m).pixels);
        assert!(a != b && b != c);
        // Nothing to compile, or all done.
        assert_eq!(at(0, 0).pixels, at(7, 7).pixels);
    }
}
