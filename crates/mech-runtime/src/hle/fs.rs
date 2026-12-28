//! `sys_fs`: files and folders.

use super::{Call, Library, done};
use crate::lv2::{self, EINVAL, ENOENT, R};
use crate::vfs::{self, Handle, Place};
use crate::{mem, stop, thread};
use std::collections::HashMap;
use std::io::{self, SeekFrom};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::time::{Duration, Instant};

const EBADF: u32 = 0x8001_002a;
const EIO: u32 = 0x8001_002b;
const EROFS: u32 = 0x8001_0026;
const EEXIST: u32 = lv2::EEXIST;
const ENOTDIR: u32 = 0x8001_002e;
const ENOTEMPTY: u32 = 0x8001_0036;
const EISDIR: u32 = 0x8001_0012;

struct Open {
    handle: Mutex<Handle>,
    folder: Mutex<Option<std::vec::IntoIter<(String, bool)>>>,
}
static OPEN: Mutex<(u32, Option<HashMap<u32, Arc<Open>>>)> = Mutex::new((3, None));

fn keep(handle: Handle, folder: Option<Vec<(String, bool)>>) -> u32 {
    let mut o = OPEN.lock().unwrap();
    o.0 += 1;
    let fd = o.0;
    let f = Open { handle: Mutex::new(handle), folder: Mutex::new(folder.map(Vec::into_iter)) };
    o.1.get_or_insert_default().insert(fd, Arc::new(f));
    fd
}
fn opened(fd: u32) -> Result<Arc<Open>, u32> {
    OPEN.lock().unwrap().1.as_ref().and_then(|o| o.get(&fd)).cloned().ok_or(EBADF)
}
fn close(fd: u32) -> R {
    OPEN.lock().unwrap().1.as_mut().and_then(|o| o.remove(&fd)).map(|_| ()).ok_or(EBADF)
}
fn code(e: io::Error) -> u32 {
    match e.kind() {
        io::ErrorKind::StorageFull => stop("Disk full. Free space on the drive containing the game data and restart."),
        io::ErrorKind::NotFound => ENOENT,
        io::ErrorKind::AlreadyExists => EEXIST,
        io::ErrorKind::ReadOnlyFilesystem => EROFS,
        io::ErrorKind::DirectoryNotEmpty => ENOTEMPTY,
        io::ErrorKind::NotADirectory => ENOTDIR,
        io::ErrorKind::InvalidInput => EINVAL,
        _ => {
            eprintln!("note: file error {e}");
            EIO
        }
    }
}
fn host(path: &str) -> Result<std::path::PathBuf, u32> {
    match vfs::resolve(path).ok_or(ENOENT)? {
        Place::Host(p) => Ok(p),
        Place::Disc(_) | Place::Flash(_) | Place::Own(_) => Err(EROFS),
    }
}

fn open(path: &str, flags: u32) -> Result<u32, u32> {
    Ok(keep(handle(path, flags)?, None))
}
/// For parts of the runtime that read a file the program names.
pub fn open_to_read(path: &str) -> Result<Handle, u32> {
    handle(path, 0)
}
fn handle(path: &str, flags: u32) -> Result<Handle, u32> {
    // Octal in the headers: 1 write, 2 read and write, 0100 create, 0200 exclusive, 01000 truncate, 02000 append.
    match vfs::resolve(path).ok_or(ENOENT)? {
        Place::Disc(p) => {
            let e = vfs::on_disc(&p).ok_or(ENOENT)?;
            if flags & 3 != 0 {
                return Err(EROFS);
            }
            Handle::disc(e).map_err(code)
        }
        Place::Flash(_) | Place::Own(_) if flags & 3 != 0 => Err(EROFS),
        Place::Own(all) => Ok(Handle::Memory(io::Cursor::new(all))),
        Place::Host(p) | Place::Flash(p) => {
            if p.is_dir() {
                return Err(EISDIR);
            }
            let write = flags & 3 != 0;
            let mut o = std::fs::OpenOptions::new();
            o.read(flags & 3 != 1).write(write);
            if write {
                o.append(flags & 0o2000 != 0).truncate(flags & 0o1000 != 0);
                o.create(flags & 0o100 != 0).create_new(flags & 0o300 == 0o300);
            }
            Handle::host(&p, &o).map_err(code)
        }
    }
}

