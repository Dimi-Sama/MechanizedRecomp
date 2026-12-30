//! Runs a recompiled program: guest memory and threads, the console's kernel, and the libraries it imports.
//!
//! What is missing stops the program and is named. Nothing pretends to have worked.

mod aim;
mod aspect;
#[cfg(feature = "desktop")]
mod awake;
mod canvas;
mod fault;
mod fps;
#[cfg(feature = "desktop")]
mod gyro;
mod hle;
pub mod icon;
#[cfg(feature = "desktop")]
mod icons;
mod input;
#[cfg(feature = "desktop")]
mod keys;
mod launcher;
mod leave;
mod look;
mod lv2;
mod mem;
mod menu;
#[cfg(all(windows, feature = "desktop"))]
pub mod pads;
mod processor;
mod profile;
mod rate;
mod room;
mod rsx;
#[cfg_attr(mech_ps5, path = "ps5/pad.rs")]
#[cfg_attr(not(any(mech_ps5, feature = "desktop")), path = "no_rumble.rs")]
mod rumble;
mod screen;
pub use screen::parse_size;
mod search;
mod socket;
mod sound;
mod spu;
mod starting;
mod thread;
mod vfs;
#[cfg_attr(mech_ps5, path = "ps5/window.rs")]
#[cfg_attr(not(any(mech_ps5, feature = "desktop")), path = "no_window.rs")]
mod window;

pub use fault::stop;
pub use fps::FpsOverlay;
pub use hle::now_text;
#[cfg(feature = "desktop")]
pub use icons::LOOKS as BUTTONS;
#[cfg(feature = "desktop")]
pub use keys::file as keys_file;
#[cfg(unix)]
pub use mech_memory::trial;
pub use menu::Chosen;
pub use starting::{Missing, bring, wait_for_game};

use anyhow::{Context, Result};
use mech_codegen::{Image, stored};
use mech_disc::game_files::Update;
use mech_disc::pack::{Named, Source};
use mech_elf::{Elf, PT_LOAD, PT_TLS, prx};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

pub struct Config {
    pub disc: PathBuf,
    /// Decrypted executable from that disc.
    pub executable: Source,
    /// Folder for everything the program writes.
    pub data: PathBuf,
    /// Decrypted copies of the disc's SDATA files, with `.unedat` behind the names.
    pub sdata: Vec<Named>,
    /// The publisher's update of the game, which has its own program. That one then runs.
    pub update: Option<Update>,
}

/// What the user can choose. `MECH_RATE`, `MECH_FULLSCREEN`, `MECH_GPU`, `MECH_SIZE`,
/// `MECH_SHADOWS`, `MECH_ANISOTROPY`, `MECH_LANGUAGE` and `MECH_FPS` in the environment win over it.
#[derive(Default)]
pub struct Options {
    /// The most pictures per second, or `None` for the console's way.
    pub rate: Option<u32>,
    pub fps_overlay: FpsOverlay,
    /// Told what the player changed in the menu over the game, to keep it for the next start.
    pub keep: Option<Box<dyn Fn(Chosen) + Send + Sync>>,
    pub fullscreen: bool,
    /// In percent less than full, so that nothing chosen means full.
    pub quieter: u32,
    /// Part of the name of the graphics processor, or nothing for the fastest kind.
    pub gpu: String,
    /// Pixels of the picture, or `None` for the console's 1280x720.
    pub picture: Option<[u32; 2]>,
    /// Pixels along a side of shadow maps, in percent of the console's.
    pub shadows: Option<u32>,
    /// The least anisotropic filtering for textures with smaller versions, or 0 for the program's own.
    pub anisotropy: u32,
    /// The console's language as an English word, like `french`, or nothing for English.
    pub language: String,
    /// How far the game turns for a move of the mouse and of the controller's motion sensors, in percent; 0 for not at all.
    pub mouse: u32,
    pub gyro: u32,
    /// Pictures smaller than the window are made larger with sharper edges.
    pub upscaling: bool,
    /// Whose buttons the game shows: `auto`, or a name of [`BUTTONS`].
    pub buttons: String,
    /// The console's user whose saves and trophies are used, from 1. 0 is the first one too.
    pub user: u32,
}
static OPTIONS: OnceLock<Options> = OnceLock::new();
fn options() -> &'static Options {
    OPTIONS.get_or_init(Options::default)
}

