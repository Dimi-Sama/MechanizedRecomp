//! Looks for a newer version on the project's own page, and puts it in the place of this one if the player says so.
//!
//! Only programs from a release do this, and only if nothing else looks after them: RecompLauncher brings its own updates.

use crate::fetch;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Which versions are offered, as in the settings and in the menu.
pub const CHANNELS: [(&str, &str); 3] = [("stable", "Stable"), ("beta", "Beta"), ("off", "Off")];

const LIST: &str = "https://api.github.com/repos/Dimi-Sama/MechanizedRecomp/releases?per_page=30";
const FILES: &str = "https://github.com/Dimi-Sama/MechanizedRecomp/releases/download/";
/// More than any version has, so that a wrong answer does not fill the disk.
const MOST: u64 = 300_000_000;

/// 0.1.3-beta.2 comes before 0.1.3, which has no such number.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Version([u32; 3], u32);
impl Version {
    fn parse(text: &str) -> Option<Version> {
        let (numbers, beta) = match text.split_once("-beta.") {
            Some((n, b)) => (n, b.parse().ok()?),
            None => (text, u32::MAX),
        };
        let numbers: Option<Vec<u32>> = numbers.split('.').map(|n| n.parse().ok()).collect();
        Some(Version(numbers?.try_into().ok()?, beta))
    }
    fn is_beta(self) -> bool {
        self.1 != u32::MAX
    }
}

/// How this program was given to the player, which is how the new one has to come.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
enum Kind {
    #[default]
    Zip,
    Tar,
    AppImage,
}
impl Kind {
    fn own() -> Kind {
        if cfg!(windows) {
            Kind::Zip
        } else if crate::own_program().ok() != std::env::current_exe().ok() {
            Kind::AppImage
        } else {
            Kind::Tar
        }
    }
    fn file(self, version: &str) -> String {
        let end = match self {
            Kind::Zip => "Windows-x64.zip",
            Kind::Tar => "Linux-x64.tar.gz",
            Kind::AppImage => "Linux-x64.AppImage",
        };
        format!("MechanizedRecomp-v{version}-{end}")
    }
}

/// A version that is newer than this one.
#[derive(Clone, PartialEq, Default, Debug)]
pub struct New {
    pub version: String,
    address: String,
    bytes: u64,
    sha256: String,
    kind: Kind,
}

/// Whether this program may replace itself at all.
pub fn possible() -> bool {
    let theirs = std::env::vars_os().any(|(k, _)| k.to_string_lossy().starts_with("RECOMPLAUNCHER_"));
    option_env!("MECH_RELEASE").is_some() && !theirs
}

/// Asks GitHub for the versions. `None` if this one is the newest of its channel.
pub fn look(channel: &str) -> Result<Option<New>, String> {
    let mut curl = fetch::curl();
    let answer = curl.args(["--max-time", "20", "--max-filesize", "4000000", LIST]).stdout(Stdio::piped()).output();
    let answer = answer.map_err(|e| format!("curl: {e}"))?;
    if !answer.status.success() {
        return Err("GitHub did not answer.".into());
    }
    newest(&answer.stdout, channel, env!("MECH_VERSION"), Kind::own())
}

fn newest(list: &[u8], channel: &str, own: &str, kind: Kind) -> Result<Option<New>, String> {
    let odd = || "GitHub's list of versions makes no sense.".to_string();
    let list: serde_json::Value = serde_json::from_slice(list).map_err(|_| odd())?;
    let own = Version::parse(own).ok_or_else(odd)?;
    let offer = |r: &serde_json::Value| {
        let name = r["tag_name"].as_str()?.strip_prefix('v')?;
        let version = Version::parse(name)?;
        let beta = r["prerelease"].as_bool()? || version.is_beta();
        if version <= own || r["draft"] == true || (beta && channel != "beta") {
            return None;
        }
        let file = kind.file(name);
        let a = r["assets"].as_array()?.iter().find(|a| a["name"] == *file)?;
        let address = a["browser_download_url"].as_str().filter(|a| a.starts_with(FILES))?;
        let sha256 = a["digest"].as_str()?.strip_prefix("sha256:")?;
        let bytes = a["size"].as_u64().filter(|n| (1..=MOST).contains(n))?;
        Some((version, New { version: name.into(), address: address.into(), bytes, sha256: sha256.into(), kind }))
    };
    Ok(list.as_array().ok_or_else(odd)?.iter().filter_map(offer).max_by_key(|(v, _)| *v).map(|(_, n)| n))
}

/// Downloads a version and puts it where this program is, under the same name, so that shortcuts stay good.
pub fn install(new: &New, progress: &dyn Fn(f32)) -> Result<(), String> {
    put(new, &crate::own_program().map_err(|e| e.to_string())?, progress)
}
fn put(new: &New, program: &Path, progress: &dyn Fn(f32)) -> Result<(), String> {
    let folder = program.parent().ok_or("the program is in no folder")?;
    // Beside it, so that the last step is only another name on the same disk.
    let work = folder.join(format!("update-{}", std::process::id()));
    std::fs::create_dir(&work).map_err(|e| format!("This folder cannot be written to: {}: {e}", folder.display()))?;
    let done = bring(new, &work, progress).and_then(|()| replace(&work, program));
    // Only what was downloaded is in there.
    let _ = std::fs::remove_dir_all(&work);
    done
}

