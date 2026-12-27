//! A .zip for a report about a problem: what the game printed, the computer, the settings, and the saves if the player
//! wants. It is only written to the disk. Nothing is sent, and paths, which often hold a name, are taken out.

use crate::files::Version;
use crate::profiles;
use crate::settings::Settings;
use std::path::{Path, PathBuf};

/// Where reports go.
pub const ISSUES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/issues");
/// The version, and the commit it was built from.
pub const BUILD: &str = concat!(env!("MECH_VERSION"), " (", env!("MECH_COMMIT"), ")");

/// Kinds of problems, and the form for each in `.github/ISSUE_TEMPLATE`.
pub const KINDS: [(&str, &str); 7] = [
    ("Crash or freeze", "crash"),
    ("Graphics", "graphics"),
    ("Sound", "other"),
    ("Slow or uneven", "performance"),
    ("Saves or progress", "saves"),
    ("Files or installation", "installation"),
    ("Something else", "other"),
];

/// Of each log, its beginning and its end.
const FIRST: usize = 64 << 10;
const LAST: usize = 960 << 10;
/// GitHub takes 25 MB.
const MOST: u64 = 25_000_000;

/// Replaces the user's folders, whichever way they are written.
fn hide(text: &str, known: &[(PathBuf, &str)]) -> String {
    let mut text = text.to_string();
    let mut known: Vec<(String, &str)> =
        known.iter().map(|(p, as_)| (p.to_string_lossy().into_owned(), *as_)).collect();
    // The longest first, because one is often inside another.
    known.sort_by_key(|k| std::cmp::Reverse(k.0.len()));
    // Shorter than this it is a whole drive.
    for (path, instead) in known.iter().filter(|k| k.0.len() > 3) {
        for way in [path.clone(), path.replace('\\', "/"), path.replace('\\', "\\\\")] {
            text = replace(&text, &way, instead);
        }
    }
    // Names of users in any other path.
    for before in ["\\Users\\", "\\\\Users\\\\", "/Users/", "/home/", "/media/"] {
        let mut out = String::new();
        let mut rest = &text[..];
        while let Some(at) = find(rest, before) {
            let (head, tail) = rest.split_at(at + before.len());
            out.push_str(head);
            let end = tail.find(['\\', '/', '"', '\'', '\n', '\r', ':']).unwrap_or(tail.len());
            // The guest's own folder for users has only a number.
            let name = &tail[..end];
            out.push_str(if name.bytes().all(|b| b.is_ascii_digit()) { name } else { "<user>" });
            rest = &tail[end..];
        }
        out.push_str(rest);
        text = out;
    }
    text
}
/// Without regard to the case of letters from A to Z, because Windows has none.
fn find(text: &str, what: &str) -> Option<usize> {
    text.as_bytes().windows(what.len()).position(|w| w.eq_ignore_ascii_case(what.as_bytes()))
}
fn replace(text: &str, what: &str, with: &str) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while let Some(at) = find(rest, what) {
        out.push_str(&rest[..at]);
        out.push_str(with);
        rest = &rest[at + what.len()..];
    }
    out + rest
}

fn shorten(log: &[u8]) -> String {
    if log.len() <= FIRST + LAST {
        return String::from_utf8_lossy(log).into_owned();
    }
    let [first, last] = [&log[..FIRST], &log[log.len() - LAST..]].map(String::from_utf8_lossy);
    format!("{first}\n--- the middle is left out ---\n{last}")
}

