//! Files as the guest sees them: the disc image read in place, and a folder for everything that is written.

use anyhow::Result;
use mech_disc::{Disc, iso::Entry};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub struct Files {
    pub image: PathBuf,
    pub disc: Disc,
    /// Holds `dev_hdd0` and `dev_hdd1`.
    pub data: PathBuf,
    /// Holds `dev_flash` with the few firmware files that programs open themselves.
    pub firmware: PathBuf,
    /// Decrypted copies of the disc's SDATA files, made by the user.
    pub sdata: PathBuf,
}
static FILES: OnceLock<Files> = OnceLock::new();

pub fn init(image: &Path, data: &Path, firmware: &Path, sdata: &Path) -> Result<()> {
    for d in ["dev_hdd0/game", "dev_hdd1"] {
        std::fs::create_dir_all(data.join(d))?;
    }
    let f = Files {
        image: image.into(),
        disc: Disc::open(image)?,
        data: data.into(),
        firmware: firmware.into(),
        sdata: sdata.into(),
    };
    assert!(FILES.set(f).is_ok());
    Ok(())
}
/// The console keeps what belongs to each of its users in a folder with an 8-digit number. The program is always told
/// about the first one, and gets the folder of the one who plays.
const HOME: [&str; 3] = ["dev_hdd0", "home", "00000001"];
fn with_user(parts: &[&str], user: u32) -> Vec<String> {
    let mut all: Vec<String> = parts.iter().map(|p| p.to_string()).collect();
    if parts.starts_with(&HOME) {
        all[2] = format!("{:08}", user.max(1));
    }
    all
}

pub fn files() -> &'static Files {
    FILES.get().unwrap()
}

/// Where a guest path leads.
#[derive(Debug, Clone)]
pub enum Place {
    /// Path on the disc, starting with `/`.
    Disc(String),
    Host(PathBuf),
    /// A firmware file: read-only.
    Flash(PathBuf),
}

pub fn resolve(path: &str) -> Option<Place> {
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            // Would mean something else to a Windows path.
            p if p.contains(['\\', ':']) => return None,
            p => parts.push(p),
        }
    }
    let rest = |n: usize| parts[n..].iter().map(|p| format!("/{p}")).collect::<String>();
    match *parts.first()? {
        "dev_bdvd" => Some(Place::Disc(rest(1))),
        "app_home" => Some(Place::Disc("/PS3_GAME/USRDIR".to_string() + &rest(1))),
        "dev_flash" => Some(Place::Flash(flash(&files().firmware, &parts))),
        "dev_hdd0" | "dev_hdd1" => {
            let parts = with_user(&parts, crate::options().user);
            Some(Place::Host(parts.iter().fold(files().data.clone(), |p, x| p.join(x))))
        }
        _ => None,
    }
}

/// A firmware file is where the console has it, or beside the modules.
fn flash(firmware: &Path, parts: &[&str]) -> PathBuf {
    let whole = parts.iter().fold(firmware.to_path_buf(), |p, x| p.join(x));
    let beside = firmware.join(parts[parts.len() - 1]);
    if whole.exists() {
        return whole;
    }
    if !beside.is_file() {
        eprintln!("note: the program looks for a firmware file that is not there: /{}", parts.join("/"));
    }
    beside
}

/// Disc names are upper case; the program asks for them in any case.
pub fn on_disc(path: &str) -> Option<&'static Entry> {
    files().disc.entries.iter().find(|e| e.path.eq_ignore_ascii_case(path))
}
/// Names directly inside a disc folder with whether each is a folder, or `None` if there is no such folder.
pub fn disc_folder(path: &str) -> Option<Vec<(String, bool)>> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for e in &files().disc.entries {
        let Some(start) = e.path.get(..path.len()) else { continue };
        let Some(rest) = e.path[path.len()..].strip_prefix('/').filter(|_| start.eq_ignore_ascii_case(path)) else {
            continue;
        };
        let name = rest.split('/').next().unwrap();
        if !out.iter().any(|o| o.0 == name) {
            out.push((name.into(), rest.contains('/')));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// An open file. Disc files keep their own position over the extents.
pub enum Handle {
    Disc { file: File, extents: Vec<(u64, u64)>, size: u64, at: u64 },
    Host(File),
}
impl Handle {
    pub fn disc(e: &Entry) -> io::Result<Handle> {
        let extents = e.extents.iter().map(|x| (x.sector as u64 * 2048, x.bytes as u64)).collect();
        Ok(Handle::Disc { file: File::open(&files().image)?, extents, size: e.size, at: 0 })
    }
    pub fn host(path: &Path, options: &OpenOptions) -> io::Result<Handle> {
        options.open(path).map(Handle::Host)
    }
    pub fn size(&self) -> io::Result<u64> {
        match self {
            Handle::Disc { size, .. } => Ok(*size),
            Handle::Host(f) => Ok(f.metadata()?.len()),
        }
    }
    /// Reads until the buffer is full or the file ends.
    pub fn read(&mut self, mut out: &mut [u8]) -> io::Result<usize> {
        let mut total = 0;
        match self {
            Handle::Host(f) => {
                while total < out.len() {
                    match f.read(&mut out[total..])? {
                        0 => break,
                        n => total += n,
                    }
                }
            }
            Handle::Disc { file, extents, at, .. } => {
                let mut start = 0;
                for (position, length) in extents.iter() {
                    if *at < start + length && !out.is_empty() {
                        let skip = *at - start;
                        let n = ((length - skip) as usize).min(out.len());
                        file.seek(SeekFrom::Start(position + skip))?;
                        file.read_exact(&mut out[..n])?;
                        out = &mut std::mem::take(&mut out)[n..];
                        *at += n as u64;
                        total += n;
                    }
                    start += length;
                }
            }
        }
        Ok(total)
    }
    pub fn write(&mut self, d: &[u8]) -> io::Result<()> {
        match self {
            Handle::Host(f) => f.write_all(d),
            Handle::Disc { .. } => Err(io::ErrorKind::ReadOnlyFilesystem.into()),
        }
    }
    pub fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match self {
            Handle::Host(f) => f.seek(to),
            Handle::Disc { size, at, .. } => {
                let v = match to {
                    SeekFrom::Start(n) => n as i64,
                    SeekFrom::Current(n) => *at as i64 + n,
                    SeekFrom::End(n) => *size as i64 + n,
                };
                *at = u64::try_from(v).map_err(|_| io::ErrorKind::InvalidInput)?;
                Ok(*at)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_user_has_a_folder() {
        let of = |path: &str, user| with_user(&path.split('/').collect::<Vec<_>>(), user).join("/");
        assert_eq!(of("dev_hdd0/home/00000001/savedata/A", 3), "dev_hdd0/home/00000003/savedata/A");
        // Nothing chosen is the first one, where saves were before there was a choice.
        assert_eq!(of("dev_hdd0/home/00000001", 0), "dev_hdd0/home/00000001");
        assert_eq!(of("dev_hdd0/game/00000001", 3), "dev_hdd0/game/00000001");
        assert_eq!(of("dev_hdd0/home", 3), "dev_hdd0/home");
    }
}
