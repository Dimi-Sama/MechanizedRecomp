//! The guest's 4 GB address space as one host reservation.
//!
//! Only committed host pages use memory. An access outside them faults on the host. A 32-bit guest address cannot
//! leave the reservation. When a host page is larger than a guest page, checked access still uses guest pages.

mod code;
#[cfg(mech_ps5)]
mod console;
mod mirror;
#[cfg(target_os = "linux")]
mod pagemap;
#[cfg(unix)]
mod protect;
pub use code::CodeMemory;
pub use mirror::Mirror;

use anyhow::{Result, ensure};

pub const SIZE: usize = 1 << 32;
/// A vector access at the very end of the address space must not leave the reservation.
const GUARD: usize = 1 << 16;
const PAGE: u32 = 0x1000;

/// Why the system did not give memory.
#[cfg(not(mech_ps5))]
fn why() -> String {
    std::io::Error::last_os_error().to_string()
}
#[cfg(mech_ps5)]
use console::why;

/// Round the guest byte range out to host pages. The endpoints are relative to the reservation.
fn host_range(first: usize, end: usize, page: usize) -> std::ops::Range<usize> {
    first / page * page..end.next_multiple_of(page)
}

pub struct GuestMemory {
    base: *mut u8,
    host_page: usize,
    /// One bit per page, for checked access.
    committed: Vec<u64>,
}

// SAFETY: the reservation belongs to this value alone and lives until it is dropped.
unsafe impl Send for GuestMemory {}

impl GuestMemory {
    pub fn new() -> Result<GuestMemory> {
        let host_page = os::page_size()?;
        ensure!(host_page.is_power_of_two() && host_page <= GUARD, "unsupported host page size {host_page}");
        let base = os::reserve(SIZE + GUARD);
        ensure!(!base.is_null(), "cannot reserve 4 GB of address space: {}", why());
        #[cfg(unix)]
        protect::begin(base);
        Ok(GuestMemory { base, host_page, committed: vec![0; SIZE / PAGE as usize / 64] })
    }

    /// Start of the reservation, which generated code adds guest addresses to.
    pub fn base(&self) -> *mut u8 {
        self.base
    }

    /// Makes a range readable and writable. New pages are zero.
    pub fn commit(&mut self, addr: u32, len: u32) -> Result<()> {
        ensure!(len > 0, "empty range");
        let first = addr / PAGE;
        let last = (addr as u64 + len as u64 - 1) / PAGE as u64;
        ensure!(last < (SIZE / PAGE as usize) as u64, "range leaves the address space");
        let range = host_range(first as usize * PAGE as usize, (last as usize + 1) * PAGE as usize, self.host_page);
        let bytes = range.len();
        // Only where new memory replaces what was there, pages that are in use already have to be left out.
        let mut parts = vec![range.clone()];
        if os::REPLACES {
            parts = range.step_by(self.host_page).map(|at| at..at + self.host_page).collect();
            parts.retain(|p| !(p.start..p.end).step_by(PAGE as usize).any(|at| self.is_committed(at as u32, 1)));
            parts.dedup_by(|next, last| {
                last.end == next.start && {
                    last.end = next.end;
                    true
                }
            });
        }
        // Making pages writable would hide from a watch that they are written from now on.
        let _held = hold(self.base.wrapping_add(first as usize * PAGE as usize), len as usize);
        for p in parts {
            // SAFETY: the host pages are aligned and end at or before SIZE, a multiple of the host page size.
            let ok = unsafe { os::commit(self.base.add(p.start), p.len()) };
            ensure!(ok, "cannot commit {bytes} bytes: {}", why());
        }
        for p in first..=last as u32 {
            self.committed[p as usize / 64] |= 1 << (p % 64);
        }
        #[cfg(unix)]
        for n in first / 16..=last as u32 / 16 {
            if os::REPLACES || self.committed[n as usize / 4] >> (n % 4 * 16) & 0xffff == 0xffff {
                protect::whole(self.base, n as usize * 16 * PAGE as usize);
            }
        }
        Ok(())
    }

    pub fn is_committed(&self, addr: u32, len: usize) -> bool {
        let last = addr as u64 + len.max(1) as u64 - 1;
        last < SIZE as u64
            && (addr / PAGE..=last as u32 / PAGE).all(|p| self.committed[p as usize / 64] >> (p % 64) & 1 != 0)
    }

