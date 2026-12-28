//! Save data (`cellSaveData…`, part of `cellSysutil`).
//!
//! The program describes what it wants through callbacks. Files are changed in memory and written when the last callback
//! has returned: into a new folder that then takes the place of the old one, so an interrupted save leaves the old save.

use super::choose::{self, Line};
use super::{Call, sysutil::error};
use crate::vfs::{self, Place};
use crate::{launcher, mem, stop};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

const CALLBACK_FAILED: u32 = 0x8002_b401;
const ACCESS: u32 = 0x8002_b402;
const PARAM: u32 = 0x8002_b404;
const BUSY: u32 = 0x8002_b408;
const NO_DATA: u32 = 0x8002_b40b;

/// What a request returns when the player goes back.
const CANCELLED: u64 = 1;

const FOLDER: &str = "/dev_hdd0/home/00000001/savedata";

/// Guest memory for the structures that callbacks get.
struct Block {
    result: u32,
    get: u32,
    set: u32,
}
/// `cellSaveData` works on one request at a time.
static WORKING: Mutex<()> = Mutex::new(());
fn block() -> &'static Block {
    static B: OnceLock<Block> = OnceLock::new();
    B.get_or_init(|| {
        let at = mem::system(0x1000);
        Block { result: at, get: at + 0x100, set: at + 0xe00 }
    })
}

/// Texts of `CellSaveDataSystemFileParam`: offset, length, and key in PARAM.SFO.
const TEXTS: [(u32, u32, &str); 4] =
    [(0, 128, "TITLE"), (128, 128, "SUB_TITLE"), (256, 1024, "DETAIL"), (1288, 8, "SAVEDATA_LIST_PARAM")];
const ATTRIBUTE_AT: u32 = 1280;

struct Save {
    name: String,
    path: PathBuf,
    exists: bool,
    files: BTreeMap<String, Vec<u8>>,
    /// Contents of PARAM.SFO.
    texts: BTreeMap<String, String>,
    time: u64,
}

impl Save {
    fn text(&self, key: &str) -> &str {
        self.texts.get(key).map_or("", String::as_str)
    }
}

fn host(name: &str) -> Option<PathBuf> {
    let plain = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    match vfs::resolve(&format!("{FOLDER}/{name}"))? {
        Place::Host(p) if plain => Some(p),
        _ => None,
    }
}

fn read(name: &str) -> Result<Save, u32> {
    let path = host(name).ok_or(PARAM)?;
    let mut s = Save {
        name: name.into(),
        exists: path.is_dir(),
        path,
        files: BTreeMap::new(),
        texts: BTreeMap::new(),
        time: 0,
    };
    let mut go = || -> io::Result<()> {
        // Left behind only if the program was interrupted between the two renames of `write`.
        let old = s.path.with_extension("old");
        if !s.exists && old.is_dir() {
            rename(&old, &s.path)?;
            s.exists = true;
        }
        if s.exists {
            for e in std::fs::read_dir(&s.path)? {
                let e = e?;
                if e.path().is_file() {
                    s.files.insert(e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path())?);
                }
            }
            let t = std::fs::metadata(&s.path)?.modified()?;
            s.time = t.duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs());
        }
        Ok(())
    };
    go().map_err(|e| failed(name, e))?;
    if let Some(p) = s.files.remove("PARAM.SFO") {
        s.texts = mech_disc::sfo::parse(&p).map_err(|e| {
            eprintln!("note: save {name}: {e}");
            0x8002_b406u32
        })?;
    }
    Ok(s)
}
fn failed(name: &str, e: io::Error) -> u32 {
    eprintln!("note: save {name}: {e}");
    ACCESS
}

