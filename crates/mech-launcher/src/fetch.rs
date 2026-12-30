//! Gets RPCS3 for a player who has none: one build from its project's own page, known by its checksum. It is only used to
//! decrypt the files, and removed afterwards. Nothing is downloaded unless the player asks for it.

use crate::decrypt::{self, Rpcs3};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

struct Build {
    address: &'static str,
    bytes: u64,
    sha256: &'static str,
}
/// Always the same build, which was tried with this program. The project keeps old ones.
const BUILD: Build = if cfg!(windows) {
    Build {
        address: "https://github.com/RPCS3/rpcs3-binaries-win/releases/download/build-f39f667171d8d7b75b632df7bba0dd644ed5ad7b/rpcs3-v0.0.44-20795-f39f6671_win64_msvc.7z",
        bytes: 36_663_260,
        sha256: "0292d717ef7aa414dfb8a467e6db773c509a6fe18fe607a9457860e7d0558e15",
    }
} else {
    Build {
        address: "https://github.com/RPCS3/rpcs3-binaries-linux/releases/download/build-d9d454d8729123b41ebe0115932b9f1fab88e6e1/rpcs3-v0.0.44-20797-d9d454d8_linux64.AppImage",
        bytes: 84_043_903,
        sha256: "9f7b647f20b3bd6ff675021ce8f4c17e73246dcbd1874aa5613a7ee194a5838d",
    }
};
#[cfg(test)]
pub const MEGABYTES: u64 = BUILD.bytes / 1_000_000;

/// Downloads RPCS3, lets it decrypt the files, and removes it again. Returns the folder with the files.
pub fn make(disc: &Path, data: &Path, progress: &dyn Fn(f32)) -> Result<PathBuf, String> {
    with(data, progress, |rpcs3| decrypt::make(rpcs3, disc, data))
}
/// Downloads RPCS3 for some work, and removes it again.
pub fn with<T>(
    data: &Path,
    progress: &dyn Fn(f32),
    work: impl FnOnce(&Rpcs3) -> Result<T, String>,
) -> Result<T, String> {
    let folder = data.join(format!("rpcs3-{}", std::process::id()));
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let made = get(&folder, progress).and_then(|rpcs3| work(&rpcs3));
    // Only the download and what it wrote itself are in there.
    let _ = std::fs::remove_dir_all(&folder);
    made
}

fn get(folder: &Path, progress: &dyn Fn(f32)) -> Result<Rpcs3, String> {
    let file = folder.join(if cfg!(windows) { "rpcs3.7z" } else { "rpcs3.AppImage" });
    download(BUILD.address, BUILD.bytes, &file, progress).map_err(|why| {
        format!("RPCS3 could not be downloaded. {why} Get it from rpcs3.net, and choose its folder under \"Choose a folder\".")
    })?;
    if !is(&file, BUILD.sha256)? {
        return Err("What was downloaded is not the RPCS3 that was expected, so it was not started.".into());
    }
    #[cfg(windows)]
    {
        sevenz_rust2::decompress_file(&file, folder).map_err(|e| format!("Unpacking RPCS3: {e}"))?;
        let _ = std::fs::remove_file(&file);
    }
    Ok(decrypt::in_folder(folder).ok_or("RPCS3 is not in the archive that was downloaded.")?.alone(folder))
}

/// The system's own curl, which Windows 10 and nearly every Linux have. It says nothing, and only uses safe connections.
pub fn curl() -> Command {
    let own = std::env::var_os("SystemRoot").map(|r| Path::new(&r).join("System32/curl.exe"));
    let curl = own.filter(|p| cfg!(windows) && p.is_file()).unwrap_or_else(|| "curl".into());
    let mut c = Command::new(curl);
    c.args(["--fail", "--location", "--silent", "--proto", "=https", "--proto-redir", "=https"]);
    c.args(["--connect-timeout", "20", "--speed-limit", "1000", "--speed-time", "30", "--retry", "2"]);
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window beside the launcher.
        c.creation_flags(0x0800_0000);
    }
    c
}

/// Gets a file of a known size.
pub fn download(address: &str, bytes: u64, file: &Path, progress: &dyn Fn(f32)) -> Result<(), String> {
    download_from(&mut curl(), address, bytes, file, progress)
}
/// The same, with a [`curl`] that was told more.
pub fn download_from(
    c: &mut Command,
    address: &str,
    bytes: u64,
    file: &Path,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    c.arg("--max-filesize").arg(bytes.to_string()).arg("--output").arg(file).arg(address);
    let mut child = c.spawn().map_err(|e| format!("curl: {e}."))?;
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(_)) => return Err("Is there a connection?".into()),
            Ok(None) => {
                let here = std::fs::metadata(file).map_or(0, |m| m.len());
                progress((here as f32 / bytes as f32).min(0.99));
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(format!("curl: {e}")),
        }
    }
}

/// Whether a file has this checksum.
pub fn is(file: &Path, sha256: &str) -> Result<bool, String> {
    let wrong = |e: std::io::Error| format!("{}: {e}", file.display());
    let mut f = std::fs::File::open(file).map_err(wrong)?;
    let (mut sum, mut part) = (Sha256::new(), vec![0; 1 << 20]);
    loop {
        match f.read(&mut part).map_err(wrong)? {
            0 => break,
            n => sum.update(&part[..n]),
        }
    }
    let sum: String = sum.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(sum == sha256)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_expected_file_is_taken() {
        let file = std::env::temp_dir().join(format!("mech-fetch-{}", std::process::id()));
        std::fs::write(&file, b"abc").unwrap();
        let sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(is(&file, sha256), Ok(true));
        assert_eq!(is(&file, BUILD.sha256), Ok(false));
        std::fs::remove_file(&file).unwrap();
    }

    /// `MECH_ISO=game.iso cargo test -p mech-launcher downloads -- --ignored`
    #[test]
    #[ignore = "downloads RPCS3 and needs a disc image"]
    fn downloads_and_decrypts() {
        let disc = PathBuf::from(std::env::var_os("MECH_ISO").expect("MECH_ISO is a disc image"));
        // RPCS3 does not run from the folder for temporary files.
        let here = std::env::current_exe().unwrap();
        let data = here.with_file_name(format!("mech-fetched-{}", std::process::id()));
        let made = make(&disc, &data, &|_| {});
        let left = std::fs::read_dir(&data).unwrap().count();
        let good = made.and_then(|m| crate::files::check_decrypted(&m).map(drop));
        std::fs::remove_dir_all(&data).unwrap();
        assert_eq!((good, left), (Ok(()), 1), "and nothing of RPCS3 stays");
    }
}
