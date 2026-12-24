//! Tells RecompLauncher which trophies the player has, if it started the program. This is written from the description of
//! its messages (github.com/elripalda/RecompAchievements, docs/SPEC.md): one JSON object on each line, over a pipe that the
//! variable `RL_SESSION` names. Everything stays on this computer; what the launcher does with it is between it and the
//! player. Without `RL_SESSION` nothing here does anything.

use serde_json::{Value, json};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::sync::{Condvar, Mutex, Once, OnceLock};
use std::time::Duration;

/// How long between two looks at the connection, or two tries to have one.
const PAUSE: Duration = Duration::from_secs(2);

pub struct Trophy {
    pub id: i32,
    pub title: String,
    pub detail: String,
}

/// What waits to be sent, oldest first.
static WAITING: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static MORE: Condvar = Condvar::new();

fn session() -> Option<&'static OsString> {
    static NAME: OnceLock<Option<OsString>> = OnceLock::new();
    NAME.get_or_init(|| std::env::var_os("RL_SESSION").filter(|n| !n.is_empty())).as_ref()
}

fn send(message: Value) {
    if session().is_some() {
        WAITING.lock().unwrap().push_back(line(&message));
        MORE.notify_one();
    }
}
fn line(message: &Value) -> String {
    format!("{message}\n")
}

/// `list` are the game's trophies without the platinum one, for which the launcher has a word of its own. `had` are those
/// that the player won before.
pub fn start(list: &[Trophy], had: impl Iterator<Item = i32>) {
    static ONCE: Once = Once::new();
    let Some(name) = session() else { return };
    ONCE.call_once(|| {
        let hello =
            json!({"t": "hello", "sdk": 1, "console": "ps3", "memory": false, "version": env!("CARGO_PKG_VERSION")});
        let list: Vec<_> =
            list.iter().map(|t| json!({"id": t.id, "title": t.title, "description": t.detail})).collect();
        let first = line(&hello) + &line(&json!({"t": "native_list", "achievements": list}));
        had.for_each(|id| send(json!({"t": "native", "id": id, "earlier": true})));
        let run = move || {
            let mut told = false;
            loop {
                let e = match Pipe::open(name) {
                    Ok(mut p) => {
                        eprintln!("RecompLauncher is told about trophies");
                        told = false;
                        talk(&mut p, &first)
                    }
                    Err(e) => e,
                };
                if !std::mem::replace(&mut told, true) {
                    eprintln!("note: no connection to RecompLauncher, trophies wait for it: {e}");
                }
                std::thread::sleep(PAUSE);
            }
        };
        if let Err(e) = std::thread::Builder::new().name("RecompLauncher".into()).spawn(run) {
            eprintln!("note: RecompLauncher is not told about trophies: {e}");
        }
    });
}
pub fn won(id: i32) {
    send(json!({"t": "native", "id": id}));
}
pub fn save_loaded() {
    send(json!({"t": "save_loaded"}));
}
/// From now on what the player wins does not count against others.
pub fn casual(reason: &str) {
    send(json!({"t": "casual", "reason": reason}));
}

/// Sends what there is and what comes, until the connection ends.
fn talk(p: &mut Pipe, first: &str) -> io::Error {
    let mut step = || {
        p.write_all(first.as_bytes())?;
        loop {
            let next = WAITING.lock().unwrap().front().cloned();
            if let Some(m) = next {
                // Only a message that went out whole leaves the list. One that arrives twice does no harm.
                p.write_all(m.as_bytes())?;
                WAITING.lock().unwrap().pop_front();
                continue;
            }
            // Nothing the launcher says matters here: it asks a program to hide its own messages about trophies, and this one
            // has none.
            p.skip()?;
            let waiting = WAITING.lock().unwrap();
            if waiting.is_empty() {
                drop(MORE.wait_timeout(waiting, PAUSE).unwrap());
            }
        }
    };
    let r: io::Result<()> = step();
    r.unwrap_err()
}

#[cfg(windows)]
struct Pipe(std::fs::File);
#[cfg(windows)]
impl Pipe {
    fn open(name: &OsString) -> io::Result<Pipe> {
        if !name.to_string_lossy().starts_with(r"\\.\pipe\") {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "RL_SESSION does not name a pipe"));
        }
        std::fs::OpenOptions::new().read(true).write(true).open(name).map(Pipe)
    }
    /// Reads what came without waiting for more.
    fn skip(&mut self) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        let mut n = 0;
        let none = std::ptr::null_mut;
        // SAFETY: the handle is open as long as `self`, `n` is written before the call returns, and the other places may be
        // null.
        let ok = unsafe {
            windows_sys::Win32::System::Pipes::PeekNamedPipe(
                self.0.as_raw_handle(),
                none(),
                0,
                std::ptr::null_mut(),
                &mut n,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        io::copy(&mut (&mut self.0).take(n as u64), &mut io::sink()).map(drop)
    }
}
#[cfg(windows)]
impl Write for Pipe {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
struct Pipe(std::os::unix::net::UnixStream);
#[cfg(unix)]
impl Pipe {
    fn open(name: &OsString) -> io::Result<Pipe> {
        let s = std::os::unix::net::UnixStream::connect(name)?;
        s.set_read_timeout(Some(Duration::from_millis(1)))?;
        Ok(Pipe(s))
    }
    /// Reads what came without waiting for more.
    fn skip(&mut self) -> io::Result<()> {
        let mut b = [0; 4096];
        loop {
            match self.0.read(&mut b) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(_) => {}
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}
#[cfg(unix)]
impl Write for Pipe {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
