//! The publisher's last update of the game, which the game needs here: other players have it too. It is a package that only RPCS3 can open, so that one unpacks and decrypts it,
//! as a copy in a folder of its own: the player's own RPCS3 gets no game from here.
//!
//! The package is the player's own file, or comes from Sony's public server, from where the console gets it. Either way it has to
//! be the one that is known here.

use crate::decrypt::{self, Rpcs3};
use crate::fetch;
use crate::files::{UPDATE_FOLDER, Update, Version, find_update};
use std::path::Path;

struct Package {
    address: &'static str,
    bytes: u64,
    sha256: &'static str,
}
fn package(version: Version) -> Package {
    match version {
        Version::Usa => Package {
            address: "http://b0.ww.np.dl.playstation.net/tppkg/np/BLUS31194/BLUS31194_T1/f715ab00b64011e8/UP0700-BLUS31194_00-ACVDDGPATCH00102-A0102-V0100-PE.pkg",
            bytes: 36_605_104,
            sha256: "c2cd02b514ce5c037607a25c96d5d241ca1cbccf89cbdf936e6ea161921ce19f",
        },
        Version::Europe => Package {
            address: "http://b0.ww.np.dl.playstation.net/tppkg/np/BLES01898/BLES01898_T0/38dfe8432adb46e1/EP0700-BLES01898_00-ACVDDGPATCH00101-A0101-V0100-PE.pkg",
            bytes: 36_740_752,
            sha256: "dd69179096f33eae89686ce30c48fe9345b3eba631673b215b0b32973706e0fa",
        },
    }
}

/// Where the update of this disc is, if the player has it: behind the disc image, or in the data folder.
pub fn find(disc: &Path, data: &Path, version: Version) -> Option<Update> {
    Some(disc)
        .filter(|d| mech_disc::pack::is(d))
        .and_then(|d| find_update(d, version))
        .or_else(|| find_update(data, version))
}

/// Gets the package from Sony, or takes the player's, and lets RPCS3 unpack it. Without `rpcs3` that is downloaded too.
pub fn make(
    own: Option<&Path>,
    rpcs3: Option<Rpcs3>,
    version: Version,
    data: &Path,
    progress: &dyn Fn(f32),
) -> Result<Update, String> {
    let work = data.join(format!("update-{}", std::process::id()));
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let made = make_in(&work, own, rpcs3, version, data, progress);
    // Only copies, and what was downloaded.
    let _ = std::fs::remove_dir_all(&work);
    made?;
    find_update(data, version).ok_or("RPCS3 did not unpack the update as expected.".into())
}

fn make_in(
    work: &Path,
    own: Option<&Path>,
    rpcs3: Option<Rpcs3>,
    version: Version,
    data: &Path,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    let wanted = package(version);
    let file = work.join("update.pkg");
    match own {
        Some(p) => {
            check(p, version)?;
            std::fs::copy(p, &file).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        None => {
            // Sony's server has no safe connections under this name. The checksum tells whether it is the right file.
            fetch::download_from(
                fetch::curl().args(["--proto", "=http"]),
                wanted.address,
                wanted.bytes,
                &file,
                progress,
            )
            .map_err(|why| {
                format!("The update could not be downloaded from Sony. {why} You can also choose your own .pkg file.")
            })?;
            if !fetch::is(&file, wanted.sha256)? {
                return Err(
                    "What Sony's server sent is not the update that was expected. Choose your own .pkg file.".into()
                );
            }
        }
    }
    let unpack = |rpcs3: &Rpcs3| decrypt::unpack(rpcs3, &work.join("rpcs3"), &file, version, &data.join(UPDATE_FOLDER));
    // The Flatpak only ever writes to its own folder. And older ones, like 0.0.40, unpack nothing without a window.
    let done = rpcs3.filter(|r| !r.is_flatpak()).map(|r| unpack(&r));
    match done {
        Some(Ok(())) => Ok(()),
        _ => fetch::with(data, progress, unpack),
    }
}

/// Reasons are sentences for the player.
fn check(file: &Path, version: Version) -> Result<(), String> {
    if fetch::is(file, package(version).sha256)? {
        return Ok(());
    }
    let other = if version == Version::Usa { Version::Europe } else { Version::Usa };
    let number = if version == Version::Usa { "1.02" } else { "1.01" };
    Err(match fetch::is(file, package(other).sha256)? {
        true => format!("This update is for the {}, and your disc is the {}.", other.name(), version.name()),
        false => format!("This is not the game's last update. For your disc it is {number}: {}", name(version)),
    })
}
/// What Sony calls the file.
pub fn name(version: Version) -> &'static str {
    package(version).address.rsplit('/').next().unwrap_or_default()
}

pub fn is_package(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pkg"))
}

/// For the command line: unpacks the player's package, or gets the one of Sony, unless that was done before.
pub fn prepare(own: Option<&Path>, files: &Path, version: Version, disc: &Path, data: &Path) -> Result<(), String> {
    if find(disc, data, version).is_some() {
        return Ok(());
    }
    let rpcs3 = decrypt::in_folder(files).or_else(decrypt::find);
    make(own, rpcs3, version, data, &|_| {}).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn another_file_is_not_taken() {
        let top = std::env::temp_dir().join(format!("mech-package-{}", std::process::id()));
        std::fs::create_dir_all(&top).unwrap();
        let file = top.join("a.PKG");
        std::fs::write(&file, b"no package").unwrap();
        assert!(is_package(&file));
        let why = make(Some(&file), None, Version::Europe, &top, &|_| {}).unwrap_err();
        assert!(why.contains("1.01") && why.contains("EP0700"), "{why}");
        // Nothing stays.
        assert_eq!(std::fs::read_dir(&top).unwrap().count(), 1);
        std::fs::remove_dir_all(&top).unwrap();
    }

    /// `MECH_RPCS3=<folder> cargo test -p mech-launcher gets_the_update -- --ignored`. Without the folder, RPCS3 is downloaded too.
    #[test]
    #[ignore = "downloads the updates from Sony"]
    fn gets_the_update() {
        let rpcs3 = std::env::var_os("MECH_RPCS3").map(|p| decrypt::in_folder(&PathBuf::from(p)).expect("RPCS3"));
        // RPCS3 does not run from the folder for temporary files.
        let data = std::env::current_exe().unwrap().with_file_name(format!("mech-updated-{}", std::process::id()));
        for version in [Version::Usa, Version::Europe] {
            let made = make(None, rpcs3.clone(), version, &data, &|_| {}).map(|u| u.number);
            assert_eq!(made, Ok(if version == Version::Usa { "1.02" } else { "1.01" }));
        }
        let left = std::fs::read_dir(&data).unwrap().count();
        std::fs::remove_dir_all(&data).unwrap();
        assert_eq!(left, 1, "nothing of RPCS3 stays");
    }
}
