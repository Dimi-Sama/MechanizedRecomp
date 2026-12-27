//! Profiles, each with saves and trophies of its own. They are the users of the console: a folder with a number in
//! `dev_hdd0/home`, and in it the name. The first one has always been there.
//!
//! Saves travel as a .zip with `saves/<folder>/<file>` in it. A report about a problem can have the same, so it can be taken
//! in like any other. What comes in is from strangers: only what looks like a save of this game is written, into a new
//! profile, so nothing that was there changes.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub number: u32,
    pub name: String,
}

/// Where the console keeps a user's name.
const NAME: &str = "localusername";
/// Letters in a name.
pub const LONGEST: usize = 24;
/// The pictures that players take in the game are most of it, about 150 MB.
const MOST_BYTES: u64 = 512 << 20;
const MOST_FILES: usize = 1000;
/// How the folders of this game's saves begin.
const GAMES: [&str; 2] = ["BLUS31194", "BLES01898"];
/// Pictures taken in the game, and records of fights. They are large, and no progress is in them.
const LARGE: [&str; 2] = ["SSIMAGE", "VSLOG"];

fn home(data: &Path) -> PathBuf {
    data.join("dev_hdd0/home")
}
fn folder(data: &Path, number: u32) -> PathBuf {
    home(data).join(format!("{number:08}"))
}

/// Without what a file system or a window cannot show, and not too long.
pub fn clean(name: &str) -> String {
    let good = |c: &char| c.is_alphanumeric() || " -_".contains(*c);
    name.chars().filter(good).take(LONGEST).collect::<String>().trim().into()
}

pub fn list(data: &Path) -> Vec<Profile> {
    let number = |e: std::fs::DirEntry| {
        let name = e.file_name().into_string().ok().filter(|n| n.len() == 8)?;
        name.parse().ok().filter(|n| *n > 0 && e.path().is_dir())
    };
    let mut all: Vec<u32> = std::fs::read_dir(home(data)).into_iter().flatten().flatten().filter_map(number).collect();
    all.push(1);
    all.sort();
    all.dedup();
    let named = |number| {
        let name = std::fs::read_to_string(folder(data, number).join(NAME)).unwrap_or_default();
        let name = Some(clean(&name)).filter(|n| !n.is_empty()).unwrap_or_else(|| format!("Profile {number}"));
        Profile { number, name }
    };
    all.into_iter().map(named).collect()
}

pub fn rename(data: &Path, number: u32, name: &str) -> Result<(), String> {
    let folder = folder(data, number);
    let done = std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(folder.join(NAME), clean(name)));
    done.map_err(|e| format!("The name was not saved: {e}"))
}

/// A new one, with its folder. Its number is free.
fn place(data: &Path) -> std::io::Result<u32> {
    std::fs::create_dir_all(home(data))?;
    let mut number = list(data).last().map_or(1, |p| p.number) + 1;
    loop {
        match std::fs::create_dir(folder(data, number)) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => number += 1,
            done => return done.map(|()| number),
        }
    }
}
pub fn create(data: &Path) -> Result<Profile, String> {
    let number = place(data).map_err(|e| format!("There is no new profile: {e}"))?;
    let name = format!("Profile {number}");
    rename(data, number, &name)?;
    Ok(Profile { number, name })
}

/// Takes a profile off the list. Nothing is deleted: its folder goes to `removed profiles`, which is returned.
pub fn remove(data: &Path, number: u32) -> Result<PathBuf, String> {
    if number <= 1 {
        return Err("The first profile stays.".into());
    }
    let name = list(data).into_iter().find(|p| p.number == number).ok_or("There is no such profile.")?.name;
    let done = std::fs::create_dir_all(data.join("removed profiles"));
    let to = unused(&data.join("removed profiles"), &name, "");
    done.and_then(|()| std::fs::rename(folder(data, number), &to)).map_err(|e| format!("The profile stays: {e}"))?;
    Ok(to)
}

/// A path in `folder` that nothing has yet, with the time in it.
pub fn unused(folder: &Path, name: &str, end: &str) -> PathBuf {
    let time = mech_runtime::now_text().replace([':', ' '], "-");
    let path = |n: u32| folder.join(format!("{name} {time}{}{end}", if n > 1 { format!(" {n}") } else { "".into() }));
    (1..).map(path).find(|p| !p.exists()).expect("endless")
}