    pub fn get(&self, addr: u32, len: usize) -> Option<&[u8]> {
        // SAFETY: the pages are committed, and writes need `&mut self`.
        self.is_committed(addr, len).then(|| unsafe { std::slice::from_raw_parts(self.base.add(addr as usize), len) })
    }

    pub fn get_mut(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
        // SAFETY: the pages are committed and `self` is borrowed exclusively.
        self.is_committed(addr, len)
            .then(|| unsafe { std::slice::from_raw_parts_mut(self.base.add(addr as usize), len) })
    }
}

/// Notices which pages of a [`GuestMemory`] were written.
pub struct Watch {
    base: *mut u8,
    /// For each page, the number of the question that found it written last.
    seen: Vec<u32>,
    count: u32,
    found: Vec<*mut core::ffi::c_void>,
    /// Used where the system does not note written pages itself.
    #[cfg(unix)]
    protect: Option<protect::Protect>,
}

/// Guest memory that the system itself is about to write to, as in `read`, at its host address. Has to live until that is
/// done; the range counts as written.
#[cfg(unix)]
pub use protect::{FAULTS, Held, hold, trial};
#[cfg(windows)]
pub struct Held;
#[cfg(windows)]
pub fn hold(_: *const u8, _: usize) -> Held {
    Held
}
// SAFETY: the pointers are only addresses here; nothing is read or written through them.
unsafe impl Send for Watch {}

impl Watch {
    /// The memory must outlive the watch, and only one watch of it may exist: asking resets what the system noted.
    pub fn new(base: *mut u8) -> Watch {
        // For comparing: `MECH_PROTECT=1` protects pages where it is not needed, and 0 lets nobody say what was written.
        let wish = std::env::var("MECH_PROTECT").ok();
        // Write tracking uses the OS page size as its unit. Fall back to content checks on hosts with larger pages.
        let pages = if wish.as_deref() != Some("0") && os::page_size().ok() == Some(PAGE as usize) {
            SIZE / PAGE as usize
        } else {
            0
        };
        #[cfg(unix)]
        let protect = (wish.as_deref() == Some("1") || wish.is_none() && !os::tells())
            .then(|| protect::Protect::new(base))
            .flatten();
        Watch {
            base,
            seen: vec![0; pages],
            count: 0,
            found: Vec::new(),
            #[cfg(unix)]
            protect,
        }
    }
    /// For tests: closes chunks again at each question, however often they are written.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn impatient(&mut self) {
        if let Some(p) = &mut self.protect {
            p.impatient();
        }
    }
    /// A number that stays the same for this range of committed pages until something writes to a page of it. `None`
    /// if the system cannot tell. Writes after the call show up in the next one.
    pub fn version(&mut self, addr: u32, len: u32) -> Option<u32> {
        #[cfg(unix)]
        if let Some(p) = &mut self.protect {
            return p.version(addr, len);
        }
        let first = addr / PAGE;
        let last = u32::try_from((addr as u64 + len.max(1) as u64 - 1) / PAGE as u64).ok()?;
        if last as usize >= self.seen.len() {
            return None;
        }
        let pages = (last + 1 - first) as usize;
        self.found.resize(self.found.len().max(pages), std::ptr::null_mut());
        // SAFETY: the pages are inside the reservation, as just checked; the list has room for each of them.
        let n = unsafe { os::written(self.base.add((first * PAGE) as usize), pages, &mut self.found)? };
        if n > 0 {
            self.count = self.count.checked_add(1)?;
            for p in &self.found[..n] {
                self.seen[(*p as usize - self.base as usize) / PAGE as usize] = self.count;
            }
        }
        self.seen[first as usize..=last as usize].iter().copied().max()
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        #[cfg(unix)]
        protect::end(self.base);
        // SAFETY: `base` came from `reserve` with this size and is not used again.
        unsafe { os::release(self.base, SIZE + GUARD) }
    }
}

#[cfg(windows)]
mod os {
    use windows_sys::Win32::System::Memory::*;
    /// From `memoryapi.h` and `winnt.h`; the crate leaves them out.
    const MEM_WRITE_WATCH: u32 = 0x20_0000;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    pub const REPLACES: bool = false;

    pub fn page_size() -> anyhow::Result<usize> {
        Ok(super::PAGE as usize)
    }

