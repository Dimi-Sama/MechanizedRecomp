# Roadmap

Ordered by risk to the goal, a fast game on a Steam Deck, not by ease.

Done: PPU and SPU recompilers, loader, kernel and libraries as far as the first mission, RSX to Vulkan, sound, input, saves.

1. **Steady 30 pictures per second in the mission, then more.** Fewer hand-overs between game and drawing thread, vertex data that
   stays on the GPU, pipelines compiled aside and kept on disk. Then the game's own limit.
2. **A Steam Deck measurement.** Page tracking on Linux first. No performance claim about the Deck before that.
3. **Movies.** Needs a decoder with a license that fits.
4. **The rest of the game.** Every mission type, the garage, the missing library functions as the game reaches them.
5. **Cheaper calls.** Stop saving registers that the calling convention says are dead, after proving it for the whole program.
6. **Native replacements for hot functions,** each checked against the recompiled original.
7. **The European version,** in one package with the American one.
8. **No 5.2 GB copy:** answer reads of the installed files from the disc image.
