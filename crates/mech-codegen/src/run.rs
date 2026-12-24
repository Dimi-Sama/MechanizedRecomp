//! What generated code expects around it: the thread block, the callbacks, and executable memory.

use crate::program::Image;
use anyhow::{Context, Result};
use mech_ppu::interp::Cpu;

/// Everything generated code reaches through its first argument. The layout is part of the generated code.
#[repr(C)]
pub struct Thread {
    pub cpu: Cpu,
    /// Start of the code block in memory.
    pub code: *const u8,
    /// For each guest instruction address, the offset of the function that starts there, or 0.
    pub dispatch: *const u32,
    pub dispatch_base: u32,
    pub dispatch_len: u32,
    pub calls: Callbacks,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Callbacks {
    /// Runs one instruction: (thread, memory, address, instruction).
    pub step: extern "C" fn(*mut Thread, *mut u8, u32, u32),
    /// Runs an imported function: (thread, memory, import number).
    pub import: extern "C" fn(*mut Thread, *mut u8, u32),
    /// An indirect call to an address without a compiled function: (thread, memory, target). Runs it, or stops.
    pub missing: extern "C" fn(*mut Thread, *mut u8, u32),
}

/// A compiled program placed in executable memory.
pub struct Loaded {
    memory: region::Allocation,
    enter: usize,
}

// SAFETY: the memory is only written in `new`; afterwards it is read and executed, which threads may share.
unsafe impl Send for Loaded {}
unsafe impl Sync for Loaded {}

impl Loaded {
    pub fn new(image: &Image) -> Result<Loaded> {
        let mut memory = region::alloc(image.code.len(), region::Protection::READ_WRITE).context("code memory")?;
        // SAFETY: the allocation is at least as long as the code, writable, and not shared yet.
        unsafe {
            std::ptr::copy_nonoverlapping(image.code.as_ptr(), memory.as_mut_ptr::<u8>(), image.code.len());
            region::protect(memory.as_ptr::<u8>(), image.code.len(), region::Protection::READ_EXECUTE)?;
        }
        Ok(Loaded { memory, enter: image.enter as usize })
    }

    pub fn thread(&self, image: &Image, calls: Callbacks) -> Box<Thread> {
        Box::new(Thread {
            cpu: Cpu::default(),
            code: self.memory.as_ptr(),
            dispatch: image.dispatch.as_ptr(),
            dispatch_base: image.dispatch_base,
            dispatch_len: image.dispatch.len() as u32,
            calls,
        })
    }

    /// Where the code block starts, to tell which function a host address belongs to.
    pub fn start(&self) -> usize {
        self.memory.as_ptr::<u8>() as usize
    }

    /// How long the code block is.
    pub fn size(&self) -> usize {
        self.memory.len()
    }

    /// The entry stub and the function at `offset`, for callers that have their own way of calling.
    pub fn entry(&self, offset: u32) -> (*const u8, *const u8) {
        let base = self.memory.as_ptr::<u8>();
        assert!(self.enter < self.memory.len() && (offset as usize) < self.memory.len());
        // SAFETY: both offsets are inside the allocation.
        unsafe { (base.add(self.enter), base.add(offset as usize)) }
    }

    /// Calls a compiled guest function.
    ///
    /// # Safety
    /// `memory` must be the start of a 4 GB reservation in which every page the function touches is accessible, and
    /// `offset` must come from the dispatch table of the image this was made from.
    pub unsafe fn call(&self, thread: &mut Thread, memory: *mut u8, offset: u32) {
        // SAFETY: `enter` is the offset of the entry stub, which has this signature.
        unsafe {
            let f: extern "C" fn(*mut Thread, *mut u8, *const u8) =
                std::mem::transmute(self.memory.as_ptr::<u8>().add(self.enter));
            f(thread, memory, self.memory.as_ptr::<u8>().add(offset as usize));
        }
    }
}
