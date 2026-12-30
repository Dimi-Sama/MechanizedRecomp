//! Makes the decrypted files with the RPCS3 that the player has: this program has no keys, and only starts that one.
//!
//! RPCS3 can decrypt files that it is given (`--decrypt`). All work is done on copies in the data folder; nothing of RPCS3's
//! own is changed.

use crate::files::{Version, check_decrypted, check_disc};
use mech_disc::Disc;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Below the disc's folder `/PS3_GAME/USRDIR`.
const OF_DISC: [&str; 3] = ["EBOOT.BIN", "bind/script.bhd.sdat", "bind/script.bdt.sdat"];
const FLATPAK: &str = "net.rpcs3.RPCS3";
/// RPCS3 needs a second or two.
const LONGEST: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq)]
pub struct Rpcs3 {
    /// `None` for the Flatpak.
    program: Option<PathBuf>,
    /// Where it keeps its own things, if not at the usual place.
    keeps: Option<PathBuf>,
}
impl Rpcs3 {
    /// It leaves nothing outside of this folder. On Windows it never does.
    pub fn alone(self, folder: &Path) -> Rpcs3 {
        Rpcs3 { keeps: Some(folder.into()), ..self }
    }
    pub fn is_flatpak(&self) -> bool {
        self.program.is_none()
    }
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
    Some(Rpcs3 { program: Some(program), keeps: None })
}

/// Folders that have another name in every language, as `~/.config/user-dirs.dirs` has them.
fn named_folders(text: &str, home: &Path) -> Vec<PathBuf> {
    let line = |l: &str| {
        let (name, folder) = l.trim().split_once('=')?;
        let folder = folder.trim_matches('"');
        ["XDG_DOWNLOAD_DIR", "XDG_DESKTOP_DIR", "XDG_DOCUMENTS_DIR"]
            .contains(&name)
            .then(|| folder.strip_prefix("$HOME/").map_or_else(|| PathBuf::from(folder), |f| home.join(f)))
    };
    text.lines().filter_map(line).collect()
}

/// Looks where people usually put it.
pub fn find() -> Option<Rpcs3> {
    let mut places = Vec::new();
    let home = home();
    for f in ["", "Downloads", "Desktop", "Documents", "Games", "Emulators", "Applications", ".local/bin"] {
        places.extend(home.as_ref().map(|h| h.join(f)));
    }
    if let Some(h) = home.as_ref().filter(|_| !cfg!(windows)) {
        let text = std::fs::read_to_string(h.join(".config/user-dirs.dirs"));
        places.extend(named_folders(&text.unwrap_or_default(), h));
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
        (!cfg!(windows) && own.is_dir()).then_some(Rpcs3 { program: None, keeps: None })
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

/// Reads the disc image and returns the folder with the decrypted files.
pub fn make(rpcs3: &Rpcs3, disc: &Path, data: &Path) -> Result<PathBuf, String> {
    let version = check_disc(disc)?;
    let out = folder(data);
    let work = out.join(format!("work-{}", std::process::id()));
    let made = std::fs::create_dir_all(&work)
        .map_err(|e| format!("{}: {e}", work.display()))
        .and_then(|()| work_in(&work, rpcs3, disc, version, &out));
    // Only copies are in there.
    let _ = std::fs::remove_dir_all(&work);
    made?;
    check_decrypted(&out)?.executable(version)?;
    Ok(out)
}

fn work_in(work: &Path, rpcs3: &Rpcs3, disc: &Path, version: Version, out: &Path) -> Result<(), String> {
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
    run(rpcs3, work, &names)?;

    let own = out.join(version.id());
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
    Ok(())
}

/// Puts a copy of the program into `folder`, so that it keeps everything there. Elsewhere than on Windows a variable does
/// that, and nothing is copied.
fn own_copy(rpcs3: &Rpcs3, folder: &Path) -> Result<Rpcs3, String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let Some(program) = rpcs3.program.as_ref().filter(|_| cfg!(windows)) else {
        return Ok(rpcs3.clone().alone(folder));
    };
    let from = program.parent().ok_or("RPCS3 is in no folder.")?;
    let copy = |from: &Path, to: &Path| {
        // The same file under another name takes no space, but only on the same drive.
        std::fs::hard_link(from, to).or_else(|_| std::fs::copy(from, to).map(drop))
    };
    let all = || -> std::io::Result<()> {
        for e in std::fs::read_dir(from)? {
            let path = e?.path();
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
                copy(&path, &folder.join(path.file_name().unwrap_or_default()))?;
            }
        }
        copy_folder(&from.join("qt6"), &folder.join("qt6"), &copy)?;
        copy(program, &folder.join("rpcs3.exe"))
    };
    all().map_err(|e| format!("Copying RPCS3: {e}"))?;
    in_folder(folder).ok_or("RPCS3 could not be copied.".into())
}
type Copy<'a> = &'a dyn Fn(&Path, &Path) -> std::io::Result<()>;
fn copy_folder(from: &Path, to: &Path, copy: Copy) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let to = to.join(e.file_name());
        if e.file_type()?.is_dir() { copy_folder(&e.path(), &to, copy)? } else { copy(&e.path(), &to)? }
    }
    Ok(())
}

