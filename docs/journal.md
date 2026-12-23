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

## 2026-12-23, later: the game runs

**Did.** Wrote the runtime, the SPU recompiler and the Vulkan renderer. The USA version starts, goes through its menus, saves,
and plays the first mission with picture and sound. Ran the same way through RPCS3, only to compare pictures.

**Found.**
- The mission is locked to 30 pictures a second, the menus to 60.
- In the mission the main PPU threads mostly wait. SPUs 1 to 3 prepare vertices and write the command stream, and the chip
  waits for them about 300 times per picture.
- The paint of the machine is drawn by the chip and then read by the program from memory, so targets have to be written back.
- The mission makes about 118 pixel counts per picture.
- Dust in the air is drawn as points whose size comes from the vertex program.
- With its default settings RPCS3 stops while loading the mission: the game itself reports that its sound library ran out of
  memory. With the settings RPCS3 recommends for this game it goes on.

**Compared.** The start of the mission, side by side with RPCS3: city, light, shadows, machine and display match by eye. The
missing dust was found this way. This is no pixel comparison: the two pictures are never taken at the same moment.

**Measured** (i7-14650HX, RTX 5070 Laptop, Windows 11, 1280x720, no window, one copy, no captures while measuring). Seven stretches
of 5 seconds from the start of the mission: 33.8, 33.3, 34.5, 34.0, 37.0, 33.3 and 33.6 ms per picture. That is 27 to 30 pictures
a second against the game's limit of 30. The slowest one meets new effects, whose textures and pipelines are made on the spot. The
drawing thread works for about 10 ms per picture and otherwise waits for the SPUs. This says nothing yet about a Steam Deck.

**Not tried.** Any mission but the first, Linux, a Steam Deck, the EUR version.

**Reproduce.** `play.cmd`, or `mech run` as in the README with `MECH_STATS=1` for the times.

## 2026-12-23, night: fewer stutters, movies

**Did.**
- `mech-cache`: a run writes down which SPU regions, shaders and pipelines it needed, and the next start prepares them in the
  background. The file (1.2 MB) holds what was needed, never the result, so a changed compiler cannot meet old code.
- A texture taken from a surface that is still drawn into reuses its copy. Before, each copy made a new Vulkan image.
- `mech-movie`: the container, MPEG-2 video and sound of the 25 movies, with no foreign code. The movie player of the console
  (`cellSail`) now opens, plays, repeats, pauses and stops them.

**Found.**
- The 25 movies are all progressive MPEG-2 at 29.97 pictures a second, with 16-bit sound that is not compressed, or with none.
- The game's sound mixer starts a thread that makes an event queue, and names that queue right after. The console runs the thread
  first; here it could be late, the mixer failed ten times in a row, and the game gave up on the movie. A trace hid it by being
  slow. Naming a queue now waits up to 50 ms for it.
- The game turns repetition on after it has started a movie.
- Two guesses about slow pictures were wrong and measured to be so: threads on slow cores, and marking of surface memory.

**Compared.** Seven movies with FFmpeg's decoder: 98 % of the samples are the same, none differs by more than 4 of 255.

**Measured** (same computer as above). Entering the mission: pictures of 773, 339 and 53 ms became 52 to 67 ms at worst. Pictures
over 40 ms in the measured part of the mission: 13, before 25 to 80. Decoding: 0.2 to 1.2 ms for a picture of the small movies,
3.1 ms at 1280x720.

The final version, alone: nine stretches of 5 seconds in the mission took 33.1 to 35.5 ms per picture, with the movies playing. A run
before it took 65 ms from 97 s on. That was six seconds after a compiler of another project had started on the same computer.
Measuring runs now have to log which compilers run beside them.

**Not tried.** The movies outside the tutorial in the places where the game plays them.
