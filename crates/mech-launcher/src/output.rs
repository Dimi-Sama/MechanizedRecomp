//! What the game prints goes to `logs/game.log` in the data folder. The logs of the two runs before are kept.

use std::fs::File;
use std::path::Path;

/// From here on everything that this process prints goes to the log.
pub fn to_log(data: &Path) -> std::io::Result<()> {
    let folder = data.join("logs");
    std::fs::create_dir_all(&folder)?;
    let name = |n: u32| folder.join(if n == 0 { "game.log".into() } else { format!("game.{n}.log") });
    for n in [1, 0] {
        // Fails when there is none yet.
        let _ = std::fs::rename(name(n), name(n + 1));
    }
    redirect(File::create(name(0))?)
}

#[cfg(windows)]
fn redirect(f: File) -> std::io::Result<()> {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
    let h = f.into_raw_handle();
    for to in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: the handle is open for writing, and nobody owns it any more, so it stays open until the process ends.
        if unsafe { SetStdHandle(to, h) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn redirect(f: File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    for to in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        // SAFETY: both are numbers of files; `dup2` makes the second one mean what the first does.
        if unsafe { libc::dup2(f.as_raw_fd(), to) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Begins a log, and tells whose it is.
pub fn first_line(process: u32) -> String {
    format!("MechanizedRecomp {}, process {process}", crate::report::BUILD)
}

/// Adds how the game ended to its log, which it can not always write itself.
pub fn last_line(data: &Path, end: std::process::ExitStatus) {
    use std::io::Write;
    let log = std::fs::OpenOptions::new().append(true).open(data.join("logs/game.log"));
    let _ = log.and_then(|mut f| writeln!(f, "the launcher saw: {end}"));
}

/// True once this process has a window and draws in it, from its log.
pub fn drawing(data: &Path, process: u32) -> bool {
    let text = std::fs::read(data.join("logs/game.log")).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    text.lines().next() == Some(&first_line(process)) && text.lines().any(|l| l.starts_with("drawing on "))
}

/// Why the last run stopped, from its log.
pub fn reason(data: &Path) -> String {
    let log = data.join("logs/game.log");
    why(&String::from_utf8_lossy(&std::fs::read(&log).unwrap_or_default()))
        .unwrap_or_else(|| format!("Its log does not say why: {}", log.display()))
}

fn why(log: &str) -> Option<String> {
    let telling = |l: &&str| ["stopped after", "Error:", "thread '"].iter().any(|s| l.starts_with(s));
    let mut lines = log.lines().skip_while(|l| !telling(l));
    let first = lines.next()?;
    // The reason of a panic is on the line below.
    let more = if first.starts_with("thread '") { lines.next().unwrap_or_default() } else { "" };
    Some(format!("{first} {more}").trim().chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_reason() {
        assert_eq!(
            why("a\nstopped after 3 s on x: no such file\n  r0 0"),
            Some("stopped after 3 s on x: no such file".into())
        );
        assert_eq!(
            why("thread 'main' panicked at a.rs:1:\nindex out of bounds"),
            Some("thread 'main' panicked at a.rs:1: index out of bounds".into())
        );
        assert_eq!(why("309 of 491 imported functions are written"), None);
    }
}
