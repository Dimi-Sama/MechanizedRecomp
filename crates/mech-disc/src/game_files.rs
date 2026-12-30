//! What the user brings: the disc image, and a folder with the files of it that they decrypted.

use crate::pack::{self, Named, Source};
use crate::{Disc, iso, sfo};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The versions of the game. Each has its own program; the other decrypted files are the same.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Version {
    Usa,
    Europe,
}
impl Version {
    pub fn id(self) -> &'static str {
        match self {
            Version::Usa => "BLUS31194",
            Version::Europe => "BLES01898",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Version::Usa => "USA version, BLUS31194",
            Version::Europe => "European version, BLES01898",
        }
    }
}
const USA_PROGRAM: &str = "58242fdddb81afdc4ef5ad29cd29efbb4b2886a4dabeba4c456ce02ad3c57b3d";
const EUROPE_PROGRAM: &str = "b58e130f78cd2a6fdc8a26a148a4117b7e753afd3af9885e335a20c3f1632bad";

/// The publisher's last update of a version. Players meet each other only with it.
struct Known {
    of: Version,
    number: &'static str,
    /// SHA-256 of [`UPDATE`]'s files.
    sums: [&'static str; 3],
}
const UPDATES: [Known; 2] = [
    Known {
        of: Version::Usa,
        number: "1.02",
        sums: [
            "3fe28771dd4b72a35bc88e86057fdff69223039f791796cd7acfb8817581e24a",
            "a56caa39b0d1a2bf082fc5dd14e4222ab2db102790df8cae3d82eafe496a79b8",
            "af1bd94374b1265e2d709c7d9ff37960e610dce2d033759a2f5ffbee72f1aa0e",
        ],
    },
    Known {
        of: Version::Europe,
        number: "1.01",
        sums: [
            "780f53c703611e5937217570582c069542aec5bb2516c31d0ce95099a71f5040",
            "92c4f1ff763d49538976a5c3da39a014dc857cb0ce03514bed96ca4337940ce0",
            "530d58dc583b10da184831170e5f4c4afff47478a2d1f083283b520523b9728e",
        ],
    },
];
/// What the program needs of an update: its own successor, what it is, and the data that changed.
pub const UPDATE: [&str; 3] = [PROGRAM, "PARAM.SFO", "patch.bnd"];
/// Where an update is among other files: below this, in a folder with the game's number.
pub const UPDATE_FOLDER: &str = "update";

#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub number: &'static str,
    pub executable: Source,
    /// The others of [`UPDATE`].
    pub files: Vec<Named>,
}
impl Update {
    /// With these files, if they are the ones that the publisher made.
    fn of(version: Version, find: impl Fn(&str) -> Option<Source>) -> Option<Update> {
        let known = UPDATES.iter().find(|u| u.of == version)?;
        let mut files = Vec::new();
        for (name, sum) in UPDATE.iter().zip(known.sums) {
            let source = find(name)?;
            if iso::hash(&mut &source.read().ok()?[..]).ok()? != sum {
                return None;
            }
            files.push((name.to_string(), source));
        }
        let executable = files.remove(0).1;
        Some(Update { number: known.number, executable, files })
    }
}
/// The update of a version, if it is whole. `place` is a folder with [`UPDATE_FOLDER`] in it, or a disc image that has
/// the files behind it.
pub fn find_update(place: &Path, version: Version) -> Option<Update> {
    if place.is_file() {
        let files = pack::open(place).ok()??.files;
        let named = |name: &str| format!("{UPDATE_FOLDER}/{name}");
        return Update::of(version, |n| files.iter().find(|f| f.0 == named(n)).map(|f| f.1.clone()));
    }
    let folder = place.join(UPDATE_FOLDER).join(version.id());
    Update::of(version, |n| Some(folder.join(n)).filter(|p| p.is_file()).map(Source::File))
}

