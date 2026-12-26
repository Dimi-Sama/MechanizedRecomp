# Roadmap

Ordered by risk to the goal, a fast game on a Steam Deck, not by ease.

Done: PPU and SPU recompilers, loader, kernel and libraries as far as the game needs them offline, RSX to Vulkan, sound, input, saves, movies,
pipelines and SPU code kept on disk, a first run on a Steam Deck, native replacements for the busiest parts of the SPU programs, a launcher.

1. **90 pictures per second on a Steam Deck.** Reached in the first mission's start view on 2026-12-25 (94 at 1280x800),
   not in fights yet (65 to 77 on 2026-12-26). There the game's own work sets the limit, not the graphics.
2. **The rest of the game.** Every story mission, played by people and not only opened by a script; UNACs, free battle, the settings.
3. **The launcher with a real controller, on Linux and with the real RecompLauncher.** Then a first release, once the licence is chosen.
4. **Cheaper calls,** second part. Only registers that nobody reads any more are left out now, which was proven for the whole program. Keeping some in the
   host's registers across calls would be next. The calling convention cannot be relied on: the game breaks it (see the journal).
5. **The European version** beyond the first mission. The launcher takes either disc.
6. **No 5.2 GB copy:** answer reads of the installed files from the disc image.
7. **Playing with others:** needs a server that does not exist, and the libraries for it.
