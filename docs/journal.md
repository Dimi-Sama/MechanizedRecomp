# Engineering journal

## 2026-12-23: discs, executables, PPU compiler

**Did.** Hashed and parsed both discs. Decrypted both executables with RPCS3. Wrote the crates listed in ARCHITECTURE.md.
Compiled the whole PPU program of both regions and compared it with the interpreter.

**Found.**
- The regions are almost one program: 95,177 of 95,181 functions have the same instructions, all 24 SPU programs are
  identical, and 99.86 % of the archive's bytes are the same.
- Each disc has 55 files in 60 directory records: the 5.5 GB archive is split in six.
- All 1,050 jump tables sit right behind their jump, with entries relative to the table.

**Bugs the checks found.**
- Tables whose entries point backwards were not recognised (20 jumps).
- Six tables were cut short because an unrelated comparison was taken for their size. Random runs met one of them about
  once in 87,000. A count over all tables found the other five. `mech check` now fails on such a jump, and counts
  separately the runs that follow a pointer made up by the random state.
- The interpreter's negation of a NaN depended on how Rust compiled it.

**Tested the tests.** Twelve one-line bugs were planted in the compiler, one at a time. Eleven change behaviour, and
`cargo test` caught all eleven, one of them as a crash. The twelfth (`v <= 0` for `v < 0` in the carry of `sraw`/`srawi`) cannot
matter: a zero loses no bits. Before that, a wrong carry in `subfic` had escaped twice; registers are now often set next
to the immediate.

**Measured** (i7-14650HX, Windows 11).
- `mech recompile`: 4.8 s and 624 MB; 10.6 s on 8 hardware threads. 23.4 bytes of native code per guest instruction.
- `mech bench … 8`: runs of 1000 or more guest instructions, one thread, warm caches: native 6.8 to 7.0 guest
  instructions per nanosecond, about 50 times the interpreter. These runs come from random states and favour loops. They are
  not a frame rate and say nothing yet about a Steam Deck.

**Decided.** ADR 1. Next: the SPU recompiler.

**Risks.** SPU speed; the size of SPURS and RSX work; shared misreadings in interpreter and compiler; cache pressure from
161 MB of code on the Deck.

**Reproduce.**

    cargo test --release
    mech audit "Iso/<USA>.iso" work/usa/EBOOT.elf manifests/usa.json
    mech audit "Iso/<EUR>.iso" work/eur/EBOOT.elf manifests/eur.json
    mech compare "Iso/<USA>.iso" work/usa/EBOOT.elf "Iso/<EUR>.iso" work/eur/EBOOT.elf reports/regional-comparison.md
    mech report manifests/usa.json manifests/eur.json reports
    mech check work/usa/EBOOT.elf 1 21
    mech check work/eur/EBOOT.elf 1 11
    mech bench work/usa/EBOOT.elf 8