/// Deletes the folder of a save, file by file: a PS5 refuses the calls that `remove_dir_all` makes (they name a file by its
/// folder's handle). What cannot be deleted gets another name, so that it is never in the way of the next save.
fn remove(folder: &Path) -> io::Result<()> {
    if !folder.exists() {
        return Ok(());
    }
    let go = || -> io::Result<()> {
        for e in std::fs::read_dir(folder)? {
            std::fs::remove_file(e?.path())?;
        }
        std::fs::remove_dir(folder)
    };
    go().or_else(|e| {
        eprintln!("note: {} stays: {e}", folder.display());
        let aside = (1..1000).map(|n| folder.with_extension(format!("left{n}"))).find(|p| !p.exists());
        rename(folder, &aside.ok_or(e)?)
    })
}
/// On Windows a folder keeps its name for as long as another program, like a virus scanner, reads something in it. They do
/// that right after files were written, and not for long.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let begin = std::time::Instant::now();
    loop {
        match std::fs::rename(from, to) {
            Err(e)
                if cfg!(windows)
                    && matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::ResourceBusy)
                    && begin.elapsed() < PATIENCE =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            done => return done,
        }
    }
}
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(3);

fn write(s: &mut Save) -> Result<(), u32> {
    for (k, v) in [("CATEGORY", "SD"), ("SAVEDATA_DIRECTORY", s.name.as_str())] {
        s.texts.insert(k.into(), v.into());
    }
    let texts: Vec<(&str, String)> = s.texts.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let (new, old) = (s.path.with_extension("new"), s.path.with_extension("old"));
    let put = |to: &Path, d: &[u8]| -> io::Result<()> {
        let mut f = std::fs::File::create(to)?;
        io::Write::write_all(&mut f, d)?;
        f.sync_all()
    };
    let go = || -> io::Result<()> {
        // Both are only ever made here. The old one is the only good one if there is no other.
        remove(&new)?;
        if s.path.exists() {
            remove(&old)?;
        }
        std::fs::create_dir_all(&new)?;
        put(&new.join("PARAM.SFO"), &mech_disc::sfo::write(&texts))?;
        for (n, d) in &s.files {
            put(&new.join(n), d)?;
        }
        if s.path.exists() {
            rename(&s.path, &old)?;
        }
        if let Err(e) = rename(&new, &s.path) {
            // The save from before is better than none. If this fails too, `read` finds it.
            if old.exists() {
                let _ = rename(&old, &s.path);
            }
            return Err(e);
        }
        // The save is there now. What is left of the old one goes next time.
        let _ = remove(&old);
        Ok(())
    };
    go().map_err(|e| failed(&s.name, e))
}

const GO_ON: i32 = 0;
/// Calls the program with fresh result and answer structures, and returns its result.
fn ask(c: &mut Call, f: u32, user: u32) -> Result<i32, u32> {
    let b = block();
    mem::bytes(b.result, 0x100).fill(0);
    mem::bytes(b.set, 0x100).fill(0);
    mem::w32(b.result + 16, user);
    c.guest(f, &[b.result as u64, b.get as u64, b.set as u64]);
    let r = mem::r32(b.result) as i32;
    if r < 0 { Err(CALLBACK_FAILED) } else { Ok(r) }
}

fn file_kind(name: &str) -> u32 {
    match name {
        "ICON0.PNG" => 2,
        "ICON1.PAM" => 3,
        "PIC1.PNG" => 4,
        "SND0.AT3" => 5,
        _ => 1,
    }
}
/// The contents of a file name that the program gave, or of the icon it means by its kind.
fn file_name(kind: u32, at: u32) -> Option<String> {
    Some(match kind {
        2 => "ICON0.PNG".into(),
        3 => "ICON1.PAM".into(),
        4 => "PIC1.PNG".into(),
        5 => "SND0.AT3".into(),
        _ => {
            let n = mem::cstr(at);
            let plain = !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
            (plain && !n.starts_with('.') && n != "PARAM.SFO").then_some(n)?
        }
    })
}

