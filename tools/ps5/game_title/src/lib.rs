//! The game as a title of the PS5.
//!
//! The game is the one file that the launcher on a PC makes ("Prepare for PS5"), under any name that ends with `.iso`. It is looked
//! for in `/data/mechanizedrecomp`, in the folder `game` of the title, and on USB drives, from where it is copied to the first. In the first two, it
//! can also be a disc image and the decrypted files, in any folders. While it is missing, the screen says so and it is looked for again.
//!
//! All else is below the title's own folder, which the console shows it as `/app0`:
//! - `data`: settings, saves, the installed game and what is made at the first start; the same as on a PC.
//! - `data/last-run.txt`: what the last run said, and `data/run-before.txt` the one before.
//! - `data/stats`: if a file of this name is there, the log also says now and then how the time was spent.
//! - `data/control.txt`: if it is there at the start, its lines are followed, also those that are added later, like `state`
//!   (see `MECH_CONTROL`).

#![cfg_attr(
    not(mech_ps5),
    allow(dead_code, reason = "only the console starts the game, and elsewhere there are only tests")
)]

mod files {
    pub use mech_disc::game_files::*;
}
#[expect(dead_code, reason = "the lists of the launcher's window")]
#[path = "../../../../crates/mech-launcher/src/settings.rs"]
mod settings;

use mech_runtime::Missing;
use settings::Settings;
use std::path::{Path, PathBuf};

/// Where a player puts the game. The title's own folder is lost when the title is deleted, and this one is not.
const FOLDER: &str = "/data/mechanizedrecomp/";

const NO_UPDATE: &str = "The game's update is missing. Make this file again with the launcher on a PC, or put the launcher's folder \"update\" beside it.";

/// A folder to look in, and whether it is only for this game. Others hold whatever their owner put there.
type Place = (PathBuf, bool);

fn places(top: &Path) -> Vec<Place> {
    let drives = (0..8).map(|n| PathBuf::from(format!("/mnt/usb{n}")));
    let drives = drives.flat_map(|d| [(d.join("mechanizedrecomp"), true), (d, false)]);
    [(top.join("game"), true), (FOLDER.into(), true)].into_iter().chain(drives).collect()
}

struct Game {
    disc: PathBuf,
    executable: mech_disc::pack::Source,
    sdata: Vec<mech_disc::pack::Named>,
    update: files::Update,
}

