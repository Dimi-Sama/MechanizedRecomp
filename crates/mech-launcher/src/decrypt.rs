//! Makes the decrypted files with the RPCS3 that the player has: this program has no keys, and only starts that one.
//!
//! RPCS3 can decrypt files that it is given (`--decrypt`) and holds the firmware that the player installed in it. All work is
//! done on copies in the data folder; nothing of RPCS3's own is changed.

use crate::files::{Version, check_decrypted, check_disc};
use mech_disc::{Disc, iso};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Below the disc's folder `/PS3_GAME/USRDIR`.
const OF_DISC: [&str; 3] = ["EBOOT.BIN", "bind/script.bhd.sdat", "bind/script.bdt.sdat"];
/// Below the firmware's folder `dev_flash`, with the hashes of the decrypted ones that the game was tried with.
const OF_FIRMWARE: [(&str, &str); 2] = [
    ("libsre", "76bccd80359396490d7fdf4849401969604084ee067f5602fb2a290e13f55f6a"),
    ("libspurs_jq", "5b37cfa0ffc334c14521d6c4adf6732d935daf1c65bc984189d2c4c48aa2886d"),
];
const FIRMWARE_FOLDER: &str = "sys/external";
const FLATPAK: &str = "net.rpcs3.RPCS3";
/// RPCS3 needs a second or two.
const LONGEST: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq)]
pub struct Rpcs3 {
    /// `None` for the Flatpak.
    program: Option<PathBuf>,
    /// Where its `dev_flash` can be.
    firmware: Vec<PathBuf>,
}
impl Rpcs3 {
    pub fn name(&self) -> String {
        self.program.as_ref().map_or_else(|| "Flatpak".into(), |p| p.display().to_string())
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn is_program(p: &Path) -> bool {
    let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let fits = match cfg!(windows) {
        true => name == "rpcs3.exe",
        false => name == "rpcs3" || name.starts_with("rpcs3") && name.ends_with(".appimage"),
    };
    fits && p.is_file()
}

/// The RPCS3 in this folder, if there is one.
pub fn in_folder(folder: &Path) -> Option<Rpcs3> {
    let mut all: Vec<_> =
        std::fs::read_dir(folder).ok()?.flatten().map(|e| e.path()).filter(|p| is_program(p)).collect();
    all.sort();
    let program = all.pop()?;
    let mut firmware = vec![folder.join("dev_flash"), folder.join("portable/dev_flash")];
    if !cfg!(windows) {
        let config = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
        firmware.extend(config.or_else(|| Some(home()?.join(".config"))).map(|c| c.join("rpcs3/dev_flash")));
    }
    Some(Rpcs3 { program: Some(program), firmware })
}

/// Looks where people usually put it.
pub fn find() -> Option<Rpcs3> {
    let mut places = Vec::new();
    let home = home();
    for f in ["", "Downloads", "Desktop", "Documents", "Games", "Emulators", "Applications", ".local/bin"] {
        places.extend(home.as_ref().map(|h| h.join(f)));
    }
    if cfg!(windows) {
        for name in ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"] {
            places.extend(std::env::var_os(name).map(PathBuf::from));
        }
        for d in b'C'..=b'Z' {
            let drive = format!("{}:\\", d as char);
            places.extend(["", "Games", "Emulators", "Emulation"].map(|f| Path::new(&drive).join(f)));
        }
    } else {
        places.extend(["/usr/bin", "/usr/local/bin", "/opt"].map(PathBuf::from));
    }
    places.iter().find_map(|p| find_below(p)).or_else(|| {
        let own = home?.join(".var/app").join(FLATPAK);
        let firmware = vec![own.join("config/rpcs3/dev_flash")];
        (!cfg!(windows) && own.is_dir()).then_some(Rpcs3 { program: None, firmware })
    })
}
/// In the folder itself, or in one below it that is called after it.
fn find_below(place: &Path) -> Option<Rpcs3> {
    in_folder(place).or_else(|| {
        let named = |p: &PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().contains("rpcs3"));
        let folders = std::fs::read_dir(place).ok()?.flatten().map(|e| e.path());
        folders.filter(named).find_map(|f| in_folder(&f))
    })
}

/// Where the files go that are made here.
pub fn folder(data: &Path) -> PathBuf {
    data.join("decrypted")
}

