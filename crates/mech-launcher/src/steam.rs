//! Puts the launcher into the user's Steam library, which is also the way into the gaming mode of a Steam Deck.
//!
//! Where the system has a command `steam`, it asks Steam to do that, in the way of SteamOS's own menu entry "Add to
//! Steam", and the game is there at once. Everywhere else it adds the game to the list that Steam reads when it starts.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const NAME: &str = "Armored Core: Verdict Day";
/// Steam takes a request only while this file is there, so that web pages cannot make one.
const ALLOWED: &str = "/tmp/addnonsteamgamefile";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Added {
    /// Steam was asked, and its list will tell.
    Asked,
    /// It is in the list, which Steam reads when it starts.
    AfterRestart,
}

/// Folders that Steam can be in.
fn folders() -> Vec<PathBuf> {
    #[cfg(windows)]
    let all: Vec<PathBuf> = registry().into_iter().collect();
    #[cfg(unix)]
    let all: Vec<PathBuf> = std::env::var_os("HOME").map_or(Vec::new(), |home| {
        let inside = [
            ".local/share/Steam",
            ".steam/steam",
            ".var/app/com.valvesoftware.Steam/.local/share/Steam",
            "snap/steam/common/.local/share/Steam",
        ];
        inside.iter().map(|f| Path::new(&home).join(f)).collect()
    });
    all.into_iter().filter(|f| f.join("userdata").is_dir()).collect()
}

/// Where Steam for Windows says it is.
#[cfg(windows)]
fn registry() -> Option<PathBuf> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows_sys::w;
    let mut text = [0u16; 1024];
    let mut size = size_of_val(&text) as u32;
    // SAFETY: the names end with a zero, and `size` is the size of `text` in bytes.
    let end = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Valve\\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let long = text.iter().position(|c| *c == 0)?;
    (end == 0 && long > 0).then(|| String::from_utf16_lossy(&text[..long]).into())
}

/// The folders of all users of this Steam who have settings.
fn users(steam: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(steam.join("userdata")).into_iter().flatten().flatten();
    let known = |p: &PathBuf| {
        let number = p.file_name().and_then(|n| n.to_str()).and_then(|n| n.parse::<u64>().ok());
        number.is_some_and(|n| n > 0) && p.join("config").is_dir()
    };
    all.map(|e| e.path()).filter(known).collect()
}
fn list_of(user: &Path) -> PathBuf {
    user.join("config/shortcuts.vdf")
}

/// True if this computer has a Steam that somebody uses.
pub fn possible() -> bool {
    folders().iter().any(|f| !users(f).is_empty())
}
/// True if there is a command that takes requests to Steam.
fn command() -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    cfg!(target_os = "linux") && std::env::split_paths(&path).any(|p| p.join("steam").is_file())
}

/// True in Steam's interface for televisions and handhelds, where a window has to fill the screen.
pub fn gaming_mode() -> bool {
    let is = |name: &str, value: &str| std::env::var(name).is_ok_and(|v| v.eq_ignore_ascii_case(value));
    is("SteamGamepadUI", "1") || is("XDG_CURRENT_DESKTOP", "gamescope")
}

/// True if a user of Steam has this program in the library.
pub fn has(program: &Path) -> bool {
    let name = program.to_string_lossy();
    let list = |user: &PathBuf| std::fs::read(list_of(user)).unwrap_or_default();
    folders().iter().flat_map(|f| users(f)).any(|user| lists(&list(&user), name.as_bytes()))
}
/// The program's whole path, and not the beginning of a longer one.
fn lists(list: &[u8], program: &[u8]) -> bool {
    !program.is_empty()
        && list
            .windows(program.len() + 1)
            .any(|w| w.starts_with(program) && matches!(w[program.len()], 0 | b'"' | b' '))
}

/// Adds the program. `data` is given to it if it would not find that folder by itself. What is needed for it goes to
/// `folder`.
pub fn add(program: &Path, folder: &Path, data: Option<&Path>) -> Result<Added, String> {
    let all = folders();
    let native = all.iter().any(|f| !f.components().any(|c| c.as_os_str() == ".var" || c.as_os_str() == "snap"));
    let wrong = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(folder).map_err(wrong)?;
    let icon = folder.join("icon.png");
    png(256).and_then(|p| std::fs::write(&icon, p)).map_err(wrong)?;
    if native && command() {
        ask(program, folder, &icon, data).map_err(wrong)?;
        return Ok(Added::Asked);
    }
    // The one who used it last.
    let used = |u: &PathBuf| std::fs::metadata(u.join("config/localconfig.vdf")).and_then(|m| m.modified()).ok();
    let user = all.iter().flat_map(|f| users(f)).max_by_key(used).ok_or("nobody has used Steam here yet")?;
    write(&list_of(&user), program, &icon, data)?;
    Ok(Added::AfterRestart)
}

