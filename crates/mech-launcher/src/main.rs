//! The program that players start: a window to choose files and settings in, and the game.
//!
//! `recomplauncher.json` describes the same options to RecompLauncher, which can take the place of the window.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod browse;
mod decrypt;
mod fetch;
mod game_update;
mod look;
mod output;
mod pad;
mod profiles;
mod ps5;
mod report;
mod settings;
mod steam;
mod update;
mod window;

use anyhow::{Context, Result};
use mech_disc::game_files as files;
use settings::Settings;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
MechanizedRecomp                 opens the launcher
MechanizedRecomp --play          starts the game at once
MechanizedRecomp --prepare       checks the files, without a window
MechanizedRecomp --report        makes a zip about a problem, without a window
MechanizedRecomp --report=saves  the same, with the saves of the profile in it
MechanizedRecomp --import=<zip>  makes a profile with the saves of such a zip
MechanizedRecomp --ps5           makes the one file for the PS5 version, without a window
  --game=<disc.iso>              the decrypted disc image, USA or European version
  --files=<folder>               the folder with the decrypted files
  --update=<file.pkg>            the game's last update, for --prepare; without it, it comes from Sony
  --data=<folder>                where saves, settings, caches and logs go";

/// The files of the user are missing or wrong.
const WRONG_FILES: u8 = 2;
/// Another game with the same data folder is running.
const RUNNING: u8 = 3;

#[derive(Clone, PartialEq, Debug)]
enum Mode {
    Window,
    Play,
    Prepare,
    Report { saves: bool },
    Import(PathBuf),
    Ps5,
}
#[derive(PartialEq, Debug)]
struct Arguments {
    mode: Mode,
    game: Option<PathBuf>,
    files: Option<PathBuf>,
    update: Option<PathBuf>,
    data: Option<PathBuf>,
}
impl Arguments {
    /// `None` for anything that is not known.
    fn parse(all: impl Iterator<Item = String>) -> Option<Arguments> {
        let mut a = Arguments { mode: Mode::Window, game: None, files: None, update: None, data: None };
        for text in all {
            let (name, value) = text.split_once('=').map_or((&*text, None), |(n, v)| (n, Some(v)));
            match (name, value) {
                ("--play", None) => a.mode = Mode::Play,
                ("--prepare", None) => a.mode = Mode::Prepare,
                ("--ps5", None) => a.mode = Mode::Ps5,
                ("--report", None) => a.mode = Mode::Report { saves: false },
                ("--report", Some("saves")) => a.mode = Mode::Report { saves: true },
                ("--import", Some(v)) => a.mode = Mode::Import(v.into()),
                ("--game", Some(v)) => a.game = Some(v.into()),
                ("--files", Some(v)) => a.files = Some(v.into()),
                // RecompLauncher can leave it empty: then nothing was chosen.
                ("--update", Some("")) => {}
                ("--update", Some(v)) => a.update = Some(v.into()),
                ("--data", Some(v)) => a.data = Some(v.into()),
                _ => return None,
            }
        }
        Some(a)
    }
}

/// The file that players start. In an AppImage the running program is in a folder that is gone when it ends, so there it is the AppImage.
fn own_program() -> std::io::Result<PathBuf> {
    let from = |name: &str| std::env::var_os(name).map(PathBuf::from);
    Ok(started_file(std::env::current_exe()?, from("APPIMAGE"), from("APPDIR")))
}
/// Both variables also reach programs that another AppImage starts, so this one has to be inside of it.
fn started_file(program: PathBuf, image: Option<PathBuf>, inside: Option<PathBuf>) -> PathBuf {
    match (image, inside) {
        (Some(image), Some(inside)) if image.is_absolute() && inside.is_absolute() && program.starts_with(&inside) => {
            image
        }
        _ => program,
    }
}

/// The folder for everything that is written.
fn data_folder(asked: Option<PathBuf>) -> Result<PathBuf> {
    let from = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let folder = if let Some(d) = asked.or_else(|| from("RECOMPLAUNCHER_DATA")) {
        d
    } else {
        let program = own_program()?;
        let beside = program.parent().context("the program is in no folder")?;
        if beside.join("portable.txt").exists() {
            beside.join("data")
        } else if cfg!(windows) {
            from("LOCALAPPDATA").context("LOCALAPPDATA is not set")?.join("MechanizedRecomp")
        } else {
            let share = from("XDG_DATA_HOME").or_else(|| Some(from("HOME")?.join(".local/share")));
            share.context("HOME is not set")?.join("MechanizedRecomp")
        }
    };
    Ok(std::path::absolute(folder)?)
}

/// RecompLauncher's view for televisions and controllers.
fn big_picture() -> bool {
    std::env::var("RECOMPLAUNCHER_MODE").is_ok_and(|m| m == "bigpicture")
}

/// Played on a couch or a handheld: windows fill the screen, and nobody may have a mouse.
fn couch() -> bool {
    big_picture() || steam::gaming_mode()
}