/// Unpacks the package of an update with a copy of RPCS3 in `work`, and puts what the game needs below `out`.
pub fn unpack(rpcs3: &Rpcs3, work: &Path, package: &Path, version: Version, out: &Path) -> Result<(), String> {
    let rpcs3 = own_copy(rpcs3, work)?;
    run_with(&rpcs3, work, |c| {
        c.args(["--headless", "--installpkg"]).arg(package);
    })?;
    let below = Path::new("dev_hdd0/game").join(version.id());
    let made = [work.to_path_buf(), work.join("rpcs3")].map(|f| f.join(&below)).into_iter().find(|f| f.is_dir());
    let made = made.ok_or("RPCS3 did not unpack the update.")?;
    let user = made.join("USRDIR");
    run_with(&rpcs3, work, |c| {
        c.arg("--decrypt").arg(user.join("EBOOT.BIN"));
    })?;
    let to = out.join(version.id());
    std::fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
    for from in [user.join("EBOOT.elf"), made.join("PARAM.SFO"), user.join("bind/patch.bnd")] {
        let name = from.file_name().unwrap_or_default();
        std::fs::rename(&from, to.join(name)).map_err(|e| format!("The update's {}: {e}", name.display()))?;
    }
    Ok(())
}

fn run(rpcs3: &Rpcs3, work: &Path, names: &[String]) -> Result<(), String> {
    run_with(rpcs3, work, |c| {
        for n in names {
            // It takes one file for each of these.
            c.arg("--decrypt").arg(work.join(n));
        }
    })
}
fn run_with(rpcs3: &Rpcs3, work: &Path, arguments: impl FnOnce(&mut Command)) -> Result<(), String> {
    let mut c = match &rpcs3.program {
        Some(p) => Command::new(p),
        None => {
            let mut c = Command::new("flatpak");
            c.arg("run").arg(format!("--filesystem={}", work.display())).arg(FLATPAK);
            c
        }
    };
    arguments(&mut c);
    if let Some(folder) = &rpcs3.keeps {
        for name in ["XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME"] {
            c.env(name, folder);
        }
    }
    #[cfg(unix)]
    if let Some(p) = &rpcs3.program {
        use std::os::unix::fs::PermissionsExt;
        // Browsers save an AppImage as a file that cannot be started. And without FUSE it has to unpack itself.
        if let Ok(m) = std::fs::metadata(p)
            && m.permissions().mode() & 0o100 == 0
        {
            let _ = std::fs::set_permissions(p, PermissionsExt::from_mode(m.permissions().mode() | 0o100));
        }
        if !Path::new("/dev/fuse").exists() {
            c.env("APPIMAGE_EXTRACT_AND_RUN", "1");
        }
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
    fn folders_have_names_in_other_languages() {
        let text = "# made by a program\nXDG_DESKTOP_DIR=\"$HOME/Bureau\"\nXDG_MUSIC_DIR=\"$HOME/Musique\"\nXDG_DOWNLOAD_DIR=\"/big/Téléchargements\"\n";
        let want = [Path::new("/home/me/Bureau"), Path::new("/big/Téléchargements")];
        assert_eq!(named_folders(text, Path::new("/home/me")), want);
    }

    #[test]
    fn finds_it_in_a_folder_and_says_what_is_missing() {
        let top = std::env::temp_dir().join(format!("mech-decrypt-{}", std::process::id()));
        let own = top.join("my RPCS3 build");
        std::fs::create_dir_all(&own).unwrap();
        assert_eq!((in_folder(&own), find_below(&top)), (None, None));
        let program = own.join(if cfg!(windows) { "rpcs3.exe" } else { "rpcs3-v0.0.40.AppImage" });
        std::fs::write(&program, b"").unwrap();
        let found = find_below(&top).unwrap();
        assert_eq!(found.name(), program.display().to_string());
        // Nothing is started or written without a disc.
        assert!(make(&found, &top.join("none.iso"), &top.join("data")).unwrap_err().contains("no such file"));
        assert!(!top.join("data").exists());
        std::fs::remove_dir_all(&top).unwrap();
    }
}
