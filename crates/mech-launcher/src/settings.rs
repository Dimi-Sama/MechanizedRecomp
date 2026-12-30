//! `settings.toml` in the data folder. Other programs, like RecompLauncher, and people edit it too, so each line is read by
//! itself, and one that makes no sense only loses its own value.

use crate::files::Version;
use mech_runtime::FpsOverlay;
use std::path::{Path, PathBuf};
use toml::Value;

pub const RATES: [u32; 4] = [30, 60, 90, 120];
/// Smaller ones first. 1280x720 is the console's and 1280x800 the Steam Deck's.
pub const SIZES: [[u32; 2]; 12] = [
    [854, 480],
    [1280, 720],
    [1280, 800],
    [1600, 900],
    [1920, 1080],
    [1920, 1200],
    [2560, 1080],
    [2560, 1440],
    [3840, 1080],
    [3440, 1440],
    [5120, 1440],
    [3840, 2160],
];
/// Sharpness of shadows in percent of the console's.
pub const SHADOWS: [u32; 5] = [50, 100, 150, 200, 300];
pub const FILTERS: [u32; 5] = [1, 2, 4, 8, 16];
/// Whose buttons the game shows, and what the menu calls that.
pub const BUTTONS: [(&str, &str); 6] = [
    ("auto", "Automatic"),
    ("playstation", "PlayStation"),
    ("xbox", "Xbox"),
    ("nintendo", "Nintendo"),
    ("deck", "Steam Deck"),
    ("keyboard", "Keyboard"),
];
/// Which newer versions of this program are offered, as in the settings and in the menu.
pub const CHANNELS: [(&str, &str); 3] = [("stable", "Stable"), ("beta", "Beta"), ("off", "Off")];
/// How far a move of the mouse or the controller turns, in percent.
pub const TURNS: [u32; 9] = [0, 25, 50, 75, 100, 150, 200, 300, 400];
/// The languages of the game, as in the file and as they call themselves. The first three are on every disc, the others
/// only on the European one.
pub const LANGUAGES: [(&str, &str); 5] = [
    ("english", "English"),
    ("french", "Français"),
    ("spanish", "Español"),
    ("german", "Deutsch"),
    ("italian", "Italiano"),
];
/// How many of them a disc has.
pub fn languages(version: Option<Version>) -> usize {
    if version == Some(Version::Usa) { 3 } else { LANGUAGES.len() }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub disc: PathBuf,
    pub files: PathBuf,
    pub rate: u32,
    pub fps_overlay: FpsOverlay,
    pub size: [u32; 2],
    pub shadows: u32,
    pub filter: u32,
    pub fullscreen: bool,
    pub volume: u32,
    pub gpu: String,
    pub language: String,
    /// 0 for off.
    pub mouse: u32,
    pub gyro: u32,
    pub upscaling: bool,
    pub buttons: String,
    /// Whose saves are used: the number of a profile.
    pub profile: u32,
    /// Which newer versions the launcher offers.
    pub updates: String,
}
impl Default for Settings {
    fn default() -> Settings {
        let none = PathBuf::new;
        Settings {
            disc: none(),
            files: none(),
            rate: 30,
            fps_overlay: FpsOverlay::Off,
            size: [1280, 720],
            shadows: 100,
            filter: 1,
            fullscreen: false,
            volume: 100,
            gpu: String::new(),
            language: LANGUAGES[0].0.into(),
            mouse: 100,
            gyro: 0,
            upscaling: false,
            buttons: BUTTONS[0].0.into(),
            profile: 1,
            updates: CHANNELS[0].0.into(),
        }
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
                ("language", Some(v)) if LANGUAGES.iter().any(|l| l.0 == v) => s.language = v.into(),
                ("rate", _) => s.rate = number.filter(|n| (30..=1000).contains(n)).unwrap_or(s.rate),
                ("fps_overlay", Some(v)) => s.fps_overlay = FpsOverlay::from_setting(v).unwrap_or(s.fps_overlay),
                ("resolution", Some(v)) => s.size = mech_runtime::parse_size(v).unwrap_or(s.size),
                ("shadows", _) => s.shadows = number.filter(|n| (25..=400).contains(n)).unwrap_or(s.shadows),
                ("filtering", _) => s.filter = number.filter(|n| (1..=16).contains(n)).unwrap_or(s.filter),
                ("profile", _) => s.profile = number.filter(|n| (1..=99_999_999).contains(n)).unwrap_or(s.profile),
                ("mouse", _) => s.mouse = number.filter(|n| *n <= 1000).unwrap_or(s.mouse),
                ("gyro", _) => s.gyro = number.filter(|n| *n <= 1000).unwrap_or(s.gyro),
                ("upscaling", Some(v)) => s.upscaling = v == "fsr",
                ("buttons", Some(v)) if BUTTONS.iter().any(|b| b.0 == v) => s.buttons = v.into(),
                ("updates", Some(v)) if CHANNELS.iter().any(|c| c.0 == v) => s.updates = v.into(),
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
# Texts of the game: english, french or spanish.
language = {}
# The most pictures per second. 30 is as on the console. More is new.
rate = {}
# The in-game FPS overlay: off, simple or detailed.
fps_overlay = {}
# Width x height that the game is drawn with. 1280x720 is as on the console.
resolution = {}
# How sharp shadows are, in percent of the console's.
shadows = {}
# Sharper ground in the distance: 1 is as on the console, 16 is the most.
filtering = {}
# How a picture that is smaller than the window is made larger: plain, or fsr for sharper edges.
upscaling = {}
fullscreen = {}
# In percent.
volume = {}
# Part of the graphics card's name. Empty takes the fastest kind.
gpu = {}
# How far the mouse turns, in percent. 0 leaves the mouse alone. The keys are in keys.toml.
mouse = {}
# Whose buttons the game shows: auto (what was touched last), playstation, xbox, nintendo, deck or keyboard.
buttons = {}
# How far the game turns when the controller is tilted, in percent. 0 is off.
gyro = {}
# Whose saves are used: the number of a folder in dev_hdd0/home.
profile = {}
# Which newer versions the launcher offers: stable, beta (also versions for testing), or off.
updates = {}
# The disc image, and the folder with the decrypted files.
disc = {}
files = {}
",
            quoted(&self.language),
            self.rate,
            quoted(self.fps_overlay.setting()),
            quoted(&format!("{}x{}", self.size[0], self.size[1])),
            self.shadows,
            self.filter,
            quoted(if self.upscaling { "fsr" } else { "plain" }),
            self.fullscreen,
            self.volume,
            quoted(&self.gpu),
            self.mouse,
            quoted(&self.buttons),
            self.gyro,
            self.profile,
            quoted(&self.updates),
            path(&self.disc),
            path(&self.files)
        )
    }

    /// What matters for a report, in one line and without paths.
    pub fn short(&self) -> String {
        let [w, h] = self.size;
        let s = self;
        format!(
            "{w}x{h}, up to {} pictures per second, FPS overlay {}, shadows {} %, filter {}x, upscaling {}, {}, {}, volume {} %, mouse {} %, motion {} %, {} buttons",
            s.rate,
            s.fps_overlay.setting(),
            s.shadows,
            s.filter,
            if s.upscaling { "FSR 1" } else { "plain" },
            if s.fullscreen { "full screen" } else { "window" },
            s.language,
            s.volume,
            s.mouse,
            s.gyro,
            s.buttons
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
            fps_overlay: FpsOverlay::Detailed,
            size: [5120, 1440],
            shadows: 200,
            filter: 16,
            fullscreen: true,
            volume: 35,
            gpu: "Radeon".into(),
            language: "french".into(),
            mouse: 75,
            gyro: 150,
            upscaling: true,
            buttons: "xbox".into(),
            profile: 3,
            updates: "beta".into(),
        };
        assert_eq!(Settings::parse(&s.text()), s);
    }

    #[test]
    fn recomp_launcher_offers_the_same() {
        let theirs = include_str!("../../../recomplauncher.json");
        let sizes = SIZES.map(|[w, h]| format!("\"resolution\": \"{w}x{h}\""));
        let shadows = SHADOWS.map(|n| format!("\"shadows\": \"{n}\""));
        let filters = FILTERS.map(|n| format!("\"filtering\": \"{n}\""));
        let languages = LANGUAGES.map(|l| format!("\"language\": \"{}\"", l.0));
        let overlay = FpsOverlay::ALL.map(|mode| format!("\"fps_overlay\": \"{}\"", mode.setting()));
        let mouse = TURNS.map(|n| format!("\"mouse\": \"{n}\""));
        let larger = ["plain", "fsr"].map(|n| format!("\"upscaling\": \"{n}\""));
        let gyro = TURNS.map(|n| format!("\"gyro\": \"{n}\""));
        let buttons = BUTTONS.map(|b| format!("\"buttons\": \"{}\"", b.0));
        assert!(BUTTONS[1..].iter().map(|b| b.0).eq(mech_runtime::BUTTONS.iter().map(|b| b.0)));
        for choice in mouse
            .iter()
            .chain(&gyro)
            .chain(&buttons)
            .chain(&larger)
            .chain(&sizes)
            .chain(&shadows)
            .chain(&filters)
            .chain(&languages)
            .chain(&overlay)
        {
            assert!(theirs.contains(&format!("\"set\": {{ {choice} }}")), "{choice}");
        }
        // With and without quotes, because either may be written.
        for line in ["resolution = \"1280x800\"", "resolution = 1280x800"] {
            assert_eq!(Settings::parse(line).size, [1280, 800]);
        }
    }

    #[test]
    fn a_bad_line_loses_only_itself() {
        let s = Settings::parse(
            "disc = \"C:\\Users\\x.iso\"\nrate = fast\nresolution = \"big\"\nshadows = 0\nvolume=250\nlanguage = \"klingon\"\n[oops\nfullscreen = true\nprofile = 0\nnew = 1",
        );
        assert_eq!(s.disc, Path::new(r"C:\Users\x.iso"));
        assert_eq!((s.rate, s.volume, s.fullscreen), (30, 100, true));
        assert_eq!((s.size, s.shadows, &*s.language), ([1280, 720], 100, "english"));
        assert_eq!(s.profile, 1);
        assert_eq!(s.fps_overlay, FpsOverlay::Off);
    }
}