/// `CellSaveDataStatGet`, with the file list in the buffer that the program brought.
fn describe(s: &Save, buffers: u32) {
    let g = block().get;
    mem::bytes(g, 1704).fill(0);
    mem::w32(g, vfs::free_kb());
    mem::w32(g + 4, !s.exists as u32);
    for n in 0..3 {
        mem::w64(g + 8 + n * 8, s.time);
    }
    mem::put_cstr(g + 32, 32, &s.name);
    let param = g + 64;
    for (at, len, key) in TEXTS {
        mem::put_cstr(param + at, len, s.texts.get(key).map_or("", String::as_str));
    }
    let attribute = s.texts.get("ATTRIBUTE").and_then(|v| v.parse().ok()).unwrap_or(0);
    mem::w32(param + ATTRIBUTE_AT, attribute);
    let size: usize = s.files.values().map(|f| f.len().div_ceil(1024)).sum();
    mem::w32(g + 1620, size as u32);
    mem::w32(g + 1624, 35); // what the console adds for its own files
    mem::w32(g + 1628, s.files.len() as u32);
    let (most, room, list) = (mem::r32(buffers + 4), mem::r32(buffers + 32) / 56, mem::r32(buffers + 36));
    let shown = (s.files.len() as u32).min(most).min(room);
    mem::w32(g + 1632, shown);
    mem::w32(g + 1636, list);
    for (n, (name, d)) in s.files.iter().take(shown as usize).enumerate() {
        let e = list + n as u32 * 56;
        mem::bytes(e, 56).fill(0);
        mem::w32(e, file_kind(name));
        mem::w64(e + 8, d.len() as u64);
        for t in 0..3 {
            mem::w64(e + 16 + t * 8, s.time);
        }
        mem::put_cstr(e + 40, 13, name);
    }
}

/// One `CellSaveDataFileSet`. Returns the number of bytes moved.
fn file_step(s: &mut Save, saving: bool) -> Result<u32, u32> {
    let f = block().set;
    let (operation, kind) = (mem::r32(f), mem::r32(f + 8));
    let name = file_name(kind, mem::r32(f + 28)).ok_or(PARAM)?;
    let [offset, size, room, buffer] = [32, 36, 40, 44].map(|o| mem::r32(f + o));
    let start = offset as usize;
    if operation == 0 {
        let d = s.files.get(&name).ok_or(NO_DATA)?;
        let n = d.len().saturating_sub(start).min(size as usize).min(room as usize);
        if n > 0 {
            mem::bytes(buffer, n as u32).copy_from_slice(&d[start..start + n]);
        }
        return Ok(n as u32);
    }
    if !saving {
        return Err(PARAM);
    }
    match operation {
        // Write, with or without cutting off what follows.
        1 | 3 => {
            if size > room {
                return Err(PARAM);
            }
            let d = s.files.entry(name).or_default();
            let end = start + size as usize;
            if operation == 1 || d.len() < end {
                d.resize(end, 0);
            }
            d[start..end].copy_from_slice(mem::bytes(buffer, size));
            Ok(size)
        }
        2 => {
            s.files.remove(&name);
            Ok(0)
        }
        _ => stop(&format!("save data operation {operation}")),
    }
}

/// The part that all requests share: status callback, then one callback for each file.
fn transfer(
    c: &mut Call,
    name: &str,
    saving: bool,
    buffers: u32,
    status: u32,
    file: u32,
    user: u32,
) -> Result<(), u32> {
    let mut s = read(name)?;
    describe(&s, buffers);
    let mut r = ask(c, status, user)?;
    let set = block().set;
    let (param, again) = (mem::r32(set), mem::r32(set + 4) & 0xffff);
    if !saving && !s.exists {
        // A program that saw the "new data" mark and is content with it gets no error.
        return if r == GO_ON { Err(NO_DATA) } else { Ok(()) };
    }
    if saving {
        if again >= 2 {
            s.files.clear();
        }
        if param != 0 {
            for (at, _, key) in TEXTS {
                s.texts.insert(key.into(), mem::cstr(param + at));
            }
            s.texts.insert("ATTRIBUTE".into(), mem::r32(param + ATTRIBUTE_AT).to_string());
        } else if !s.exists {
            return Err(PARAM);
        }
    }
    let get = block().get;
    mem::bytes(get, 68).fill(0);
    while r == GO_ON {
        r = ask(c, file, user)?;
        if r != GO_ON {
            break;
        }
        let n = file_step(&mut s, saving)?;
        mem::w32(get, n);
    }
    if saving {
        return write(&mut s);
    }
    launcher::save_loaded();
    Ok(())
}

