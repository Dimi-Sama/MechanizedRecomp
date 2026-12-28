//! Whether Rust's standard library works in a title. Builds a static library to link into one:
//! `tools/ps5/build_probe.sh` does it.
//!
//! Does what the engine needs from the standard library: heap, threads, thread-local values, a clock, a file.
mod engine;

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char};
use std::io::Write;
thread_local!(static OWN: Cell<u32> = const { Cell::new(1) });

/// 0 if all is well, else the number of the step that failed. Writes a small file at `path`.
///
/// # Safety
/// `path` must be a string that ends with a zero.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mech_ps5_rust_probe(path: *const c_char) -> u32 {
    let begin = std::time::Instant::now();
    OWN.set(2);
    let t = std::thread::Builder::new().stack_size(1 << 20).spawn(|| {
        let v: Vec<u64> = (0..1000).collect();
        (OWN.get(), v.iter().sum::<u64>())
    });
    let Ok(t) = t else { return 1 };
    if t.join().ok() != Some((1, 499_500)) {
        return 2;
    }
    if OWN.get() != 2 {
        return 3;
    }
    // SAFETY: the caller promises it.
    let path = unsafe { CStr::from_ptr(path) };
    let file = std::fs::File::create(&*path.to_string_lossy());
    if file.and_then(|mut f| writeln!(f, "after {:?}", begin.elapsed())).is_err() {
        return 4;
    }
    0
}

/// Tries parts of the engine and tells `say` of each step. Gives the number of failed steps. Writes a small file at `path`.
///
/// # Safety
/// `path` must be a string that ends with a zero, and `say` a function that takes such a string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mech_ps5_engine_probe(path: *const c_char, say: extern "C" fn(*const c_char)) -> u32 {
    // SAFETY: the caller promises it.
    let path = unsafe { CStr::from_ptr(path) }.to_string_lossy();
    engine::check(&path, &|m| say(CString::new(m).unwrap_or_default().as_ptr()))
}
