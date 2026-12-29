//! Makes the one file that the PS5 version needs, which the player copies to the console.

use crate::files::{Decrypted, Version, check_decrypted, check_disc, write_pack};
use crate::{decrypt, profiles};
use mech_disc::pack;
use std::path::{Path, PathBuf};

/// Where the decrypted files are: behind the disc image itself, or in the folder that was chosen.
pub fn decrypted<'a>(disc: &'a Path, files: &'a Path) -> &'a Path {
    if pack::is(disc) { disc } else { files }
}

/// The decrypted files that are there already, or that the player's RPCS3 makes now.
fn find(disc: &Path, files: &Path, data: &Path, version: Version) -> Result<Decrypted, String> {
    let own = decrypt::folder(data);
    for place in [files, &own] {
        if let Some(found) = check_decrypted(place).ok().filter(|f| f.executable(version).is_ok()) {
            return Ok(found);
        }
    }
    let rpcs3 = decrypt::in_folder(files).or_else(decrypt::find);
    let rpcs3 = rpcs3.ok_or("RPCS3 was not found. Go to Decrypted files on the first page, which can download it.")?;
    check_decrypted(&decrypt::make(&rpcs3, disc, data)?)
}

/// Returns the file. It is made beside the disc image, or in the folder "shared" if nothing can be written there.
pub fn make(disc: &Path, files: &Path, data: &Path, progress: &dyn Fn(f32)) -> Result<PathBuf, String> {
    let version = check_disc(disc)?;
    if pack::is(disc) {
        check_decrypted(disc)?;
        return Ok(disc.into());
    }
    let found = find(disc, files, data, version)?;
    let id = if version == Version::Usa { "BLUS31194" } else { "BLES01898" };
    let shared = profiles::shared(data);
    let beside = disc.parent().filter(|p| can_write(p));
    let to = match beside {
        Some(p) => p,
        None => {
            std::fs::create_dir_all(&shared).map_err(|e| format!("{}: {e}", shared.display()))?;
            &shared
        }
    };
    let to = to.join(format!("MechanizedRecomp-PS5-{id}.iso"));
    write_pack(disc, &found, &to, progress)?;
    Ok(to)
}
fn can_write(folder: &Path) -> bool {
    let test = folder.join(format!("mechanizedrecomp-{}.tmp", std::process::id()));
    std::fs::write(&test, b"").and_then(|()| std::fs::remove_file(&test)).is_ok()
}
