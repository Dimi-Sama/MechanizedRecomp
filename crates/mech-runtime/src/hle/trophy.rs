//! `sceNpTrophy`: trophies, kept as a list of numbers on the emulated hard disk.

use super::{Call, Library, sysutil::error};
use crate::vfs::{self, Place};
use crate::{mem, once, stop};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

// The game only looks at the sign of these.
const BAD_CONTEXT: u32 = 0x8002_2905;
const ALREADY_UNLOCKED: u32 = 0x8002_2911;

const INSTALLED: u64 = 3;

/// Names of the sets behind the contexts; a context's number is its place here, from 1.
static SETS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn list(context: u32) -> Option<PathBuf> {
    let set = SETS.lock().unwrap().get(context.checked_sub(1)? as usize)?.clone();
    match vfs::resolve(&format!("/dev_hdd0/home/00000001/trophy/{set}/unlocked.txt")) {
        Some(Place::Host(p)) => Some(p),
        _ => None,
    }
}

fn create_context(c: &mut Call) -> u64 {
    // 9 characters, a zero, the set's number.
    let id = c.arg(1);
    let set = format!("{}_{:02}", mem::cstr(id), mem::r8(id + 10));
    if vfs::on_disc(&format!("/PS3_GAME/TROPDIR/{set}/TROPHY.TRP")).is_none() {
        stop(&format!("the disc has no trophy set {set}"));
    }
    let mut s = SETS.lock().unwrap();
    s.push(set);
    mem::w32(c.arg(0), s.len() as u32);
    0
}

fn unlock(c: &mut Call) -> u64 {
    let (context, id, platinum) = (c.arg(0), c.int(2), c.arg(3));
    let Some(path) = list(context) else { return error(BAD_CONTEXT) };
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let mut all: BTreeSet<i32> = old.lines().filter_map(|l| l.parse().ok()).collect();
    if platinum != 0 {
        once!("the platinum trophy is not awarded yet");
        mem::w32(platinum, u32::MAX);
    }
    if !all.insert(id) {
        return error(ALREADY_UNLOCKED);
    }
    let text: String = all.iter().map(|n| format!("{n}\n")).collect();
    let r = std::fs::create_dir_all(path.parent().unwrap()).and_then(|()| std::fs::write(&path, text));
    if let Err(e) = r {
        eprintln!("note: trophy {id} could not be saved: {e}");
    }
    eprintln!("trophy {id} unlocked");
    0
}

pub const LIBRARY: Library = &[
    ("sceNpTrophyInit", |_| 0),
    ("sceNpTrophyTerm", |_| 0),
    ("sceNpTrophyCreateHandle", |c| {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        mem::w32(c.arg(0), NEXT.fetch_add(1, Ordering::Relaxed));
        0
    }),
    ("sceNpTrophyDestroyHandle", |_| 0),
    ("sceNpTrophyCreateContext", create_context),
    ("sceNpTrophyDestroyContext", |_| 0),
    ("sceNpTrophyGetRequiredDiskSpace", |c| {
        // The set stays on the disc.
        mem::w64(c.arg(2), 0);
        0
    }),
    ("sceNpTrophyRegisterContext", |c| {
        let (context, callback, user) = (c.long(0), c.arg(2), c.long(3));
        if list(context as u32).is_none() {
            return error(BAD_CONTEXT);
        }
        c.guest(callback, &[context, INSTALLED, 0, 0, user]);
        0
    }),
    ("sceNpTrophyUnlockTrophy", unlock),
];