/// Names of files in a zip, with where they come from.
pub type Files = Vec<(String, PathBuf)>;

/// All saves of a profile, or only those that tell its progress.
pub fn saves(data: &Path, number: u32, all: bool) -> Files {
    let inside = |p: PathBuf| std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path());
    let name = |p: &Path| p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
    let mut files = Files::new();
    for save in inside(folder(data, number).join("savedata")) {
        let of = name(&save);
        if !all && LARGE.iter().any(|l| of.get(9..).is_some_and(|rest| rest.starts_with(l))) {
            continue;
        }
        files.extend(inside(save).map(|p| (format!("saves/{of}/{}", name(&p)), p)).filter(|f| parts(&f.0).is_some()));
    }
    files.sort();
    files
}

/// Folder and file of a save, from its name in a zip. `None` for anything else, so for every name that leads elsewhere or
/// means something special.
fn parts(name: &str) -> Option<(&str, &str)> {
    let (folder, file) = name.strip_prefix("saves/")?.split_once('/')?;
    let plain = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    // As on the console: a name of up to 8 letters, and an ending of up to 3. No names of devices, like CON.
    let (stem, end) = file.split_once('.')?;
    let device = ["CON", "PRN", "AUX", "NUL"].iter().any(|d| stem.eq_ignore_ascii_case(d))
        || stem.len() == 4 && ["COM", "LPT"].iter().any(|d| stem[..3].eq_ignore_ascii_case(d));
    let good = plain(folder)
        && folder.len() <= 32
        && GAMES.iter().any(|g| folder.starts_with(g))
        && (1..=8).contains(&stem.len())
        && (1..=3).contains(&end.len())
        && plain(stem)
        && plain(end)
        && !device;
    good.then_some((folder, file))
}

/// Writes a zip that nobody sees before it is whole.
pub fn pack(to: &Path, texts: &[(String, Vec<u8>)], files: &Files) -> Result<(), String> {
    let part = to.with_extension("part");
    let write = || -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(to.parent().ok_or("no folder")?)?;
        let mut z = zip::ZipWriter::new(std::io::BufWriter::new(std::fs::File::create(&part)?));
        let options = SimpleFileOptions::default();
        for (name, text) in texts {
            z.start_file(name, options)?;
            z.write_all(text)?;
        }
        for (name, from) in files {
            z.start_file(name, options)?;
            std::io::copy(&mut std::fs::File::open(from)?, &mut z)?;
        }
        z.finish()?.flush()?;
        Ok(std::fs::rename(&part, to)?)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&part);
        format!("{} was not written: {e}", to.display())
    })
}

/// Everything that the launcher makes for others is here.
pub fn shared(data: &Path) -> PathBuf {
    data.join("shared")
}

pub fn export(data: &Path, profile: &Profile) -> Result<PathBuf, String> {
    let files = saves(data, profile.number, true);
    if files.is_empty() {
        return Err("This profile has no saves yet.".into());
    }
    let to = unused(&shared(data), &format!("MechanizedRecomp saves {}", profile.name), ".zip");
    pack(&to, &[], &files)?;
    Ok(to)
}

