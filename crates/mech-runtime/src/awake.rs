//! Keeps the screen on while the game has a window. Systems count keys and the mouse as somebody being there, but not
//! always a controller, so the screen went dark in the middle of a fight.

/// Lasts until the process ends. Call it on the window's thread, which lives as long.
#[cfg(windows)]
pub fn stay() {
    use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, SetThreadExecutionState};
    // SAFETY: it takes only flags, and the request ends with the thread.
    if unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED) } == 0 {
        eprintln!("note: Windows does not keep the screen on");
    }
}

/// Lasts until the process ends.
#[cfg(unix)]
pub fn stay() {
    use std::process::{Command, Stdio};
    // `cat` ends when nobody holds the other end of its input any more, however this process came to its end.
    let helper = Command::new("systemd-inhibit")
        .args(["--what=idle", "--who=MechanizedRecomp", "--why=The game is running", "--mode=block", "cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn();
    match helper {
        // Never closed on purpose.
        Ok(mut h) => std::mem::forget(h.stdin.take()),
        Err(e) => eprintln!("note: the screen may go dark while nobody touches a key: systemd-inhibit: {e}"),
    }
}