struct Stat {
    folder: bool,
    size: u64,
    writable: bool,
    time: u64,
}
fn stat(path: &str) -> Result<Stat, u32> {
    match vfs::resolve(path).ok_or(ENOENT)? {
        Place::Disc(p) => {
            if let Some(e) = vfs::on_disc(&p) {
                return Ok(Stat { folder: false, size: e.size, writable: false, time: 0 });
            }
            vfs::disc_folder(&p).ok_or(ENOENT)?;
            Ok(Stat { folder: true, size: 2048, writable: false, time: 0 })
        }
        Place::Own(all) => Ok(Stat { folder: false, size: all.len() as u64, writable: false, time: 0 }),
        Place::Host(p) | Place::Flash(p) => {
            let m = p.metadata().map_err(code)?;
            let time = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            let size = if m.is_dir() { 4096 } else { m.len() };
            Ok(Stat { folder: m.is_dir(), size, writable: true, time: time.map_or(0, |t| t.as_secs()) })
        }
    }
}
/// `CellFsStat`: 52 bytes, with the 64-bit fields on 4-byte boundaries.
fn put_stat(at: u32, s: &Stat) {
    let kind = if s.folder { 0o040_000 } else { 0o100_000 };
    let access = if s.writable { 0o777 } else { 0o555 };
    mem::w32(at, kind | access);
    mem::w32(at + 4, 0);
    mem::w32(at + 8, 0);
    for o in [12, 20, 28] {
        mem::w64(at + o, s.time);
    }
    mem::w64(at + 36, s.size);
    mem::w64(at + 44, 4096);
}

fn read(fd: u32, buffer: u32, size: u64, count: u32) -> R {
    let f = opened(fd)?;
    let r = f.handle.lock().unwrap().read(mem::bytes(buffer, size as u32)).map_err(code)?;
    slow_down(r);
    if count != 0 {
        mem::w64(count, r as u64);
    }
    Ok(())
}