/// `MECH_FIRMWARE=folder` runs these decrypted modules of the console's firmware as compiled code instead of our own
/// functions (`hle/spurs.rs`), to compare. Nobody needs them to play.
fn firmware() -> Option<&'static Path> {
    static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOLDER.get_or_init(|| std::env::var_os("MECH_FIRMWARE").map(PathBuf::from)).as_deref()
}
const MODULES: [&str; 2] = ["libsre.prx", "libspurs_jq.prx"];
const PROGRAM_PATH: &str = "/dev_bdvd/PS3_GAME/USRDIR/EBOOT.BIN";

pub fn exit_process(code: i32) -> ! {
    rumble::end();
    eprintln!("the program ended with code {code} after {:.2?}", thread::since_boot());
    #[cfg(mech_ps5)]
    window::leave();
    #[cfg(not(mech_ps5))]
    std::process::exit(code)
}

/// The language of the console's owner, as in [`Options::language`], if the game has it.
#[cfg(mech_ps5)]
pub fn system_language() -> Option<&'static str> {
    window::language()
}
/// Shows a text of the system over whatever is on the screen.
#[cfg(mech_ps5)]
pub fn tell(text: &str) {
    window::tell(text);
}
/// Shows why the program cannot go on, and ends it.
#[cfg(mech_ps5)]
pub fn give_up(why: &str) -> ! {
    window::tell(&format!("MechanizedRecomp stopped: {why}"));
    window::leave()
}

fn read(p: &Path) -> Result<Vec<u8>> {
    std::fs::read(p).with_context(|| format!("reading {}", p.display()))
}

/// Where the game keeps what it prepared. The folder is hidden because these files change while the game runs: each time, the
/// file indexer of KDE, which leaves out hidden folders, read them again and took up to a whole core of the Steam Deck.
fn cache(data: &Path) -> PathBuf {
    let (folder, before) = (data.join(".cache"), data.join("cache"));
    if !folder.exists() && before.exists() {
        // Where this does not work, everything is made again.
        let _ = std::fs::rename(before, &folder);
    }
    folder
}

/// What the user chose. Call it once, before [`run`]; without it, everything is as on the console.
pub fn choose(options: Options) {
    aim::set(options.mouse, options.gyro);
    mech_video::set_upscaling(options.upscaling);
    #[cfg(feature = "desktop")]
    icons::choose(&options.buttons);
    mech_video::prefer(&options.gpu);
    let _ = OPTIONS.set(options);
    screen::start();
}

