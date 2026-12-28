//! Memory that the processor may run.

use anyhow::{Result, ensure};

/// Pages that can be read and run, and written too if they were asked for that way. All zeros at the start.
pub struct CodeMemory {
    #[cfg(not(mech_ps5))]
    pages: region::Allocation,
    #[cfg(mech_ps5)]
    pages: (*mut u8, usize),
}
// SAFETY: the pages belong to this value and stay where they are. Who writes to them is the matter of its owner.
unsafe impl Send for CodeMemory {}
// SAFETY: as above.
unsafe impl Sync for CodeMemory {}

impl CodeMemory {
    /// Can be written while other parts of it run.
    pub fn open(len: usize) -> Result<CodeMemory> {
        let m = CodeMemory::writable(len)?;
        m.run(true)?;
        Ok(m)
    }
    /// Holds this code and is not written any more.
    pub fn with(code: &[u8]) -> Result<CodeMemory> {
        let m = CodeMemory::writable(code.len())?;
        // SAFETY: as long as the code, writable, and not shared yet.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), m.start(), code.len()) };
        m.run(false)?;
        Ok(m)
    }
}

#[cfg(not(mech_ps5))]
impl CodeMemory {
    fn writable(len: usize) -> Result<CodeMemory> {
        ensure!(len > 0, "no code");
        Ok(CodeMemory { pages: region::alloc(len, region::Protection::READ_WRITE)? })
    }
    fn run(&self, write: bool) -> Result<()> {
        let how = if write { region::Protection::READ_WRITE_EXECUTE } else { region::Protection::READ_EXECUTE };
        // SAFETY: only this value knows the pages yet.
        unsafe { region::protect(self.start(), self.size(), how)? };
        Ok(())
    }
    pub fn start(&self) -> *mut u8 {
        self.pages.as_ptr::<u8>().cast_mut()
    }
    /// At least what was asked for.
    pub fn size(&self) -> usize {
        self.pages.len()
    }
}

#[cfg(mech_ps5)]
impl CodeMemory {
    fn writable(len: usize) -> Result<CodeMemory> {
        use crate::console;
        ensure!(len > 0, "no code");
        let len = len.next_multiple_of(console::UNIT);
        let at = console::reserve(len, console::UNIT);
        ensure!(!at.is_null(), "no room for code: {}", console::why());
        let m = CodeMemory { pages: (at, len) };
        // SAFETY: the whole of a new reservation.
        ensure!(unsafe { console::back(at, len, [(0, 0, len)].into_iter()) }, "no memory for code: {}", console::why());
        Ok(m)
    }
    fn run(&self, write: bool) -> Result<()> {
        use crate::console;
        // SAFETY: given by `back`, and only this value knows it yet.
        let good = unsafe { console::run(self.pages.0, self.pages.1, write) };
        ensure!(good, "the system does not let code run: {}", console::why());
        Ok(())
    }
    pub fn start(&self) -> *mut u8 {
        self.pages.0
    }
    /// At least what was asked for.
    pub fn size(&self) -> usize {
        self.pages.1
    }
}
#[cfg(mech_ps5)]
impl Drop for CodeMemory {
    fn drop(&mut self) {
        // SAFETY: reserved with this size, and not used again.
        unsafe { crate::console::release(self.pages.0, self.pages.1) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_runs() {
        // `mov eax, 7; ret`
        let code = [0xb8, 7, 0, 0, 0, 0xc3];
        let kept = CodeMemory::with(&code).unwrap();
        let open = CodeMemory::open(1 << 20).unwrap();
        assert!(open.size() >= 1 << 20);
        // SAFETY: the memory is open for writing, and the code is a function without parameters that returns a number.
        unsafe {
            let second = open.start().add(4096);
            std::ptr::copy_nonoverlapping(code.as_ptr(), second, code.len());
            second.add(1).write(9);
            for (at, n) in [(kept.start(), 7), (second, 9)] {
                assert_eq!(std::mem::transmute::<*mut u8, extern "C" fn() -> u32>(at)(), n);
            }
        }
    }
}