fn ask(program: &Path, folder: &Path, icon: &Path, data: Option<&Path>) -> std::io::Result<()> {
    let entry = folder.join("MechanizedRecomp.desktop");
    std::fs::write(&entry, describe(program, icon, data))?;
    std::fs::write(ALLOWED, b"")?;
    // Steam stays open if it was not running, so nobody waits for the end of this.
    Command::new("steam")
        .arg(format!("steam://addnonsteamgame/{}", encoded(&entry.to_string_lossy())))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// Adds the program to a list of Steam, and keeps the list as it was beside it.
fn write(list: &Path, program: &Path, icon: &Path, data: Option<&Path>) -> Result<(), String> {
    let old = match std::fs::read(list) {
        Ok(old) => old,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => EMPTY.to_vec(),
        Err(e) => return Err(format!("{}: {e}", list.display())),
    };
    let new = longer(&old, &entry(program, icon, data)).ok_or("its list of games is not as expected")?;
    let wrong = |e: std::io::Error| format!("{}: {e}", list.display());
    if old != EMPTY {
        std::fs::write(list.with_extension("vdf.before-mechanizedrecomp"), &old).map_err(wrong)?;
    }
    // Never leaves half a list behind.
    let beside = list.with_extension("vdf.new-mechanizedrecomp");
    std::fs::write(&beside, new).and_then(|()| std::fs::rename(&beside, list)).map_err(wrong)
}

// Steam's list: fields of a kind, a name that ends with a zero, and a value. 8 ends a group of fields.
const GROUP: u8 = 0;
const TEXT: u8 = 1;
const NUMBER: u8 = 2;
const END: u8 = 8;
const EMPTY: &[u8] = b"\0shortcuts\0\x08\x08";

/// Reads up to the zero.
fn word<'a>(d: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = d.iter().position(|b| *b == 0)?;
    let (word, rest) = d.split_at(n);
    *d = &rest[1..];
    Some(word)
}
/// Goes past the fields of a group and its end, and counts them. `None` for anything unknown.
fn skip(d: &mut &[u8], deep: u32) -> Option<usize> {
    for n in 0.. {
        let (kind, rest) = d.split_first()?;
        *d = rest;
        if *kind == END {
            return Some(n);
        }
        word(d)?;
        match *kind {
            GROUP if deep < 8 => {
                skip(d, deep + 1)?;
            }
            TEXT => {
                word(d)?;
            }
            NUMBER => *d = d.get(4..)?,
            _ => return None,
        }
    }
    None
}
/// The list with one more game at its end, if all of it is understood.
fn longer(list: &[u8], game: &[u8]) -> Option<Vec<u8>> {
    let mut rest = list;
    let head = rest.get(..11)?;
    if !head.eq_ignore_ascii_case(&EMPTY[..11]) {
        return None;
    }
    rest = &rest[11..];
    let count = skip(&mut rest, 0)?;
    if rest != [END] {
        return None;
    }
    let (games, end) = list.split_at(list.len() - 2);
    let name = [&[GROUP], count.to_string().as_bytes(), &[0]].concat();
    Some([games, &name, game, end].concat())
}
/// The fields of the program.
fn entry(program: &Path, icon: &Path, data: Option<&Path>) -> Vec<u8> {
    let quote = |p: &Path| format!("\"{}\"", p.display());
    let exe = quote(program);
    // Steam's own numbers for such games have the highest bit set.
    let id = crc([exe.as_bytes(), NAME.as_bytes()].concat()) | 0x8000_0000;
    let mut out = Vec::new();
    let number = |out: &mut Vec<u8>, name: &str, n: u32| {
        out.extend([&[NUMBER], name.as_bytes(), &[0], &n.to_le_bytes()].concat());
    };
    let text = |out: &mut Vec<u8>, name: &str, t: &str| {
        out.extend([&[TEXT], name.as_bytes(), &[0], t.as_bytes(), &[0]].concat());
    };
    number(&mut out, "appid", id);
    text(&mut out, "AppName", NAME);
    text(&mut out, "Exe", &exe);
    text(&mut out, "StartDir", &program.parent().map_or(String::new(), quote));
    text(&mut out, "icon", &icon.display().to_string());
    text(&mut out, "ShortcutPath", "");
    text(&mut out, "LaunchOptions", &data.map_or(String::new(), |d| format!("\"--data={}\"", d.display())));
    for (name, n) in
        [("IsHidden", 0), ("AllowDesktopConfig", 1), ("AllowOverlay", 1), ("OpenVR", 0), ("LastPlayTime", 0)]
    {
        number(&mut out, name, n);
    }
    out.extend(b"\0tags\0\x08\x08");
    out
}
fn crc(d: Vec<u8>) -> u32 {
    !d.iter().fold(!0, |c, b| (0..8).fold(c ^ *b as u32, |c, _| c >> 1 ^ (c & 1) * 0xedb8_8320))
}