    pub fn reserve(len: usize) -> *mut u8 {
        // SAFETY: asks for new address space only.
        unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_WRITE_WATCH, PAGE_NOACCESS).cast() }
    }
    /// # Safety
    /// The range must be inside a reservation made by [`reserve`].
    pub unsafe fn commit(at: *mut u8, len: usize) -> bool {
        unsafe { !VirtualAlloc(at.cast(), len, MEM_COMMIT, PAGE_READWRITE).is_null() }
    }
    /// Lists the pages written since the last call for them.
    ///
    /// # Safety
    /// The pages must be inside a reservation made by [`reserve`].
    pub unsafe fn written(at: *mut u8, pages: usize, list: &mut [*mut core::ffi::c_void]) -> Option<usize> {
        let (mut n, mut size) = (list.len().min(pages), 0);
        let len = pages * super::PAGE as usize;
        let list = list.as_mut_ptr();
        // SAFETY: the caller gives pages of a reservation, and `n` is no more than `list` has room for.
        (unsafe { GetWriteWatch(WRITE_WATCH_FLAG_RESET, at.cast(), len, list, &mut n, &mut size) } == 0).then_some(n)
    }
    /// # Safety
    /// `at` must come from [`reserve`] and not be used afterwards.
    pub unsafe fn release(at: *mut u8, _: usize) {
        // SAFETY: the caller gives the start of a reservation that nothing uses any more.
        unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) };
    }
}

#[cfg(mech_ps5)]
mod os {
    use super::console;
    /// Each call for a range puts new memory there.
    pub const REPLACES: bool = true;
    pub fn tells() -> bool {
        false
    }

    /// Pages are smaller, but this is what memory is given out in.
    pub fn page_size() -> anyhow::Result<usize> {
        Ok(console::UNIT)
    }
    pub fn reserve(len: usize) -> *mut u8 {
        console::reserve(len, 16 << 20)
    }
    /// # Safety
    /// The range must be inside a reservation made by [`reserve`], and not in use.
    pub unsafe fn commit(at: *mut u8, len: usize) -> bool {
        // SAFETY: as the caller promises.
        unsafe { console::back(at, len, [(0, 0, len)].into_iter()) }
    }
    /// # Safety
    /// None needed; the signature is the same for every system.
    pub unsafe fn written(_: *mut u8, _: usize, _: &mut [*mut core::ffi::c_void]) -> Option<usize> {
        None
    }
    /// # Safety
    /// `at` must come from [`reserve`] with this length and not be used afterwards.
    pub unsafe fn release(at: *mut u8, len: usize) {
        // SAFETY: as the caller promises.
        unsafe { console::release(at, len) }
    }
}

#[cfg(all(unix, not(mech_ps5)))]
mod os {
    pub const REPLACES: bool = false;
    /// Whether the system notes which pages are written.
    pub fn tells() -> bool {
        #[cfg(target_os = "linux")]
        return super::pagemap::tells();
        #[cfg(not(target_os = "linux"))]
        return false;
    }
    /// Pages are watched in pieces of this size, which must not reach into memory of anybody else.
    pub const ALIGN: usize = 16 << 20;

    pub fn page_size() -> anyhow::Result<usize> {
        static SIZE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        SIZE.get_or_init(|| {
            // SAFETY: sysconf reads a property of the host and takes no pointers.
            let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            usize::try_from(size).ok().filter(|n| *n > 0)
        })
        .ok_or_else(|| anyhow::anyhow!("could not read host page size"))
    }