pub const LIBRARY: Library = &[
    ("cellFsOpen", |c| {
        let r = open(&c.text(0), c.arg(1));
        if std::env::var_os("MECH_FILES").is_some() {
            eprintln!("{:.3?} open {} -> {r:x?}", thread::since_boot(), c.text(0));
        }
        done(r.map(|fd| mem::w32(c.arg(2), fd)))
    }),
    ("cellFsClose", |c| done(close(c.arg(0)))),
    ("cellFsRead", |c| done(read(c.arg(0), c.arg(1), c.long(2), c.arg(3)))),
    ("cellFsWrite", |c| {
        done(opened(c.arg(0)).and_then(|f| {
            f.handle.lock().unwrap().write(mem::bytes(c.arg(1), c.arg(2))).map_err(code)?;
            if c.arg(3) != 0 {
                mem::w64(c.arg(3), c.long(2));
            }
            Ok(())
        }))
    }),
    ("cellFsLseek", |c| {
        done(opened(c.arg(0)).and_then(|f| {
            let to = match c.arg(2) {
                0 => SeekFrom::Start(c.long(1)),
                1 => SeekFrom::Current(c.long(1) as i64),
                2 => SeekFrom::End(c.long(1) as i64),
                _ => return Err(EINVAL),
            };
            let at = f.handle.lock().unwrap().seek(to).map_err(code)?;
            mem::w64(c.arg(3), at);
            Ok(())
        }))
    }),
    ("cellFsFstat", |c| {
        done(opened(c.arg(0)).and_then(|f| {
            let h = f.handle.lock().unwrap();
            let writable = matches!(*h, Handle::Host(_));
            put_stat(c.arg(1), &Stat { folder: false, size: h.size().map_err(code)?, writable, time: 0 });
            Ok(())
        }))
    }),
    ("cellFsStat", |c| {
        let r = stat(&c.text(0));
        if std::env::var_os("MECH_FILES").is_some() {
            eprintln!("{:.3?} stat {} -> {:x?}", thread::since_boot(), c.text(0), r.as_ref().err());
        }
        done(r.map(|s| put_stat(c.arg(1), &s)))
    }),
    ("cellFsMkdir", |c| done(host(&c.text(0)).and_then(|p| std::fs::create_dir(p).map_err(code)))),
    ("cellFsRmdir", |c| done(host(&c.text(0)).and_then(|p| std::fs::remove_dir(p).map_err(code)))),
    ("cellFsUnlink", |c| done(host(&c.text(0)).and_then(|p| std::fs::remove_file(p).map_err(code)))),
    ("cellFsRename", |c| {
        done(host(&c.text(0)).and_then(|a| {
            let b = host(&c.text(1))?;
            if b.exists() {
                return Err(EEXIST);
            }
            std::fs::rename(a, b).map_err(code)
        }))
    }),
    ("cellFsFsync", |c| {
        done(opened(c.arg(0)).and_then(|f| match &*f.handle.lock().unwrap() {
            Handle::Host(h) => h.sync_all().map_err(code),
            Handle::Disc { .. } | Handle::Memory(_) => Err(EROFS),
        }))
    }),
    ("cellFsFtruncate", |c| {
        done(opened(c.arg(0)).and_then(|f| match &*f.handle.lock().unwrap() {
            Handle::Host(h) => h.set_len(c.long(1)).map_err(code),
            Handle::Disc { .. } | Handle::Memory(_) => Err(EROFS),
        }))
    }),
    ("cellFsOpendir", |c| done(open_folder(&c.text(0)).map(|fd| mem::w32(c.arg(1), fd)))),
    ("cellFsReaddir", |c| done(read_folder(c))),
    ("cellFsClosedir", |c| done(close(c.arg(0)))),
    ("cellFsGetFreeSize", |c| {
        mem::w32(c.arg(1), 4096);
        mem::w64(c.arg(2), u64::from(vfs::free_kb()) / 4);
        0
    }),
    ("cellFsSdataOpen", |c| {
        let r = open_sdata(&c.text(0));
        done(r.map(|fd| mem::w32(c.arg(2), fd)))
    }),
    ("cellFsAioInit", |_| 0),
    ("cellFsAioRead", |c| done(aio(c, false))),
    ("cellFsAioWrite", |c| done(aio(c, true))),
];

fn open_folder(path: &str) -> Result<u32, u32> {
    let list = match vfs::resolve(path).ok_or(ENOENT)? {
        Place::Disc(p) => vfs::disc_folder(&p).ok_or(ENOENT)?,
        Place::Own(_) => return Err(ENOTDIR),
        Place::Host(p) | Place::Flash(p) => {
            let mut v = Vec::new();
            for e in std::fs::read_dir(p).map_err(code)? {
                let e = e.map_err(code)?;
                v.push((e.file_name().to_string_lossy().into_owned(), e.path().is_dir()));
            }
            v
        }
    };
    let mut all = vec![(".".to_string(), true), ("..".to_string(), true)];
    all.extend(list);
    // A folder has no file behind it; the image stands in so that every number has a handle.
    let handle = Handle::Host(std::fs::File::open(&vfs::files().image).map_err(code)?);
    Ok(keep(handle, Some(all)))
}
fn read_folder(c: &mut Call) -> R {
    let f = opened(c.arg(0))?;
    let mut list = f.folder.lock().unwrap();
    let next = list.as_mut().ok_or(ENOTDIR)?.next();
    let entry = c.arg(1);
    mem::bytes(entry, 258).fill(0);
    // The count is the size of the entry, or 0 at the end.
    mem::w64(c.arg(2), if next.is_some() { 258 } else { 0 });
    if let Some((name, folder)) = next {
        mem::w8(entry, if folder { 1 } else { 2 });
        mem::w8(entry + 1, name.len().min(255) as u8);
        mem::put_cstr(entry + 2, 256, &name);
    }
    Ok(())
}
fn open_sdata(path: &str) -> Result<u32, u32> {
    let Some(Place::Disc(p)) = vfs::resolve(path) else { return Err(ENOENT) };
    vfs::on_disc(&p).ok_or(ENOENT)?;
    let name = format!("{}.unedat", p.rsplit('/').next().unwrap());
    let folder = &vfs::files().sdata;
    // The host's file names may care about case; the program's do not.
    let copy = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(&name))
        .unwrap_or_else(|| stop(&format!("{path} is encrypted and {} has no {name}", folder.display())))
        .path();
    let h = Handle::host(&copy, std::fs::OpenOptions::new().read(true)).map_err(code)?;
    Ok(keep(h, None))
}

