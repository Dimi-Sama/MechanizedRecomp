# Known limitations

- The game does not run. No loader, system calls, imports, threads, SPU execution, graphics, sound, input or saves.
- Decrypting `EBOOT.BIN` is left to the user's own tools. `SCRIPT_BHD/BDT.SDAT` and `NET_LICENSE*.SDAT` are still encrypted and
  were not inspected.
- `mech recompile` writes raw code for measuring size. It has no header and cannot be loaded.
- `lwarx`/`stwcx.` are only checked on one thread. `mftb` and system calls are not covered by `mech check`.
- Random states reach the end of about 40 % of functions. For the rest, only their single instructions are checked.
- Known differences from the console: `vrefp`/`vrsqrtefp` are exact instead of estimates; denormals are not flushed; FPSCR status
  bits are not set; NaN bits can differ; `stfs` rounds a value that is not a single, where the console truncates.
- Linux: the code type-checks. It has not been run there, nor on a Steam Deck.
- Function pairs between regions are matched on instructions only, not on the data they refer to.
- 6,131 words of the code segments are never reached by the analysis and are not compiled.
