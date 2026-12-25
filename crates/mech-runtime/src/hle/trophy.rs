//! `sceNpTrophy`: trophies, kept as a list of numbers on the emulated hard disk.

use super::{Call, Library, sysutil::error};
use crate::launcher::{self, Trophy};
use crate::vfs::{self, Handle, Place};
use crate::{mem, stop};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

// The game only looks at the sign of these.
const BAD_CONTEXT: u32 = 0x8002_2905;
const ALREADY_UNLOCKED: u32 = 0x8002_2911;

const INSTALLED: u64 = 3;

struct Set {
    name: String,
    /// The trophy for having all others, and those others.
    platinum: Option<(i32, BTreeSet<i32>)>,
}
/// The sets behind the contexts; a context's number is its place here, from 1.
static SETS: Mutex<Vec<Set>> = Mutex::new(Vec::new());

fn list(context: u32) -> Option<PathBuf> {
    let set = SETS.lock().unwrap().get(context.checked_sub(1)? as usize)?.name.clone();
    match vfs::resolve(&format!("/dev_hdd0/home/00000001/trophy/{set}/unlocked.txt")) {
        Some(Place::Host(p)) => Some(p),
        _ => None,
    }
}

fn create_context(c: &mut Call) -> u64 {
    // 9 characters, a zero, the set's number.
    let id = c.arg(1);
    let set = format!("{}_{:02}", mem::cstr(id), mem::r8(id + 10));
    let Some(file) = vfs::on_disc(&format!("/PS3_GAME/TROPDIR/{set}/TROPHY.TRP")) else {
        stop(&format!("the disc has no trophy set {set}"));
    };
    let mut start = vec![0; 0x1_0000];
    let n = Handle::disc(file).and_then(|mut h| h.read(&mut start)).unwrap_or(0);
    let platinum = platinum(&start[..n]);
    if platinum.is_none() {
        eprintln!("note: the trophy for all trophies is not known, so it is not awarded");
    }
    let last = platinum.as_ref().map(|p| p.0);
    let context = {
        let mut s = SETS.lock().unwrap();
        s.push(Set { name: set, platinum });
        s.len() as u32
    };
    mem::w32(c.arg(0), context);
    let mut names = names(&start[..n]);
    names.retain(|t| Some(t.id) != last);
    let had = list(context).and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    launcher::start(&names, had.lines().filter_map(|l| l.parse().ok()).filter(|id| Some(*id) != last));
    0
}

/// A text at the start of a set's archive.
fn file(archive: &[u8], name: &str) -> Option<String> {
    let (count, size) = (archive.get(16..20)?, archive.get(20..24)?);
    let number = |b: &[u8]| b.iter().fold(0usize, |n, b| n << 8 | *b as usize);
    let entries = archive.get(64..)?.chunks_exact(number(size).max(48)).take(number(count));
    let entry = { entries }.find(|e| e[..32].split(|b| *b == 0).next() == Some(name.as_bytes()))?;
    let from = number(&entry[32..40]);
    Some(String::from_utf8_lossy(archive.get(from..from.checked_add(number(&entry[40..48]))?)?).into_owned())
}

/// Reads the list of trophies, a text like `<trophy id="001" ttype="B" pid="000"/>`. `pid` is the platinum trophy that this
/// one counts for.
fn platinum(archive: &[u8]) -> Option<(i32, BTreeSet<i32>)> {
    let text = file(archive, "TROPCONF.SFM")?;
    let trophies: Vec<_> = text
        .split("<trophy ")
        .skip(1)
        .filter_map(|t| {
            let t = &t[..t.find('>')?];
            let value = |name: &str| t.split_once(&format!("{name}=\""))?.1.split('"').next();
            Some((
                value(" id").or(value("id"))?.parse::<i32>().ok()?,
                value("ttype")?,
                value("pid")?.parse::<i32>().ok()?,
            ))
        })
        .collect();
    let id = trophies.iter().find(|t| t.1 == "P")?.0;
    let others: BTreeSet<i32> = trophies.iter().filter(|t| t.2 == id).map(|t| t.0).collect();
    (!others.is_empty()).then_some((id, others))
}