fn prepare(s: &Settings, update: Option<&Path>, data: &Path) -> ExitCode {
    let wrong = |input: &str, why: String| {
        println!("wrong-input {input} {why}");
        ExitCode::from(WRONG_FILES)
    };
    println!("progress 0.1 Checking your disc image");
    let version = match files::check_disc(&s.disc) {
        Ok(v) => v,
        Err(why) => return wrong("game", why),
    };
    let files = match decrypt::in_folder(&s.files) {
        _ if mech_disc::pack::is(&s.disc) => s.disc.clone(),
        None => s.files.clone(),
        Some(rpcs3) => {
            println!("progress 0.3 RPCS3 decrypts the files");
            match decrypt::make(&rpcs3, &s.disc, data) {
                Ok(made) => made,
                Err(why) => return wrong("files", why),
            }
        }
    };
    println!("progress 0.5 Checking your decrypted files");
    if let Err(why) = files::check_decrypted(&files).and_then(|f| f.executable(version).map(|_| ())) {
        return wrong("files", why);
    }
    println!(
        "progress 0.7 {}",
        match update {
            Some(_) => "Unpacking the game's update",
            None => "Getting the game's update from Sony",
        }
    );
    if let Err(why) = game_update::prepare(update, &s.files, version, &s.disc, data) {
        return wrong("update", why);
    }
    println!("progress 1 Everything is there");
    ExitCode::SUCCESS
}

/// Two games would write the same saves. False if another one is running; otherwise the folder is taken until this
/// process ends.
fn alone(data: &Path) -> std::io::Result<bool> {
    std::fs::create_dir_all(data)?;
    let file = std::fs::File::create(data.join("running.lock"))?;
    match file.try_lock() {
        Ok(()) => std::mem::forget(file),
        Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
        // Some file systems have no locks.
        Err(std::fs::TryLockError::Error(e)) => eprintln!("note: {}: {e}", data.display()),
    }
    Ok(true)
}

/// Writes what the player changed in the menu over the game to the settings, and leaves all else as it is there.
fn keep_in(data: PathBuf) -> impl Fn(mech_runtime::Chosen) {
    move |c| {
        let old = Settings::load(&data);
        let language = c.language().into();
        let looks = Settings { size: c.picture, shadows: c.shadows, fps_overlay: c.fps_overlay, ..old };
        let new = Settings { mouse: c.mouse, gyro: c.gyro, upscaling: c.upscaling, language, ..looks };
        if let Err(e) = new.save(&data) {
            eprintln!("note: the settings could not be kept: {e}");
        }
    }
}

fn play(s: Settings, data: PathBuf) -> ExitCode {
    let found = files::check_disc(&s.disc).map_err(|why| format!("{}: {why}", s.disc.display()));
    let found = found.and_then(|version| {
        // RecompLauncher gives the same folder here as for the preparation.
        let made = decrypt::in_folder(&s.files).map(|_| decrypt::folder(&data));
        let all = files::check_decrypted(ps5::decrypted(&s.disc, made.as_deref().unwrap_or(&s.files)));
        let all = all.and_then(|f| f.executable(version).cloned().map(|e| (e, f)));
        let (executable, found) = all.map_err(|why| format!("{}: {why}", s.files.display()))?;
        let update = game_update::find(&s.disc, &data, version);
        Ok((
            executable,
            found,
            update.ok_or("The game's update is missing. Get it in the launcher, under Setup game.")?,
        ))
    });
    let (executable, found, update) = match found {
        Ok(f) => f,
        Err(why) => {
            eprintln!("Error: {why}");
            return ExitCode::from(WRONG_FILES);
        }
    };
    let options = mech_runtime::Options {
        // 30 is the console's own way, which is not a limit but a wait for its display.
        rate: (s.rate > 30).then_some(s.rate),
        fps_overlay: s.fps_overlay,
        keep: Some(Box::new(keep_in(data.clone()))),
        fullscreen: s.fullscreen || couch(),
        quieter: 100 - s.volume,
        gpu: s.gpu,
        picture: Some(s.size),
        shadows: Some(s.shadows),
        anisotropy: s.filter,
        language: s.language,
        mouse: s.mouse,
        gyro: s.gyro,
        upscaling: s.upscaling,
        buttons: s.buttons.clone(),
        user: s.profile,
    };
    mech_runtime::choose(options);
    let config = mech_runtime::Config { disc: s.disc, executable, data, sdata: found.sdata, update: Some(update) };
    let Err(e) = mech_runtime::run(config);
    eprintln!("Error: {e:#}");
    ExitCode::FAILURE
}

/// What to tell the user about a game that did not end well.
fn stopped(end: std::process::ExitStatus, data: &Path) -> String {
    if end.code() == Some(RUNNING.into()) {
        return "The game is already running.".into();
    }
    format!("The game stopped. {} Tools can make a report about it.", output::reason(data))
}