/// Only returns when the program cannot start.
pub fn run(config: Config) -> Result<Infallible> {
    let begin = Instant::now();
    processor::check()?;
    starting::begin();
    let modules = match firmware() {
        Some(f) => MODULES.iter().map(|m| read(&f.join(m))).collect::<Result<Vec<_>>>()?,
        None => Vec::new(),
    };
    let (program, update) = match config.update {
        Some(u) => {
            eprintln!("with the game's update {}", u.number);
            (u.executable, Some(u.files))
        }
        None => (config.executable, None),
    };
    vfs::init(&config.disc, &config.data, config.sdata, update)?;
    let mut executable = program.read().context("reading the decrypted program")?;
    rate::adjust(&mut executable);
    room::adjust(&mut executable);
    let look = look::adjust(&mut executable);
    let aspect = aspect::adjust(&mut executable);
    let linked = prx::link(Elf::parse(executable)?, &modules)?;
    let elf = &linked.elf;
    look::expect(elf, &look);
    aspect::expect(elf, aspect);
    // `MECH_FORGET=1` starts as if nothing was known from earlier runs, to measure.
    let forget = std::env::var_os("MECH_FORGET").is_some() || mech_codegen::program::spoil();
    let cache = cache(&config.data);
    let kept = cache.join("program.bin");
    let sources: Vec<&[u8]> = modules.iter().map(|m| &m[..]).chain([&elf.data[..]]).collect();
    let key = stored::key(&sources)?;
    let known = if forget { None } else { stored::load(&kept, &key) };
    let new = known.is_none();
    let image = known.map_or_else(
        || {
            processor::gently(&cache.join("preparing"), || {
                let analysis = mech_analysis::analyze(elf, &linked.imports);
                mech_codegen::compile(elf, &analysis, true, |_| true)
            })
        },
        Ok,
    )?;
    anyhow::ensure!(image.stats.failed.is_empty(), "not compiled: {:?}", image.stats.failed);
    let how = if new { "compiled" } else { "taken from the last start" };
    eprintln!("{} functions {how}, {:.2?}", image.stats.compiled, begin.elapsed());

    mem::init()?;
    fault::install();
    profile::start();
    // Waits with a time limit are only as exact as the system's timer, 15 ms unless asked otherwise.
    #[cfg(windows)]
    // SAFETY: has no requirements; the request ends with the process.
    unsafe {
        windows_sys::Win32::Media::timeBeginPeriod(1);
    }
    spu::hurry();
    if !forget {
        spu::remember(&cache.join("spu.bin"));
        let _ = rsx::REMEMBER.set(cache.join("graphics.bin"));
    }
    for s in elf.segments.iter().filter(|s| s.kind == PT_LOAD && s.mem_size > 0) {
        mem::commit(s.vaddr as u32, s.mem_size as u32)?;
        let bytes = &elf.data[s.offset as usize..(s.offset + s.file_size) as usize];
        mem::bytes(s.vaddr as u32, s.file_size as u32).copy_from_slice(bytes);
    }
    let tls = elf.segments.iter().find(|s| s.kind == PT_TLS);
    let tls = tls.map_or((0, 0, 0), |s| (s.vaddr as u32, s.file_size as u32, s.mem_size as u32));
    let code = thread::set_program(image, tls)?;
    if new && !forget {
        std::thread::Builder::new().name("keep the program".into()).spawn(move || {
            let image = Image { code, ..thread::program().image.clone() };
            if let Err(e) = stored::save(&kept, &key, &image) {
                eprintln!("note: the next start has to compile again: {e:#}");
            }
        })?;
    } else {
        // This function stays until the program ends, and with it would the code, which is long.
        drop(code);
    }
    let total = linked.imports.len();
    let written = hle::install(linked.imports);
    hle::join(linked.joined);
    eprintln!("{written} of {total} imported functions are written");

    let param = elf.proc_param()?.context("the executable has no process parameters")?;
    let _ = lv2::SDK_VERSION.set(param.sdk_version);
    let main = thread::create("main".into(), param.primary_priority, param.primary_stack, false).context("stack")?;
    let (id, starts) = (main.id, linked.modules.iter().filter_map(|m| m.start).collect::<Vec<_>>());
    let (entry, page) = (elf.entry as u32, param.malloc_page_size);
    // argv, then envp, each a list of 64-bit pointers that ends with 0.
    let args = mem::system(0x100);
    let program = vfs::update().map_or(PROGRAM_PATH.into(), |u| format!("{u}/USRDIR/EBOOT.BIN"));
    mem::put_cstr(args + 0x40, 0xc0, &program);
    mem::w64(args, args as u64 + 0x40);
    thread::since_boot();
    thread::start(main.clone(), entry, 0, move |c| {
        for s in starts {
            thread::call(c, s, &[0, 0]);
        }
        let r = [1, args as u64, args as u64 + 0x10, 0, id as u64, tls.0 as u64, tls.1 as u64, tls.2 as u64];
        c.gpr[3..11].copy_from_slice(&r);
        c.gpr[11] = entry as u64;
        c.gpr[12] = page as u64;
    });
    input::start();
    let wait = move || -> ! {
        let mut done = main.exited.lock().unwrap();
        while done.is_none() {
            done = main.exit_signal.wait(done).unwrap();
        }
        exit_process(done.unwrap() as i32)
    };
    if window::headless() {
        wait();
    }
    std::thread::Builder::new().name("wait for the end".into()).spawn(move || wait())?;
    window::run("MechanizedRecomp".into())
}