/// The first game in these places that is whole. Otherwise, what is wrong with the first that is not.
fn look(places: &[Place]) -> Result<Game, Missing> {
    let mut wrong = Missing::Nowhere;
    for (folder, own) in places {
        let Ok(all) = std::fs::read_dir(folder) else { continue };
        // Other systems leave files with a dot before the name of each file that they copy.
        let hidden = |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
        let is_image = |p: &PathBuf| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("iso")) && !hidden(p);
        let mut found: Vec<_> = all.flatten().map(|e| e.path()).filter(is_image).collect();
        found.sort_by_cached_key(|p| (!mech_disc::pack::is(p), p.clone()));
        for disc in found {
            match check(&disc, folder, *own) {
                Ok(game) => return Ok(game),
                Err(Some(m)) if wrong == Missing::Nowhere => wrong = m,
                Err(_) => {}
            }
        }
    }
    Err(wrong)
}
/// `None` as the reason for files that have nothing to do with this game.
fn check(disc: &Path, folder: &Path, own: bool) -> Result<Game, Option<Missing>> {
    let name = || disc.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let whole = mech_disc::pack::is(disc);
    let known = own || name().starts_with("MechanizedRecomp");
    let version = match files::check_disc(disc) {
        Ok(v) => v,
        // The beginning of a copy that has just begun is no disc image yet.
        Err(_) if known && !whole => return Err(Some(Missing::Unfinished(name()))),
        Err(why) => return Err((known || whole).then(|| Missing::Wrong(name(), why))),
    };
    if !whole && !(own && files::check_decrypted(folder).is_ok()) {
        return Err(Some(Missing::Unfinished(name())));
    }
    let found = files::check_decrypted(if whole { disc } else { folder });
    let found = found.and_then(|f| f.executable(version).cloned().map(|e| (e, f.sdata)));
    let (executable, sdata) = found.map_err(|why| Some(Missing::Wrong(name(), why)))?;
    // Behind the disc image, or beside it as the launcher on a PC has it: `update/<number of the game>`.
    let update = files::find_update(disc, version).or_else(|| files::find_update(folder, version));
    let update = update.or_else(|| files::find_update(Path::new(FOLDER), version));
    let update = update.ok_or_else(|| Some(Missing::Wrong(name(), NO_UPDATE.into())))?;
    eprintln!("{}: {}", version.name(), disc.display());
    Ok(Game { disc: disc.into(), executable, sdata, update })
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

/// What the player chose, or the first time, what suits the console.
fn options(data: &Path) -> mech_runtime::Options {
    let s = settings(data);
    let kept = data.to_path_buf();
    let keep = move |c: mech_runtime::Chosen| {
        let new = Settings {
            size: c.picture,
            shadows: c.shadows,
            fps_overlay: c.fps_overlay,
            language: c.language().into(),
            gyro: c.gyro,
            upscaling: c.upscaling,
            ..Settings::load(&kept)
        };
        if let Err(e) = new.save(&kept) {
            eprintln!("note: the settings could not be kept: {e}");
        }
    };
    eprintln!("{}", s.short());
    mech_runtime::Options {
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
        mouse: 0,
        gyro: s.gyro,
        upscaling: s.upscaling,
        buttons: String::new(),
        user: s.profile,
    }
}

#[cfg(mech_ps5)]
mod console {
    use super::{FOLDER, look, options, places};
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
        match mech_runtime::trial(&data.join(".cache/protection"), env!("CARGO_PKG_VERSION")) {
            Ok(time) => eprintln!("written memory is noticed, {time:.1?} each time"),
            Err(why) => {
                eprintln!("note: written memory is not noticed, so textures are compared: {why}");
                // SAFETY: as above.
                unsafe { std::env::set_var("MECH_PROTECT", "0") };
            }
        }
        let control = data.join("control.txt");
        if control.exists() {
            // SAFETY: as above.
            unsafe { std::env::set_var("MECH_CONTROL", control) };
        }
        mech_runtime::choose(options(&data));
        // There to be found by whoever copies the game. The console's FTP programs may be another user.
        let made = std::fs::create_dir(FOLDER);
        let open = std::os::unix::fs::PermissionsExt::from_mode(0o777);
        if let Err(e) = made.and_then(|()| std::fs::set_permissions(FOLDER, open))
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            eprintln!("note: {FOLDER} cannot be made: {e}");
        }
        let places = places(top);
        let mut game = mech_runtime::wait_for_game(FOLDER, || look(&places));
        if game.disc.starts_with("/mnt")
            && let Some(name) = game.disc.file_name()
        {
            // Without room for a copy, or if the player wants that, the game runs from the drive.
            match mech_runtime::bring(&game.disc, &Path::new(FOLDER).join(name)) {
                Ok(true) => match look(&places) {
                    Ok(copy) => game = copy,
                    Err(e) => eprintln!("note: the copy cannot be used: {e:?}"),
                },
                Ok(false) => {}
                Err(e) => eprintln!("note: the game stays on the drive: {e}"),
            }
        }
        let config = mech_runtime::Config {
            disc: game.disc,
            executable: game.executable,
            data,
            sdata: game.sdata,
            update: Some(game.update),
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
        let (own, drive) = (top.join("game"), top.join("usb"));
        let why = || look(&[(own.clone(), true), (drive.clone(), false)]).err().unwrap();
        assert_eq!(why(), Missing::Nowhere);
        for folder in [&own, &drive] {
            std::fs::create_dir_all(folder).unwrap();
        }
        // Nobody wants to hear of other images on a drive, or of what other systems leave there.
        std::fs::write(drive.join("other.iso"), b"no image").unwrap();
        std::fs::write(own.join("._a.iso"), b"no image").unwrap();
        assert_eq!(why(), Missing::Nowhere);
        std::fs::write(drive.join("MechanizedRecomp-PS5.iso"), b"half").unwrap();
        assert_eq!(why(), Missing::Unfinished("MechanizedRecomp-PS5.iso".into()));
        std::fs::write(own.join("a.ISO"), b"no image").unwrap();
        assert_eq!(why(), Missing::Unfinished("a.ISO".into()));
        std::fs::write(own.join("a.ISO"), b"no image but the end mark MECHPACK").unwrap();
        assert!(matches!(why(), Missing::Wrong(name, _) if name == "a.ISO"));
        let data = top.join("data");
        assert_eq!(settings(&data).size, [3840, 2160]);
        Settings { rate: 90, size: [1920, 1080], ..Settings::load(&data) }.save(&data).unwrap();
        assert_eq!((settings(&data).rate, settings(&data).size), (90, [1920, 1080]));
        std::fs::remove_dir_all(&top).unwrap();
    }
}
