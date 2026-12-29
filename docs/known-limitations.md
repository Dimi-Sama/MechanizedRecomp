# Known limitations

## Hardware and installation

- The game checks the CPU features listed in the README before loading generated code. The launcher itself must still be able to open.
- The renderer needs a Vulkan 1.3 graphics queue, presentation support and `VK_KHR_swapchain` for a window,
  `VK_KHR_push_descriptor`, independent blend, depth clamp, depth bias clamp, sampler anisotropy, BC texture compression,
  precise occlusion queries, dynamic rendering and synchronization2. The window must support opaque presentation and transfer destination images. A driver can still fail after device selection.
- The game data is read from the disc image. An installation that an earlier version made is used if both archives have the size of those on the disc,
  which does not prove that they are whole. One that is not complete is left alone and not used.
- A [review of the remaining imports](beta-checklist.md#imported-functions) groups them by feature. Later offline missions may still hit an unimplemented call.

## The game

- The European mission 03-1 reached its report after both a voluntary retreat and defeat from enemy damage. Both reports let the
  player launch the same mission again. A music volume change survived closing and reopening the settings menu.
  Free Battle was disabled in the offline World Menu with the European test save.

- The European version has been started, installed, and played by a script in French: first mission, saves, workshop, a trophy, and the UNAC test
  fight. Its other languages were seen in one message each. Everything else here is about the USA version. The way through the first mission, team creation, the world menu, the workshop with
  its shop, the first story mission to its end, the start of the second and the AC test has been seen. The first mission was won
  by a script whose armour was held in memory, not by playing. Over twenty missions of the first five chapters were opened, moved in
  for a minute and ended as won by an event sent into the game, so nobody knows yet whether each can be played through.
- Movies: only what the 25 on the disc use is written (progressive MPEG-2, sound without compression). Only the ones of the
  tutorial and the prologue have been seen where they belong.
- Mouse and motion sensors move the game's right stick. The game turns by at most about 67 degrees per second with the first machine, so quick moves are cut short.
- Motion aiming was written after documents and has not been tried with a real controller, on no system. Neither have the button pictures with a Nintendo one.
- Button pictures are replaced in the game's one small texture of them, which is the same in the USA and the European version. Pictures of buttons anywhere else, if there are any, stay those of the console.
- There is no DLSS and no FSR 2 or later. They need to know how each pixel moved, which this game does not tell, and DLSS is a closed library.
- No online play, voice, microphone or camera.
- Indices and vertices inside the command stream, clears of single colour channels and stencil values in packed depth are
  missing. Each prints a note the first time the game asks for it.
- Pixel counts of occlusion reports arrive when the host's chip has finished the frame, up to a few pictures later than on the
  console. Until then a report holds a guess: hidden if a box at nearly the same place was hidden in the last pictures, seen
  otherwise. An object that comes out from behind another one can appear a few pictures late. Counts of the console's early
  depth test stay 0.
- The keyboard over the picture has the letters, signs and accents of Western European languages. Others can be typed on the host's keyboard, and are shown if the font has them.
- JPEG encoding, voice and most of the online libraries are missing. A library function that is missing stops the program and
  says its name. The lists for choosing and deleting saves are written but have not been seen in the game.
- What was drawn into the graphics chip's local memory reaches guest memory only when the game locks it as a texture.
- Profiles, exporting and importing saves, and reports have been tried with files of a script and by tests, not by players. In gaming mode the form on GitHub cannot be
  opened, so its address is shown.
- The console installs 5.2 GB on the way into the game. Here the game is told that this was done, and its installed files are answered from the
  disc image, where the same bytes are.
- Textures, and vertices in local memory, are looked at once in each frame, when they are first used. A program that changes them
  and draws with them again in the same frame would see the old ones the second time. Nothing like that has been seen yet.
- An SPU program that writes over instructions it is just running notices it only when it comes to a new region. Programs that
  load code and then jump to it are not affected.
- The Vulkan device was lost once, for a reason that is not known. Since then a fault was found and corrected that may have done it (see the
  journal, 2026-12-25, afternoon). Startup now logs driver and device IDs. RSX errors include the command offset, flip and draw count. A loss has not been reproduced with this logging.

## Speed

- Picture rate in the mission: see the journal. SPU code, shaders and pipelines are made when they are first needed, which can
  stutter, mostly in the first run. Later runs start with what earlier ones made. That takes about 90 MB in the folder `.cache` after
  two missions, 59 of them for PPU code; the file for SPU code never gets longer than 96 MB. Other threads make new pipelines, but
  a picture still waits for the slowest one it needs.
- RecompLauncher is told about trophies. This was tried on Windows with a stand-in for it, not with the program itself, whose
  achievements are only open to testers so far. The way over a socket, for Linux, has only been compiled.
- `MECH_RATE` changes a few instructions of the game before it is compiled (`crates/mech-runtime/src/rate.rs`). It has been tried
  for a minute each in over twenty missions, which a script ended. Anything in missions that counts pictures instead of time would run too fast; nothing like that
  has been seen yet. The heaviest view reached 64 to 83 pictures a second on the development computer.
- Resolutions, 21:9, 32:9 and 16:10 have been looked at in the menus, the workshop, a movie, a briefing, two missions and a test
  fight, not in the whole game. In wide pictures a few bars of menus end where the 16:9 picture does. Photos are still 1280x720.
- The disk is made as slow as a console's, because the game counts on it when it changes its sounds. `MECH_DISK` changes the speed. The game
  also gets 18 MB for its sounds instead of 10 (`crates/mech-runtime/src/room.rs`), because it ran out of them after missions.
- Some runs had a second or so in which every picture took 1.3 to 2 times as long. Other compilers on the same computer do
  that (see the journal) and may be the whole cause; it has not been shown for each case.
- Before Linux 6.7 the system does not say which pages were written. The runtime then makes memory read-only and notices the first write. That
  was tried by force on a Steam Deck with a newer Linux, not on an old one. If it fails there, `MECH_PROTECT=0` turns it off, which is slower.

## PlayStation 5

- **A start can stop on a black screen**, about a second after the loading bar. Seen twice in a row on 2026-12-28 on the one console that this was
  tried on (firmware 14.00). The two starts after that were fine, and so were over 80 on PCs, so the cause is not known and it cannot be
  reproduced at will. Close the game and start it again. If it happens, `data/last-run.txt` helps, or `data/run-before.txt` if the game was
  started once more; with a file `data/control.txt` that has the lines `wait 12` and `state`, the log also says what every thread waits for.
- The screen shows 60 pictures per second. A higher `rate` is possible, and the pictures in between are not shown.
- Played there so far: the start of the story. RecompStore, with this repository as a source, installed 0.1.1 over a copy made by hand and kept `game` and `data`. A fresh setup through it has not been tried.

## Tools and code

- Decrypting `EBOOT.BIN` and the SDATA files is left to the player's own RPCS3, which the launcher starts, to one that the launcher downloads if asked, or to other tools.
- `mech recompile` writes raw code for measuring size. It has no header and cannot be loaded.
- `lwarx`/`stwcx.` are only checked on one thread. `mftb` and system calls are not covered by `mech check`.
- Random states reach the end of about 40 % of functions. For the rest, only their single instructions are checked.
- Known differences from the console: `vrefp`/`vrsqrtefp` are exact instead of estimates; denormals are not flushed; FPSCR status
  bits are not set; NaN bits can differ; `stfs` rounds a value that is not a single, where the console truncates.
- C++ exceptions and `longjmp` of the guest are not supported.
- "Add to Steam" and playing in gaming mode worked for the user on a Steam Deck (2026-12-26). On Windows and with Steam from Flatpak or Snap, what
  it writes was only compared with copies of real lists, and Steam from Flatpak may not be allowed to see the launcher's folder.
- Of two controllers of the same kind, without Steam between, the wrong one may vibrate on Linux.
- Vibration has been seen to arrive at a virtual controller on Linux. No real controller has been tried, and on Windows only the
  game's requests were seen.
- Linux: run on one Steam Deck only, linked on Windows against that system's libraries. There are no reports of guest faults
  there, and `MECH_PROFILE` only names generated code for `perf`.
- Function pairs between regions are matched on instructions only, not on the data they refer to.
- 6,131 words of the code segments are never reached by the analysis and are not compiled.
