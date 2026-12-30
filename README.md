# MechanizedRecomp

**A native PC version of the PlayStation 3 game *Armored Core: Verdict Day*, for Windows, Linux and the Steam Deck, made by static recompilation.**
Written in Rust, drawn with Vulkan, prepared on your own computer from your own copy. It is not an emulator with a game in it, and nothing of the game is in here.

[Getting started](#getting-started) · [State](#state) · [Controls](#controls) · [Report a problem](#report-a-problem) · [Changelog](CHANGELOG.md) · [Known limitations](docs/known-limitations.md)

[![Verified developer on RecompStore](https://recompstore.com/assets/press/verified-dark.svg)](https://recompstore.com/dev/dimi-sama)

![A UNAC test fight: a machine boosts away from an explosion](docs/images/fight-explosion.jpg)

> This project is independent. It is not affiliated with, endorsed or sponsored by FromSoftware, Bandai Namco or Sony. It contains **no
> game files, no game code, no keys and no firmware**, and downloads none. You need your own legally obtained copy. *Armored Core* and
> *PlayStation* are trademarks of their owners, and are named here only to say what this program works with. The pictures below show the
> game running with this project; its art belongs to its owners.

> [!IMPORTANT]
> **0.1 is the first release, for Windows, Linux and the Steam Deck.** The game starts and can be played, but nobody has played it from start to end, so a mission may stop you.
> Keep copies of your saves (**Profile > Export saves**), and please [report](#report-a-problem) what goes wrong.

| | |
|---|---|
| ![First mission: a street between tall buildings, seen on a Steam Deck](docs/images/first-mission-deck.jpg) First mission, on a Steam Deck | ![A fight at close range](docs/images/fight-danger.jpg) UNAC test fight |
| ![The workshop with a rifle and its values](docs/images/workshop.jpg) Workshop | ![The world map with the mission areas](docs/images/world-menu.jpg) World menu |

The launcher. Logo and background are read from your own disc image, and are not part of this project:

![The launcher, ready to start, with the logo and background of the disc](docs/images/launcher-ready.jpg)

<details>
<summary>Before a disc image is chosen</summary>

![The launcher without a disc image](docs/images/launcher.png)

</details>

## What it does

- **More than 30 pictures per second.** The console aims at 30. Here you choose up to 60, 90 or 120, and the game keeps its speed.
- **Any size and shape.** From 854x480 to 3840x2160, 16:10 for the Steam Deck, 21:9 and 32:9 with more of the world to the sides. Sharper shadows and textures if you like.
- **A launcher for controllers too.** It checks your files, holds the settings, and adds itself to Steam for Big Picture and the gaming mode of a Steam Deck.
- **Profiles.** Each has its own saves and trophies. Saves go out and come in as a zip.
- **Problem reports.** One button makes a zip with logs and facts about the computer, without your folders and names.
- **Both discs.** USA (BLUS31194) and Europe (BLES01898), in English, French and Spanish, and the European one in German and Italian.

## State

| | |
|---|---|
| Menus, pilot and team, saves, movies, workshop, trophies | Work |
| First story mission | Won by a script, with armour that did not run out |
| UNAC and AC test | Played by a script |
| Over twenty missions of the first five chapters | Start and run for a minute. Not played to their end |
| Mission 03-1, European version | Retreated, lost and retried with scripted controls |
| Later missions | Unverified |
| Free Battle | Disabled in the European offline World Menu tested |
| Online play, voice chat | Not there |
| Windows 11 with an NVIDIA card, Steam Deck OLED | Tried |
| Other cards, other Linux systems | Not tried. Reports are welcome |
| PlayStation 5 with homebrew | Experimental, in the release since 0.1.1. [Runs](docs/ps5-install.md) on one console with firmware 14.00, with a [hang at some starts](docs/known-limitations.md#playstation-5) |

Speed on a Steam Deck OLED at 1280x800 without a limit, 2026-12-26:

| Place | Pictures per second |
|---|---|
| Start of the first mission | 98 |
| UNAC test fight, mean of 8 | 69 (65 to 77) |

For now, try a 60 fps cap on Deck. It is not a guaranteed minimum. These measurements cover fixed scenes. In play, the first mission still falls into the 40s at some places. A later headless run reached the first enemies and saw individual pictures over 25 ms.
It did not reproduce a sustained drop into the 40s. Details are in the [journal](docs/journal.md).

## Getting started

**You need**

- Windows 10 or 11, or Linux, on x86-64, with SSE3, SSSE3, SSE4.1/4.2, POPCNT, AVX, AVX2, FMA, BMI1/2 and LZCNT enabled.
- A graphics card with Vulkan 1.3 and a current driver. See the [required features](docs/known-limitations.md#hardware-and-installation).
- About 7 GB: 6 for the disc image, and some for caches. Nothing is installed from it: the game reads the image itself.
- Your own **decrypted disc image** (`.iso`), USA or European version. **It is the only game file you have to provide**; the launcher can get the game's update from Sony.
- For one step before the first start, [RPCS3](https://rpcs3.net) decrypts three files from your disc image and unpacks the update. If you do not have it, the launcher can download
  it for that and remove it afterwards. No PlayStation 3 firmware is needed, and playing does not need RPCS3.

This project holds no keys, and cannot give you a disc image or tell you where to get one. Please do not ask for it in issues.

**Get it** from the [releases](https://github.com/Dimi-Sama/MechanizedRecomp/releases) and unpack it into a folder of its own.
From 0.1.3 on, the launcher offers newer versions itself and puts them in the place of the old one; nothing is downloaded without your click. **Tools > Updates** also has betas, or turns
this off, and then GitHub is not asked. With RecompLauncher, updates come from there.
On Linux and the Steam Deck you can take the `.AppImage` instead: one file, nothing to unpack. Allow it to be run as a program, and keep it at one place, because Steam remembers where it is.

**Or build it** with [Rust](https://rustup.rs) 1.100 or later. On Linux, the headers of ALSA, udev, Wayland and xkbcommon are needed too
(`libasound2-dev libudev-dev libwayland-dev libxkbcommon-dev` on Debian and Ubuntu). On Windows, [CMake](https://cmake.org) and Microsoft's C++ build
tools are needed, for SDL.

    git clone https://github.com/Dimi-Sama/MechanizedRecomp
    cd MechanizedRecomp
    cargo build --release -p mech-launcher

**Start** `MechanizedRecomp` (`target/release/MechanizedRecomp` if you built it), then:

1. Choose your disc image.
   It is under **Setup game**, like the next two steps. They are needed once.
2. Take **Decrypted files > Make them with RPCS3**. Without RPCS3 on your computer, the row says **Download it**: the launcher then gets it from its project's
   GitHub page, checks it, uses it and removes it.
3. Take **Game update**: the publisher's last update, which this game needs from now on. **Download it from Sony** gets it from the server that the console uses, or **Choose your own file** takes
   a `.pkg` that you have kept, in case that server is gone one day. It is 1.02 for the USA disc and 1.01 for the European one, which are the same but for the languages. RPCS3 unpacks it.
4. Take **Sortie**.

The first start compiles the game, which took 22 seconds
on a Steam Deck. Shaders are made when they are first needed, so the first visit to a place can stutter.

<details><summary>Without RPCS3: use files that you decrypted yourself</summary>

Choose one folder with these files from your own disc under **Decrypted files**. Folders inside it are searched too.

| File | From |
|---|---|
| `EBOOT.elf` | The disc's `EBOOT.BIN`. It has to be of the same version as the disc image |
| `script.bhd.sdat.unedat`, `script.bdt.sdat.unedat` | The disc |

</details>

**Coming from 0.1.1 or earlier?** The folder `dev_hdd0/game/BLUS31194_INSTALL` or `BLES01898_INSTALL` in the data folder is still used if it is there. It is not
needed any more, and you can delete it to get 5.2 GB back. Leave `dev_hdd0/home` alone: your saves are in it.

Everything it writes goes to `%LOCALAPPDATA%\MechanizedRecomp`, on Linux to `~/.local/share/MechanizedRecomp`. With an empty file `portable.txt`
beside the program it goes to a folder `data` there.

**On a Steam Deck** do this once in desktop mode, then take **Tools > Add to Steam**. After that it runs in gaming mode.
Where Steam cannot be asked (Windows, and Steam from Flatpak or Snap), the launcher writes to Steam's list of other games, keeps the
old list beside it, and Steam has to be started again.

## Profiles and saves

![The launcher's page for profiles: name, new profile, export and import of saves](docs/images/launcher-profiles.png)

**Profile** in the launcher switches between profiles with left and right. Enter opens the rest: a name, a new profile, **Export saves**, which
writes a zip into the folder `shared`, and **Import saves**. What comes in always gets a new profile, so your own saves are never written over.
You can also drop such a zip on the window. A profile that you remove goes to the folder `removed profiles`; nothing is deleted.

Pilot and team names are in the saves. Trophies stay with the profile and are not in the zip.

## Report a problem

![The launcher's page to report a problem, here without a disc image](docs/images/launcher-report.png)

1. Look into the [known limitations](docs/known-limitations.md) and the [issues](https://github.com/Dimi-Sama/MechanizedRecomp/issues).
2. In the launcher: **Tools > Report a problem**, choose the kind, and **Make the zip**. It gets the logs of the last three starts, the settings, and what
   computer it is. Your folders are replaced by words like `<data>`. If the problem is at one place of the game, put the saves in too.
3. Look into the zip. Everyone can read what is attached to an issue.
4. **Open GitHub** opens the right form with version and computer filled in. Drag the zip into it.

The launcher sends nothing by itself. If its window does not open, `MechanizedRecomp --report` makes the same zip, and `--report=saves` one with saves.

## Settings

Without a choice the game looks as on the console.

| Setting | In `settings.toml` | For one start |
|---|---|---|
| Most pictures per second in missions, 30 to 1000 | `rate = 60` | `MECH_RATE=60` |
| Resolution; the file takes any size from 480x360 to 7680x4320 | `resolution = "1280x800"` | `MECH_SIZE=1280x800` |
| Sharpness of shadows in percent, 25 to 400 | `shadows = 100` | `MECH_SHADOWS=100` |
| Texture filter, 1 to 16 | `filtering = 1` | `MECH_ANISOTROPY=1` |
| Making a small picture larger: `plain`, or `fsr` for sharper edges | `upscaling = "fsr"` | |
| How far the mouse and motion sensors turn, in percent, 0 for off | `mouse = 100`, `gyro = 0` | |
| Buttons shown in the game: `auto`, `playstation`, `xbox`, `nintendo`, `deck`, `keyboard` | `buttons = "auto"` | |
| Language; the USA disc shows English for German and Italian | `language = "french"` | `MECH_LANGUAGE=french` |

Wide pictures show more of the world to the sides, and those of the Steam Deck, 16:10, more above and below. Menus and the display in fights keep
their shape in the middle, and movies have black borders. A resolution above the screen's makes edges smoother.

## Controls

Gamepads work without setup, in the launcher too, and vibrate as the game asks (its option is "Vibration Function").

| Pad | Keyboard | Pad | Keyboard |
|---|---|---|---|
| Left stick | W A S D | Right stick | Mouse, or I J K L |
| Cross | Space or X | Circle | C or Escape |
| Square | Z | Triangle | V |
| L1, R1 | Left and right mouse button, or Q, E | L2, R2 | Left Shift, mouse button 4, or 1, 3 |
| L3, R3 | Mouse button 5 and the middle one, or F, G | Direction pad | Arrows |
| Start | Enter | Select | Tab or Backspace |

- **Other keys:** **Controls > Keys** in the launcher opens `keys.toml`. Letters there are places on a QWERTY keyboard, so W A S D is Z Q S D on an AZERTY one, and
  the game shows them that way.
- **Mouse:** it belongs to the game in missions, and F8 frees it. In menus, left is Cross, right is Circle, and the wheel goes up and down.
- **Motion aiming:** off by default, under **Controls**. It works with DualShock 4 and DualSense on Windows and with sensors that Linux knows. For a Steam Deck or anything else
  under Steam Input, set the gyro to mouse in Steam.
- **Button pictures** in the game follow what you touched last. Steam Input shows most controllers to games as an Xbox one, so choose yours under **Controls** if needed.
- **Leave the game:** hold Select and Start (View and Menu on a Steam Deck) for a second.
- **Resolution while you play:** Select + L3 (View and the left stick on a Steam Deck) or F9 opens a small menu for resolution, upscaling, shadows, motion aiming, the mouse and the FPS overlay. Changes show at once and are kept for the next start. The game goes on below it, so pause first.
- **Full screen:** F11.
- **FPS overlay:** choose Off, Simple or Detailed on the launcher's FPS overlay row with the D-pad or mouse. It starts off by default. In game, F10 or Select + R3 cycles through the three modes. Both visible modes show FPS and the slowest frame in the past second. Detailed adds a frame-time graph and draw count.
- **Typing with a controller:** Cross types, Square deletes, Triangle is the space, L2 the capitals (twice to keep them), L3 signs and accents, L1 and R1 move the
  cursor, R2 or Start is OK, Circle cancels. The letters are AZERTY in French and QWERTY otherwise. A real keyboard works too.

## For developers

Work happens on [`dev`](CONTRIBUTING.md#branches), `beta` is what is being tried, and `main` is the last release. Pull requests go to `dev`.

    cargo test --release        # needs no game data
    MechanizedRecomp --play     # without the launcher; --prepare only checks the files
    mech run <disc.iso> <EBOOT.elf> <data folder> <decrypted SDATA folder>
    mech check <EBOOT.elf> [every Nth function] [seed]
    mech bench <EBOOT.elf> [every Nth function] [seed]
    mech audit <disc.iso> <EBOOT.elf> <manifest.json>
    mech compare <a.iso> <a.elf> <b.iso> <b.elf> <report.md>
    mech report <manifest.json>... <report directory>
    mech recompile <EBOOT.elf> <output file>

`recomplauncher.json` describes the program to [RecompLauncher](https://recomplauncher.com). Started from there, the game also tells it about trophies, for its
[Recomp Achievements](https://github.com/elripalda/RecompAchievements).

[Architecture](ARCHITECTURE.md) · [Roadmap](ROADMAP.md) · [Contributing](CONTRIBUTING.md) · [Journal](docs/journal.md) · [Prior art](docs/prior-art.md) ·
[Decision: compile directly with Cranelift](docs/adr/0001-direct-native-code.md) · generated reports in `reports/`

## Thanks and licences

Built on [Cranelift](https://cranelift.dev), [ash](https://github.com/ash-rs/ash), [naga](https://github.com/gfx-rs/wgpu), [egui](https://github.com/emilk/egui) and many other
crates: see [third-party code](THIRD_PARTY.md). [RPCS3](https://rpcs3.net) served to compare pictures; no code comes from it.

**MechanizedRecomp is free software under the [GNU Affero General Public License, version 3](LICENSE)**: you may use, change and pass it on, and whoever gets a changed version
from you gets its source under the same licence. `crates/mech-mp3` is under the MIT licence. Third-party parts keep their own, and the licence covers nothing of the game.
