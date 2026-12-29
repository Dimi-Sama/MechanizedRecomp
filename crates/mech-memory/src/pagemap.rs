//! Which pages were written, on Linux 6.7 and later.
//!
//! Pages are registered with a `userfaultfd` that write-protects them without telling anybody: the first write makes the
//! kernel lift the protection and note it. `PAGEMAP_SCAN` lists such pages and protects them again in one step, so no
//! write between two questions is lost.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{LazyLock, Mutex};

const PAGE: u64 = 0x1000;
/// Memory is registered in pieces of this size when it is first asked about.
const PIECE: u64 = super::os::ALIGN as u64;

/// From `linux/userfaultfd.h` and `linux/fs.h`.
const UFFD_USER_MODE_ONLY: i32 = 1;
const UFFD_API: u64 = 0xaa;
const WP_UNPOPULATED: u64 = 1 << 13;
const WP_ASYNC: u64 = 1 << 15;
const MODE_WP: u64 = 2;
const UFFDIO_API: u64 = 0xc018_aa3f;
const UFFDIO_REGISTER: u64 = 0xc020_aa00;
const PAGEMAP_SCAN: u64 = 0xc060_6610;
const PAGE_IS_WRITTEN: u64 = 1 << 1;
const SCAN_WP_MATCHING: u64 = 1;
const SCAN_CHECK_WPASYNC: u64 = 2;

#[repr(C)]
struct Api {
    api: u64,
    features: u64,
    ioctls: u64,
}
#[repr(C)]
struct Register {
    start: u64,
    len: u64,
    mode: u64,
    ioctls: u64,
}
/// Pages from `start` to `end` that are alike.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Run {
    start: u64,
    end: u64,
    categories: u64,
}
#[repr(C)]
#[derive(Default)]
struct Scan {
    size: u64,
    flags: u64,
    start: u64,
    end: u64,
    walk_end: u64,
    vec: u64,
    vec_len: u64,
    max_pages: u64,
    category_inverted: u64,
    category_mask: u64,
    category_anyof_mask: u64,
    return_mask: u64,
}

struct Tracker {
    faults: OwnedFd,
    pagemap: std::fs::File,
    /// Pieces that are registered, by address. The value says whether the system took them.
    pieces: std::collections::HashMap<u64, bool>,
}
impl Tracker {
    fn new() -> std::io::Result<Tracker> {
        // SAFETY: makes a new file descriptor, which belongs to nobody else yet.
        let faults = unsafe {
            let n = libc::syscall(libc::SYS_userfaultfd, libc::O_CLOEXEC | libc::O_NONBLOCK | UFFD_USER_MODE_ONLY);
            if n < 0 {
                return Err(std::io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(n as i32)
        };
        let mut api = Api { api: UFFD_API, features: WP_ASYNC | WP_UNPOPULATED, ioctls: 0 };
        // SAFETY: the kernel reads and writes this structure during the call only.
        if unsafe { libc::ioctl(faults.as_raw_fd(), UFFDIO_API as _, &mut api) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Tracker { faults, pagemap: std::fs::File::open("/proc/self/pagemap")?, pieces: Default::default() })
    }
    fn register(&mut self, piece: u64) -> bool {
        let faults = self.faults.as_raw_fd();
        *self.pieces.entry(piece).or_insert_with(|| {
            let mut r = Register { start: piece, len: PIECE, mode: MODE_WP, ioctls: 0 };
            // SAFETY: as above. Registering changes nothing that a program can see of its memory.
            unsafe { libc::ioctl(faults, UFFDIO_REGISTER as _, &mut r) == 0 }
        })
    }
}

static TRACKER: LazyLock<Option<Mutex<Tracker>>> = LazyLock::new(|| match Tracker::new() {
    Ok(t) => Some(Mutex::new(t)),
    Err(e) => {
        eprintln!("note: this system does not tell which pages were written ({e}); they are protected instead");
        None
    }
});
/// Whether this system can say it at all.
pub fn tells() -> bool {
    TRACKER.is_some()
}

/// `None` as well for a piece that the system does not take.
pub fn written(at: *mut u8, pages: usize, found: &mut [*mut core::ffi::c_void]) -> Option<usize> {
    let mut t = TRACKER.as_ref()?.lock().unwrap();
    let (mut start, end) = (at as u64, at as u64 + pages as u64 * PAGE);
    for piece in (start / PIECE..=(end - 1) / PIECE).map(|n| n * PIECE) {
        if !t.register(piece) {
            return None;
        }
    }
    let (mut runs, mut n) = ([Run::default(); 64], 0);
    while start < end {
        let mut scan = Scan {
            size: size_of::<Scan>() as u64,
            flags: SCAN_WP_MATCHING | SCAN_CHECK_WPASYNC,
            start,
            end,
            vec: runs.as_mut_ptr() as u64,
            vec_len: runs.len() as u64,
            category_mask: PAGE_IS_WRITTEN,
            return_mask: PAGE_IS_WRITTEN,
            ..Default::default()
        };
        // SAFETY: the kernel fills at most as many runs as there is room for, and protects pages that `register` has
        // made it lift the protection of by itself.
        let got = unsafe { libc::ioctl(t.pagemap.as_raw_fd(), PAGEMAP_SCAN as _, &mut scan) };
        if got < 0 || scan.walk_end <= start {
            return None;
        }
        for page in runs[..got as usize].iter().flat_map(|r| (r.start..r.end).step_by(PAGE as usize)) {
            *found.get_mut(n)? = page as *mut _;
            n += 1;
        }
        start = scan.walk_end;
    }
    Some(n)
}