/// Reasons are sentences for the user.
pub fn check_disc(path: &Path) -> Result<Version, String> {
    if !path.is_file() {
        return Err("There is no such file.".into());
    }
    let disc = Disc::open(path).map_err(|_| "This is not a PlayStation 3 disc image.")?;
    let read = |name: &str| disc.find(name).and_then(|e| disc.read(e).ok());
    let about = read("/PS3_GAME/PARAM.SFO").ok_or("This is not a PlayStation 3 disc image.")?;
    let about = sfo::parse(&about).map_err(|_| "This image is still encrypted, or damaged. Use a decrypted one.")?;
    let version = match about.get("TITLE_ID").map_or("", |s| s.as_str()) {
        "BLUS31194" => Version::Usa,
        "BLES01898" => Version::Europe,
        id => return Err(format!("This is another game or version ({id}). It has to be BLUS31194 or BLES01898.")),
    };
    let mut head = [0; 4];
    let program = disc.find("/PS3_GAME/USRDIR/EBOOT.BIN").ok_or("The program is missing in this image.")?;
    disc.file(program).read_exact(&mut head).map_err(|_| "This image is cut off.")?;
    if head != *b"SCE\0" {
        return Err("This image is still encrypted, or damaged. Use a decrypted one.".into());
    }
    Ok(version)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decrypted {
    /// One of each version at most, and one at least.
    executables: Vec<(Version, Source)>,
    /// The disc's SDATA files.
    pub sdata: Vec<Named>,
}
impl Decrypted {
    pub fn executable(&self, disc: Version) -> Result<&Source, String> {
        let found = self.executables.iter().find(|e| e.0 == disc);
        found.map(|e| &e.1).ok_or_else(|| {
            let has = self.executables[0].0.name();
            format!("EBOOT.elf is from another version ({has}) than the disc image ({}).", disc.name())
        })
    }
}

/// Files called one of `names` in `folder` and the folders in it.
fn search(folder: &Path, names: &[&str]) -> Vec<PathBuf> {
    // Enough for a folder made for this, and an end for one that was chosen by mistake.
    let (mut left, mut found) = (50_000, Vec::new());
    let mut folders = vec![(folder.to_path_buf(), 0)];
    while let Some((f, depth)) = folders.pop() {
        for e in std::fs::read_dir(f).into_iter().flatten().flatten() {
            left -= 1;
            if left == 0 {
                return found;
            }
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() && depth < 6 {
                folders.push((e.path(), depth + 1));
            } else if e.file_name().to_str().is_some_and(|n| names.iter().any(|m| m.eq_ignore_ascii_case(n))) {
                found.push(e.path());
            }
        }
    }
    found.sort();
    found
}

/// The first folder that has all of these files.
fn together(found: &[PathBuf], names: &[&str]) -> Option<PathBuf> {
    let folders = found.iter().filter_map(|p| p.parent());
    folders.into_iter().find(|f| names.iter().all(|n| f.join(n).is_file())).map(Path::to_path_buf)
}

const PROGRAM: &str = "EBOOT.elf";
const SDATA: [&str; 2] = ["script.bhd.sdat.unedat", "script.bdt.sdat.unedat"];

/// Writes one file with the disc image and what belongs to it.
pub fn write_pack(
    disc: &Path,
    found: &Decrypted,
    update: &Update,
    to: &Path,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    let mut files = vec![(PROGRAM, found.executable(check_disc(disc)?)?)];
    files.extend(found.sdata.iter().map(|(name, source)| (name.as_str(), source)));
    let of_update = [(PROGRAM, &update.executable)].into_iter().chain(update.files.iter().map(|f| (&*f.0, &f.1)));
    let named: Vec<(String, &Source)> =
        of_update.map(|(name, source)| (format!("{UPDATE_FOLDER}/{name}"), source)).collect();
    files.extend(named.iter().map(|(name, source)| (name.as_str(), *source)));
    pack::write(disc, &files, to, progress)
}
/// What is behind a disc image, if there is anything.
fn check_pack(path: &Path) -> Result<Decrypted, String> {
    let not = "This is a disc image without the decrypted files, or a copy of one that was cut off.";
    let files = pack::open(path)?.ok_or(not)?.files;
    let find = |name: &str| files.iter().find(|f| f.0 == name).cloned().ok_or(not);
    let program = find(PROGRAM)?.1;
    let version = program.read().ok().and_then(|p| version_of(&mut &p[..])).ok_or(not)?;
    Ok(Decrypted { executables: vec![(version, program)], sdata: vec![find(SDATA[0])?, find(SDATA[1])?] })
}
fn version_of(program: &mut dyn Read) -> Option<Version> {
    match iso::hash(program).ok()?.as_str() {
        USA_PROGRAM => Some(Version::Usa),
        EUROPE_PROGRAM => Some(Version::Europe),
        _ => None,
    }
}

/// `folder` can also be a disc image that has the files behind it.
pub fn check_decrypted(folder: &Path) -> Result<Decrypted, String> {
    if folder.is_file() {
        return check_pack(folder);
    }
    if !folder.is_dir() {
        return Err("There is no such folder.".into());
    }
    let found = search(folder, &[PROGRAM, SDATA[0]]);
    let mut executables: Vec<(Version, Source)> = Vec::new();
    let mut other = false;
    for p in found.iter().filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("elf"))) {
        let Some(version) = std::fs::File::open(p).ok().and_then(|mut f| version_of(&mut f)) else {
            other = true;
            continue;
        };
        if executables.iter().all(|e| e.0 != version) {
            executables.push((version, Source::File(p.clone())));
        }
    }
    if executables.is_empty() {
        return Err(if other {
            "EBOOT.elf is not the program of the game (BLUS31194 or BLES01898), or it is damaged."
        } else {
            "EBOOT.elf is missing: the disc's EBOOT.BIN, decrypted."
        }
        .into());
    }
    let sdata = together(&found, &SDATA)
        .ok_or("script.bhd.sdat.unedat and script.bdt.sdat.unedat are missing: two files of the disc, decrypted.")?;
    let sdata = SDATA.map(|n| (n.to_string(), Source::File(sdata.join(n)))).into();
    Ok(Decrypted { executables, sdata })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_missing() {
        let top = std::env::temp_dir().join(format!("mech-files-{}", std::process::id()));
        let deep = top.join("a/b");
        std::fs::create_dir_all(&deep).unwrap();
        assert!(check_decrypted(&top).unwrap_err().contains("EBOOT.elf is missing"));
        std::fs::write(deep.join("eboot.ELF"), b"something else").unwrap();
        assert!(check_decrypted(&top).unwrap_err().contains("is not the program"));
        std::fs::write(deep.join("one.sdat"), b"").unwrap();
        let found = search(&top, &["one.sdat"]);
        assert_eq!(found, [deep.join("one.sdat")]);
        let of = |v| Decrypted { executables: vec![(v, Source::File(deep.join("eboot.ELF")))], sdata: Vec::new() };
        assert!(of(Version::Europe).executable(Version::Europe).is_ok());
        assert!(of(Version::Europe).executable(Version::Usa).unwrap_err().contains("BLES01898) than"));
        // One of two is not enough.
        assert_eq!(together(&found, &["one.sdat", "two.sdat"]), None);
        assert_eq!(together(&found, &["one.sdat"]), Some(deep.clone()));
        assert!(check_disc(&deep.join("one.sdat")).unwrap_err().contains("not a PlayStation 3"));
        assert!(check_disc(&top).is_err());
        assert!(check_decrypted(&deep.join("eboot.ELF")).unwrap_err().contains("without the decrypted files"));
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn an_update_has_to_be_the_publishers() {
        let top = std::env::temp_dir().join(format!("mech-update-{}", std::process::id()));
        let folder = top.join(UPDATE_FOLDER).join("BLUS31194");
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(find_update(&top, Version::Usa), None);
        for name in UPDATE {
            std::fs::write(folder.join(name), b"something else").unwrap();
        }
        assert_eq!(find_update(&top, Version::Usa), None);
        assert_eq!(find_update(&folder.join("patch.bnd"), Version::Usa), None);
        std::fs::remove_dir_all(&top).unwrap();
    }
}