struct Request {
    block: u32,
    id: u32,
    callback: u32,
    file: Arc<Open>,
}
static REQUESTS: Mutex<Option<mpsc::Sender<Request>>> = Mutex::new(None);
static NEXT_REQUEST: AtomicU32 = AtomicU32::new(1);

/// `CellFsAio`: file (+0), offset (+8), buffer (+16), size (+24). The callback gets (aio, error, id, bytes), on a thread
/// of the system, one request after the other.
fn aio(c: &mut Call, write: bool) -> R {
    if write {
        stop("asynchronous file writes are not implemented");
    }
    let block = c.arg(0);
    let r = Request {
        block,
        id: NEXT_REQUEST.fetch_add(1, Ordering::Relaxed),
        callback: c.arg(2),
        file: opened(mem::r32(block))?,
    };
    mem::w32(c.arg(1), r.id);
    let mut to = REQUESTS.lock().unwrap();
    let to = to.get_or_insert_with(|| {
        let (send, receive) = mpsc::channel();
        let t = thread::create("file requests".into(), 0, 0x1_0000, false).unwrap_or_else(|| stop("no stack left"));
        thread::start_host(t, thread::new_tls(), move |cpu| receive.into_iter().for_each(|r| answer(cpu, r)));
        send
    });
    to.send(r).expect("the thread runs as long as the program");
    Ok(())
}
fn answer(cpu: &mut mech_ppu::interp::Cpu, r: Request) {
    let (offset, buffer, size) = (mem::r64(r.block + 8), mem::r32(r.block + 16), mem::r64(r.block + 24) as u32);
    let read = || {
        let mut h = r.file.handle.lock().unwrap();
        // The file's own position stays where it is.
        let before = h.seek(SeekFrom::Current(0))?;
        h.seek(SeekFrom::Start(offset))?;
        let n = h.read(mem::bytes(buffer, size));
        h.seek(SeekFrom::Start(before))?;
        n
    };
    let (error, n) = read().map_err(code).map_or_else(|e| (e, 0), |n| (0, n));
    slow_down(n);
    thread::call(cpu, r.callback, &[r.block as u64, error as i32 as i64 as u64, r.id as u64, n as u64]);
}
/// Reads take as long as from a disk with 50 MB per second, which is about the best the console's own could do, and the
/// first one after a rest [`START`] longer.
/// Programs depend on that without knowing: this one asks for the sounds of its menus, frees those of the mission one
/// picture later, and runs out of sound memory if the first of them are there before. `MECH_DISK=n` sets another speed,
/// 0 no limit.
fn slow_down(bytes: usize) {
    static RATE: LazyLock<f64> =
        LazyLock::new(|| std::env::var("MECH_DISK").ok().and_then(|v| v.parse().ok()).unwrap_or(50.0));
    /// When the disk has done all it was asked for.
    static BUSY: Mutex<Option<Instant>> = Mutex::new(None);
    if *RATE <= 0.0 {
        return;
    }
    let now = Instant::now();
    let until = {
        let mut b = BUSY.lock().unwrap();
        let start = match *b {
            Some(b) if now < b + REST => b.max(now),
            _ => now + START,
        };
        let until = start + Duration::from_secs_f64(bytes as f64 / (*RATE * 1e6));
        *b = Some(until);
        until
    };
    // Sleeping is not exact, so small reads add up until it is worth it.
    let left = until - now;
    if left > Duration::from_millis(2) {
        std::thread::sleep(left);
    }
}
/// More than a picture of a program that makes 30 per second. A disk needs some 20 for each place it goes to; those within
/// a longer load are left out, because there are over a hundred when a mission starts and nothing is known to depend on them.
const START: Duration = Duration::from_millis(40);
const REST: Duration = Duration::from_millis(100);
