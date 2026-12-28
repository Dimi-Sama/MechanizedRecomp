//! What is said when the guest program cannot go on.

use crate::{mem, thread};
use std::sync::Mutex;

/// Return addresses of the calling guest thread, innermost first.
pub fn backtrace() -> Vec<u32> {
    thread::registers().map_or(Vec::new(), |c| walk(c.gpr[1] as u32, c.lr as u32))
}
/// Return addresses on a guest stack.
pub fn walk(mut sp: u32, lr: u32) -> Vec<u32> {
    let mut out = vec![lr];
    while out.len() < 24 && sp != 0 && sp & 7 == 0 && mem::is_mapped(sp, 32) {
        let next = mem::r64(sp) as u32;
        if next <= sp || !mem::is_mapped(next, 32) {
            break;
        }
        out.push(mem::r64(next + 16) as u32);
        sp = next;
    }
    out
}

/// Reports why the program cannot continue, with where the guest was, and ends the process.
pub fn stop(why: &str) -> ! {
    // One report at a time: the others would only describe the consequences.
    static ONCE: Mutex<()> = Mutex::new(());
    let _one = ONCE.lock();
    let t = thread::try_current();
    let who = t.map_or("a host thread".into(), |t| format!("guest thread {:#x} {:?}", t.id, t.name));
    eprintln!("\nstopped after {:.2?} on {who}: {why}", thread::since_boot());
    if let Some(l) = crate::spu::last_command() {
        eprintln!("  {l}");
    }
    if let Some(c) = thread::registers() {
        for r in (0..32).step_by(8) {
            let v: Vec<_> = c.gpr[r..r + 8].iter().map(|v| format!("{v:x}")).collect();
            eprintln!("  r{r:<2} {}", v.join(" "));
        }
        let b: Vec<_> = backtrace().iter().map(|a| format!("{a:#x}")).collect();
        eprintln!("  called from {}", b.join(" "));
    }
    crate::hle::describe();
    // `MECH_LOOK=address,address` shows guest memory there.
    for at in std::env::var("MECH_LOOK").unwrap_or_default().split(',').filter_map(|a| u32::from_str_radix(a, 16).ok())
    {
        for line in (at..at + 0x200).step_by(16).filter(|a| mem::is_mapped(*a, 16)) {
            let v: Vec<_> = (0..4).map(|n| format!("{:08x}", mem::r32(line + n * 4))).collect();
            eprintln!("  {line:08x} {}", v.join(" "));
        }
    }
    #[cfg(mech_ps5)]
    crate::give_up(why);
    #[cfg(not(mech_ps5))]
    std::process::exit(3)
}

/// The guest function that contains a host address.
pub fn guest_function(host: usize) -> Option<u32> {
    let p = thread::program();
    let offset = host.checked_sub(p.loaded.start())?;
    if offset >= p.loaded.size() {
        return None;
    }
    let n = p.offsets.partition_point(|o| o.0 as usize <= offset);
    Some(p.offsets.get(n.checked_sub(1)?)?.1)
}

/// Host address, length and guest address of every compiled function.
#[cfg(not(windows))]
pub fn guest_functions() -> Vec<(usize, usize, u32)> {
    let p = thread::program();
    let ends = p.offsets.iter().skip(1).map(|o| o.0 as usize).chain([p.loaded.size()]);
    p.offsets.iter().zip(ends).map(|(o, end)| (p.loaded.start() + o.0 as usize, end - o.0 as usize, o.1)).collect()
}

#[cfg(windows)]
pub fn install() {
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};
    unsafe extern "system" fn handler(p: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes valid records for the duration of the call.
        let (r, rip) = unsafe { (&*(*p).ExceptionRecord, (*(*p).ContextRecord).Rip as usize) };
        const FATAL: [i32; 5] = [
            EXCEPTION_ACCESS_VIOLATION,
            EXCEPTION_ILLEGAL_INSTRUCTION,
            EXCEPTION_INT_DIVIDE_BY_ZERO,
            EXCEPTION_INT_OVERFLOW,
            EXCEPTION_STACK_OVERFLOW,
        ];
        if !FATAL.contains(&r.ExceptionCode) {
            return 0;
        }
        let place = guest_function(rip).map_or(format!("host code {rip:#x}"), |f| format!("guest function {f:#x}"));
        let guest = r.ExceptionInformation[1].wrapping_sub(mem::base() as usize);
        let what = if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION && guest < 1 << 32 {
            let how = if r.ExceptionInformation[0] == 1 { "write to" } else { "read of" };
            format!("{how} unmapped guest address {guest:#x}")
        } else {
            format!("host exception {:#x}", r.ExceptionCode)
        };
        stop(&format!("{what} in {place}"));
    }
    // SAFETY: the handler has the required signature and stays valid for the whole process.
    unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
}
/// Room for the handler to run after a stack overflow.
#[cfg(windows)]
pub fn guard_thread() {
    let mut n = 64 << 10;
    // SAFETY: only sets a size for the calling thread.
    unsafe { windows_sys::Win32::System::Threading::SetThreadStackGuarantee(&mut n) };
}

/// Names the guest address, as nobody sees the console's own report. Where the code was is in the guest's registers only.
#[cfg(mech_ps5)]
pub fn install() {
    extern "C" fn handler(signal: i32, about: *mut libc::siginfo_t, _: *mut libc::c_void) {
        // A second fault, in the report itself, has to end the process.
        // SAFETY: the system passes a valid record, and the default action is a valid one.
        let at = unsafe {
            libc::signal(signal, libc::SIG_DFL);
            (*about).si_addr as usize
        };
        let guest = at.wrapping_sub(mem::base() as usize);
        let what = match guest_function(at) {
            _ if guest < 1 << 32 => format!("fault at guest address {guest:#x}"),
            Some(f) => format!("fault in guest function {f:#x}"),
            None => format!("fault at host address {at:#x}"),
        };
        stop(&format!("{what}, signal {signal}"));
    }
    for signal in [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE] {
        // SAFETY: the handler has the signature that SA_SIGINFO asks for, and stays valid.
        unsafe {
            let mut a: libc::sigaction = std::mem::zeroed();
            a.sa_sigaction = handler as *const () as usize;
            a.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            if libc::sigaction(signal, &a, std::ptr::null_mut()) != 0 {
                eprintln!("note: signal {signal} is not described: {}", std::io::Error::last_os_error());
            }
        }
    }
}
#[cfg(not(any(windows, mech_ps5)))]
pub fn install() {
    // Without a handler a fault still ends the process; it only says less. The report needs a SIGSEGV handler.
    eprintln!("note: guest faults are not described on this system yet");
    let _ = guest_function;
}
#[cfg(not(windows))]
pub fn guard_thread() {}