/// Makes a new profile with the saves of a zip.
pub fn import(data: &Path, from: &Path) -> Result<Profile, String> {
    let bad = |e: zip::result::ZipError| format!("This zip cannot be read: {e}");
    let file = std::fs::File::open(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let mut z = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(bad)?;
    let names: Vec<String> =
        z.file_names().filter_map(|n| n.ok().filter(|n| parts(n).is_some()).map(|n| n.into_owned())).collect();
    if names.is_empty() {
        return Err("There are no saves of this game in this zip.".into());
    }
    if names.len() > MOST_FILES {
        return Err("There are too many files in this zip.".into());
    }
    let number = place(data).map_err(|e| format!("There is no new profile: {e}"))?;
    let mut unpack = || -> Result<(), String> {
        let mut left = MOST_BYTES;
        for name in &names {
            let (save, file) = parts(name).expect("only such names were taken");
            let to = folder(data, number).join("savedata").join(save);
            // What the zip says about sizes is not trusted.
            let entry = z.by_name(name).map_err(bad)?;
            let mut out = std::fs::create_dir_all(&to)
                .and_then(|()| std::fs::File::create_new(to.join(file)))
                .map_err(|e| format!("{file} of {save}: {e}"))?;
            let n = std::io::copy(&mut entry.take(left + 1), &mut out).map_err(|e| format!("{file} of {save}: {e}"))?;
            left = left.checked_sub(n).ok_or("The saves in this zip are too large.")?;
        }
        Ok(())
    };
    let done = unpack().and_then(|()| {
        let name = from.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let name = name.replace("MechanizedRecomp ", "").replace("saves ", "");
        let name = Some(clean(&name)).filter(|n| !n.is_empty()).unwrap_or_else(|| format!("Profile {number}"));
        rename(data, number, &name)?;
        Ok(Profile { number, name })
    });
    if done.is_err() {
        // It was made just now, and only from this zip.
        let _ = std::fs::remove_dir_all(folder(data, number));
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mech-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn save(data: &Path, number: u32, name: &str, text: &str) {
        let to = folder(data, number).join("savedata").join(name);
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("GAME.DAT"), text).unwrap();
    }

    #[test]
    fn saves_go_from_one_to_another() {
        let d = data("profiles");
        assert_eq!(list(&d), [Profile { number: 1, name: "Profile 1".into() }]);
        assert!(export(&d, &list(&d)[0]).unwrap_err().contains("no saves"));
        save(&d, 1, "BLUS31194GAME20C8", "first");
        save(&d, 1, "BLUS31194SSIMAGE064", "pictures");
        rename(&d, 1, "  Mü/ller: 1 ").unwrap();
        assert_eq!(list(&d)[0].name, "Müller 1");

        let zip = export(&d, &list(&d)[0]).unwrap();
        let new = import(&d, &zip).unwrap();
        assert_eq!(new.number, 2);
        assert!(new.name.starts_with("Müller 1"), "{}", new.name);
        let read = |n, s: &str| std::fs::read_to_string(folder(&d, n).join("savedata").join(s).join("GAME.DAT"));
        assert_eq!(read(2, "BLUS31194GAME20C8").unwrap(), "first");
        assert_eq!(read(2, "BLUS31194SSIMAGE064").unwrap(), "pictures");
        assert_eq!(saves(&d, 2, false).len(), 1);
        // Two in the same minute have different names.
        assert_ne!(export(&d, &new).unwrap(), export(&d, &new).unwrap());

        assert_eq!(create(&d).unwrap().number, 3);
        let gone = remove(&d, 2).unwrap();
        assert!(gone.join("savedata/BLUS31194GAME20C8/GAME.DAT").is_file());
        assert_eq!(list(&d).iter().map(|p| p.number).collect::<Vec<_>>(), [1, 3]);
        assert!(remove(&d, 1).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn takes_nothing_else_from_a_zip() {
        for bad in [
            "saves/../GAME.DAT",
            "saves/BLUS31194GAME/../../x.txt",
            "saves/BLUS31194GAME/..",
            "saves/BLUS31194GAME/a\\b.DAT",
            "saves/BLUS31194GAME/C:x.DAT",
            "saves/BLUS31194GAME/nul.DAT",
            "saves/BLUS31194GAME/COM1.DAT",
            "saves/BLUS31194GAME/run.html",
            "saves/BLUS99999GAME/GAME.DAT",
            "/saves/BLUS31194GAME/GAME.DAT",
            "logs/game.log",
        ] {
            assert_eq!(parts(bad), None, "{bad}");
        }
        assert_eq!(parts("saves/BLES01898GAME20C8/ICON0.PNG"), Some(("BLES01898GAME20C8", "ICON0.PNG")));

        let d = data("strangers");
        let zip = d.join("bad.zip");
        pack(&zip, &[("saves/../../x.txt".into(), b"x".to_vec()), ("logs/game.log".into(), vec![])], &vec![]).unwrap();
        assert!(import(&d, &zip).unwrap_err().contains("no saves"));
        std::fs::write(&zip, b"not a zip").unwrap();
        assert!(import(&d, &zip).is_err());
        // Two names that are one on Windows: whatever happens, nothing half remains.
        let twice = ["a.DAT", "A.DAT"].map(|n| (format!("saves/BLUS31194X/{n}"), b"1".to_vec()));
        pack(&zip, &twice, &vec![]).unwrap();
        let left = import(&d, &zip).is_ok() as usize;
        assert_eq!(list(&d).len(), 1 + left);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
