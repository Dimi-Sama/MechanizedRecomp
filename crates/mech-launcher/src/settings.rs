//! `settings.toml` in the data folder. Other programs, like RecompLauncher, and people edit it too, so each line is read by
//! itself, and one that makes no sense only loses its own value.

use std::path::{Path, PathBuf};
use toml::Value;

pub const RATES: [u32; 4] = [30, 60, 90, 120];

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub disc: PathBuf,
    pub files: PathBuf,
    pub rate: u32,
    pub fullscreen: bool,
    pub volume: u32,
    pub gpu: String,
}
impl Default for Settings {
    fn default() -> Settings {
        let none = PathBuf::new;
        Settings { disc: none(), files: none(), rate: 30, fullscreen: false, volume: 100, gpu: String::new() }
    }
}

impl Settings {
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
            let Some((key, raw)) = line.split_once('=') else { continue };
            let value = line.parse::<toml::Table>().ok().and_then(|t| t.into_iter().next()).map(|(_, v)| v);
            // A path of Windows in quotes, where every \ should have been two.
            let value = value.unwrap_or_else(|| Value::String(raw.trim().trim_matches('"').into()));
            let number = value.as_integer().and_then(|n| u32::try_from(n).ok());
            match (key.trim(), value.as_str()) {
                ("disc", Some(v)) => s.disc = v.into(),
                ("files", Some(v)) => s.files = v.into(),
                ("gpu", Some(v)) => s.gpu = v.into(),
                ("rate", _) => s.rate = number.filter(|n| (30..=1000).contains(n)).unwrap_or(s.rate),
                ("volume", _) => s.volume = number.map_or(s.volume, |n| n.min(100)),
                ("fullscreen", _) => s.fullscreen = value.as_bool().unwrap_or(s.fullscreen),
                _ => {}
            }
        }
        s
    }

    fn text(&self) -> String {
        let quoted = |s: &str| Value::String(s.into()).to_string();
        let path = |p: &Path| quoted(&p.to_string_lossy());
        format!(
            "\
# The most pictures per second. 30 is as on the console. More has only been tried in the first mission.
rate = {}
fullscreen = {}
# In percent.
volume = {}
# Part of the graphics card's name. Empty takes the fastest kind.
gpu = {}
# The disc image, and the folder with the decrypted files.
disc = {}
files = {}
",
            self.rate,
            self.fullscreen,
            self.volume,
            quoted(&self.gpu),
            path(&self.disc),
            path(&self.files)
        )
    }

    pub fn load(data: &Path) -> Settings {
        Settings::parse(&std::fs::read_to_string(data.join("settings.toml")).unwrap_or_default())
    }
    pub fn save(&self, data: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(data)?;
        // Never leaves half a file behind.
        let new = data.join("settings.toml.new");
        std::fs::write(&new, self.text())?;
        std::fs::rename(new, data.join("settings.toml"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comes_back_as_it_was() {
        let s = Settings {
            disc: r#"C:\Games\new "quoted" é.iso"#.into(),
            files: "/home/me/files".into(),
            rate: 120,
            fullscreen: true,
            volume: 35,
            gpu: "Radeon".into(),
        };
        assert_eq!(Settings::parse(&s.text()), s);
    }

    #[test]
    fn a_bad_line_loses_only_itself() {
        let s =
            Settings::parse("disc = \"C:\\Users\\x.iso\"\nrate = fast\nvolume=250\n[oops\nfullscreen = true\nnew = 1");
        assert_eq!(s.disc, Path::new(r"C:\Users\x.iso"));
        assert_eq!((s.rate, s.volume, s.fullscreen), (30, 100, true));
    }
}
