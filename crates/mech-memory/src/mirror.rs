//! Memory that comes again before and after itself.
//!
//! An SPU cuts every address to the size of its local store. With the same memory on both sides of it, an address needs
//! to be cut only once, and offsets from it stay valid even where they pass the end.

use anyhow::{Result, ensure};

/// `len` bytes that are seen three times in a row, and `extra` bytes after them. All zeros at the start.
pub struct Mirror {
    start: *mut u8,
    len: usize,
    extra: usize,
}
// SAFETY: the memory belongs to this value and lives until it is dropped.
unsafe impl Send for Mirror {}

impl Mirror {
    /// Both sizes must be multiples of 64 KB, the unit in which Windows places views.
    pub fn new(len: usize, extra: usize) -> Result<Mirror> {
        assert!(len > 0 && (len | extra).is_multiple_of(1 << 16));
        let start = os::map(len, extra);
        ensure!(!start.is_null(), "cannot map a local store: {}", crate::why());
        Ok(Mirror { start, len, extra })
    }
    /// The second of the three. Valid from `len` bytes before it to `2 * len + extra` bytes after it.
    pub fn middle(&self) -> *mut u8 {
        // SAFETY: inside the mapping.
        unsafe { self.start.add(self.len) }
    }
}
impl Drop for Mirror {
    fn drop(&mut self) {
        // SAFETY: made by `map` with these sizes, and not used again.
        unsafe { os::unmap(self.start, self.len, self.extra) }
    }
}

/// Where each view lies, and where in the memory behind it starts what it shows.
fn views(len: usize, extra: usize) -> impl Iterator<Item = (usize, usize, usize)> {
    [(0, 0, len), (len, 0, len), (2 * len, 0, len), (3 * len, len, extra)].into_iter().filter(|v| v.2 > 0)
}

#[cfg(windows)]
mod os {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::*;

    pub fn map(len: usize, extra: usize) -> *mut u8 {
        let size = (len + extra) as u64;
        // SAFETY: new memory, which nothing else knows. Every view is checked, and undone if a later one fails.
        unsafe {
            let (high, low) = ((size >> 32) as u32, size as u32);
            let file =
                CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, high, low, std::ptr::null());
            if file.is_null() {
                return std::ptr::null_mut();
            }
            let mut found = std::ptr::null_mut::<u8>();
            // Another thread may take the place between finding and using it.
            for _ in 0..100 {
                let place = VirtualAlloc(std::ptr::null(), 3 * len + extra, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
                if place.is_null() {
                    break;
                }
                VirtualFree(place.cast(), 0, MEM_RELEASE);
                let mut done = Vec::new();
                for (at, from, n) in super::views(len, extra) {
                    let v = MapViewOfFileEx(file, FILE_MAP_ALL_ACCESS, 0, from as u32, n, place.add(at).cast());
                    if v.Value.is_null() {
                        break;
                    }
                    done.push(v);
                }
                if done.len() == super::views(len, extra).count() {
                    found = place;
                    break;
                }
                for v in done {
                    UnmapViewOfFile(v);
                }
            }
            // The views keep the memory.
            CloseHandle(file);
            found
        }
    }
    /// # Safety
    /// `start` must come from [`map`] with the same sizes and not be used afterwards.
    pub unsafe fn unmap(start: *mut u8, len: usize, extra: usize) {
        for (at, ..) in super::views(len, extra) {
            // SAFETY: the start of a view.
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: start.add(at).cast() }) };
        }
    }
}

#[cfg(mech_ps5)]
mod os {
    use crate::console;

    pub fn map(len: usize, extra: usize) -> *mut u8 {
        let start = console::reserve(3 * len + extra, console::UNIT);
        // SAFETY: the views lie in the new reservation, which nothing else knows.
        if !start.is_null() && !unsafe { console::back(start, len + extra, super::views(len, extra)) } {
            // SAFETY: as above.
            unsafe { console::release(start, 3 * len + extra) };
            return std::ptr::null_mut();
        }
        start
    }
    /// # Safety
    /// `start` must come from [`map`] with the same sizes and not be used afterwards.
    pub unsafe fn unmap(start: *mut u8, len: usize, extra: usize) {
        // SAFETY: as the caller promises.
        unsafe { console::release(start, 3 * len + extra) }
    }
}

#[cfg(all(unix, not(mech_ps5)))]
mod os {
    pub fn map(len: usize, extra: usize) -> *mut u8 {
        let size = 3 * len + extra;
        // SAFETY: the views replace parts of a reservation of our own that nothing else knows.
        unsafe {
            let file = libc::memfd_create(c"local store".as_ptr(), libc::MFD_CLOEXEC);
            if file < 0 {
                return std::ptr::null_mut();
            }
            let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
            #[cfg(target_os = "linux")]
            let flags = flags | libc::MAP_NORESERVE;
            let place = libc::mmap(std::ptr::null_mut(), size, libc::PROT_NONE, flags, -1, 0);
            let mut good = place != libc::MAP_FAILED && libc::ftruncate(file, (len + extra) as libc::off_t) == 0;
            for (at, from, n) in super::views(len, extra).filter(|_| place != libc::MAP_FAILED) {
                let to = place.cast::<u8>().add(at).cast();
                let how = libc::MAP_SHARED | libc::MAP_FIXED;
                let v = libc::mmap(to, n, libc::PROT_READ | libc::PROT_WRITE, how, file, from as libc::off_t);
                good &= v != libc::MAP_FAILED;
            }
            libc::close(file);
            if good {
                return place.cast();
            }
            if place != libc::MAP_FAILED {
                libc::munmap(place, size);
            }
            std::ptr::null_mut()
        }
    }
    /// # Safety
    /// `start` must come from [`map`] with the same sizes and not be used afterwards.
    pub unsafe fn unmap(start: *mut u8, len: usize, extra: usize) {
        // SAFETY: the whole mapping, which nothing uses any more.
        unsafe { libc::munmap(start.cast(), 3 * len + extra) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_shows_on_both_sides() {
        let len = 1 << 18;
        let m = Mirror::new(len, 1 << 16).unwrap();
        // SAFETY: all addresses are in the range that `middle` promises.
        unsafe {
            let p = m.middle();
            p.add(16).write_volatile(7);
            assert_eq!(p.add(16 + len).read_volatile(), 7);
            assert_eq!(p.sub(len - 16).read_volatile(), 7);
            p.add(2 * len + 100).write_volatile(9);
            assert_eq!(p.add(100).read_volatile(), 0);
            assert_eq!(p.add(2 * len + 100).read_volatile(), 9);
        }
    }
}