fn finish(what: &str, name: &str, r: Result<(), u32>) -> u64 {
    match r {
        Ok(()) => {
            eprintln!("{what} {name}: done");
            0
        }
        Err(e) => {
            eprintln!("{what} {name}: {e:#x}");
            error(e)
        }
    }
}

/// (version, folder, error dialog, buffers, status callback, file callback, container, user value)
fn auto(c: &mut Call, saving: bool) -> u64 {
    let Ok(_one) = WORKING.try_lock() else { return error(BUSY) };
    let (name, buffers, status, file, user) = (c.text(1), c.arg(3), c.arg(4), c.arg(5), c.arg(7));
    let r = transfer(c, &name, saving, buffers, status, file, user);
    finish(if saving { "save" } else { "load" }, &name, r)
}
pub fn auto_load(c: &mut Call) -> u64 {
    auto(c, false)
}
pub fn auto_save(c: &mut Call) -> u64 {
    auto(c, true)
}

/// The saves whose names start as the list settings (sort by, order, name starts) ask, in the order they ask for.
fn saves(prefixes: &str, by: u32, order: u32) -> Vec<Save> {
    let mut found = Vec::new();
    if let Some(Place::Host(p)) = vfs::resolve(FOLDER) {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if host(&n).is_some()
                && prefixes.split('|').any(|p| n.starts_with(p))
                && let Ok(s) = read(&n)
            {
                found.push(s);
            }
        }
    }
    let key =
        |s: &Save| (if by == 1 { s.text("SUB_TITLE").to_string() } else { String::new() }, s.time, s.name.clone());
    found.sort_by_key(key);
    if order != 1 {
        found.reverse();
    }
    found
}
/// Describes the saves to the program: how many there are, how many it gets, and the list in the buffer it brought.
fn list(settings: u32, buffers: u32) {
    let found = saves(&mem::cstr(mem::r32(settings + 8)), mem::r32(settings), mem::r32(settings + 4));
    let g = block().get;
    let (most, room, list) = (mem::r32(buffers), mem::r32(buffers + 32) / 48, mem::r32(buffers + 36));
    let shown = (found.len() as u32).min(most).min(room);
    mem::bytes(g, 76).fill(0);
    for (n, v) in [found.len() as u32, shown, list].into_iter().enumerate() {
        mem::w32(g + n as u32 * 4, v);
    }
    for (n, s) in found.iter().take(shown as usize).enumerate() {
        let e = list + n as u32 * 48;
        mem::bytes(e, 48).fill(0);
        mem::put_cstr(e, 32, &s.name);
        mem::put_cstr(e + 32, 8, s.text("SAVEDATA_LIST_PARAM"));
    }
}

/// (version, list settings, buffers, choice callback, status callback, file callback, container, user value)
fn fixed(c: &mut Call, saving: bool) -> u64 {
    let Ok(_one) = WORKING.try_lock() else { return error(BUSY) };
    let [settings, buffers, choice, status, file, _, user] = std::array::from_fn(|n| c.arg(n + 1));
    list(settings, buffers);
    let what = if saving { "save" } else { "load" };
    match ask(c, choice, user) {
        Ok(GO_ON) => {}
        Ok(_) => return finish(what, "(nothing chosen)", Ok(())),
        Err(e) => return finish(what, "(nothing chosen)", Err(e)),
    }
    let name = mem::cstr(mem::r32(block().set));
    let r = transfer(c, &name, saving, buffers, status, file, user);
    finish(what, &name, r)
}
pub fn fixed_load(c: &mut Call) -> u64 {
    fixed(c, false)
}
pub fn fixed_save(c: &mut Call) -> u64 {
    fixed(c, true)
}