/// Reads the disc image and the firmware, and returns the folder with the decrypted files.
pub fn make(rpcs3: &Rpcs3, disc: &Path, data: &Path) -> Result<PathBuf, String> {
    let version = check_disc(disc)?;
    let firmware = rpcs3.firmware.iter().map(|f| f.join(FIRMWARE_FOLDER)).find(|f| f.join("libsre.sprx").is_file());
    let firmware = firmware.ok_or(
        "RPCS3 has no PlayStation 3 firmware yet. Install it there first: File, Install Firmware. Then try again.",
    )?;
    let out = folder(data);
    let work = out.join(format!("work-{}", std::process::id()));
    let made = std::fs::create_dir_all(&work)
        .map_err(|e| format!("{}: {e}", work.display()))
        .and_then(|()| work_in(&work, rpcs3, disc, &firmware, version, &out));
    // Only copies are in there.
    let _ = std::fs::remove_dir_all(&work);
    made?;
    check_decrypted(&out)?.executable(version)?;
    Ok(out)
}

fn work_in(
    work: &Path,
    rpcs3: &Rpcs3,
    disc: &Path,
    firmware: &Path,
    version: Version,
    out: &Path,
) -> Result<(), String> {
    let image = Disc::open(disc).map_err(|e| format!("{e:#}"))?;
    let mut names = Vec::new();
    for path in OF_DISC {
        let name = path.rsplit('/').next().unwrap_or(path);
        let entry =
            image.find(&format!("/PS3_GAME/USRDIR/{path}")).ok_or(format!("{name} is missing in this image."))?;
        let bytes = image.read(entry).map_err(|e| format!("{name}: {e:#}"))?;
        std::fs::write(work.join(name), bytes).map_err(|e| format!("{name}: {e}"))?;
        names.push(name.to_string());
    }
    let copy = |name: &str, to: &Path| {
        let bytes = std::fs::read(firmware.join(name)).and_then(|b| std::fs::write(to.join(name), b));
        bytes.map_err(|e| format!("{name} of the firmware: {e}"))
    };
    for (module, _) in OF_FIRMWARE {
        let name = format!("{module}.sprx");
        copy(&name, work)?;
        names.push(name);
    }
    run(rpcs3, work, &names)?;

    let own = out.join(if version == Version::Usa { "BLUS31194" } else { "BLES01898" });
    std::fs::create_dir_all(&own).map_err(|e| format!("{}: {e}", own.display()))?;
    let take = |name: &str, to: &Path| {
        if !work.join(name).is_file() {
            return Err(format!("RPCS3 did not make {name}. Close RPCS3 if it is open, update it, and try again."));
        }
        std::fs::rename(work.join(name), to.join(name)).map_err(|e| format!("{name}: {e}"))
    };
    take("EBOOT.elf", &own)?;
    for name in ["script.bhd.sdat.unedat", "script.bdt.sdat.unedat"] {
        take(name, out)?;
    }
    for (module, known) in OF_FIRMWARE {
        let name = format!("{module}.prx");
        take(&name, out)?;
        let hash = std::fs::File::open(out.join(&name)).ok().and_then(|mut f| iso::hash(&mut f).ok());
        if hash.as_deref() != Some(known) {
            eprintln!("note: {name} is from another firmware than the one that the game was tried with");
        }
    }
    Ok(())
}

fn run(rpcs3: &Rpcs3, work: &Path, names: &[String]) -> Result<(), String> {
    let mut c = match &rpcs3.program {
        Some(p) => Command::new(p),
        None => {
            let mut c = Command::new("flatpak");
            c.arg("run").arg(format!("--filesystem={}", work.display())).arg(FLATPAK);
            c
        }
    };
    for n in names {
        // It takes one file for each of these.
        c.arg("--decrypt").arg(work.join(n));
    }
    let c = c.current_dir(work).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = c.spawn().map_err(|e| format!("RPCS3 does not start: {e}"))?;
    let begin = Instant::now();
    loop {
        match child.try_wait() {
            // What it made says more than how it ended.
            Ok(Some(_)) => return Ok(()),
            Ok(None) if begin.elapsed() < LONGEST => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("RPCS3 did not finish. Start it once by itself, close it, and try again.".into());
            }
            Err(e) => return Err(format!("RPCS3: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_it_in_a_folder_and_says_what_is_missing() {
        let top = std::env::temp_dir().join(format!("mech-decrypt-{}", std::process::id()));
        let own = top.join("my RPCS3 build");
        std::fs::create_dir_all(&own).unwrap();
        assert_eq!((in_folder(&own), find_below(&top)), (None, None));
        let program = own.join(if cfg!(windows) { "rpcs3.exe" } else { "rpcs3-v0.0.40.AppImage" });
        std::fs::write(&program, b"").unwrap();
        let found = find_below(&top).unwrap();
        assert_eq!((found.name(), &found.firmware[0]), (program.display().to_string(), &own.join("dev_flash")));
        // Nothing is started or written without a disc.
        assert!(make(&found, &top.join("none.iso"), &top.join("data")).unwrap_err().contains("no such file"));
        assert!(!top.join("data").exists());
        std::fs::remove_dir_all(&top).unwrap();
    }
}
