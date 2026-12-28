# Architecture

    disc image ──> mech-disc ──┐
    EBOOT.elf ───> mech-elf ───┴─> mech-analysis ──> mech-codegen ──> native code + dispatch table
                                                          │
             mech-ppu (decoder, reference interpreter) ───┴──> mech-validation

| Crate | Job |
|---|---|
| `mech-disc` | Disc regions, ISO 9660 with multi-extent files, PARAM.SFO, archive index (BHD5) |
| `mech-elf` | SELF header, ELF, imports and their names, embedded SPU programs |
| `mech-ppu` | PPU/VMX decoder and the reference interpreter |
| `mech-spu` | SPU decoder and interpreter |
| `mech-analysis` | Functions, blocks, jump tables; pairing of functions between regions |
| `mech-codegen` | PPU and SPU code to x86-64 through Cranelift |
| `mech-memory` | 4 GB guest address reservation, committed on demand |
| `mech-validation` | Native code against the interpreter: single instructions and whole functions |
| `mech-runtime` | Threads, kernel, libraries, SPU units, RSX command stream, files, sound, input, window |
| `mech-video` | RSX state to Vulkan 1.3: shaders, targets, textures, transfers |
| `mech-movie` | The movies: container, MPEG-2 video, sound, colours |
| `mech-cache` | A file that remembers what a run had to make, so that the next one prepares it |
| `mech-cli` | The `mech` command |
| `mech-launcher` | `MechanizedRecomp`, the program for players: launcher with profiles and problem reports, `--play`, `--prepare`, `--report`, `--import` |

## Generated code

- Guest registers live in a thread block. Inside a function, those it uses are SSA values; they are written back before
  calls and exits, but only if something may still read them there. `needs.rs` finds that out for the whole program: what
  each function, and all that it may call, reads before writing it, and what callers read after it returned.
- A guest address is a 32-bit offset from the reservation's base, so an access needs no lookup or bounds check.
- Direct calls are native calls. Guest tail jumps are native tail calls. Indirect ones go through a table with one entry
  per guest code word.
- An indirect jump to an address without code calls a handler that stops the program. It never returns silently.
- Rare instructions call the interpreter, one at a time, by design; `mech recompile` lists them. An instruction with no
  translation is a compile error for its function.
- Baseline: the Steam Deck's Zen 2 (AVX2, FMA, BMI, LZCNT). AVX-512 is never used.

## Running the game

- The PPU program and two firmware modules (SPURS and its job queue) are linked and compiled at the first start, in seconds.
  The code is kept in the cache folder and used again as long as the program, the modules, the settings that change them and
  this program itself are the same (`stored.rs`).
  SPURS schedules most of the game's work, so its own code runs. All other libraries are written anew in Rust.
- Each guest thread and each SPU is a host thread. SPU programs are compiled region by region when they are first met,
  in the background, while the interpreter goes on (`spu/queue.rs`). Their code is kept as well (`spu/made.rs`): host addresses
  in it have names, which are filled in when it is loaded.
  `MECH_SPU_CHECK=1` runs the interpreter beside them and stops at the first difference.
- One host thread reads the RSX command stream and records Vulkan commands. Programs are translated to WGSL, then to SPIR-V.
- Drawn surfaces stay on the GPU, by address. A texture whose memory was drawn into is made from the surfaces there, also when
  colour is read as depth, or faces and levels were drawn one by one. Targets in main memory are written back before the
  program is told that drawing is done, because it reads them: machine paint is drawn, then compressed on an SPU.
- Textures are read again when a page of theirs was written. Windows tells which; elsewhere a digest does.
- What is missing stops the program with its name, or prints a note if only the picture suffers.

## Other systems than a desktop

`mech-runtime` has a feature `desktop`, on by default: the window (`winit`), controllers (`gilrs`) and sound output (`cpal`). Without it
the rest builds by itself and runs like with `MECH_HEADLESS`. This is the start for the [PS5](docs/ps5-port.md). To see that nothing else needs a desktop:

    cargo check --release -p mech-runtime --no-default-features --target x86_64-unknown-freebsd

## Size and shape of the picture

