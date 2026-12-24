//! Where the threads spend their time. `MECH_PROFILE=file` looks at every thread a thousand times per second and writes
//! what it found there every few seconds.
//!
//! On Linux it only writes the names of the generated code to `/tmp/perf-<process>.map`, where `perf report` looks for them.

#[cfg(windows)]
mod sampler {
    use crate::spu::Spu;
    use crate::thread::Ppu;
    use std::collections::{HashMap, VecDeque};
    use std::fmt::Write;
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, ResumeThread, SuspendThread};

    struct Watched {
        name: String,
        handle: usize,
        guest: Option<Arc<Ppu>>,
        spu: Option<Arc<Spu>>,
        /// For an SPU, how often it was near each address, whoever's code it was in.
        places: HashMap<u32, u32>,
        /// For an SPU, how often each instruction was looked at, with the region it was in.
        lines: HashMap<(u32, u32), u32>,
        seen: HashMap<Place, u32>,
        /// The latest looks, by their number.
        latest: VecDeque<(u64, Place)>,
    }
    /// Looks that are drawn as a line of time for each thread.
    const LINE: usize = 200;
    /// A host address, and the call the program was in, or 0.
    type Place = (usize, u32);
    static FILE: LazyLock<Option<String>> = LazyLock::new(|| std::env::var("MECH_PROFILE").ok());
    static ALL: Mutex<Vec<Watched>> = Mutex::new(Vec::new());

    #[repr(align(16))]
    struct Aligned(CONTEXT);

    pub fn watch(name: &str, guest: Option<Arc<Ppu>>, spu: Option<Arc<Spu>>) {
        if FILE.is_none() {
            return;
        }
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates the calling thread's own handle within this process.
        let ok = unsafe {
            let p = GetCurrentProcess();
            DuplicateHandle(p, GetCurrentThread(), p, &mut handle, 0, 0, DUPLICATE_SAME_ACCESS)
        };
        if ok != 0 {
            let mut all = ALL.lock().unwrap();
            // Some SPU programs start hundreds of times per second. They count as one.
            if let Some(w) = all.iter_mut().find(|w| w.name == name) {
                // SAFETY: the handle is ours, and nobody uses it while the list is locked.
                unsafe { CloseHandle(w.handle as HANDLE) };
                (w.handle, w.guest, w.spu) = (handle as usize, guest, spu);
            } else {
                all.push(Watched {
                    name: name.into(),
                    handle: handle as usize,
                    guest,
                    spu,
                    places: HashMap::new(),
                    lines: HashMap::new(),
                    seen: HashMap::new(),
                    latest: VecDeque::new(),
                });
            }
        }
    }

    pub fn start() {
        let Some(file) = &*FILE else { return };
        std::thread::spawn(move || {
            let mut n = 0u64;
            let start = std::time::Instant::now();
            let mut looks = VecDeque::new();
            loop {
                n += 1;
                std::thread::sleep(Duration::from_millis(1));
                for w in ALL.lock().unwrap().iter_mut() {
                    // SAFETY: all zeros is a valid context.
                    let mut c = Aligned(unsafe { std::mem::zeroed() });
                    c.0.ContextFlags = CONTEXT_CONTROL_AMD64;
                    let handle = w.handle as HANDLE;
                    // SAFETY: the handle stays open. While the thread stands still nothing here allocates or locks,
                    // because it may hold any lock.
                    let ok = unsafe {
                        if SuspendThread(handle) == u32::MAX {
                            continue;
                        }
                        let ok = GetThreadContext(handle, &mut c.0);
                        ResumeThread(handle);
                        ok
                    };
                    if ok == 0 {
                        continue;
                    }
                    let rip = c.0.Rip as usize;
                    let call = w.guest.as_ref().filter(|g| g.log.inside()).and_then(|g| Some(g.log.lines().last()?.0));
                    let place = (rip, call.unwrap_or(0));
                    *w.seen.entry(place).or_default() += 1;
                    if let Some(s) = &w.spu {
                        *w.places.entry(s.pc.load(std::sync::atomic::Ordering::Relaxed)).or_default() += 1;
                    }
                    w.latest.push_back((n, place));
                    if w.latest.len() > LINE {
                        w.latest.pop_front();
                    }
                }
                let pictures = crate::hle::gcm::FLIPS.load(std::sync::atomic::Ordering::Relaxed);
                looks.push_back((n, start.elapsed().as_micros() as u64, pictures));
                if looks.len() > LINE {
                    looks.pop_front();
                }
                if n.is_multiple_of(5000) {
                    write(file, &looks);
                }
            }
        });
    }

    /// Names a region by its address and a digest, and leaves its instructions next to the profile.
    fn spu_region(at: usize) -> Option<String> {
        let (pc, source) = crate::spu::LIBRARY.at(at)?;
        let digest =
            source.iter().flat_map(|s| s.1.iter()).fold(0u32, |h, b| (h ^ *b as u32).wrapping_mul(0x0100_0193));
        let size: usize = source.iter().map(|s| s.1.len()).sum();
        let name = format!("SPU {pc:05x} {digest:08x}");
        let file = format!("{}.{pc:05x}-{digest:08x}.txt", FILE.as_ref()?);
        if !std::path::Path::new(&file).exists() {
            let mut text = String::new();
            for (at, d) in &source {
                for (n, w) in d.chunks_exact(4).enumerate() {
                    let w = u32::from_be_bytes(w.try_into().unwrap());
                    let _ = writeln!(text, "{:5x} {w:08x} {}", at + n as u32 * 4, mech_spu::decode(w).unwrap_or("?"));
                }
            }
            let _ = std::fs::write(file, text);
        }
        Some(format!("{name}, {} instructions", size / 4))
    }
    /// Our own functions by their offset in the program, from the linker's map next to it if there is one
    /// (`cargo rustc --release --bin mech -- -C link-arg=/MAP:mech.map`).
    static MAP: LazyLock<Vec<(usize, String)>> = LazyLock::new(|| {
        let file = std::env::current_exe().map(|e| e.with_extension("map"));
        let text = file.and_then(std::fs::read).unwrap_or_default();
        let line = |l: &str| {
            let w: Vec<&str> = l.split_whitespace().collect();
            let at = usize::from_str_radix(w.get(2).filter(|a| a.len() == 16)?, 16).ok()?;
            Some((at.checked_sub(0x1_4000_0000)?, w[1].to_string()))
        };
        let mut all: Vec<_> = String::from_utf8_lossy(&text).lines().filter_map(line).collect();
        all.sort();
        all
    });
    fn own(at: usize) -> Option<String> {
        // SAFETY: asks for the module of the program itself.
        let base = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) } as usize;
        let at = at.checked_sub(base)?;
        let n = MAP.partition_point(|f| f.0 <= at);
        // Behind the last function lie other modules.
        (n < MAP.len()).then(|| MAP.get(n.checked_sub(1)?).map(|f| f.1.clone())).flatten()
    }
    /// The function at a host address, and whether it is generated code.
    fn describe(at: usize) -> (String, bool) {
        use windows_sys::Win32::System::Diagnostics::Debug::{SYMBOL_INFO, SymFromAddr, SymInitialize};
        use windows_sys::Win32::System::Memory::{MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery};
        if let Some(f) = crate::fault::guest_function(at) {
            return (format!("program {f:#x}"), true);
        }
        // SAFETY: the structures are valid when zero, live through the calls, and have the sizes that are given.
        unsafe {
            let mut m: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery(at as *const _, &mut m, size_of_val(&m));
            if m.Type == MEM_PRIVATE {
                return (spu_region(at).unwrap_or("SPU program".into()), true);
            }
            if let Some(name) = own(at) {
                return (name, false);
            }
            static READY: std::sync::Once = std::sync::Once::new();
            READY.call_once(|| {
                SymInitialize(GetCurrentProcess(), std::ptr::null(), 1);
            });
            const NAME: usize = 256;
            #[repr(C)]
            struct Symbol(SYMBOL_INFO, [u8; NAME]);
            let mut s: Symbol = std::mem::zeroed();
            s.0.SizeOfStruct = size_of::<SYMBOL_INFO>() as u32;
            s.0.MaxNameLen = NAME as u32;
            if SymFromAddr(GetCurrentProcess(), at as u64, std::ptr::null_mut(), &mut s.0) == 0 {
                return ("unknown".into(), false);
            }
            let start = std::mem::offset_of!(SYMBOL_INFO, Name);
            let all = std::slice::from_raw_parts((&raw const s).cast::<u8>().add(start), NAME);
            let end = all.iter().position(|b| *b == 0).unwrap_or(NAME);
            (String::from_utf8_lossy(&all[..end]).into_owned(), false)
        }
    }

    /// One character for each look: `.` waits, `#` is in the game's code, `o` in ours.
    fn line(w: &Watched, looks: &VecDeque<(u64, u64, u64)>, known: &mut HashMap<usize, (String, bool)>) -> String {
        let at: HashMap<u64, Place> = w.latest.iter().copied().collect();
        let each = looks.iter().map(|(n, ..)| {
            let Some((at, _)) = at.get(n) else { return ' ' };
            let (name, made) = known.entry(*at).or_insert_with(|| describe(*at));
            match (*made, name.contains("Wait") || name.contains("Delay")) {
                (true, _) => '#',
                (_, true) => '.',
                _ => 'o',
            }
        });
        each.collect()
    }

    fn write(file: &str, looks: &VecDeque<(u64, u64, u64)>) {
        let mut out = format!("at {:.1?}\n", crate::thread::since_boot());
        let (mut addresses, mut instructions) = (String::new(), String::new());
        let mut guest: HashMap<usize, Option<(u32, u32)>> = HashMap::new();
        let mut known: HashMap<usize, (String, bool)> = HashMap::new();
        // New pictures, then the threads that do something.
        let mut last = looks.front().map_or(0, |l| l.2);
        let flips: String =
            looks.iter().map(|l| if std::mem::replace(&mut last, l.2) == l.2 { ' ' } else { '|' }).collect();
        let time = looks.back().map_or(0, |l| l.1) - looks.front().map_or(0, |l| l.1);
        let _ = writeln!(out, "{:>28} {flips} {:.1} ms", "pictures", time as f64 / 1e3);
        for w in ALL.lock().unwrap().iter() {
            let l = line(w, looks, &mut known);
            if l.contains(['#', 'o']) {
                let _ = writeln!(out, "{:>28} {l}", w.name.chars().take(28).collect::<String>());
            }
        }
        for w in ALL.lock().unwrap().iter_mut() {
            // The addresses in our own program, for a disassembler: file `<report>.places`.
            // SAFETY: asks for the module of the program itself.
            let base =
                unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) } as usize;
            for ((at, _), n) in w.seen.iter().filter(|_| w.spu.is_some()) {
                if own(*at).is_some() {
                    let _ = writeln!(addresses, "{} {:x} {n}", w.name, at - base + 0x1_4000_0000);
                }
            }
            let (mut all, mut generated) = (0, 0);
            let mut sums: HashMap<String, u32> = HashMap::new();
            for ((at, call), n) in std::mem::take(&mut w.seen) {
                if w.spu.is_some()
                    && let Some(place) = *guest.entry(at).or_insert_with(|| crate::spu::LIBRARY.line(at))
                {
                    *w.lines.entry(place).or_default() += n;
                }
                let (name, made) = known.entry(at).or_insert_with(|| describe(at)).clone();
                all += n;
                generated += if made { n } else { 0 };
                let name = if call == 0 || made { name } else { format!("{name} in {}", crate::hle::name(call)) };
                *sums.entry(name).or_default() += n;
            }
            if all == 0 {
                continue;
            }
            let part = |n: u32| n as f64 * 100.0 / all as f64;
            let mut list: Vec<_> = sums.into_iter().collect();
            list.sort_by_key(|e| std::cmp::Reverse(e.1));
            let _ = writeln!(out, "{}: {:.0}% generated code", w.name, part(generated));
            for (name, n) in list.iter().take(40).filter(|e| part(e.1) >= 0.5) {
                let _ = writeln!(out, "  {:5.1}% {name}", part(*n));
            }
        }
        for w in ALL.lock().unwrap().iter_mut() {
            let places = std::mem::take(&mut w.places);
            let all: u32 = places.values().sum();
            let mut list: Vec<_> = places.into_iter().map(|(p, n)| (n as f64 * 100.0 / all as f64, p)).collect();
            list.sort_by(|a, b| b.0.total_cmp(&a.0));
            let text: Vec<_> =
                list.iter().take(24).filter(|e| e.0 >= 1.0).map(|(n, p)| format!("{p:05x} {n:.1}%")).collect();
            if !text.is_empty() {
                let _ = writeln!(out, "{} is in or was called from: {}", w.name, text.join(", "));
            }
            let mut lines: Vec<_> = std::mem::take(&mut w.lines).into_iter().collect();
            lines.sort();
            for ((region, pc), n) in lines {
                let _ = writeln!(instructions, "{} {region:05x} {pc:05x} {n}", w.name);
            }
        }
        use std::io::Write as _;
        let _ = std::fs::write(format!("{file}.places"), addresses);
        // How often each SPU instruction was looked at: thread, start of its region, its address, looks.
        let _ = std::fs::write(format!("{file}.instructions"), instructions);
        let to = std::fs::OpenOptions::new().append(true).create(true).open(file);
        if let Ok(mut f) = to {
            let _ = f.write_all(out.as_bytes());
        }
    }
}
#[cfg(windows)]
pub use sampler::{start, watch};

#[cfg(not(windows))]
pub fn watch(_: &str, _: Option<std::sync::Arc<crate::thread::Ppu>>, _: Option<std::sync::Arc<crate::spu::Spu>>) {}
#[cfg(not(windows))]
pub fn start() {
    use std::fmt::Write;
    if std::env::var_os("MECH_PROFILE").is_none() {
        return;
    }
    let file = format!("/tmp/perf-{}.map", std::process::id());
    eprintln!("names of the generated code go to {file}");
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            let mut text = String::new();
            for (at, len, guest) in crate::fault::guest_functions() {
                let _ = writeln!(text, "{at:x} {len:x} program_{guest:x}");
            }
            for (at, pc) in crate::spu::LIBRARY.places() {
                let _ = writeln!(text, "{:x} {:x} SPU_{pc:05x}", at.start, at.len());
            }
            let _ = std::fs::write(&file, text);
        }
    });
}