fn processor() -> String {
    #[cfg(windows)]
    let name = windows::text(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString");
    #[cfg(unix)]
    let name = std::fs::read_to_string("/proc/cpuinfo").ok().and_then(|t| {
        let line = t.lines().find(|l| l.starts_with("model name"))?;
        Some(line.split_once(':')?.1.trim().to_string())
    });
    let threads = std::thread::available_parallelism().map_or(0, |n| n.get());
    format!("{}, {threads} threads", name.as_deref().unwrap_or("unknown").trim())
}
fn system() -> String {
    #[cfg(windows)]
    {
        const KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        let read = |name| windows::text(KEY, name).unwrap_or_default();
        // Windows 11 still calls itself 10 there, and only the number of the build tells them apart.
        let build = read("CurrentBuildNumber");
        let which = if build.parse().is_ok_and(|n: u32| n >= 22_000) { 11 } else { 10 };
        format!("Windows {which} {}, build {build}", read("DisplayVersion"))
    }
    #[cfg(unix)]
    {
        let about = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        let name = about.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).unwrap_or("Linux").trim_matches('"');
        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        let deck = std::fs::read_to_string("/sys/class/dmi/id/product_name").unwrap_or_default();
        let deck = match deck.trim() {
            "Jupiter" => ", Steam Deck LCD",
            "Galileo" => ", Steam Deck OLED",
            _ => "",
        };
        format!("{name}, kernel {}{deck}", kernel.trim())
    }
}
fn memory() -> String {
    #[cfg(windows)]
    let bytes = windows::memory();
    #[cfg(unix)]
    let bytes = std::fs::read_to_string("/proc/meminfo").ok().and_then(|t| {
        let kb = t.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.trim().split(' ').next()?.parse::<u64>().ok()?;
        Some(kb << 10)
    });
    bytes.map_or("unknown".into(), |b| format!("{:.1} GB", b as f64 / (1u64 << 30) as f64))
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    /// A text of the registry, for all users.
    pub fn text(key: &str, name: &str) -> Option<String> {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (key, name) = (wide(key), wide(name));
        let mut out = [0u16; 256];
        let mut size = size_of_val(&out) as u32;
        // SAFETY: both names end with a zero, and `size` is the size of `out` in bytes.
        let done = unsafe {
            let to = out.as_mut_ptr().cast();
            let none = std::ptr::null_mut();
            RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, none, to, &mut size)
        };
        let end = out.iter().position(|c| *c == 0)?;
        (done == 0).then(|| String::from_utf16_lossy(&out[..end]))
    }
    pub fn memory() -> Option<u64> {
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: the structure tells its own size.
        (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullTotalPhys)
    }
}

/// Lines about the computer and the game: name and value.
fn facts(s: &Settings, version: Option<Version>) -> Vec<(&'static str, String)> {
    let cards = mech_video::cards().unwrap_or_default();
    let mut all = vec![
        ("MechanizedRecomp", BUILD.to_string()),
        ("Game", version.map_or("no usable disc image", |v| v.name()).into()),
        ("System", system()),
        ("Processor", processor()),
        ("Memory", memory()),
    ];
    if cards.is_empty() {
        all.push(("Graphics card", "none with Vulkan 1.3".into()));
    }
    all.extend(cards.iter().map(|c| ("Graphics card", format!("{}, {}", c.name, c.driver))));
    all.push(("Settings", s.short()));
    all.push(("Started from Steam's gaming mode", if crate::steam::gaming_mode() { "yes" } else { "no" }.into()));
    all
}

const READ_ME: &str = "\
A report about a problem with MechanizedRecomp.

The launcher wrote it on your disk. It was sent to nobody. Look into it before you give it to others.

issue.md     to paste into an issue on GitHub, with this zip attached
logs         what the last three starts printed; your folders are replaced by words like <data>
saves        only if you asked for it: your progress, with the names of your pilot and team

To play with these saves: in the launcher, Profile, then Import saves, and choose this zip.
";

/// Makes the zip, and returns where it is.
pub fn make(
    data: &Path,
    s: &Settings,
    version: Option<Version>,
    kind: usize,
    with_saves: bool,
) -> Result<PathBuf, String> {
    let known = |p: &Path, name| (p.to_path_buf(), name);
    let mut paths = vec![known(data, "<data>"), known(&s.disc, "<disc image>"), known(&s.files, "<files>")];
    paths.extend(s.disc.parent().map(|p| known(p, "<folder of the disc image>")));
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    paths.extend(home.map(|h| (h.into(), "<home>")));

    let mut texts = vec![("README.txt".to_string(), READ_ME.as_bytes().to_vec())];
    let mut missing = Vec::new();
    for name in ["game.log", "game.1.log", "game.2.log"] {
        match std::fs::read(data.join("logs").join(name)) {
            Ok(log) => texts.push((format!("logs/{name}"), hide(&shorten(&log), &paths).into_bytes())),
            Err(_) => missing.push(name),
        }
    }
    let files = if with_saves { profiles::saves(data, s.profile, false) } else { Vec::new() };
    let saves = match (with_saves, files.is_empty()) {
        (true, false) => "in the zip",
        (true, true) => "there are none",
        _ => "not in the zip",
    };
    let mut lines: Vec<String> = facts(s, version).iter().map(|(n, v)| format!("- **{n}:** {v}")).collect();
    lines.push(format!("- **Saves:** {saves}"));
    if !missing.is_empty() {
        lines.push(format!("- **Not there:** {}", missing.join(", ")));
    }
    let issue = format!(
        "## {}\n\nWhat happened:\n\nWhat you did before:\n\nDoes it happen each time:\n\n## The computer\n\n{}\n",
        KINDS[kind].0,
        lines.join("\n")
    );
    texts.push(("issue.md".into(), hide(&issue, &paths).into_bytes()));

    let to = profiles::unused(&profiles::shared(data), "MechanizedRecomp report", ".zip");
    profiles::pack(&to, &texts, &files)?;
    let size = std::fs::metadata(&to).map_or(0, |m| m.len());
    if size > MOST {
        return Err(format!(
            "{} has {} MB, and GitHub takes 25. Make one without saves.",
            to.display(),
            size / 1_000_000
        ));
    }
    Ok(to)
}

