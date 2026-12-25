//! The program that players start: a window to choose files and settings in, and the game.
//!
//! `recomplauncher.json` describes the same options to RecompLauncher, which can take the place of the window.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod browse;
mod files;
mod look;
mod output;
mod pad;
mod settings;
mod steam;
mod window;

use anyhow::{Context, Result};
use settings::Settings;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
MechanizedRecomp                 opens the launcher
MechanizedRecomp --play          starts the game at once
MechanizedRecomp --prepare       checks the files, without a window
  --game=<disc.iso>              the decrypted disc image, USA version
  --files=<folder>               the folder with the decrypted files
  --data=<folder>                where saves, settings, caches and logs go";

/// The files of the user are missing or wrong.
const WRONG_FILES: u8 = 2;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Window,
    Play,
    Prepare,
}
#[derive(PartialEq, Debug)]
struct Arguments {
    mode: Mode,
    game: Option<PathBuf>,
    files: Option<PathBuf>,
    data: Option<PathBuf>,
}
impl Arguments {
    /// `None` for anything that is not known.
    fn parse(all: impl Iterator<Item = String>) -> Option<Arguments> {
        let mut a = Arguments { mode: Mode::Window, game: None, files: None, data: None };
        for text in all {
            let (name, value) = text.split_once('=').map_or((&*text, None), |(n, v)| (n, Some(v)));
            match (name, value) {
                ("--play", None) => a.mode = Mode::Play,
                ("--prepare", None) => a.mode = Mode::Prepare,
                ("--game", Some(v)) => a.game = Some(v.into()),
                ("--files", Some(v)) => a.files = Some(v.into()),
                ("--data", Some(v)) => a.data = Some(v.into()),
                _ => return None,
            }
        }
        Some(a)
    }
}

/// The folder for everything that is written.
fn data_folder(asked: Option<PathBuf>) -> Result<PathBuf> {
    let from = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let folder = if let Some(d) = asked.or_else(|| from("RECOMPLAUNCHER_DATA")) {
        d
    } else {
        let program = std::env::current_exe()?;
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

fn prepare(s: &Settings) -> ExitCode {
    let wrong = |input: &str, why: String| {
        println!("wrong-input {input} {why}");
        ExitCode::from(WRONG_FILES)
    };
    println!("progress 0.1 Checking your disc image");
    if let Err(why) = files::check_disc(&s.disc) {
        return wrong("game", why);
    }
    println!("progress 0.5 Checking your decrypted files");
    if let Err(why) = files::check_decrypted(&s.files) {
        return wrong("files", why);
    }
    println!("progress 1 Everything is there");
    ExitCode::SUCCESS
}

fn play(s: Settings, data: PathBuf) -> ExitCode {
    let found = files::check_disc(&s.disc).map_err(|why| format!("{}: {why}", s.disc.display()));
    let found =
        found.and_then(|()| files::check_decrypted(&s.files).map_err(|why| format!("{}: {why}", s.files.display())));
    let found = match found {
        Ok(f) => f,
        Err(why) => {
            eprintln!("Error: {why}");
            return ExitCode::from(WRONG_FILES);
        }
    };
    let options = mech_runtime::Options {
        // 30 is the console's own way, which is not a limit but a wait for its display.
        rate: (s.rate > 30).then_some(s.rate),
        fullscreen: s.fullscreen || couch(),
        quieter: 100 - s.volume,
        gpu: s.gpu,
        picture: Some(s.size),
        shadows: Some(s.shadows),
        anisotropy: s.filter,
    };
    let Err(e) = mech_runtime::run(mech_runtime::Config {
        disc: s.disc,
        executable: found.executable,
        firmware: found.firmware,
        data,
        sdata: found.sdata,
        options,
    });
    eprintln!("Error: {e:#}");
    ExitCode::FAILURE
}

/// Shows the window until the user leaves, or a game that they started ends well.
fn launcher(mut s: Settings, data: PathBuf) -> Result<()> {
    let mut trouble = None;
    loop {
        let (new, game) = window::show(s, &data, trouble.take())?;
        s = new;
        let Some(mut game) = game else { return Ok(()) };
        if game.wait()?.success() {
            return Ok(());
        }
        trouble = Some(format!("The game stopped. {}", output::reason(&data)));
    }
}

fn main() -> ExitCode {
    let Some(a) = Arguments::parse(std::env::args().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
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
        Ok(match a.mode {
            Mode::Prepare => prepare(&s),
            Mode::Play => {
                output::to_log(&data).with_context(|| format!("writing to {}", data.display()))?;
                eprintln!("{}", output::first_line(std::process::id()));
                play(s, data)
            }
            Mode::Window => {
                launcher(s, data)?;
                ExitCode::SUCCESS
            }
        })
    };
    run().unwrap_or_else(|e| {
        eprintln!("Error: {e:#}");
        if a.mode == Mode::Window {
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
    fn arguments() {
        let parse = |a: &[&str]| Arguments::parse(a.iter().map(|s| s.to_string()));
        let a = parse(&["--play", "--game=C:/a=b.iso", "--data=x y"]).unwrap();
        assert_eq!(
            (a.mode, a.game, a.files, a.data),
            (Mode::Play, Some("C:/a=b.iso".into()), None, Some("x y".into()))
        );
        assert_eq!(parse(&[]).unwrap().mode, Mode::Window);
        assert_eq!(parse(&["--game"]), None);
        assert_eq!(parse(&["something.iso"]), None);
    }
}
