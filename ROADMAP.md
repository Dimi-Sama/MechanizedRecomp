# Roadmap

The [0.1 test plan](docs/beta-checklist.md) lists release decisions and the remaining manual tests.
The [PS5 port plan](docs/ps5-port.md) records the work and console tests needed for the third 0.1 build.

Done: PPU and SPU recompilers, loader, kernel and libraries as far as the game needs them offline, RSX to Vulkan, sound, input, saves, movies,
pipelines and SPU code kept on disk, a first run on a Steam Deck, native replacements for the busiest parts of the SPU programs, a launcher.

1. **Reproduce the sustained dips into the 40s.** The Deck shows a large first-use stall on mission entry. Capture the precise
   location in play with `MECH_STATS=1 MECH_SLOW_MS=20`. Repeat it with a warm cache before changing the compiler.
2. **90 pictures per second on a Steam Deck.** Reached in the first mission's start view on 2026-12-25 (94 at 1280x800),
   not in fights yet (65 to 77 on 2026-12-26). There the game's own work sets the limit, not the graphics.
3. **The rest of the game.** Every story mission, played by people and not only opened by a script; UNACs, free battle, the settings.
4. **The launcher with a real controller, on Linux and with the real RecompLauncher.** Then a first release, once the licence is chosen.
5. **Cheaper calls,** second part. Only registers that nobody reads any more are left out now, which was proven for the whole program. Keeping some in the
   host's registers across calls would be next. The calling convention cannot be relied on: the game breaks it (see the journal).
6. **The European version** beyond the first mission. The launcher takes either disc.
7. **No 5.2 GB copy:** answer reads of the installed files from the disc image.
8. **Playing with others:** needs a server that does not exist, and the libraries for it.
