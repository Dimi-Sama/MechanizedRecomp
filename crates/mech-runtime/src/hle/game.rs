//! `cellGame`: where the program and its data live.

use super::{Call, Library, sysutil::error};
use crate::vfs::{self, Place};
use crate::{mem, once, stop};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

const NONE: u64 = 2;
const DISC: u32 = 1;
const GAME_DATA: u32 = 3;
/// The program that runs is the one of an update.
const FROM_UPDATE: u32 = 1;
const NOT_A_PATCH: u32 = 0x8002_cb27;
const PARAM: u32 = 0x8002_cb07;
const BUSY: u32 = 0x8002_cb23;
const EXISTS: u32 = 0x8002_cb26;
const FAILURE: u32 = 0x8002_cb22;

/// Folder that `cellGameContentPermit` hands out: the one the last check was about.
static CHECKED: Mutex<Option<String>> = Mutex::new(None);

fn param() -> &'static BTreeMap<String, String> {
    static P: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    P.get_or_init(|| {
        let e = vfs::on_disc("/PS3_GAME/PARAM.SFO").unwrap_or_else(|| stop("the disc has no PARAM.SFO"));
        let data = match vfs::of_update("PARAM.SFO") {
            Some(d) => Ok(d.to_vec()),
            None => vfs::files().disc.read(e),
        };
        data.and_then(|d| mech_disc::sfo::parse(&d)).unwrap_or_else(|e| stop(&format!("PARAM.SFO: {e}")))
    })
}
fn put_size(at: u32) {
    if at != 0 {
        mem::w32(at, vfs::free_kb()); // free space in KB
        mem::w32(at + 4, 0);
        mem::w32(at + 8, 0);
    }
}
fn host(path: &str) -> std::path::PathBuf {
    match vfs::resolve(path) {
        Some(Place::Host(p)) => p,
        _ => stop(&format!("{path} is not on the hard disk")),
    }
}

fn boot_check(c: &mut Call) -> u64 {
    mem::w32(c.arg(0), DISC);
    if c.arg(1) != 0 {
        mem::w32(c.arg(1), if vfs::update().is_some() { FROM_UPDATE } else { 0 });
    }
    put_size(c.arg(2));
    if c.arg(3) != 0 {
        mem::put_cstr(c.arg(3), 32, "");
    }
    *CHECKED.lock().unwrap() = Some("/dev_bdvd/PS3_GAME".into());
    0
}
fn data_check(c: &mut Call) -> u64 {
    let (kind, name) = (c.arg(0), c.text(1));
    put_size(c.arg(2));
    if kind == DISC {
        *CHECKED.lock().unwrap() = Some("/dev_bdvd/PS3_GAME".into());
        return 0;
    }
    if kind != GAME_DATA {
        stop(&format!("game data check of kind {kind} for {name:?}"));
    }
    let dir = format!("/dev_hdd0/game/{name}");
    let there = vfs::from_image(&name) || host(&dir).join("PARAM.SFO").exists();
    // An empty string is what the program gets for a folder that is not there.
    *CHECKED.lock().unwrap() = Some(if there { dir } else { String::new() });
    if there { 0 } else { NONE }
}
fn permit(c: &mut Call) -> u64 {
    let Some(dir) = CHECKED.lock().unwrap().take() else { return error(FAILURE) };
    let user = if dir.is_empty() { String::new() } else { format!("{dir}/USRDIR") };
    mem::put_cstr(c.arg(0), 128, &dir);
    mem::put_cstr(c.arg(1), 128, &user);
    0
}
/// `CellGameSetInitParams`: title (128 bytes), title id (10), version (at 140, 6).
fn create(c: &mut Call) -> u64 {
    let init = c.arg(0);
    let id = mem::cstr(init + 128);
    if CHECKED.lock().unwrap().is_none() {
        return error(BUSY);
    }
    let name = LAST_NAME.lock().unwrap().clone().unwrap_or(id.clone());
    let dir = format!("/dev_hdd0/game/{name}");
    let path = host(&dir);
    if path.join("PARAM.SFO").exists() {
        return error(EXISTS);
    }
    let sfo = [
        ("CATEGORY", "GD".to_string()),
        ("TITLE", mem::cstr(init)),
        ("TITLE_ID", id),
        ("VERSION", mem::cstr(init + 140)),
    ];
    let r = std::fs::create_dir_all(path.join("USRDIR"))
        .and_then(|()| std::fs::write(path.join("PARAM.SFO"), mech_disc::sfo::write(&sfo)));
    if let Err(e) = r {
        eprintln!("note: cannot create game data: {e}");
        return error(FAILURE);
    }
    mem::put_cstr(c.arg(1), 128, &dir);
    mem::put_cstr(c.arg(2), 128, &format!("{dir}/USRDIR"));
    *CHECKED.lock().unwrap() = Some(dir);
    0
}
static LAST_NAME: Mutex<Option<String>> = Mutex::new(None);

pub const LIBRARY: Library = &[
    ("cellGameBootCheck", boot_check),
    ("cellGamePatchCheck", |c| {
        let Some(folder) = vfs::update() else { return error(NOT_A_PATCH) };
        put_size(c.arg(0));
        *CHECKED.lock().unwrap() = Some(folder);
        0
    }),
    ("cellGameDataCheck", |c| {
        *LAST_NAME.lock().unwrap() = Some(c.text(1));
        data_check(c)
    }),
    ("cellGameContentPermit", permit),
    ("cellGameCreateGameData", create),
    ("cellGameGetSizeKB", |c| {
        mem::w32(c.arg(0), 0);
        0
    }),
    ("cellGameGetParamInt", |c| {
        let key = match c.arg(0) {
            102 => "PARENTAL_LEVEL",
            103 => "RESOLUTION",
            104 => "SOUND_FORMAT",
            _ => return error(PARAM),
        };
        mem::w32(c.arg(1), param().get(key).and_then(|v| v.parse().ok()).unwrap_or(0));
        0
    }),
    ("cellGameGetParamString", |c| {
        let key = match c.arg(0) {
            0..=20 => "TITLE",
            100 => "TITLE_ID",
            101 => "VERSION",
            106 => "APP_VER",
            _ => return error(PARAM),
        };
        mem::put_cstr(c.arg(1), c.arg(2), param().get(key).map_or("", String::as_str));
        0
    }),
    ("cellGameSetParamString", |_| {
        once!("titles of game data are not updated");
        0
    }),
    ("cellGameContentErrorDialog", |c| {
        stop(&format!("the program reports a content error: kind {}, {} KB needed", c.int(0), c.int(1)))
    }),
];
