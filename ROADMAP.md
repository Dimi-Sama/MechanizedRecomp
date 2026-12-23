# Roadmap

Ordered by risk to the goal, a fast game on a Steam Deck, not by ease.

1. **SPU recompiler.** The authors of two other ports name SPU or CPU work as what limits heavy fights. The 24 embedded
   programs are byte-identical in both regions. Same method as for the PPU: interpreter, direct compile, comparison.
   Done when all 24 compile and agree with the interpreter on random states.
2. **Cheaper calls.** Stop saving registers that the calling convention says are dead, after proving it for the whole
   program. Targets to measure: under 15 bytes of native code per guest instruction (23.4 today) and a higher `mech bench`.
3. **A Steam Deck measurement.** Run `mech bench` on one. No performance claim about the Deck before that.
4. **First boot.** Loader, threads, synchronisation, files; then each of the 496 imports as the game reaches it.
   An import that is missing stops the program and says its name.
5. **RSX to Vulkan.** First frame, then shader translation.
6. **SPURS, audio, video, input, saves.**
7. **Native replacements for hot functions,** each checked against the recompiled original, as Drakengard 3 Recompiled
   does.
8. **One package for both regions,** sharing code where the comparison allows it.