/// Shows the window until the user leaves, or a game that they started ends well.
fn launcher(mut s: Settings, data: PathBuf) -> Result<()> {
    let mut trouble = None;
    loop {
        let (new, game) = window::show(s, &data, trouble.take())?;
        s = new;
        let Some(mut game) = game else { return Ok(()) };
        let end = game.wait()?;
        output::last_line(&data, end);
        if end.success() {
            return Ok(());
        }
        trouble = Some(stopped(end, &data));
    }
}

fn main() -> ExitCode {
    let Some(a) = Arguments::parse(std::env::args().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    let window = a.mode == Mode::Window;
    let run = || -> Result<ExitCode> {
        let data = data_folder(a.data)?;
        let mut s = Settings::load(&data);
        let mut take = |to: fn(&mut Settings) -> &mut PathBuf, from: Option<PathBuf>| -> Result<()> {
            if let Some(p) = from {
                *to(&mut s) = std::path::absolute(p)?;
            }
            Ok(())
        };
        take(|s| &mut s.disc, a.game)?;
        take(|s| &mut s.files, a.files)?;
        let update = a.update.map(std::path::absolute).transpose()?;
        let told = |done: Result<String, String>| match done {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(why) => {
                eprintln!("Error: {why}");
                ExitCode::FAILURE
            }
        };
        Ok(match a.mode {
            Mode::Report { saves } => {
                let version = files::check_disc(&s.disc).ok();
                told(report::make(&data, &s, version, report::KINDS.len() - 1, saves).map(|p| p.display().to_string()))
            }
            Mode::Import(zip) => {
                told(profiles::import(&data, &zip).map(|p| format!("profile {}: {}", p.number, p.name)))
            }
            Mode::Ps5 => told(ps5::make(&s.disc, &s.files, &data, &|_| {}).map(|p| p.display().to_string())),
            Mode::Prepare => prepare(&s, update.as_deref(), &data),
            Mode::Play => {
                // Before the log, which belongs to the other one.
                if !alone(&data).with_context(|| format!("writing to {}", data.display()))? {
                    eprintln!("Error: the game is already running");
                    return Ok(ExitCode::from(RUNNING));
                }
                output::to_log(&data).with_context(|| format!("writing to {}", data.display()))?;
                eprintln!("{}", output::first_line(std::process::id()));
                play(s, data)
            }
            Mode::Window => {
                update::clean();
                launcher(s, data)?;
                ExitCode::SUCCESS
            }
        })
    };
    run().unwrap_or_else(|e| {
        eprintln!("Error: {e:#}");
        if window {
            let text = format!("{e:#}");
            rfd::MessageDialog::new().set_title("MechanizedRecomp").set_description(text).show();
        }
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn an_appimage_is_its_own_program() {
        let started = |program: &str, image: Option<&str>, inside: Option<&str>| {
            started_file(program.into(), image.map(PathBuf::from), inside.map(PathBuf::from))
        };
        let (image, inside) = (Some("/games/M.AppImage"), Some("/tmp/.mount_M"));
        assert_eq!(started("/tmp/.mount_M/MechanizedRecomp", image, inside), Path::new("/games/M.AppImage"));
        // Started by a program from another AppImage, or unpacked.
        assert_eq!(started("/games/MechanizedRecomp", image, inside), Path::new("/games/MechanizedRecomp"));
        assert_eq!(started("/games/MechanizedRecomp", None, Some("/games")), Path::new("/games/MechanizedRecomp"));
        assert_eq!(started("/games/MechanizedRecomp", None, None), Path::new("/games/MechanizedRecomp"));
    }

    #[test]
    fn one_game_at_a_time() {
        let data = std::env::temp_dir().join(format!("mech-alone-{}", std::process::id()));
        assert!(alone(&data).unwrap());
        assert!(!alone(&data).unwrap());
        // The first one holds the file until this process ends, so Windows may keep it.
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn arguments() {
        let parse = |a: &[&str]| Arguments::parse(a.iter().map(|s| s.to_string()));
        let a = parse(&["--play", "--game=C:/a=b.iso", "--data=x y"]).unwrap();
        assert_eq!(
            (a.mode, a.game, a.files, a.data),
            (Mode::Play, Some("C:/a=b.iso".into()), None, Some("x y".into()))
        );
        assert_eq!(parse(&[]).unwrap().mode, Mode::Window);
        assert_eq!(parse(&["--report=saves"]).unwrap().mode, Mode::Report { saves: true });
        assert_eq!(parse(&["--ps5"]).unwrap().mode, Mode::Ps5);
        assert_eq!(parse(&["--import=a.zip"]).unwrap().mode, Mode::Import("a.zip".into()));
        assert_eq!(parse(&["--report=all"]), None);
        assert_eq!(parse(&["--game"]), None);
        assert_eq!(parse(&["something.iso"]), None);
    }
}
