# MechanizedRecomp 0.1 on PS5

The target is a native PS5 title for an existing homebrew environment on firmware 14.00.
Windows and Linux keep their current desktop launcher. On PS5, RecompStore is the preferred place to
install, supply inputs and press Play. A separate PS5 setup app is the fallback if the store cannot
stage all required inputs. The first launch of the game handles validation, compilation and the existing
5.2 GiB installation in either case.
The Linux or WSL toolchain builds the homebrew release for developers. The player's PS5 does the
game-specific compilation at first launch in the preferred design.

RecompStore 4.0.1 added support for firmware 14.00 through 14.42. That is a result for the store.
The game's title, renderer, file access and launch path need their own run on 14.00.
[RecompStore 4.0.1](https://github.com/elripalda/RecompStore/releases/tag/v4.0.1)

## First title on 14.00

Use the native title build from [PS5 Vulkan Template](https://github.com/mihawk-99/PS5_VulkanTemplate)
with its matching PS5_Vulkan, Mesa and SDK revisions. Build it on Linux or WSL in a separate directory.
Start with its Vulkan sample in the existing homebrew environment. Give the test title its own ID so it
can coexist with the eventual game. Record the firmware, SDK and driver revisions and the console log.
Repeat the start and exit once. A successful sample establishes the title and display path on that setup.

Add [the CPU probe](../tools/ps5/cpu_probe.c) to that test title. Call
`mech_ps5_missing_cpu_features(const char **missing, size_t capacity)` with room for 11 names and log
the result. Next link a small Rust library. Exercise a call from C to Rust, a heap allocation, a thread,
thread-local storage, a clock read and a write to the title's data directory. Keep the report for the
standard library and linker configuration. The Rust [platform support table](https://doc.rust-lang.org/rustc/platform-support.html)
has FreeBSD targets. Linking and running against the PS5 SDK needs its own validation.

Reserve the 4 GiB guest address range and guard without backing the whole range. Commit and check small
ranges, including adjacent 4 KiB guest pages inside one 16 KiB host page. Add a test of the SPU local-store
views that writes through one view and reads through the others. Use the supported memory interfaces
in the [SDK platform layer](https://github.com/mihawk-99/PS5_PayloadSDK). Finally run a synthetic
Cranelift function through the title's supported executable-memory interface. Check its return value
and repeat from a worker thread. These checks use no game files.

## What the console allows

Read on 2026-12-28 in the guides of the [template](https://github.com/mihawk-99/PS5_VulkanTemplate/tree/HEAD/skills), whose author measured on a console with firmware 10.01 to 13.40.
Except where it says so, nothing here has been tried by this project, and not on 14.00.

| Question | Answer there | What it means here |
|---|---|---|
| May a title run code that it makes itself? | Yes, in direct memory through `ps5platform/exec.h`. Dolphin and PPSSPP do. `mmap` with execute is refused | The design stays. `mech-codegen` allocates code in two places (`run.rs`, `spu/code.rs`), and both need this way |
| Memory seen at several addresses | Yes, `ps5platform/shm.h` | Local stores of SPUs (`mech-memory/src/mirror.rs`) |
| Page size | 16 KiB | Guest memory is ready for it. Local stores use steps of 64 KiB, which fit |
| Which pages were written? | Nothing found | The runtime makes pages read-only and catches the first write (`mech-memory/src/protect.rs`). Not tried on the console yet. The title tries it at each start; if that fails or ended the title last time, textures and vertices are compared for each picture |
| Vulkan | RADV with 1.4, linked into the title, without a loader | `ash` needs `Entry::from_static_fn`, and a surface of `VK_KHR_display` |
| Picture sizes on the screen | 3840x2160, 2560x1440 and 1920x1080, at 59.94 or 119.88 Hz | The game's own resolution is free. The menu over the game changes it while it runs |
| Writing files | About 1.3 GiB fast, then 2 MiB/s. Seen here too on 2026-12-29: after some 2.6 GB from a USB drive, 1.9 to 2.4 MB/s. 22 MiB/s through the console's own FTP server | The game's installation of 5.2 GiB would take over half an hour. Reading it from the disc image (ROADMAP) would avoid it, or the store places it |
| Folders | `/app0` only, unless a daemon grants `/data` | Data root and inputs belong below `/app0` |
| Thread-local storage | Emulated | Rust's standard library has to be built for it (`-Z build-std` and `-Z tls-model=emulated`). `tools/ps5/rust_probe` builds that way and has no other kind of thread-local access in it. Ran on the console on 2026-12-28, as a payload |
| Rounding | Threads start with denormals flushed to zero | Each thread sets its own state first |
| Leaving | `sceSystemServiceLoadExec("exit")`, never `exit` | `exit_process` |

**Licence.** Each such title links parts under GPL-3.0-or-later. This project is under the AGPL-3.0, which goes together with that.

## What other ports found out

Read on 2026-12-28, for facts and not for code: [Skate 3](https://github.com/elripalda/skate3-ps5), [GTA IV](https://github.com/elripalda/gta4-ps5) and
[Army of Two: The Devil's Cartel](https://github.com/cptlamarca/AOT-TDC-PS5), all recompiled from the Xbox 360, all on RADV through `VK_KHR_display`. GTA IV reports 4K with 60 in most of the city.

- **Installing at full speed** works when a payload loader is there: a small payload does the writing, and two minutes were enough for a whole disc. Without one it still works, slowly. So reading from the disc image is not the only way out.
- **Locks are expensive.** A lock that the game takes all the time cost so much as a system mutex that the whole game ran slow, and a spinning one solved it. Waiting threads look for their signal for some microseconds before they sleep. Our SPU and PPU waits need the same look.
- **Stacks** of threads come from the small budget: about 20 threads with 16 MB each, and no more could be made. They take direct memory for them.
- **The ready picture data** of earlier play is shipped with one port, so that the first scenes do not stutter. Ours may not contain anything of the game, so only pipelines could be considered.
- **What pages were written** is found with protected pages and faults, and by checking a few pages with each picture.
- They build on Linux with `ps5-native-tool` for the package.

## Connect the runtime

Done on 2026-12-28: window, controllers and sound of a desktop are optional now (feature `desktop` of `mech-runtime`), and everything else, with the
compiler, passes `cargo check` for FreeBSD, the relative of the console's system. It has not been linked or run there.

With `--cfg mech_ps5` the runtime takes the console's own way for the screen (`Window` in `mech-video/src/gpu.rs`, Vulkan from the linked driver), the controller and its motors
(`mech-runtime/src/ps5/pad.rs`), sound (`speaker.rs`), the system's first picture and the end of the program (`window.rs`). This compiles and has not been linked or run.
Select is the touch pad's button.

### The first title

`tools/ps5/first_title/` shows a moving picture through `mech-video`, reads the controller, plays a tone and ends properly. It uses the runtime's own files for these
and nothing of the game. Its test draws on a PC. Its title ID is PPSA99412. To build it:

1. The driver, in Linux as an ordinary user: `setup-native-dependencies.sh`, `build-radv.sh release` and `rebuild-libc.sh` of PS5_Vulkan (7f492b4c), beside checkouts of PS5_PayloadSDK
   and PS5_Mesa. Then `ps5/tools/setup-sdk.sh` of PS5_VulkanTemplate (91179df7): its newer kit has `readlink` and `mkstemp`, which a title lacks otherwise.
2. The Rust part, on any system: in its folder `cargo build --release -Z build-std=std,panic_abort --target x86_64-unknown-freebsd` with `RUSTC_BOOTSTRAP=1` and
   `RUSTFLAGS="-Z tls-model=emulated -C relocation-model=pic -C target-cpu=znver2 --cfg mech_ps5"`.
3. In Linux `tools/ps5/link_title.sh PS5_VULKAN PS5_VULKANTEMPLATE/.deps/native/ps5-payload-sdk libmech_first_title.a tools/ps5/first_title OUT`, which makes the folder to copy to `/data/homebrew/`.

It has not run on the console yet. When the picture is closed it repeats the engine's steps of `rust_probe`, now as a title.

### The game as a title

`tools/ps5/game_title/` is the whole engine with a `main`: PPSA99413, built with the same three steps. It looks for the disc image and the decrypted files in `/app0/game`, keeps everything
else in `/app0/data`, and names what is missing in a notification and in `data/last-run.txt`. [What a player does](ps5-install.md) is written down.
`python tools/package.py OUT/PPSA99413 PS5 x86_64-unknown-freebsd DIST` makes the archive with all notices. It links and is signed; it has **not run** yet.

- Threads get their stacks from direct memory (`threads.c`; `threads_test.c` tries it on Linux with 1,200 threads from six others at once).
- The slow installation is avoided by copying `dev_hdd0` from a PC. Reading the archives from the disc image is still open.
- Our waits already spin before they sleep. What they cost on the console has to be measured.

| Area | Work | Evidence before testing missions |
|---|---|---|
| Startup | Add a PS5 entry point for `mech-runtime::run`. Build the Rust core against the SDK with the same ABI as the native title. Exclude the desktop window, controller and audio dependencies from that build. | The title identifies the build, shows an input error and exits cleanly. |
| Memory and code | Add PS5 implementations for the guest address range, SPU mirrors and code allocation. The Windows and Unix backends already keep separate guest-page bookkeeping. Check `current_exe`, cache keys, code relocations and the generated code's call convention in the title. | Synthetic PPU and SPU checks, then cold and warm starts with a private cache on PS5. |
| Graphics | Load Vulkan entry points from the linked RADV and create its `VK_KHR_display` surface. Preserve the RSX renderer. Check dynamic rendering, synchronization2, push descriptors, BC textures, precise occlusion queries, blits to the swapchain and readback. | A frame of the game's own rendering on the TV, with a matching screenshot and no device loss. |
| Pad, sound and files | Feed the existing controller state from DualSense. Send the existing stereo mix to AudioOut. Keep saves, logs, settings and caches in writable locations with an explicit data root. | Controller menus, sound in combat, save and reload after closing the title. Verify the FPS overlay modes with the Select + R3 mapping on DualSense. |

Use the European disc for the first mission test, then repeat setup and launch with the USA disc.
Keep the game data and generated code each player supplies or creates on their own system. Build
PPU code on the PS5 on the first launch and let SPU regions fill their local cache. Keep data separate
from the executable and test updating the title without replacing the saved profile.

## RecompStore launch contract

Start with `Install → Easy Setup → Play`. Verify that the store can place or pass the ISO and the
five decrypted files listed in the [README](../README.md#getting-started). Prefer fixed input paths or a
small paths file in a writable location so Play can start the native title directly. Use
`mech_disc::game_files` for the same region and file checks as the desktop launcher. A missing input should name the file and
tell the player where to supply it. Show preparation progress in the PS5 title while files and caches
are created.

The repo's [desktop manifest](../recomplauncher.json) names desktop executables and desktop arguments.
Test the actual PS5 store with a local title and verify multi-file setup and path persistence before
shipping PS5 metadata. If that path fails, use a small separate PS5 setup app to select inputs and write
their locations. The game then starts from RecompStore with that setup. Windows and Linux continue to
ship their current manifest. See the [RecompStore overview](https://www.recompstore.com/how?lang=en-GB)
and [submission page](https://www.recompstore.com/submit).

### What the store does, read from its source and its public list

Read on 2026-12-28 from RecompStore 4.0.3 and `catalog.json` of its site. Nothing of this has been tried with our title yet.

- It installs the zip of a **public** GitHub release into `/data/homebrew/<title ID>`. Under "Your own sources" a player can add any
  GitHub repository, marked as not checked. That is the way to try ours before it is listed.
- A listing says in `setup` which files the player picks, and the store copies or moves them into the title's folder. PPSA99413 was
  not in the list on that day.
- `keep` names what an update leaves alone, `saves` what "delete but keep saves" and backups cover, `logs` what a report takes.
- The store has kinds for Xbox 360 discs, which it unpacks. A PlayStation 3 image has to be a plain `file`, as the title reads it whole.

A listing for this title, as a draft for the submission page:

```json
{
  "id": "PPSA99413",
  "setup": {
    "dataDir": "",
    "slots": [
      { "key": "game", "label": "Game disc (USA or Europe)", "kind": "file", "ext": ".iso", "to": "game", "move": true, "required": true },
      { "key": "files", "label": "Your folder with the decrypted files", "kind": "folder", "pick": "EBOOT.elf", "to": "game/files", "required": true }
    ]
  },
  "saves": ["data/dev_hdd0/home", "data/settings.toml"],
  "logs": ["data/*.txt"],
  "keep": ["game", "data"],
  "minStore": "2.6.0"
}
```

The title finds the image in `game` and the decrypted files in any folder below it. The hard step for players is the second one: other
titles in the list need only a disc image, ours also needs files that the player decrypts on a PC.

## Measure and package

1. Get to the first mission at 720p/30 first. Check save and reload, retreat, defeat and retry.
2. Measure the same fight with a warm cache in 1080p, 1440p and native 4K. Record render and display
   resolution separately. Check a 4K display with 1440p internal resolution if that delivers better
   pacing. Compare long frame times, CPU/SPU activity, GPU waits and audio gaps. A solid 60 fps target
   means about 16.7 ms per frame in combat, not just 60 in menus.
3. Use a single version for the release's Windows ZIP, Linux tarball and PS5 ZIP. The PS5 ZIP contains
   one title directory with the native executable, title metadata and notices. PC archives keep their
   existing layout. List the native SDK and driver dependencies alongside the Rust notices and review
   their licences before redistributing. Keep game inputs, firmware, saves and generated caches
   out of all archives.
4. Run `python tools/check_release.py DIST VERSION` on the three archives. It prints checksums only
   after all three pass the format checks. Use `--desktop-only` for the two PC builds during porting.
   The checker does not attest that an executable will run on the console. Keep the PS5 build out of the
   publishing workflows until it can be built and tested locally.

The current PC can emit a relocatable `x86_64-sie-ps5` CPU probe with Clang. WSL 2 registration failed
with `HCS_E_HYPERV_NOT_INSTALLED`. The WSL 1 Windows feature was enabled and Windows reports that a
restart is required. An Ubuntu 24.04 archive in `work/codex/ps5` was verified against
[Canonical's SHA256SUMS](https://cloud-images.ubuntu.com/wsl/releases/noble/current/SHA256SUMS).
After the restart, import that archive with [`wsl --import` and `--version 1`](https://learn.microsoft.com/en-us/windows/wsl/basic-commands#import-a-distribution),
then verify the sample's SDK requirements in that environment. The native title and the game still need a console test.

The shared runtime measures FPS and the longest flip interval over the last second for the corner
overlay. Verify it on PS5 when the title has windowed or direct display presentation. Check the
controller toggle and record frame-time comparisons in combat at the same internal and display resolutions.

**Without Linux.** On 2026-12-28 the PS5 kit turned out to be enough on Windows: `tools/ps5/build_probe.sh SDK OUT` builds a whole program from C and Rust with the
LLVM and Rust of this PC and the kit's [v0.45 archive](https://github.com/ps5-payload-dev/sdk/releases/tag/v0.45), without WSL. Rust's standard library lacked two functions there (`std_gaps.c`).
The program is for a payload loader, needs no game file, shows a notification with its result and ends.

**First run on a console, 2026-12-28:** the user's PS5 (firmware 14.00 as they told us), sent to the payload loader on port 9021. Answer: `CPU features missing: 0`, `Rust: good (step 0)`. So heap, a thread,
thread-local values, the clock and writing a file work from Rust there. This was a payload and not a title, and says nothing yet about code memory, graphics, pad or sound.


**Second run, the same day: parts of the engine** (`rust_probe/src/engine.rs`), again as a payload, with a game of the user's open:

| Step | Answer |
|---|---|
| 4 GB for the game, small pages inside one large page, last page | good, 2.2 ms with 32 MB taken |
| Code that is written once and then runs | good |
| Code that is added while other code of the same memory can run | good, 100 functions |
| Local store seen in three places | good |
| SPU compiler: a small program of our own, compiled by Cranelift, each result compared with the interpreter | good, 1.2 ms with compiling, then 37 µs for 30,000 rounds (500 µs and 13 µs on the PC) |
| Size of a file | wrong: 0. Good in the third run, after the correction below |

- Without a running application all memory steps failed with `0x80020002`: a payload borrows direct memory from the application. A title has its own, and that way has not been tried yet.
- The size was wrong because the console has the file structures from before FreeBSD 12 and Rust expects those after. `std_gaps.c` translates now, and `build_probe.sh` leads Rust's calls there. In a third run that day all steps were good, also numbers below the smallest usual one on a new thread.
- The engine's side is `crates/mech-memory/src/console.rs`, used with `--cfg mech_ps5`; the second flag `mech_ps5_payload` is for programs of a payload loader.

Linux is still needed once, for the graphics driver: its build uses tools (`mesa_clc`) that need LLVM's development files. What comes out is one archive to link with, so any Linux can make it.
Signing and packing a title uses `ps5-native-tool` of PS5_Vulkan, which has not been tried on Windows.

To repeat the object build with LLVM on Windows:

```powershell
clang.exe --target=x86_64-sie-ps5 -std=c11 -O2 -Wall -Wextra -Werror -ffreestanding -c tools/ps5/cpu_probe.c -o target/cpu_probe.ps5.o
llvm-readobj.exe --file-headers --symbols target/cpu_probe.ps5.o
```

The result is a link input for the test title.
