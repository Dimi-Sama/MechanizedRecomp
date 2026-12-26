# MechanizedRecomp

A static recompiler, in Rust, for the PlayStation 3 version of *Armored Core: Verdict Day*. Targets: Windows and Linux on
x86-64, with the Steam Deck as the performance yardstick.

**State: the USA and European versions boot and can be played.** Menus, pilot and team creation, saves, movies, the workshop, 3D graphics and
sound work on Windows. The tutorial, the first story mission and the AC test have been tried; the second mission starts.
There is no online play. The first mission also starts on a Steam Deck, with 37 pictures per second in its first and heaviest view (the console
aims at 30). See [known limitations](docs/known-limitations.md).

No game data, firmware or keys are included. You need your own disc image, a decrypted `EBOOT.elf` made from it, and decrypted
firmware modules.

## Use

Rust 1.100 or later. Inputs go in `Iso/` and `work/`, which Git ignores.

    cargo build --release
    mech run <disc.iso> <EBOOT.elf> <firmware folder> <data folder> <decrypted SDATA folder>
    mech audit <disc.iso> <EBOOT.elf> <manifest.json>
    mech compare <a.iso> <a.elf> <b.iso> <b.elf> <report.md>
    mech report <manifest.json>... <report directory>
    mech recompile <EBOOT.elf> <output file>
    mech check <EBOOT.elf> [every Nth function] [seed]
    mech bench <EBOOT.elf> [every Nth function] [seed]
    cargo test --release        # needs no game data

`MechanizedRecomp` is the program for players: a launcher that asks for the disc image and one folder with the decrypted files,
checks them, and has the settings. The folder needs `EBOOT.elf`, `libsre.prx`, `libspurs_jq.prx`, `flashMP3.pic` (without it there is no
sound), `script.bhd.sdat.unedat` and `script.bdt.sdat.unedat`. `--play` starts the game without it, `--prepare` only checks the files. Everything it writes
goes to the user's data folder, to `data` beside the program if there is a `portable.txt`, or to `--data=<folder>`. On Windows,
`play.cmd` opens it with the files from `Iso/` and `work/`. Select and Start, held together for a second, ask whether to leave the
game. On a Steam Deck these are the buttons View and Menu.

`recomplauncher.json` describes the same to [RecompLauncher](https://recomplauncher.com). It has to be at the top of every
release archive; `tools/package.py` makes such an archive with the notices of all libraries. There is no release yet.
Started from RecompLauncher, the game also tells it about trophies (`crates/mech-runtime/src/launcher.rs`), for its
[Recomp Achievements](https://github.com/elripalda/RecompAchievements).

Missions run at 30 pictures per second, as on the console. `MECH_RATE=60` in the environment allows up to 60, or any other number
up to 1000; the game keeps its speed. It has been tried for a minute each in over twenty missions, but nobody has played with it from start to end.

The launcher sets how the game looks. Without a choice it looks as on the console.

| Setting | In `settings.toml` | For one start |
|---|---|---|
| Resolution, 854x480 to 3840x2160; the file takes any size from 480x360 to 7680x4320 | `resolution = "1280x800"` | `MECH_SIZE=1280x800` |
| Sharpness of shadows in percent, 25 to 400 | `shadows = 100` | `MECH_SHADOWS=100` |
| Texture filter, 1 to 16 | `filtering = 1` | `MECH_ANISOTROPY=1` |
| Language that the game is told | `language = "french"` | `MECH_LANGUAGE=french` |

Both discs have English, French and Spanish texts, and the European one German and Italian too. With any other language they show
English.

Wide pictures, like 21:9 and 32:9, show more of the world to the sides, and those of the Steam Deck, 16:10, more above and below.
Menus and the display in fights keep their shape in the middle, and movies have black borders. A resolution above the screen's makes
edges smoother.

| Pad | Keyboard | Pad | Keyboard |
|---|---|---|---|
| Left stick | W A S D | Right stick | I J K L |
| Cross | Space or X | Circle | C or Escape |
| Square | Z | Triangle | V |
| L1, R1 | Q, E | L2, R2 | 1, 3 |
| L3, R3 | F, G | Direction pad | Arrows |
| Start | Enter | Select | Backspace |

When the game asks for a text, a keyboard comes up: AZERTY in French, QWERTY otherwise. Cross types, Square deletes, Triangle is
the space, L2 the capitals (twice to keep them), L3 signs and accents, L1 and R1 move the cursor, R2 or Start is OK, and Circle cancels.
A real keyboard works too.

F11 switches to full screen. Gamepads work without setup, in the launcher too, and vibrate as the game asks (its option is
"Vibration Function"). The screen stays on while the game runs.

"Add to Steam" in the launcher puts it into Steam's library, for the gaming mode of a Steam Deck among others. Where Steam cannot
be asked to do it (Windows, and Steam from Flatpak or Snap), the launcher writes to Steam's list of other games, keeps the old
list beside it, and Steam has to be started again. In gaming mode the launcher and the game take the full screen.

## Read more

[Architecture](ARCHITECTURE.md) · [Roadmap](ROADMAP.md) · [Prior art](docs/prior-art.md) ·
[Decision: compile directly with Cranelift](docs/adr/0001-direct-native-code.md) · [Journal](docs/journal.md) ·
[Third-party code](THIRD_PARTY.md) · [Contributing](CONTRIBUTING.md) · generated reports in `reports/`