/// The trophies' numbers, names and what they are for, in English: `<trophy id="001"><name>A</name><detail>B</detail></trophy>`.
fn names(archive: &[u8]) -> Vec<Trophy> {
    let part = |t: &str, name: &str| {
        let t = t.split_once(&format!("<{name}>"))?.1.split_once(&format!("</{name}>"))?.0;
        Some(plain(t).trim().to_string())
    };
    let text = file(archive, "TROP.SFM").unwrap_or_default();
    let all = text.split("<trophy ").skip(1).filter_map(|t| {
        let id = t.split_once("id=\"")?.1.split('"').next()?.parse().ok()?;
        Some(Trophy { id, title: part(t, "name")?, detail: part(t, "detail")? })
    });
    all.collect()
}
/// Puts the characters in that XML writes as `&amp;` or `&#x41;`.
fn plain(text: &str) -> String {
    let mut parts = text.split('&');
    let mut out = parts.next().unwrap_or_default().to_string();
    for p in parts {
        let known = p.split_once(';').and_then(|(name, rest)| {
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                _ => char::from_u32(match name.strip_prefix("#x") {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => name.strip_prefix('#')?.parse().ok()?,
                })?,
            };
            Some((c, rest))
        });
        let (c, rest) = known.unwrap_or(('&', p));
        out.push(c);
        out.push_str(rest);
    }
    out
}

fn unlock(c: &mut Call) -> u64 {
    let (context, id, also) = (c.arg(0), c.int(2), c.arg(3));
    let Some(path) = list(context) else { return error(BAD_CONTEXT) };
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let mut all: BTreeSet<i32> = old.lines().filter_map(|l| l.parse().ok()).collect();
    if also != 0 {
        mem::w32(also, u32::MAX);
    }
    if !all.insert(id) {
        return error(ALREADY_UNLOCKED);
    }
    let last = match &SETS.lock().unwrap()[context as usize - 1].platinum {
        Some((p, others)) if others.is_subset(&all) && all.insert(*p) => Some(*p),
        _ => None,
    };
    let text: String = all.iter().map(|n| format!("{n}\n")).collect();
    // Never leaves half a list behind.
    let new = path.with_extension("new");
    let r = std::fs::create_dir_all(path.parent().unwrap())
        .and_then(|()| std::fs::write(&new, text))
        .and_then(|()| std::fs::rename(&new, &path));
    if let Err(e) = r {
        eprintln!("note: trophy {id} could not be saved: {e}");
    }
    eprintln!("trophy {id} unlocked");
    launcher::won(id);
    if let Some(p) = last {
        eprintln!("trophy {p} unlocked, the one for all others");
        if also != 0 {
            mem::w32(also, p as u32);
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_tells_what_the_platinum_trophy_needs() {
        let text = b"<!--x--><trophyconf><npcommid>A</npcommid>
            <trophy id=\"000\" hidden=\"no\" ttype=\"P\" pid=\"-1\"/>
            <trophy id=\"001\" hidden=\"no\" ttype=\"B\" pid=\"000\"/>
            <trophy id=\"012\" hidden=\"yes\" ttype=\"G\" pid=\"000\"/>
            <trophy id=\"013\" hidden=\"no\" ttype=\"G\" pid=\"-1\"/></trophyconf>";
        let mut a = vec![0u8; 64 + 2 * 64];
        (a[19], a[23]) = (2, 64);
        a[64..75].copy_from_slice(b"TROP_00.SFM");
        a[128..140].copy_from_slice(b"TROPCONF.SFM");
        (a[128 + 39], a[128 + 46], a[128 + 47]) = (192, (text.len() >> 8) as u8, text.len() as u8);
        a.extend(text);
        assert_eq!(platinum(&a), Some((0, BTreeSet::from([1, 12]))));
        assert_eq!(platinum(&a[..a.len() - 1]), None);
        assert_eq!(platinum(&[]), None);
    }

    #[test]
    fn names_are_read_as_people_see_them() {
        let text = "<trophy id=\"003\" ttype=\"B\">\n <name>A &amp; B&#x0a;</name>\n <detail>1 &lt; 2 & &#233;</detail></trophy>";
        let mut a = vec![0u8; 64 + 64];
        (a[19], a[23]) = (1, 64);
        a[64..72].copy_from_slice(b"TROP.SFM");
        (a[64 + 39], a[64 + 47]) = (128, text.len() as u8);
        a.extend(text.as_bytes());
        let n = names(&a);
        assert_eq!((n.len(), n[0].id, &*n[0].title, &*n[0].detail), (1, 3, "A & B", "1 < 2 & é"));
        assert!(names(&[]).is_empty());
    }
}