fn png(side: u32) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, side, side);
    e.set_color(png::ColorType::Rgba);
    e.write_header()?.write_image_data(&mech_runtime::icon::picture(side))?;
    Ok(out)
}

fn describe(program: &Path, icon: &Path, data: Option<&Path>) -> String {
    let mut run = quoted(&program.to_string_lossy());
    if let Some(d) = data {
        run += " ";
        run += &quoted(&format!("--data={}", d.display()));
    }
    format!(
        "[Desktop Entry]\nType=Application\nName={NAME}\nExec={run}\nIcon={}\nTerminal=false\nCategories=Game;\n",
        icon.display()
    )
}
/// A word of a command as desktop entries have it. Without need there are no quotes, because not every reader knows them.
fn quoted(word: &str) -> String {
    let word = word.replace('%', "%%");
    if word.chars().all(|c| c.is_alphanumeric() || "/._-=+:%".contains(c)) {
        return word;
    }
    let mut out = String::from("\"");
    for c in word.chars() {
        match c {
            // Once for the command, and once more for the file.
            '\\' => out += r"\\\\",
            '"' | '`' | '$' => out.extend([r"\\", &c.to_string()]),
            c => out.push(c),
        }
    }
    out + "\""
}
fn encoded(text: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.~".contains(&b);
    text.bytes().map(|b| if plain(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_steam_understands() {
        assert_eq!(encoded("/home/a b/é.desktop"), "%2Fhome%2Fa%20b%2F%C3%A9.desktop");
        let entry = describe(Path::new("/g/Mech"), Path::new("/g/icon.png"), None);
        assert!(entry.contains("\nExec=/g/Mech\nIcon=/g/icon.png\n"));
        let entry = describe(Path::new("/my g/Mech"), Path::new("/i"), Some(Path::new("/d$ 5%")));
        assert!(entry.contains("\nExec=\"/my g/Mech\" \"--data=/d\\\\$ 5%%\"\n"), "{entry}");
    }

    #[test]
    fn knows_a_program_from_one_with_a_longer_name() {
        let list = b"\x01Exe\0\"/g/Mech2\"\0\x01StartDir\0/g/\0";
        assert!(lists(list, b"/g/Mech2"));
        assert!(!lists(list, b"/g/Mech"));
        assert!(!lists(b"", b"/g/Mech"));
        assert!(!lists(list, b""));
    }

    #[test]
    fn one_more_game_in_the_list() {
        assert_eq!(crc(b"123456789".to_vec()), 0xcbf4_3926);
        let game = entry(Path::new("/g/Mech"), Path::new("/i"), Some(Path::new("/d d")));
        let one = longer(EMPTY, &game).unwrap();
        assert!(one.starts_with(b"\0shortcuts\0\x000\0\x02appid\0") && one.ends_with(b"\0tags\0\x08\x08\x08\x08"));
        assert!(lists(&one, b"/g/Mech"));
        let two = longer(&one, &game).unwrap();
        // What was there stays as it was.
        assert_eq!(two[..one.len() - 2], one[..one.len() - 2]);
        assert!(two[one.len() - 2..].starts_with(b"\x001\0\x02appid\0"));
        assert!(longer(&two, &game).is_some());
        // Cut off, longer than it should be, or something else.
        for bad in [&two[..two.len() - 1], &[&two[..], b"\0"].concat(), b"", b"\0shortcuts\0\x05a\0\x08\x08"] {
            assert!(longer(bad, &game).is_none());
        }
    }

    #[test]
    fn keeps_the_list_from_before() {
        let top = std::env::temp_dir().join(format!("mech-steam-{}", std::process::id()));
        std::fs::create_dir_all(&top).unwrap();
        let list = top.join("shortcuts.vdf");
        let add = |name: &str| write(&list, Path::new(name), Path::new("/i"), None);
        add("/a/one").unwrap();
        let before = std::fs::read(&list).unwrap();
        add("/a/two").unwrap();
        let now = std::fs::read(&list).unwrap();
        assert!(lists(&now, b"/a/one") && lists(&now, b"/a/two"));
        assert_eq!(std::fs::read(top.join("shortcuts.vdf.before-mechanizedrecomp")).unwrap(), before);
        // A list that is not understood is not touched.
        std::fs::write(&list, b"something else").unwrap();
        assert!(add("/a/three").is_err());
        assert_eq!(std::fs::read(&list).unwrap(), b"something else");
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn the_icon_is_a_picture() {
        assert!(png(16).unwrap().starts_with(b"\x89PNG"));
    }
}
