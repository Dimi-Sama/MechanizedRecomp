//! Memory on a PS5, for builds with `--cfg mech_ps5`.
//!
//! `mmap` draws from a small budget there and gives nothing executable. Large things live in direct memory: it is taken
//! from the system by its physical place and mapped at addresses that were reserved before. It is not empty when it comes.
//! What the system allows is described in `docs/ps5-port.md`.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

/// Direct memory comes in units of this size.
pub const UNIT: usize = 1 << 16;
const READ: i32 = 1;
const WRITE: i32 = 2;
const RUN: i32 = 4;
const FIXED: i32 = 0x10;
/// The kind of memory that only the processor uses.
const KIND: i32 = 12;
/// Addresses without a wish can end up where the graphics driver wants its own. From here on much is free.
const FROM: usize = 0x10_0000_0000;

unsafe extern "C" {
    fn sceKernelGetDirectMemorySize() -> i64;
    #[cfg(not(mech_ps5_payload))]
    fn sceKernelAllocateDirectMemory(from: i64, to: i64, len: usize, align: usize, kind: i32, place: *mut i64) -> i32;
    /// A payload has no direct memory of its own, and takes from what belongs to the running application.
    #[cfg(mech_ps5_payload)]
    #[link_name = "sceKernelAllocateDirectMemoryForApp"]
    fn sceKernelAllocateDirectMemory(from: i64, to: i64, len: usize, align: usize, kind: i32, place: *mut i64) -> i32;
    fn sceKernelReleaseDirectMemory(place: i64, len: usize) -> i32;
    fn sceKernelMapDirectMemory(
        at: *mut *mut c_void,
        len: usize,
        how: i32,
        flags: i32,
        place: i64,
        align: usize,
    ) -> i32;
    fn sceKernelReserveVirtualRange(at: *mut *mut c_void, len: usize, flags: i32, align: usize) -> i32;
    fn sceKernelMprotect(at: *const c_void, len: usize, how: i32) -> i32;
    fn sceKernelMunmap(at: *mut c_void, len: usize) -> i32;
}

/// The last call that failed, and its answer.
static FAILED: Mutex<&str> = Mutex::new("nothing");
static ANSWER: AtomicI32 = AtomicI32::new(0);
/// Why something did not work, for messages.
pub fn why() -> String {
    format!("{} answered {:#x}", FAILED.lock().unwrap(), ANSWER.load(Relaxed))
}
fn good(what: &'static str, answer: i32) -> bool {
    if answer != 0 {
        *FAILED.lock().unwrap() = what;
        ANSWER.store(answer, Relaxed);
    }
    answer == 0
}

/// Physical places and sizes of what is mapped, by address.
static TAKEN: Mutex<BTreeMap<usize, (i64, usize)>> = Mutex::new(BTreeMap::new());

/// Address space that nothing is behind yet. Null if there is none.
pub fn reserve(len: usize, align: usize) -> *mut u8 {
    let mut at = FROM as *mut c_void;
    // SAFETY: asks for new address space only. Without `FIXED` the address is a wish.
    let answer = unsafe { sceKernelReserveVirtualRange(&mut at, len.next_multiple_of(UNIT), 0, align.max(UNIT)) };
    if good("sceKernelReserveVirtualRange", answer) { at.cast() } else { std::ptr::null_mut() }
}

/// Puts new memory, all zeros, behind parts of a reservation: `(offset in it, offset in the memory, length)` for each view. All are
/// multiples of [`UNIT`].
///
/// # Safety
/// The views must lie inside a reservation made by [`reserve`], and nothing may use what is there.
pub unsafe fn back(at: *mut u8, len: usize, views: impl Iterator<Item = (usize, usize, usize)>) -> bool {
    let mut place = 0;
    // SAFETY: `place` lives through the call.
    let answer =
        unsafe { sceKernelAllocateDirectMemory(0, sceKernelGetDirectMemorySize(), len, UNIT, KIND, &mut place) };
    if !good("sceKernelAllocateDirectMemory", answer) {
        return false;
    }
    let mut first = None;
    for (to, from, n) in views {
        let wish = at.wrapping_add(to);
        let mut got = wish.cast();
        // SAFETY: the caller owns this part of a reservation, and the memory is as long as the view needs.
        let answer = unsafe { sceKernelMapDirectMemory(&mut got, n, READ | WRITE, FIXED, place + from as i64, UNIT) };
        if !good("sceKernelMapDirectMemory", answer) {
            // What is mapped already goes with the reservation, and the memory when nothing shows it any more.
            TAKEN.lock().unwrap().insert(first.unwrap_or(wish as usize), (place, len));
            return false;
        }
        first = first.or(Some(wish as usize));
        // SAFETY: just mapped for writing, and nobody else knows it.
        unsafe { wish.write_bytes(0, n) };
    }
    TAKEN.lock().unwrap().insert(first.unwrap_or(at as usize), (place, len));
    true
}

/// Whether memory may be written. For a signal handler as well, so it keeps no record of what went wrong.
///
/// # Safety
/// The range must have been given by [`back`].
pub unsafe fn allow(at: *mut c_void, len: usize, write: bool) -> bool {
    // SAFETY: the caller owns the memory.
    unsafe { sceKernelMprotect(at, len, READ | if write { WRITE } else { 0 }) == 0 }
}

/// Lets memory be run, and written too if `write` is set.
///
/// # Safety
/// The range must have been given by [`back`].
pub unsafe fn run(at: *mut u8, len: usize, write: bool) -> bool {
    let how = READ | RUN | if write { WRITE } else { 0 };
    // SAFETY: the caller owns the memory.
    good("sceKernelMprotect", unsafe { sceKernelMprotect(at.cast(), len.next_multiple_of(UNIT), how) })
}

/// Gives back a whole reservation with everything behind it.
///
/// # Safety
/// `at` must come from [`reserve`] with this length, and nothing may use it afterwards.
pub unsafe fn release(at: *mut u8, len: usize) {
    let len = len.next_multiple_of(UNIT);
    // SAFETY: the caller owns the range.
    unsafe { sceKernelMunmap(at.cast(), len) };
    let mut all = TAKEN.lock().unwrap();
    let mut rest = all.split_off(&(at as usize));
    all.append(&mut rest.split_off(&(at as usize + len)));
    for (place, len) in rest.into_values() {
        // SAFETY: all views of it are gone.
        unsafe { sceKernelReleaseDirectMemory(place, len) };
    }
}