fn line(s: &Save) -> Line {
    let size: usize = s.files.values().map(Vec::len).sum();
    let (title, sub) = (s.text("TITLE"), s.text("SUB_TITLE"));
    let name = if title.is_empty() { &s.name } else { title };
    Line { name: name.into(), detail: format!("{}  {} KB  {sub}", super::rtc::text(s.time), size.div_ceil(1024)) }
}
/// The line that is marked first, from a `CellSaveDataListSet` whose list is `names`.
fn first(set: u32, names: &[String], times: &[u64]) -> usize {
    let all = || (0..names.len()).filter(|n| times[*n] > 0);
    let at = match mem::r32(set) {
        0 => names.iter().position(|n| *n == mem::cstr(mem::r32(set + 4))),
        1 => Some(0),
        2 => names.len().checked_sub(1),
        3 => all().max_by_key(|n| times[*n]),
        4 => all().min_by_key(|n| times[*n]),
        // The place for a new save.
        5 => times.iter().position(|t| *t == 0),
        _ => None,
    };
    at.unwrap_or(0)
}

/// The same as `fixed`, but the player chooses from a list that the program makes.
fn listed(c: &mut Call, saving: bool) -> u64 {
    let Ok(_one) = WORKING.try_lock() else { return error(BUSY) };
    let [settings, buffers, choice, status, file, _, user] = std::array::from_fn(|n| c.arg(n + 1));
    list(settings, buffers);
    let what = if saving { "save" } else { "load" };
    match ask(c, choice, user) {
        Ok(GO_ON) => {}
        Ok(_) => return finish(what, "(nothing chosen)", Ok(())),
        Err(e) => return finish(what, "(nothing chosen)", Err(e)),
    }
    let set = block().set;
    let (count, at, new) = (mem::r32(set + 8), mem::r32(set + 12), mem::r32(set + 16));
    let (mut names, mut times, mut lines) = (Vec::new(), Vec::new(), Vec::new());
    for n in 0..count {
        let name = mem::cstr(at + n * 48);
        match read(&name) {
            Ok(s) if s.exists => {
                lines.push(line(&s));
                times.push(s.time.max(1));
                names.push(name);
            }
            _ => eprintln!("note: the program lists a save that is not there: {name}"),
        }
    }
    if saving && new != 0 {
        let n = if mem::r32(new) == 0 { 0 } else { names.len() };
        let icon = mem::r32(new + 8);
        let title = if icon == 0 { String::new() } else { mem::cstr(mem::r32(icon)) };
        let title = if title.is_empty() { "New save".into() } else { title };
        lines.insert(n, Line { name: title, detail: String::new() });
        times.insert(n, 0);
        names.insert(n, mem::cstr(mem::r32(new + 4)));
    }
    let mut at = first(set, &names, &times);
    let name = loop {
        let lines = lines.iter().map(|l| Line { name: l.name.clone(), detail: l.detail.clone() }).collect();
        match choose::ask(if saving { "Save where?" } else { "Load which save?" }, lines, at) {
            None => return CANCELLED,
            Some(n) if saving && times[n] > 0 && !choose::sure("Write over this save?", &names[n]) => at = n,
            Some(n) => break names[n].clone(),
        }
    };
    let r = transfer(c, &name, saving, buffers, status, file, user);
    finish(what, &name, r)
}
pub fn list_load(c: &mut Call) -> u64 {
    listed(c, false)
}
pub fn list_save(c: &mut Call) -> u64 {
    listed(c, true)
}

