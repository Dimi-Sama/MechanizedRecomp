//! What the user brings: the disc image, and a folder with the files of it and of the firmware that they decrypted.

use mech_disc::{Disc, sfo};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The versions of the game. Each has its own program; the other decrypted files are the same.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Version {
    Usa,
    Europe,
}
impl Version {
    pub fn name(self) -> &'static str {
        match self {
            Version::Usa => "USA version, BLUS31194",
            Version::Europe => "European version, BLES01898",
        }
    }
}
const USA_PROGRAM: &str = "58242fdddb81afdc4ef5ad29cd29efbb4b2886a4dabeba4c456ce02ad3c57b3d";
const EUROPE_PROGRAM: &str = "b58e130f78cd2a6fdc8a26a148a4117b7e753afd3af9885e335a20c3f1632bad";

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

/// Where the codec for the game's sound can be, from the folder with the modules.
const CODEC: [&str; 2] = ["flashMP3.pic", "dev_flash/sys/external/flashMP3.pic"];

#[derive(Debug, Clone, PartialEq)]
pub struct Decrypted {
    /// One of each version at most, and one at least.
    executables: Vec<(Version, PathBuf)>,
    pub firmware: PathBuf,
    pub sdata: PathBuf,
}
impl Decrypted {
    pub fn executable(&self, disc: Version) -> Result<&Path, String> {
        let found = self.executables.iter().find(|e| e.0 == disc);
        found.map(|e| &*e.1).ok_or_else(|| {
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

pub fn check_decrypted(folder: &Path) -> Result<Decrypted, String> {
    const FIRMWARE: [&str; 2] = ["libsre.prx", "libspurs_jq.prx"];
    const SDATA: [&str; 2] = ["script.bhd.sdat.unedat", "script.bdt.sdat.unedat"];
    if !folder.is_dir() {
        return Err("There is no such folder.".into());
    }
    let found = search(folder, &["EBOOT.elf", FIRMWARE[0], SDATA[0]]);
    let mut executables: Vec<(Version, PathBuf)> = Vec::new();
    let mut other = false;
    for p in found.iter().filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("elf"))) {
        let hash = std::fs::File::open(p).ok().and_then(|mut f| mech_disc::iso::hash(&mut f).ok());
        let version = match hash.as_deref() {
            Some(USA_PROGRAM) => Version::Usa,
            Some(EUROPE_PROGRAM) => Version::Europe,
            _ => {
                other = true;
                continue;
            }
        };
        if executables.iter().all(|e| e.0 != version) {
            executables.push((version, p.clone()));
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
    let firmware = together(&found, &FIRMWARE)
        .ok_or("libsre.prx and libspurs_jq.prx are missing: two modules of the firmware, decrypted.")?;
    // The game goes on without this one, but with no sound at all.
    if !CODEC.iter().any(|f| firmware.join(f).is_file()) {
        return Err("flashMP3.pic is missing: a file of the firmware, for sound. Put it beside libsre.prx.".into());
    }
    let sdata = together(&found, &SDATA)
        .ok_or("script.bhd.sdat.unedat and script.bdt.sdat.unedat are missing: two files of the disc, decrypted.")?;
    Ok(Decrypted { executables, firmware, sdata })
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
        std::fs::write(deep.join("libsre.prx"), b"").unwrap();
        let found = search(&top, &["libsre.prx"]);
        assert_eq!(found, [deep.join("libsre.prx")]);
        let of =
            |v| Decrypted { executables: vec![(v, deep.join("eboot.ELF"))], firmware: top.clone(), sdata: top.clone() };
        assert!(of(Version::Europe).executable(Version::Europe).is_ok());
        assert!(of(Version::Europe).executable(Version::Usa).unwrap_err().contains("BLES01898) than"));
        // One of two is not enough.
        assert_eq!(together(&found, &["libsre.prx", "libspurs_jq.prx"]), None);
        assert_eq!(together(&found, &["libsre.prx"]), Some(deep.clone()));
        assert!(check_disc(&deep.join("libsre.prx")).unwrap_err().contains("not a PlayStation 3"));
        assert!(check_disc(&top).is_err());
        std::fs::remove_dir_all(&top).unwrap();
    }
}
