//! The guest's 4 GB address space as one host reservation.
//!
//! Only committed ranges use memory. An access outside them faults on the host, so a wild guest pointer is caught
//! where it happens, and generated code needs no bounds checks: a 32-bit guest address cannot leave the reservation.

use anyhow::{Result, ensure};

pub const SIZE: usize = 1 << 32;
/// A vector access at the very end of the address space must not leave the reservation.
const GUARD: usize = 1 << 16;
const PAGE: u32 = 0x1000;

pub struct GuestMemory {
    base: *mut u8,
    /// One bit per page, for checked access.
    committed: Vec<u64>,
}

// SAFETY: the reservation belongs to this value alone and lives until it is dropped.
unsafe impl Send for GuestMemory {}

impl GuestMemory {
    pub fn new() -> Result<GuestMemory> {
        let base = os::reserve(SIZE + GUARD);
        ensure!(!base.is_null(), "cannot reserve 4 GB of address space: {}", std::io::Error::last_os_error());
        Ok(GuestMemory { base, committed: vec![0; SIZE / PAGE as usize / 64] })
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
        let bytes = (last as usize + 1 - first as usize) * PAGE as usize;
        // SAFETY: the page range was just checked to be inside the reservation.
        let ok = unsafe { os::commit(self.base.add((first * PAGE) as usize), bytes) };
        ensure!(ok, "cannot commit {bytes} bytes: {}", std::io::Error::last_os_error());
        for p in first..=last as u32 {
            self.committed[p as usize / 64] |= 1 << (p % 64);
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

impl Drop for GuestMemory {
    fn drop(&mut self) {
        // SAFETY: `base` came from `reserve` with this size and is not used again.
        unsafe { os::release(self.base, SIZE + GUARD) }
    }
}

#[cfg(windows)]
mod os {
    use windows_sys::Win32::System::Memory::*;
    pub fn reserve(len: usize) -> *mut u8 {
        // SAFETY: asks for new address space only.
        unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_NOACCESS).cast() }
    }
    /// # Safety
    /// The range must be inside a reservation made by [`reserve`].
    pub unsafe fn commit(at: *mut u8, len: usize) -> bool {
        unsafe { !VirtualAlloc(at.cast(), len, MEM_COMMIT, PAGE_READWRITE).is_null() }
    }
    /// # Safety
    /// `at` must come from [`reserve`] and not be used afterwards.
    pub unsafe fn release(at: *mut u8, _: usize) {
        unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) };
    }
}

#[cfg(unix)]
mod os {
    pub fn reserve(len: usize) -> *mut u8 {
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
        // SAFETY: asks for new address space only.
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_NONE, flags, -1, 0) };
        if p == libc::MAP_FAILED { std::ptr::null_mut() } else { p.cast() }
    }
    /// # Safety
    /// The range must be inside a reservation made by [`reserve`].
    pub unsafe fn commit(at: *mut u8, len: usize) -> bool {
        unsafe { libc::mprotect(at.cast(), len, libc::PROT_READ | libc::PROT_WRITE) == 0 }
    }
    /// # Safety
    /// `at` must come from [`reserve`] with this length and not be used afterwards.
    pub unsafe fn release(at: *mut u8, len: usize) {
        unsafe { libc::munmap(at.cast(), len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
