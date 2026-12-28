//! The whole screen of a PS5. There is no window, and the renderer opens the screen itself.

use std::time::Duration;

/// A message of the system in a corner of the screen, as it wants it.
#[repr(C)]
struct Message {
    unknown: [u8; 45],
    text: [u8; 3075],
}

unsafe extern "C" {
    fn sceKernelSendNotificationRequest(kind: i32, what: *const Message, size: usize, wait: i32) -> i32;
    fn sceSystemServiceHideSplashScreen() -> i32;
    fn sceSystemServiceParamGetInt(which: i32, value: *mut i32) -> i32;
    fn sceSystemServiceLoadExec(path: *const std::ffi::c_char, args: *const *const std::ffi::c_char) -> i32;
}

/// `None` in runs without a picture.
pub fn handles() -> Option<mech_video::Window> {
    (!headless()).then_some(mech_video::Window)
}

/// `MECH_HEADLESS` runs without a picture.
pub fn headless() -> bool {
    std::env::var_os("MECH_HEADLESS").is_some()
}

/// Shows a short text on the screen, also before there is a picture and after it is gone.
pub fn tell(text: &str) {
    let mut m = Box::new(Message { unknown: [0; 45], text: [0; 3075] });
    let mut n = text.len().min(m.text.len() - 1);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    m.text[..n].copy_from_slice(&text.as_bytes()[..n]);
    // SAFETY: the message is as long as it says and ends with a zero, and the system copies it.
    unsafe { sceKernelSendNotificationRequest(0, &*m, size_of::<Message>(), 0) };
}

/// There is a picture, so the system's own one can go, which would stay before it.
pub fn ready() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: takes nothing.
        let answer = unsafe { sceSystemServiceHideSplashScreen() };
        if answer != 0 {
            eprintln!("note: the system's first picture may stay: {answer:#x}");
        }
    });
}

/// `None` for languages that the game does not have.
pub fn language() -> Option<&'static str> {
    let mut n = -1;
    // SAFETY: `n` lives through the call. 1 asks for the language.
    let answer = unsafe { sceSystemServiceParamGetInt(1, &mut n) };
    if answer != 0 {
        eprintln!("note: the system does not tell its language: {answer:#x}");
        return None;
    }
    Some(match n {
        // The second number is that of another country.
        1 | 18 => "english",
        2 | 22 => "french",
        3 | 20 => "spanish",
        4 => "german",
        5 => "italian",
        _ => return None,
    })
}

/// Never returns.
pub fn run(_: String) -> ! {
    ready();
    loop {
        std::thread::park();
    }
}

/// `exit` is not allowed there: the system has to be asked, and ends the process a little later.
pub fn leave() -> ! {
    // SAFETY: a fixed text, and no arguments.
    let answer = unsafe { sceSystemServiceLoadExec(c"exit".as_ptr(), std::ptr::null()) };
    if answer != 0 {
        eprintln!("the system does not end the program: {answer:#x}");
    }
    loop {
        std::thread::sleep(Duration::from_millis(100));
    }
}
