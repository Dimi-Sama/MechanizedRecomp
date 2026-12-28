//! The game as a title of the PS5.
//!
//! Everything is below the title's own folder, which the console shows it as `/app0`:
//! - `game`: the one file that the launcher on a PC makes ("Prepare for PS5"), under any name that ends with `.iso`. Or a disc image and
//!   the decrypted files, in any folders.
//! - `data`: settings, saves, the installed game and what is made at the first start; the same as on a PC.
//! - `data/last-run.txt`: what the last run said, and `data/run-before.txt` the one before.
//! - `data/stats`: if a file of this name is there, the log also says now and then how the time was spent.
//! - `data/control.txt`: if it is there at the start, its lines are followed, also those that are added later, like `state`
//!   (see `MECH_CONTROL`).

mod files {
    pub use mech_disc::game_files::*;
}
#[expect(dead_code, reason = "the lists of the launcher's window")]
#[path = "../../../../crates/mech-launcher/src/settings.rs"]
mod settings;

use settings::Settings;
use std::path::{Path, PathBuf};

/// The first disc image in the folder, by name. One that has the decrypted files with it comes before others.
fn image(folder: &Path) -> Result<PathBuf, String> {
    let all = std::fs::read_dir(folder).map_err(|e| format!("The folder game cannot be read: {e}."))?;
    let is_image = |p: &PathBuf| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("iso"));
    let mut found: Vec<_> = all.flatten().map(|e| e.path()).filter(is_image).collect();
    found.sort_by_cached_key(|p| (!mech_disc::pack::is(p), p.clone()));
    let missing = "The game file is missing. On a PC, choose Tools > Prepare for PS5 in the launcher, and copy the .iso into the folder game.";
    found.into_iter().next().ok_or_else(|| missing.into())
}

/// Reads the settings, or writes the first ones: 4K, and the language of the console.
fn settings(data: &Path) -> Settings {
    #[cfg(mech_ps5)]
    let language = mech_runtime::system_language();
    #[cfg(not(mech_ps5))]
    let language: Option<&str> = None;
    eprintln!("the console speaks {}", language.unwrap_or("a language that the game does not have, or does not say"));
    if data.join("settings.toml").exists() {
        return Settings::load(data);
    }
    let first = Settings { size: [3840, 2160], rate: 60, ..Settings::default() };
    let first = Settings { language: language.map_or(first.language, str::to_string), ..first };
    if let Err(e) = first.save(data) {
        eprintln!("note: the settings could not be written: {e}");
    }
    first
}

/// Finds and checks everything. Reasons are sentences for the player.
fn prepare(top: &Path) -> Result<mech_runtime::Config, String> {
    let (game, data) = (top.join("game"), top.join("data"));
    let disc = image(&game)?;
    let version = files::check_disc(&disc)?;
    let found = files::check_decrypted(if mech_disc::pack::is(&disc) { &disc } else { &game })?;
    let executable = found.executable(version)?.clone();
    let s = settings(&data);
    let kept = data.clone();
    let keep = move |c: mech_runtime::Chosen| {
        let new = Settings {
            size: c.picture,
            shadows: c.shadows,
            fps_overlay: c.fps_overlay,
            language: c.language().into(),
            ..Settings::load(&kept)
        };
        if let Err(e) = new.save(&kept) {
            eprintln!("note: the settings could not be kept: {e}");
        }
    };
    eprintln!("{}, {}", version.name(), s.short());
    let options = mech_runtime::Options {
        rate: (s.rate > 30).then_some(s.rate),
        fps_overlay: s.fps_overlay,
        keep: Some(Box::new(keep)),
        fullscreen: true,
        quieter: 100 - s.volume,
        gpu: String::new(),
        picture: Some(s.size),
        shadows: Some(s.shadows),
        anisotropy: s.filter,
        language: s.language,
        user: s.profile,
    };
    Ok(mech_runtime::Config { disc, executable, data, sdata: found.sdata, options })
}

#[cfg(mech_ps5)]
mod console {
    use super::prepare;
    use std::path::Path;

    /// Messages go to a file from here, as a title has no other place for them.
    fn log(data: &Path) {
        let path = data.join("last-run.txt");
        // Not there at the first start.
        let _ = std::fs::rename(&path, data.join("run-before.txt"));
        let Ok(path) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else { return };
        unsafe extern "C" {
            fn mech_ps5_log(path: *const std::ffi::c_char) -> i32;
        }
        // SAFETY: a path that ends with a zero.
        if unsafe { mech_ps5_log(path.as_ptr()) } != 0 {
            mech_runtime::tell(&format!("No log: {}", std::io::Error::last_os_error()));
        }
    }

    fn play() -> ! {
        let top = Path::new("/app0");
        let data = top.join("data");
        if let Err(e) = std::fs::create_dir_all(&data) {
            mech_runtime::give_up(&format!("The folder data cannot be made: {e}."));
        }
        log(&data);
        eprintln!("MechanizedRecomp {} on PS5", env!("CARGO_PKG_VERSION"));
        if data.join("stats").exists() {
            // SAFETY: the only other thread is the first one, which sleeps, so nobody reads the environment now.
            unsafe { std::env::set_var("MECH_STATS", "1") };
        }
        let control = data.join("control.txt");
        if control.exists() {
            // SAFETY: as above.
            unsafe { std::env::set_var("MECH_CONTROL", control) };
        }
        let config = match prepare(top) {
            Ok(c) => c,
            Err(why) => {
                eprintln!("Error: {why}");
                mech_runtime::give_up(&why)
            }
        };
        let Err(e) = mech_runtime::run(config);
        eprintln!("Error: {e:#}");
        mech_runtime::give_up(&format!("{e:#}"))
    }

    /// Called by the console's start code.
    #[unsafe(no_mangle)]
    pub extern "C" fn main(_: i32, _: *const *const std::ffi::c_char) -> i32 {
        std::panic::set_hook(Box::new(|p| {
            eprintln!("{p}");
            mech_runtime::give_up(&p.to_string());
        }));
        // The first thread's stack is short for the compiler.
        match std::thread::Builder::new().name("start".into()).stack_size(32 << 20).spawn(|| play()) {
            Ok(_) => loop {
                std::thread::park();
            },
            Err(e) => mech_runtime::give_up(&format!("no thread: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_missing_and_keeps_settings() {
        let top = std::env::temp_dir().join(format!("mech-title-{}", std::process::id()));
        let why = |top: &Path| prepare(top).err().unwrap();
        assert!(why(&top).contains("folder game"));
        std::fs::create_dir_all(top.join("game")).unwrap();
        assert!(why(&top).contains(".iso"));
        std::fs::write(top.join("game/a.ISO"), b"no image").unwrap();
        assert!(why(&top).contains("not a PlayStation 3"));
        let data = top.join("data");
        assert_eq!(settings(&data).size, [3840, 2160]);
        Settings { rate: 90, size: [1920, 1080], ..Settings::load(&data) }.save(&data).unwrap();
        assert_eq!((settings(&data).rate, settings(&data).size), (90, [1920, 1080]));
        std::fs::remove_dir_all(&top).unwrap();
    }
}