/// Deletes a save that the player has agreed to lose.
fn delete(s: &Save) -> Result<(), u32> {
    let go = || -> io::Result<()> {
        // An old copy would come back at the next start (see `read`).
        for p in [s.path.with_extension("old"), s.path.with_extension("deleted")] {
            remove(&p)?;
        }
        // Under another name first, so that an interruption never leaves half a save.
        let gone = s.path.with_extension("deleted");
        rename(&s.path, &gone)?;
        remove(&gone)
    };
    go().map_err(|e| failed(&s.name, e))
}
/// (list settings, buffers, choice callback, callback at the end, container, user value)
pub fn fixed_delete(c: &mut Call) -> u64 {
    let Ok(_one) = WORKING.try_lock() else { return error(BUSY) };
    let [settings, buffers, choice, done, _, user] = std::array::from_fn(|n| c.arg(n));
    list(settings, buffers);
    match ask(c, choice, user) {
        Ok(GO_ON) => {}
        Ok(_) => return finish("delete", "(nothing chosen)", Ok(())),
        Err(e) => return finish("delete", "(nothing chosen)", Err(e)),
    }
    let name = mem::cstr(mem::r32(block().set));
    let asked = mem::r32(block().set + 8) & 0xffff == 0;
    let r = read(&name).and_then(|s| if s.exists { Ok(s) } else { Err(NO_DATA) });
    let r = match r {
        Ok(s) if asked && !choose::sure("Delete this save?", &line(&s).name) => return CANCELLED,
        Ok(s) => delete(&s),
        Err(e) => Err(e),
    };
    // `CellSaveDataDoneGet`: result, name, size, free space.
    let g = block().get;
    mem::bytes(g, 108).fill(0);
    mem::w32(g, r.err().map_or(0, |e| error(e) as u32));
    mem::put_cstr(g + 4, 32, &name);
    mem::w32(g + 40, vfs::free_kb());
    let last = if done == 0 { Ok(0) } else { ask(c, done, user) };
    finish("delete", &name, r.and(last.map(|_| ())))
}
/// The player deletes any of the saves, until they go back.
pub fn delete_any(_: &mut Call) -> u64 {
    let Ok(_one) = WORKING.try_lock() else { return error(BUSY) };
    let mut result = CANCELLED;
    loop {
        let found = saves("", 0, 0);
        let Some(n) = choose::ask("Delete which save?", found.iter().map(line).collect(), 0) else { return result };
        if choose::sure("Delete this save?", &line(&found[n]).name) {
            result = finish("delete", &found[n].name, delete(&found[n]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As a virus scanner does it: reads a new file for a moment, while the folder should get its name.
    #[cfg(windows)]
    #[test]
    fn a_save_waits_for_other_programs() {
        let folder = std::env::temp_dir().join(format!("mech-busy-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("A");
        let mut s = Save {
            name: "A".into(),
            path: path.clone(),
            exists: false,
            files: BTreeMap::from([("DATA".to_string(), b"1".to_vec())]),
            texts: BTreeMap::new(),
            time: 0,
        };
        write(&mut s).unwrap();
        s.files.insert("DATA".into(), b"2".to_vec());
        let open = std::fs::File::open(path.join("DATA")).unwrap();
        assert!(std::fs::rename(&path, folder.join("B")).is_err());
        let reader = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(open);
        });
        write(&mut s).unwrap();
        reader.join().unwrap();
        assert_eq!(std::fs::read(path.join("DATA")).unwrap(), b"2");
        assert!(!path.with_extension("old").exists() && !path.with_extension("new").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn what_cannot_be_deleted_is_not_in_the_way() {
        let folder = std::env::temp_dir().join(format!("mech-stays-{}", std::process::id()));
        let path = folder.join("A");
        // A folder in it is something that no save has, and `remove` cannot delete.
        std::fs::create_dir_all(path.with_extension("old").join("more")).unwrap();
        let mut s = Save {
            name: "A".into(),
            path: path.clone(),
            exists: false,
            files: BTreeMap::from([("DATA".to_string(), b"0".to_vec())]),
            texts: BTreeMap::new(),
            time: 0,
        };
        for n in [b"1", b"2", b"3", b"4"] {
            s.files.insert("DATA".into(), n.to_vec());
            write(&mut s).unwrap();
            assert_eq!(std::fs::read(path.join("DATA")).unwrap(), n);
        }
        let mut left: Vec<_> =
            std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["A", "A.left1"]);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn only_the_chosen_save_is_deleted() {
        let folder = std::env::temp_dir().join(format!("mech-saves-{}", std::process::id()));
        let make = |name: &str, time| {
            let path = folder.join(name);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("DATA"), name).unwrap();
            Save { name: name.into(), path, exists: true, files: BTreeMap::new(), texts: BTreeMap::new(), time }
        };
        let all = [make("A1", 1), make("A1.old", 1), make("A10", 1), make("B", 1)];
        delete(&all[0]).unwrap();
        let mut left: Vec<_> =
            std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["A10", "B"]);
        assert_eq!(std::fs::read(folder.join("B/DATA")).unwrap(), b"B");
        // What is not there cannot be deleted.
        assert!(delete(&all[0]).is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
