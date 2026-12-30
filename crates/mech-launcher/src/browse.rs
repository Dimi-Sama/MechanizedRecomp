//! Chooses a file or a folder with a few buttons. The dialogs of the system need a mouse, and there are none in Steam's
//! gaming mode.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Want {
    Disc,
    Folder,
    /// A zip with saves.
    Saves,
    /// The package of the game's update.
    Package,
}
#[derive(Clone, PartialEq, Debug)]
pub enum Entry {
    /// The folder that is shown is the one.
    Here,
    Up,
    Folder(PathBuf),
    File(PathBuf),
}

pub struct Browser {
    pub want: Want,
    /// `None` shows the places to begin at, like drives.
    pub folder: Option<PathBuf>,
    pub entries: Vec<Entry>,
    pub at: usize,
}

/// Where files can be: the user's folder, and drives or memory cards.
fn places() -> Vec<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let mut all: Vec<PathBuf> = home.into_iter().collect();
    if cfg!(windows) {
        all.extend((b'A'..=b'Z').map(|d| PathBuf::from(format!("{}:\\", d as char))));
    } else {
        // A card is in one of these, or in a folder with the user's name in it.
        for top in ["/run/media", "/media", "/mnt"] {
            for f in inside(Path::new(top)).0 {
                let deeper = inside(&f).0;
                all.push(f);
                all.extend(deeper);
            }
        }
        all.push("/".into());
    }
    all.retain(|p| p.is_dir());
    all
}

/// Folders and files in a folder, by name. Hidden ones are left out.
fn inside(folder: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let hidden = |p: &PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(['.', '$']));
    let mut all: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).collect();
    all.retain(|p| !hidden(p));
    all.sort_by_cached_key(|p| p.to_string_lossy().to_lowercase());
    all.into_iter().partition(|p| p.is_dir())
}

impl Browser {
    /// Begins at what is chosen now, if it is still there.
    pub fn open(want: Want, now: &Path) -> Browser {
        let mut b = Browser { want, folder: None, entries: Vec::new(), at: 0 };
        let start = now.ancestors().skip((want != Want::Folder) as usize).find(|p| p.is_absolute() && p.is_dir());
        b.go(start.map(Path::to_path_buf), Some(now));
        b
    }

    /// Shows a folder, with the cursor on `on` if that is in it.
    fn go(&mut self, folder: Option<PathBuf>, on: Option<&Path>) {
        self.entries = match &folder {
            None => places().into_iter().map(Entry::Folder).collect(),
            Some(f) => {
                let (folders, files) = inside(f);
                let end = match self.want {
                    Want::Saves => "zip",
                    Want::Package => "pkg",
                    Want::Disc | Want::Folder => "iso",
                };
                let fits = |p: &PathBuf| p.extension().is_some_and(|e| e.eq_ignore_ascii_case(end));
                let first = if self.want == Want::Folder { vec![Entry::Here, Entry::Up] } else { vec![Entry::Up] };
                let files = files.into_iter().filter(|p| self.want != Want::Folder && fits(p)).map(Entry::File);
                first.into_iter().chain(files).chain(folders.into_iter().map(Entry::Folder)).collect()
            }
        };
        let is = |e: &Entry| matches!(e, Entry::Folder(p) | Entry::File(p) if Some(&**p) == on);
        self.at = self.entries.iter().position(is).unwrap_or(0);
        self.folder = folder;
    }

    pub fn step(&mut self, by: isize) {
        self.at = self.at.saturating_add_signed(by).min(self.entries.len().saturating_sub(1));
    }

    pub fn up(&mut self) {
        if let Some(f) = self.folder.take() {
            self.go(f.parent().map(Path::to_path_buf), Some(&f));
        }
    }

    /// Opens what the cursor is on, or returns it if it is what is wanted.
    pub fn take(&mut self) -> Option<PathBuf> {
        match self.entries.get(self.at)?.clone() {
            Entry::Here => return self.folder.clone(),
            Entry::File(p) => return Some(p),
            Entry::Up => self.up(),
            Entry::Folder(p) => self.go(Some(p), None),
        }
        None
    }

    /// Goes into the folder below the cursor, but chooses nothing.
    pub fn enter(&mut self) {
        if let Some(Entry::Folder(p)) = self.entries.get(self.at) {
            self.go(Some(p.clone()), None);
        }
    }

    pub fn name(&self, e: &Entry) -> String {
        let last = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
        match e {
            Entry::Here => "Use this folder".into(),
            Entry::Up => "..".into(),
            // Places are told apart by their whole path.
            Entry::Folder(p) if self.folder.is_none() => p.display().to_string(),
            Entry::Folder(p) | Entry::File(p) => last(p).unwrap_or_else(|| p.display().to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_disc_and_a_folder() {
        let top = std::env::temp_dir().join(format!("mech-browse-{}", std::process::id()));
        for f in ["b/deep", "A", ".hidden"] {
            std::fs::create_dir_all(top.join(f)).unwrap();
        }
        for f in ["b/game.ISO", "b/notes.txt"] {
            std::fs::write(top.join(f), b"").unwrap();
        }
        let mut b = Browser::open(Want::Disc, &top.join("gone.iso"));
        assert_eq!(b.folder.as_deref(), Some(&*top));
        assert_eq!(b.entries, [Entry::Up, Entry::Folder(top.join("A")), Entry::Folder(top.join("b"))]);
        b.step(9);
        assert_eq!((b.at, b.take()), (2, None));
        // Only what can be a disc, and before the folders.
        assert_eq!(b.entries, [Entry::Up, Entry::File(top.join("b/game.ISO")), Entry::Folder(top.join("b/deep"))]);
        b.step(1);
        assert_eq!(b.name(&b.entries[1]), "game.ISO");
        assert_eq!(b.take(), Some(top.join("b/game.ISO")));
        // Back up, the cursor is on where one came from.
        b.up();
        assert_eq!(b.entries[b.at], Entry::Folder(top.join("b")));

        let mut b = Browser::open(Want::Folder, &top.join("b"));
        assert_eq!(b.entries, [Entry::Here, Entry::Up, Entry::Folder(top.join("b/deep"))]);
        assert_eq!(b.take(), Some(top.join("b")));
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn begins_at_the_places_without_a_choice() {
        let mut b = Browser::open(Want::Disc, Path::new(""));
        assert_eq!(b.folder, None);
        assert!(!b.entries.is_empty());
        b.up();
        assert_eq!(b.folder, None);
        // From the top of a drive it goes back to them.
        b.go(Some(std::env::temp_dir().ancestors().last().unwrap().into()), None);
        b.up();
        assert_eq!(b.folder, None);
    }
}