/// Puts the new files into `work`, where the program is called `program`.
fn bring(new: &New, work: &Path, progress: &dyn Fn(f32)) -> Result<(), String> {
    let file = work.join("download");
    fetch::download(&new.address, new.bytes, &file, progress)
        .map_err(|why| format!("Version {} could not be downloaded. {why}", new.version))?;
    if !fetch::is(&file, &new.sha256)? {
        return Err("What was downloaded is damaged, so nothing was changed. Try again.".into());
    }
    let wrong = |e: &dyn std::fmt::Display| format!("Unpacking version {}: {e}", new.version);
    match new.kind {
        Kind::AppImage => std::fs::rename(&file, work.join(PROGRAM)).map_err(|e| wrong(&e))?,
        Kind::Zip => {
            let f = std::fs::File::open(&file).map_err(|e| wrong(&e))?;
            let mut zip = zip::ZipArchive::new(f).map_err(|e| wrong(&e))?;
            for (name, to) in [("MechanizedRecomp.exe", PROGRAM)].into_iter().chain(BESIDE.map(|n| (n, n))) {
                let mut from = zip.by_name(name).map_err(|e| wrong(&e))?;
                let mut to = std::fs::File::create(work.join(to)).map_err(|e| wrong(&e))?;
                std::io::copy(&mut from, &mut to).map_err(|e| wrong(&e))?;
            }
        }
        Kind::Tar => {
            let mut tar = Command::new("tar");
            tar.arg("-xzf").arg(&file).arg("-C").arg(work).arg("MechanizedRecomp").args(BESIDE);
            let done = tar.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
            if !done.map_err(|e| wrong(&e))?.success() {
                return Err(wrong(&"tar does not like the archive"));
            }
            std::fs::rename(work.join("MechanizedRecomp"), work.join(PROGRAM)).map_err(|e| wrong(&e))?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let may_run = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(work.join(PROGRAM), may_run).map_err(|e| wrong(&e))?;
    }
    Ok(())
}
/// What the new program is called until it is in its place.
const PROGRAM: &str = "program";
/// What else is in an archive. An AppImage has it inside.
const BESIDE: [&str; 3] = ["recomplauncher.json", "LICENSE.txt", "THIRD-PARTY-NOTICES.txt"];

/// Where the program that still runs goes on Windows, which does not let go of it before it ends.
fn old(program: &Path) -> PathBuf {
    let mut name = program.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    program.with_file_name(name)
}

fn replace(work: &Path, program: &Path) -> Result<(), String> {
    let wrong = |e: std::io::Error| format!("The new version could not be put in place, so the old one stays: {e}");
    if cfg!(windows) {
        let old = old(program);
        let _ = std::fs::remove_file(&old);
        std::fs::rename(program, &old).map_err(wrong)?;
        if let Err(e) = std::fs::rename(work.join(PROGRAM), program) {
            std::fs::rename(&old, program).map_err(|e| format!("The program is now called {}: {e}", old.display()))?;
            return Err(wrong(e));
        }
    } else {
        std::fs::rename(work.join(PROGRAM), program).map_err(wrong)?;
    }
    // The program works without the others, so they do not undo it.
    for name in BESIDE.iter().filter(|n| work.join(n).exists()) {
        if let Err(e) = std::fs::rename(work.join(name), program.with_file_name(name)) {
            eprintln!("note: {name} is still the old one: {e}");
        }
    }
    Ok(())
}

/// Takes away what an update left: the old program, which may need a moment to end, and downloads that were cut short.
pub fn clean() {
    let Ok(program) = crate::own_program() else { return };
    let here = program.parent().and_then(|f| f.read_dir().ok()).into_iter().flatten().flatten();
    for e in here.filter(|e| is_ours(&e.file_name().to_string_lossy()) && e.path().is_dir()) {
        let _ = std::fs::remove_dir_all(e.path());
    }
    let old = old(&program);
    if cfg!(windows) && old.exists() {
        std::thread::spawn(move || {
            for _ in 0..40 {
                if std::fs::remove_file(&old).is_ok() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        });
    }
}

/// The folders of [`put`].
fn is_ours(name: &str) -> bool {
    name.strip_prefix("update-").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Starts the new program the way this one was started.
pub fn restart() -> std::io::Result<()> {
    Command::new(crate::own_program()?).args(std::env::args_os().skip(1)).spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Vec<u8> {
        let one = |v: &str, pre: bool| {
            let file = |end: &str| {
                let name = format!("MechanizedRecomp-v{v}-{end}");
                format!(
                    r#"{{"name":"{name}","size":5,"digest":"sha256:ab","browser_download_url":"{FILES}v{v}/{name}"}}"#
                )
            };
            let files = [file("Windows-x64.zip"), file("Linux-x64.AppImage"), file("Linux-x64.tar.gz")].join(",");
            format!(r#"{{"tag_name":"v{v}","draft":false,"prerelease":{pre},"assets":[{files}]}}"#)
        };
        let all = [one("0.1.3-beta.9", true), one("0.1.10-beta.2", true), one("0.1.9", false), one("0.1.3", false)];
        format!("[{}]", all.join(",")).into_bytes()
    }

    #[test]
    fn only_newer_versions_of_the_channel_are_offered() {
        let offered = |own: &str, channel: &str| {
            newest(&list(), channel, own, Kind::Zip).unwrap().map(|n| n.version).unwrap_or_default()
        };
        assert_eq!(offered("0.1.3", "stable"), "0.1.9");
        assert_eq!(offered("0.1.3", "beta"), "0.1.10-beta.2");
        assert_eq!(offered("0.1.9", "stable"), "");
        // Out of the beta channel: nothing older, and then the next stable one.
        assert_eq!(offered("0.1.10-beta.2", "stable"), "");
        assert_eq!(offered("0.1.9-beta.1", "stable"), "0.1.9");
        let v = |t| Version::parse(t).unwrap();
        assert!(v("0.1.3-beta.9") < v("0.1.3-beta.10") && v("0.1.3-beta.10") < v("0.1.3") && v("0.1.9") < v("0.1.10"));
        assert_eq!(Version::parse("0.1"), None);
        assert_eq!(["update-12", "update-", "update-me"].map(is_ours), [true, false, false]);
    }

    #[test]
    fn files_from_elsewhere_are_not_taken() {
        let text = String::from_utf8(list()).unwrap();
        let from = |text: String| newest(text.as_bytes(), "stable", "0.1.0", Kind::Tar).unwrap();
        assert!(from(text.clone()).unwrap().address.ends_with("/v0.1.9/MechanizedRecomp-v0.1.9-Linux-x64.tar.gz"));
        assert_eq!(from(text.replace("github.com/Dimi-Sama", "example.org/Dimi-Sama")), None);
        assert_eq!(from(text.replace("sha256:", "md5:")), None);
        assert!(newest(b"<html>", "stable", "0.1.0", Kind::Tar).is_err());
    }

    #[test]
    #[ignore = "downloads three files of a release"]
    fn a_real_release_takes_the_place_of_a_program_that_runs() {
        let mut curl = fetch::curl();
        let list = curl.arg(LIST).stdout(Stdio::piped()).output().unwrap().stdout;
        let folder = std::env::temp_dir().join(format!("mech-real-update-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for kind in [Kind::Zip, Kind::Tar, Kind::AppImage] {
            let new = newest(&list, "stable", "0.1.1", kind).unwrap().unwrap();
            let program = folder.join(format!("{kind:?}.exe"));
            let (sleeper, wait) = if cfg!(windows) {
                ("C:/Windows/System32/ping.exe", ["-n", "60", "127.0.0.1"].as_slice())
            } else {
                ("/bin/sleep", ["60"].as_slice())
            };
            std::fs::copy(sleeper, &program).unwrap();
            let mut running = Command::new(&program).args(wait).stdout(Stdio::null()).spawn().unwrap();
            put(&new, &program, &|_| {}).unwrap();
            assert!(running.try_wait().unwrap().is_none(), "it still runs");
            running.kill().unwrap();
            running.wait().unwrap();
            let start = std::fs::read(&program).unwrap();
            assert!(start.len() as u64 >= new.bytes, "{kind:?}: {}", start.len());
            assert!(start.starts_with(if kind == Kind::Zip { b"MZ".as_slice() } else { b"\x7fELF".as_slice() }));
            println!("{kind:?}: {} is in place, {} bytes", new.version, start.len());
        }
        let left: Vec<_> = folder.read_dir().unwrap().map(|e| e.unwrap().file_name()).collect();
        println!("{left:?}");
        assert!(!left.iter().any(|n| is_ours(&n.to_string_lossy())));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_new_program_takes_the_place_of_the_old_one() {
        let folder = std::env::temp_dir().join(format!("mech-update-{}", std::process::id()));
        let work = folder.join("work");
        std::fs::create_dir_all(&work).unwrap();
        // A name that the player gave it.
        let program = folder.join("AC.exe");
        std::fs::write(&program, "old").unwrap();
        assert!(replace(&work, &program).is_err());
        assert_eq!(std::fs::read(&program).unwrap(), b"old");
        std::fs::write(work.join(PROGRAM), "new").unwrap();
        std::fs::write(work.join(BESIDE[0]), "{}").unwrap();
        replace(&work, &program).unwrap();
        assert_eq!(std::fs::read(&program).unwrap(), b"new");
        assert!(folder.join(BESIDE[0]).exists());
        assert_eq!(old(&program).exists(), cfg!(windows));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