/// The page to report a problem, with the version and the computer filled in.
pub fn page(s: &Settings, version: Option<Version>, kind: usize) -> String {
    let facts = facts(s, version);
    let computer: Vec<String> = facts[1..].iter().map(|(n, v)| format!("{n}: {v}")).collect();
    let code = |s: &str| -> String {
        let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.~".contains(&b);
        s.bytes().map(|b| if plain(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
    };
    let (form, build, computer) = (KINDS[kind].1, code(BUILD), code(&computer.join("\n")));
    format!("{ISSUES}/new?template={form}.yml&version={build}&computer={computer}")
}

/// Opens a page, a folder or a file with what the system has for it.
pub fn open(what: &std::ffi::OsStr) -> std::io::Result<()> {
    let program = if cfg!(windows) { "explorer" } else { "xdg-open" };
    std::process::Command::new(program).arg(what).spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nobody_is_named() {
        let known = [
            (PathBuf::from(r"C:\Users\Ann Smith"), "<home>"),
            (PathBuf::from(r"C:\Users\Ann Smith\Games\data"), "<data>"),
            (PathBuf::from("/"), "<root>"),
        ];
        let hidden = |t: &str| hide(t, &known);
        assert_eq!(hidden(r"at c:\users\ann smith\games\DATA\logs"), r"at <data>\logs");
        assert_eq!(hidden("C:/Users/Ann Smith/x C:\\\\Users\\\\Ann Smith\\\\y"), "<home>/x <home>\\\\y");
        assert_eq!(hidden("/home/bob/a, D:\\Users\\Eve\\é"), "/home/<user>/a, D:\\Users\\<user>\\é");
        // The game's own paths stay.
        assert_eq!(hidden("/dev_hdd0/home/00000001/savedata"), "/dev_hdd0/home/00000001/savedata");
    }

    #[test]
    fn long_logs_keep_both_ends() {
        let mut log = b"first line\n".to_vec();
        log.resize(5 << 20, b'x');
        log.extend(b"\nlast line");
        let short = shorten(&log);
        assert!(short.starts_with("first line\n") && short.ends_with("\nlast line"));
        assert!(short.len() < 1100 << 10);
        assert_eq!(shorten(b"all\xff"), "all\u{fffd}");
    }

    #[test]
    fn a_report_has_what_is_asked_for() {
        let data = std::env::temp_dir().join(format!("mech-report-{}", std::process::id()));
        let save = data.join("dev_hdd0/home/00000001/savedata/BLUS31194GAME20C8");
        std::fs::create_dir_all(&save).unwrap();
        std::fs::create_dir_all(data.join("logs")).unwrap();
        std::fs::write(save.join("GAME.DAT"), "progress").unwrap();
        let line = format!("Error: {} is full", data.join("x").display());
        std::fs::write(data.join("logs/game.log"), &line).unwrap();
        let s = Settings { disc: data.join("my secret name.iso"), ..Settings::default() };
        let without = make(&data, &s, None, 0, false).unwrap();
        let with = make(&data, &s, None, 0, true).unwrap();
        assert!(profiles::import(&data, &without).is_err());
        assert_eq!(profiles::import(&data, &with).unwrap().number, 2);
        let mut z = zip::ZipArchive::new(std::fs::File::open(&with).unwrap()).unwrap();
        let mut text = |name: &str| std::io::read_to_string(z.by_name(name).unwrap()).unwrap();
        assert!(text("logs/game.log").starts_with("Error: <data>"), "{}", text("logs/game.log"));
        let issue = text("issue.md");
        assert!(issue.contains("Crash or freeze") && issue.contains("game.1.log") && !issue.contains("secret"));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn every_kind_has_a_form() {
        let forms = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/ISSUE_TEMPLATE");
        for (_, form) in KINDS {
            let text = std::fs::read_to_string(forms.join(format!("{form}.yml"))).unwrap();
            // The page fills these in.
            assert!(text.contains("id: version") && text.contains("id: computer"), "{form}");
        }
        assert!(page(&Settings::default(), None, 0).contains("/issues/new?template=crash.yml&version="));
    }
}