    pub fn reserve(len: usize) -> *mut u8 {
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
        #[cfg(target_os = "linux")]
        let flags = flags | libc::MAP_NORESERVE;
        // SAFETY: asks for new address space only.
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len + ALIGN, libc::PROT_NONE, flags, -1, 0) };
        if p == libc::MAP_FAILED {
            return std::ptr::null_mut();
        }
        let skip = p.cast::<u8>().align_offset(ALIGN);
        // SAFETY: gives back what lies before and behind the aligned part, which nothing uses yet.
        unsafe {
            let at = p.cast::<u8>().add(skip);
            if skip > 0 {
                libc::munmap(p, skip);
            }
            libc::munmap(at.add(len).cast(), ALIGN - skip);
            at
        }
    }
    /// # Safety
    /// The range must be inside a reservation made by [`reserve`].
    pub unsafe fn commit(at: *mut u8, len: usize) -> bool {
        // SAFETY: the caller gives a range inside our own reservation.
        unsafe { libc::mprotect(at.cast(), len, libc::PROT_READ | libc::PROT_WRITE) == 0 }
    }
    /// Lists the pages written since the last call for them, like the function for Windows. `None` where the system cannot
    /// tell: that takes Linux 6.7.
    ///
    /// # Safety
    /// The pages must be inside a reservation made by [`reserve`], and committed.
    #[cfg(target_os = "linux")]
    pub unsafe fn written(at: *mut u8, pages: usize, found: &mut [*mut core::ffi::c_void]) -> Option<usize> {
        super::pagemap::written(at, pages, found)
    }
    /// # Safety
    /// None needed; the signature is the same for every system.
    #[cfg(not(target_os = "linux"))]
    pub unsafe fn written(_: *mut u8, _: usize, _: &mut [*mut core::ffi::c_void]) -> Option<usize> {
        None
    }
    /// # Safety
    /// `at` must come from [`reserve`] with this length and not be used afterwards.
    pub unsafe fn release(at: *mut u8, len: usize) {
        // SAFETY: the caller gives a whole reservation that nothing uses any more.
        unsafe { libc::munmap(at.cast(), len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_changes_the_version_of_its_page() {
        let mut m = GuestMemory::new().unwrap();
        m.commit(0x2_0000, 0x4000).unwrap();
        m.get_mut(0x2_0000, 0x4000).unwrap().fill(1);
        let mut w = Watch::new(m.base());
        let (all, last) = (w.version(0x2_0000, 0x4000), w.version(0x2_3000, 0x1000));
        if !cfg!(any(windows, target_os = "linux")) || m.host_page != PAGE as usize {
            assert_eq!(all, None);
            assert_eq!(last, None);
            return;
        }
        if cfg!(target_os = "linux") && all.is_none() {
            eprintln!("this system cannot tell which pages were written");
            return;
        }
        assert!(all.is_some());
        assert_eq!(all, w.version(0x2_0000, 0x4000));
        m.get_mut(0x2_1ffc, 4).unwrap().fill(2);
        // Asking for one range must not hide the write from another that shares the page.
        let part = w.version(0x2_1000, 0x1000);
        assert!(part > all);
        assert_eq!(part, w.version(0x2_0000, 0x4000));
        assert_eq!(last, w.version(0x2_3000, 0x1000));
    }

    #[test]
    fn rounds_to_host_pages_without_extending_the_guest_range() {
        assert_eq!(host_range(0x1000, 0x3000, 0x1000), 0x1000..0x3000);
        assert_eq!(host_range(0x1000, 0x3000, 0x4000), 0..0x4000);
        assert_eq!(host_range(0x3000, 0x5000, 0x4000), 0..0x8000);
        assert_eq!(host_range(SIZE - 0x1000, SIZE, 0x4000), SIZE - 0x4000..SIZE);

        // Exercise the 16 KiB policy on 4 KiB test hosts as well.
        let mut memory = GuestMemory::new().unwrap();
        memory.host_page = memory.host_page.max(0x4000);
        memory.commit(0x1000, 0x1000).unwrap();
        memory.get_mut(0x1000, 1).unwrap()[0] = 17;
        assert!(!memory.is_committed(0x2000, 1));
        memory.commit(0x2000, 0x1000).unwrap();
        assert_eq!(memory.get(0x2000, 1), Some([0].as_slice()));
        assert_eq!(memory.get(0x1000, 1), Some([17].as_slice()));
    }

    #[test]
    fn only_committed_pages_are_reachable() {
        let mut m = GuestMemory::new().unwrap();
        m.commit(0x1_0ff0, 0x20).unwrap();
        m.get_mut(0x1_0ffe, 4).unwrap().copy_from_slice(b"abcd");
        assert_eq!(m.get(0x1_1000, 2).unwrap(), b"cd");
        assert!(m.get(0x1_1ffe, 4).is_none());
        assert!(m.get(0xffff_fffe, 4).is_none());
        assert!(m.commit(0xffff_f000, 0x2000).is_err());
        m.commit(0xffff_f000, 0x1000).unwrap();
        assert!(m.get(0xffff_fffc, 4).is_some());
    }
}
