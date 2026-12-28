//! `cellSysutil`: system events, settings, video and audio output.

use super::{Call, Library};
use crate::{lv2, mem};
use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};

/// Sign-extends an error code for the result register.
pub fn error(code: u32) -> u64 {
    lv2::status(Err(code))
}

struct Events {
    callbacks: [(u32, u32); 4],
    queue: VecDeque<(u64, u64)>,
}
static EVENTS: Mutex<Events> = Mutex::new(Events { callbacks: [(0, 0); 4], queue: VecDeque::new() });

/// Queues a system event. The program receives it on its own thread, the next time it asks.
pub fn post(event: u64, param: u64) {
    EVENTS.lock().unwrap().queue.push_back((event, param));
}

fn check_callback(c: &mut Call) -> u64 {
    loop {
        let (event, callbacks) = {
            let mut e = EVENTS.lock().unwrap();
            (e.queue.pop_front(), e.callbacks)
        };
        let Some((event, param)) = event else { return 0 };
        for (f, user) in callbacks.into_iter().filter(|c| c.0 != 0) {
            c.guest(f, &[event, param, user as u64]);
        }
    }
}

/// A language of the game. The disc of the USA has texts in these.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Speech {
    English,
    French,
    Spanish,
    German,
    Italian,
}
impl Speech {
    /// The first three are on every disc, the others only on the European one.
    pub const ALL: [Speech; 5] = [Speech::English, Speech::French, Speech::Spanish, Speech::German, Speech::Italian];
    /// As in `Options::language`.
    pub fn word(self) -> &'static str {
        ["english", "french", "spanish", "german", "italian"][self as usize]
    }
    pub fn own_name(self) -> &'static str {
        ["English", "Français", "Español", "Deutsch", "Italiano"][self as usize]
    }
}
/// The console's number for the language its owner speaks. The program picks its texts by it, and English ones for those that
/// it does not have.
static LANGUAGE: LazyLock<u32> = LazyLock::new(|| {
    let name = std::env::var("MECH_LANGUAGE").unwrap_or_else(|_| crate::options().language.clone());
    let known = ["japanese", "english", "french", "spanish", "german", "italian"];
    known.iter().position(|k| *k == name).map_or_else(
        || {
            if !name.is_empty() {
                eprintln!("note: the language {name} is not one of {}", known.join(", "));
            }
            1
        },
        |n| n as u32,
    )
});
pub fn speech() -> Speech {
    match *LANGUAGE {
        2 => Speech::French,
        3 => Speech::Spanish,
        4 => Speech::German,
        5 => Speech::Italian,
        _ => Speech::English,
    }
}

/// The settings a console owner would have made.
fn setting(id: u32) -> Option<u32> {
    Some(match id {
        0x0111 => *LANGUAGE,
        0x0112 => 1,                        // enter button: cross
        0x0114 => 1,                        // date: day, month, year
        0x0115 => 1,                        // time: 24 hours
        0x0116 => *super::rtc::ZONE as u32, // minutes from UTC
        0x0117 => 0,                        // summer time
        0x0121 => 0,                        // parental level: off
        0x0123 => 0,                        // internet browser restriction: off
        0x0141 => 0,                        // no network account
        0x0151 => 0,                        // camera power line frequency
        0x0152 => 1,                        // rumble: on
        0x0153 => 0,                        // keyboard type
        0x0154 => 0,                        // Japanese keyboard entry
        0x0155 => 0,                        // Japanese keyboard entry
        0x0156 => 0,                        // pad auto off
        _ => return None,
    })
}

const RESOLUTION_720: u32 = 2;
/// Every mode the video output offers is 1280x720, progressive, 59.94 Hz: the resolution the game renders for.
fn put_mode(at: u32) {
    mem::w8(at, RESOLUTION_720 as u8);
    mem::w8(at + 1, 1); // progressive
    mem::w8(at + 2, 0);
    mem::w8(at + 3, 2); // 16:9
    mem::w16(at + 4, 0);
    mem::w16(at + 6, 1); // 59.94 Hz
}