The game draws 1280x720 and counts everything in those pixels. `mech-video` gives its targets other sizes (`scale.rs`): what has the
picture's shape follows the resolution, large square depth targets follow the setting for shadows, and all else stays. Viewports,
scissors, copies and pixel counts are converted where they are recorded.

Other shapes than 16:9 need the game itself (`crates/mech-runtime/src/aspect.rs`). Two of its instructions are replaced before it is
compiled: one gives every camera the shape of the picture, so that culling is right too, and one tells the game that its picture
goes on outside of the middle, so that frames stay around their enemies. Flat things are recognised in `pipeline.rs` by their
matrix and moved to the middle. What reaches an edge of the 16:9 picture and has no picture on it is stretched to the edge of
the real one.

Settings for looking inside are environment variables: `MECH_STATS` (times per picture), `MECH_PROFILE=file` (where threads
spend time), `MECH_TRACE` (library calls), `MECH_CONTROL=file` (scripted input, pictures, recorded frames), `MECH_HEADLESS`,
`MECH_FORGET` (neither read nor write the cache; with `MECH_PROFILE`, SPU instructions are only named for regions made in the
same run), `MECH_SPU_WAIT` (SPU programs wait for their code), `MECH_SPU_PLACES=check` (native parts of SPU programs, compared with the program), `MECH_VALIDATE` (Vulkan's validation layers, which
have to be installed and are ignored for programs with an administrator's rights). The control file can also find numbers in memory and hold them, for
tests of what comes after a fight. A run that does so says it in its log.

`MECH_FPS=off|simple|detailed` overrides the launcher's FPS overlay setting. A control file can change it with `fps simple`,
`fps detailed` or `fps off`. The RSX runtime measures intervals between flips, including the frame rate cap, and updates the
panel four times a second. The renderer blits a separate corner texture onto the swapchain and adds it to requested screenshots.

## How correctness is checked

1. `cargo test`: every translated instruction kind on edge values, native against interpreter. No game data needed.
2. `mech check`: the same on instruction words from the game, then every function on random states, comparing registers and
   memory. That is done twice: with nonsense written to all registers that nothing is said to read any more, and with all of
   them kept up to date and compared. `MECH_SPOIL=1` plays the game with that nonsense. It fails on any difference and on any branch or jump table leading to
   code the analysis missed.
3. Planted bugs: the tests were themselves tested by breaking the compiler on purpose (see the journal).

The interpreter and the compiler were written by the same hand. A misreading of the manual shared by both would pass. The
decoder was checked against Capstone; instruction *semantics* have not been checked against hardware or RPCS3.

## Investigating slow pictures

Set `MECH_STATS=1 MECH_SLOW_MS=20` to catch a 25 ms picture. The default threshold is 40 ms. Positive fractional
milliseconds are accepted. At each flip the RSX thread reads CPU clocks for live PPU and SPU workers. Slow lines
include the six busiest workers at most, the last PPU call and site or SPU position, draw count and time spent
sleeping for the rate cap. Pipeline waits time only unresolved pipeline requests at submission. CPU intervals overlap,
include spinning and exclude workers that finished before the sample. Windows thread clocks can be coarse.
A new pipeline or SPU region can be made in parallel. Its presence does not establish how long the picture waited.

Use `say start_street` and `say end_street` around input in a control file. Keep screenshots outside the interval.
Run `python tools/pictures.py game.log` and check the screenshots before counting a run. Only logged pictures
are counted in the slow columns. Use the same threshold at or below 25 ms, same save, controls and display settings,
first with an empty cache then with the same cache. Use separate caches for different builds.

For the USA version, `python tools/street.py work/codex/run1` creates a new directory and a control file.
Use a disposable data folder containing the installation and a copy of the save just after initial setup,
before pilot creation. Set `MECH_CONTROL=work/codex/run1/control.txt`, `MECH_HEADLESS=1`, `MECH_RATE=60`,
`MECH_SIZE=1280x800`, `MECH_SOUND=work/codex/run1/audio.wav` and the diagnostic variables above.
The route lifts the cap in the street unless generated with e.g. `--rate 60`. Allow at least five minutes.
It can autosave. Recreate the starting save for each run. Menus, collisions and enemy positions can differ.