pub const LIBRARY: Library = &[
    ("cellSysutilRegisterCallback", |c| {
        let slot = c.arg(0) as usize;
        let mut e = EVENTS.lock().unwrap();
        let Some(s) = e.callbacks.get_mut(slot) else { return error(0x8002_b102) };
        *s = (c.arg(1), c.arg(2));
        0
    }),
    ("cellSysutilUnregisterCallback", |c| {
        if let Some(s) = EVENTS.lock().unwrap().callbacks.get_mut(c.arg(0) as usize) {
            *s = (0, 0);
        }
        0
    }),
    ("cellSysutilCheckCallback", check_callback),
    ("cellSysutilGetSystemParamInt", |c| match setting(c.arg(0)) {
        Some(v) => {
            mem::w32(c.arg(1), v);
            0
        }
        None => crate::stop(&format!("system setting {:#x} is not known", c.arg(0))),
    }),
    ("cellSysutilGetSystemParamString", |c| {
        mem::put_cstr(c.arg(1), c.arg(2), "Raven");
        0
    }),
    ("cellSysutilGetBgmPlaybackStatus", |c| {
        // The first byte says whether music from the system menu is playing: 0 if so, 1 if not. While it is, the program
        // leaves out its own. The second is 0 if it may be played.
        mem::bytes(c.arg(0), 32).fill(0);
        mem::w8(c.arg(0), 1);
        0
    }),
    ("cellSysCacheMount", |c| {
        let p = c.arg(0);
        let dir = format!("/dev_hdd1/{}", mem::cstr(p));
        let fresh = match crate::vfs::resolve(&dir) {
            Some(crate::vfs::Place::Host(h)) => {
                let fresh = !h.is_dir();
                if let Err(e) = std::fs::create_dir_all(&h) {
                    crate::stop(&format!("cannot make the cache folder {}: {e}", h.display()));
                }
                fresh
            }
            _ => return error(0x8002_bc02),
        };
        mem::put_cstr(p + 32, 1055, &dir);
        !fresh as u64
    }),
    ("cellSaveDataAutoLoad2", super::save::auto_load),
    ("cellSaveDataAutoSave2", super::save::auto_save),
    ("cellSaveDataFixedLoad2", super::save::fixed_load),
    ("cellSaveDataFixedSave2", super::save::fixed_save),
    ("cellSaveDataListLoad2", super::save::list_load),
    ("cellSaveDataListSave2", super::save::list_save),
    ("cellSaveDataFixedDelete", super::save::fixed_delete),
    ("cellSaveDataDelete2", super::save::delete_any),
    ("cellVideoOutGetNumberOfDevice", |c| (c.arg(0) == 0) as u64),
    ("cellVideoOutGetState", |c| {
        let s = c.arg(2);
        mem::bytes(s, 16).fill(0);
        if c.arg(0) != 0 {
            mem::w8(s, 1); // the second output is off
            return 0;
        }
        mem::w8(s + 1, 1); // RGB
        put_mode(s + 8);
        0
    }),
    ("cellVideoOutGetResolution", |c| {
        let (w, h) = match c.arg(0) {
            1 => (1920, 1080),
            2 => (1280, 720),
            4 => (720, 480),
            5 => (720, 576),
            _ => return error(0x8002_b222),
        };
        mem::w16(c.arg(1), w);
        mem::w16(c.arg(1) + 2, h);
        0
    }),
    ("cellVideoOutGetResolutionAvailability", |c| {
        (c.arg(0) == 0 && c.arg(1) == RESOLUTION_720 && matches!(c.arg(2), 0 | 2)) as u64
    }),
    ("cellVideoOutConfigure", |c| {
        let id = mem::r8(c.arg(1)) as u32;
        if c.arg(0) != 0 || id != RESOLUTION_720 {
            crate::stop(&format!("video output {} with resolution {id}", c.arg(0)));
        }
        0
    }),
    ("cellAudioOutConfigure", |_| 0),
    ("cellAudioOutGetSoundAvailability", |c| {
        // Linear PCM at 48 kHz on two channels.
        if c.arg(0) == 0 && c.arg(1) == 0 && c.arg(2) == 4 { 2 } else { 0 }
    }),
    ("cellOskDialogLoadAsync", super::osk::load),
    ("cellOskDialogUnloadAsync", super::osk::unload),
    ("cellOskDialogAbort", super::osk::abort),
    ("cellMsgDialogOpenErrorCode", |c| {
        eprintln!("the program shows error code {:#x}", c.arg(0));
        c.guest(c.arg(1), &[1, c.long(2)]);
        0
    }),
];
