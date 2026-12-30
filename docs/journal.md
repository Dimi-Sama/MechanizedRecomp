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

## 2026-12-24: more than 30 pictures a second

**Did.**
- `MECH_RATE=<number>` allows up to so many pictures per second. Without it everything stays as on the console.
- SPU regions know the shuffle masks they work with, and function calls stay inside a region.
- Reserved lines are read without a lock, commands no longer wait for their own stores, and loading the same code again is
  not a change any more.
- The profiler names our own functions and shows where an SPU program spends its time.

**Found.**
- The limit was not where it was looked for. One SPU reads the drawing commands and leaves a job for each object to the others,
  in a queue for 43 jobs. When it is full, the SPU waits until the last job is done, about 43 times per picture. Making the
  jobs or the commands faster changed nothing, because the time moved into this wait.
- The 43 comes from a buffer of 32 KB that the game passes to its library. With 256 KB there is room for 491.
- After that a real limit showed: the game asks for one picture per two vertical blanks in missions, and one per blank in menus.
- The game measures the length of each picture in missions and in the start screens, and moves everything by that. Menus count
  pictures, so they have to stay at 60.
- An own test program that hung had used one core during most of an hour of measuring. It cost about 1 ms per picture.

**Compared.** Turning for 4 s at 20 pictures a second and back for 4 s at 58, walking for 3 s at 20 and back for 3 s at about
43: the view and the place are the same as before. The start screens change at the same moments, and a button pulses with the
same period, at 30 and at 120. 3,168 kept states of SPU programs from the mission: the recompiler agrees with the interpreter in
all.

**Measured** (same computer, alone, 1280x720, no window). Start of the mission, the heaviest view so far: 33.6 ms per picture
before, 22 to 24 ms with `MECH_RATE=60`, that is about 43 pictures a second. Turned away from the long road:
58 with a limit of 60, about 95 with a limit of 120.

**Not tried.** A Steam Deck. It has 8 threads, so it keeps the game's four SPUs; the change to six was worth about 5 ms here. Any
other mission, fights with many machines, and playing by hand. The sound was only checked for gaps, not listened to.

**Reproduce.** `set MECH_RATE=60`, then `play.cmd`.

## 2026-12-24, later: better code for the SPUs

**Did.**
- Registers of a region stay at their place in memory and are loaded where they are used. Loads move down to their first use, and
  registers that nothing reads any more are not written back.
- Singles round towards zero, as on the console. They were rounded to the nearest until now. With that a result can no longer be an
  infinity, so nothing has to look for one after each calculation. Doubles, which round to the nearest, go to the interpreter.
- Operands are taken for ordinary numbers, and one look before the first store tells whether all were. If not, the interpreter
  does that block again. After eight times the block is made the careful way.
- Shuffle masks stay known when they are made from other masks, and across function calls. The code looks whether they still hold.
- A local store is mapped three times in a row, so nearby addresses need to be cut to its size only once.
- The queue for drawing jobs has 1 MB with `MECH_RATE`, not 256 KB.

**Found.**
- `f32::powi` calls a function of the Windows runtime that is not exact when the host rounds towards zero: 252 of 254 powers of
  two were off by one place. Cranelift's conversion to unsigned words relies on rounding to the nearest as well. The replay had missed
  the first one, because it compiled before it changed the rounding. It now does so after.
- Two of the kept states went wrong while masks were carried across calls: a block that is also reached by a jump was treated as if
  only functions returned to it.
- The vertex code was already running about three SPU instructions per tick of the time stamp counter. Checking operands less often
  gave a few percent there, not the large gain that counting instructions had suggested.
- Some blocks really do meet singles that are no numbers to the host (0d00c, 3970c). They gain nothing from the guess.

**Compared.** 3,168 kept states: no differences to the interpreter, in the registers that anything still reads and in memory.
A run of 60 s with `MECH_SPU_CHECK=1` (1,311 pictures, start screens and menus, not the mission) met no difference either. Blocks
that go back because of a number are not compared in that mode. The pictures of both views look the same as before.

**Measured** (same computer and views as above, no compiler running, one run each of 8 and 4 seconds):

| Version | Start of the mission | Turned away |
|---|---|---|
| before (`e6e1387`), two runs | 27.5 and 26.3 ms | 12.4 and 11.9 ms |
| new code, queue of 256 KB (with the inexact powers of two) | 24.4 ms | 11.2 ms |
| the same, queue of 1 MB | 20.9 ms | 9.9 ms |
| final version | 19.5 ms | 9.2 ms |

The run before this entry had given 22 to 24 ms for the first line. The computer is used for other things, so only numbers from
the same day compare. In the replay, regions of the vertex SPUs take 23 % less time and those of the command SPU 35 % less.

**Not tried.** A Steam Deck, other missions, and listening to the sound.

## 2026-12-24, evening: the busiest loops written for the host

**Did.**
- `spu/native.rs` has eight loops of the game's SPU programs, written by hand with AVX2: positions and normals moved by bones (five
  loops), positions brought to the screen, triangles that cannot be seen left out, and numbers of a few bits unpacked.
- The translator knows a loop by a hash of its instructions, so no code of the game is in the repository. It calls the function on
  the way into the loop. The function does all rounds but the last, and the translated loop does that one, so all registers end
  up as on the console.
- A function looks at the registers, constants and memory areas it relies on first. If anything differs, it does nothing and the
  translated loop does all rounds. The same happens without AVX2 and FMA, or with `MECH_SPU_TRANSLATE=1`.

**Found.**
- Rust does not inline code for AVX2 into its generic functions such as `map` and `zip`. The first version of the triangle loop
  called a function for each instruction and was slower than the translated one. `each!` stands in for them now.
- The last two rounds of the triangle loop load indices that are none. The first version refused every list because of them.

- States kept from the game had never reached two of the eight loops (one and three vectors per vertex). Breaking each loop on
  purpose showed that. States with real registers and random memory reach all of them.
- These random states also showed a check that the triangle loop lacked: whether the indices that the program had already loaded are
  still those in memory.

**Compared.** With the interpreter, in the registers that anything still reads and in memory:
- the 3,168 states from before: no differences;
- 4,814 new states of the regions with these loops, after walking, after turning, and flying: no differences;
- 925 states with random numbers, among them infinities, denormals and negative zeros: five differ, with and without the native
  loops. Their headers ask for 13,568 vertices, so the program writes over its own code.

A run of 154 s with `MECH_SPU_CHECK=1` met no difference either, but it is too slow to get to the mission, and none of these loops
ran in it.
The pictures of both views look right.

**Measured** (alone, except where noted; versions in turn, 8 and 4 seconds each):

| Version | Start of the mission | Turned away |
|---|---|---|
| new, another program running beside it | 15.6 ms | 6.9 ms |
| before (`f79695c`), a program of about half a core beside it | 19.8 ms | 10.4 ms |
| new | 12.0 ms | 5.9 ms |
| before | 16.9 ms | 8.0 ms |
| new, with the added check, later | 12.4 ms | 5.8 ms |

The third and fourth run are the cleanest pair: 83 pictures a second instead of 59 at the start of the mission. In the replay the
regions of the vertex SPUs take 2,789 million ticks, before 6,340.

**Not tried.** A Steam Deck, whose processor has AVX2 but runs it slower. Other missions may use loops that are not among the
eight. The European version has the same eight loops, byte for byte, but has not been started with them.

## 2026-12-24, night: first runs on a Steam Deck

**Did.**
- Linked the first Linux program, on Windows, with clang and lld against the system libraries of the Deck (SteamOS 3.9.8, Linux
  7.2, RADV). All 62 tests that exist there passed on it, and so did 154 kept SPU states, with and without the native loops.
- `mech-memory/src/pagemap.rs`: on Linux 6.7 and later the runtime now knows which pages were written (`userfaultfd` with
  asynchronous write protection, `PAGEMAP_SCAN`), so textures are no longer read again for every picture.
- SPU programs that start get the region tables of one that ended, instead of filling 1 MB of new ones. Looking for a region no
  longer copies the lists that only the compiler needs.
- `MECH_PROFILE` on Linux names the generated code for `perf`.

**Found.**
- The first mission starts and runs. The pictures of both views look right.
- SPU threads use about three quarters of the processor time, four of them at nearly 90 % each. No single place stands out: about
  half is translated code in many regions of at most 2 % each; the rest is native loops, copies, and going from region to region.
- The Deck is at its limit of 15 W. The graphics chip reported 200 MHz most of the time, of 1,600 possible.
- With an empty cache the program starts too slowly for the script that presses the buttons, and two runs measured a menu at 240
  pictures per second. Runs now start with a filled cache and only count if pixel counts show that the mission was drawn.

**Measured** on the Deck, charging, without a window, `MECH_RATE=60` and the limit lifted for the measurement, 8 and 4 seconds:

| Version | Start of the mission | Turned away |
|---|---|---|
| first Linux program | 36.4 ms | 18.8 ms |
| with known pages | 36.4, 36.0 ms | 18.6, 18.3 ms |
| with kept tables as well | 34.6, 33.6 ms | 17.7, 17.7 ms |
| the same without native loops | 52.6 ms | 27.4 ms |

A run in full screen took 40.2 and 19.2 ms with `perf` watching; runs without a window took 38.5 to 38.7 and 18.3 to 18.6 ms with
it. Known pages save the drawing thread about 2 ms, but it waits for the SPUs anyway. One run on the development computer
with the last version took 11.8 and 5.5 ms.

**Compared.** 7,982 kept states against the interpreter with the last version: no differences. `MECH_SPU_CHECK=1` was not run
again.

**Not tried.** Playing by hand on the Deck, its controls and sound, battery, Gaming Mode, and anything after the first seconds of
the mission.

## 2026-12-24, late: the start of the mission

The view at the start draws about 2,350 objects, the one after turning away 980. On the Deck the SPU threads limit both; on the
development computer it is the drawing thread.

**Did, for the SPUs.**
- `spu/code.rs`: translated regions now lie side by side in blocks of 8 MB instead of in pages of their own. On the Deck this
  took away 66 % of the misses in the table of instruction pages.
- What is needed to see that a region still fits is now in one cache line for 83 % of the entries, and two for the rest. Before,
  regions that touch many places always went the slow way; that was a quarter of all entries.
- With `MECH_RATE`, the game gets six SPUs for its jobs from eight processors on, not only from twelve.
- Four more loops in `spu/native.rs`, twelve now: compressed positions (`widen`), numbers of vertices from single bits (`number`),
  triangles from two bits each (`connect`), and the mixing of eight sound channels into eight (`mix`).

**Did, for drawing.**
- `mirror.rs`: the graphics chip has its own copy of the guest's local memory for vertices, and gets blocks of 64 KB with written
  pages again. Before, every draw copied its vertices: 23 MB for a picture, 13 MB of them more than once, and of the 10.1 MB
  that were different 10.0 MB were the same as in the picture before.
- Lists and strips of triangles are drawn with the program's own 16-bit numbers. The game always has a number set that starts a
  strip anew, and the short way for lists had been meant for draws without one, so it was never taken.
- Shaders and pipelines are looked up with one hash each instead of two, over fewer pieces. The times that `MECH_STATS` prints
  come from the processor's clock; asking the system took 8 % of the drawing thread on the Deck.

**Found.**
- Counting the instructions of the kept states, weighted by how often each region ran: before `mix`, 90 % were in loops that have
  a native version. Half of the rest was the sound loop alone. No other single loop is above 5 % of the rest.
- A first random test of the index loops reported 500 differences, also without the native versions: the states let the program
  run on behind the loop into code that never belonged to it. The states now end behind the loop.
- One of 925 random states of the older loops differs, with and without native loops, also in earlier versions: there the program
  writes over its own code while it runs, which a translated region only notices when it is entered again. See the limitations.
- The development computer is not a quiet place to measure: the same program took 11.9, 12.0 and 14.2 ms, another one 13.8 and
  11.6 ms. Differences below a fifth need several runs there. The Deck repeats to within about 1 ms.

Ticks of a region on the development computer, before and after: 0ef88 3,747 and 964; 0e5f0 6,393 and 3,074; 04560 68,992 and
6,026.

**Measured**, in milliseconds for a picture with `MECH_RATE=60`, not held back by the screen. "Before" is commit `1379a24`.

| | start | turned away |
|---|---|---|
| Deck, before | 33.6 to 34.6 | 17.7 |
| Deck, regions side by side, one cache line | 31.3 | 16.3 |
| Deck, and the four loops (with `MECH_PROFILE`) | 30.7 | 15.4 |
| Deck, and clock, numbers, hashes | 30.1 | 15.6 |
| Deck, and the mirror | 29.7 | 15.2 |
| Deck, and six SPUs for jobs (two runs) | 26.8, 26.9 | 13.3, 13.1 |
| Deck, the same in full screen | 27.2 | 13.2 |
| Development computer, the same (two runs) | 11.6, 10.9 | 5.4, 4.9 |

The steps in between are single runs. That is 37 and 76 pictures a second on the Deck, from 29 and 56. The step to 60 at the
start is still far: 16.7 ms.

**Tried and taken back: longer regions.** A third of the entries into regions end after fewer than 20 instructions. With the
interpreter running ahead to choose what gets into a region, and conditional returns kept inside, an entry ran 3,100
instructions on average instead of 1,535 and only 17 % were short. In the replay of kept states that looked better. In the game
it was worse, on the Deck with the same number of draws: 29.2 and 15.2 ms, or 28.8 and 14.5 ms with at most 600 instructions
in a region instead of 1,200, against 27.0 and 13.4 ms without the change on the same way through the menus (one run each). On
the development computer 11.2 to 14.4 and 6.0 to 6.1 ms, and a slower start on the Deck (47 pictures after five seconds, not
81). So the replay cannot decide about the shape of regions; why the game gets slower was not looked into.

**Compared.** 7,982 states kept from the game and 5,258 random ones give the same as the interpreter. A live comparison in the
running game (`MECH_SPU_CHECK=1`) found nothing in 1,715 pictures of the menus; it is too slow to have reached the mission.

**Not tried.** Playing by hand, missions after the first, Gaming Mode and the battery.

## 2026-12-24, night: what is left in the geometry jobs

Timed inside the kept states of the mission (five states each): 90 % of the skinning job, 96 % of the culling and 92 % of the
projection are spent in the native loops. The translator can win nothing more there.

58 % of the skinning job turns normals and makes them one long. Followed through 1,210 states until the job ends: no command
sends them anywhere, and the jobs hand on only indices. They are still worked out here. Later loops that read past the end of
their own data do read some of them, so leaving them out would change what registers and memory hold, and jobs of other missions
may use them.

## 2026-12-24, night: beyond the first mission

Played with scripted buttons, one step at a time, looking at a picture after each. New ground, all of it working as far as the
pictures show: driving, shooting and the menu in the tutorial mission, leaving it, creating a team, the world menu, loading that
save again, the prologue movie, the briefing and the first story mission with its opening scene, killing enemies there, losing,
the mission report, assembly, paint, AC data, shop, and the AC test on a third map. The sound was not listened to.

**Did.**
- A keyboard over the picture for text entry (`hle/osk.rs`, `mech-video/src/panel.rs`), which the controller moves on. Before,
  the text was only in the window's title and only the host's keyboard could type, so a player with a controller was stuck at
  the first name. The game sees no buttons while it is open, and a button that is still down when it closes only once it was
  let go. A key of the host's keyboard that was let go during text entry no longer counts as down afterwards.
- When a movie's sound came too late, silence went in its place and all that followed stayed late. What comes too late is now left
  out. How much it was is printed when the movie ends.
- The note about a target that is read as another texture format came also when the memory had been given to a texture since,
  which is fine. It now only comes when what was drawn is still there.

**Open.** No mission was won. "Texture format 0x90" is a depth buffer that is read where nothing was drawn; it reads as nothing.

## 2026-12-24: a launcher

`crates/mech-launcher` makes `MechanizedRecomp`, one program with a window for files and settings, `--play` and `--prepare`. The
game runs as a process of its own. The window stays until the game has one, because compiling takes 5 to 10 seconds, and comes
back with the reason if the game stops badly.

It looks like the game's menus, but is drawn by itself. The picture and the logo come from the disc image. The two halves of the
sight are gauges for the frame rate and the volume. Select and Start, held for a moment, now ask whether to leave the game.

**Tried on Windows.** First opening without files, wrong files, keys, starting the game, leaving it, the game's process killed,
and a window of 1280x800. Mouse clicks only in a test. **Not tried.** A real controller in the launcher, the file dialogs, the
launcher on Linux (its code passes clippy for it), and RecompLauncher itself; `recomplauncher.json` passes its schema.

## 2026-12-24: compiled code is kept, and nobody waits for new code

**Did.**
- The compiled PPU program and all SPU regions go to the cache folder and are used at the next start (`stored.rs`, `spu/made.rs`).
  The key is a digest of this program and of what the code was made from. Host addresses in SPU code are names that are filled in
  when it is loaded, because the host's libraries lie elsewhere in each run.
- SPU regions that are new are made by threads of their own, and the interpreter runs the program until they are there
  (`spu/queue.rs`). Before, the SPU stood still, and mostly the picture with it. `MECH_SPU_WAIT=1` does that again.
- Test tools: the control file can find numbers in memory (`find`) and hold them (`hold`).

**Measured** (i7-14650HX, other work on the same computer, one run each). A script went the same way from the start to the first enemies of
the first mission, 240 seconds, at 30 pictures per second. A picture is slow if it took much longer than its neighbours.

| | slow pictures | over 100 ms | longest | all together |
|---|---|---|---|---|
| no SPU code kept, SPUs wait | 29 | 12 | 2,415 ms | 8.7 s |
| kept, SPUs wait for what is new | 18 | 2 | 290 ms | 1.4 s |
| no SPU code kept, made in the background | 9 | 0 | 100 ms | 0.59 s |
| kept, and the rest made in the background | 6 | 0 | 65 ms | 0.33 s |

The script saves pictures on the way, and each costs one slow picture of 50 to 60 ms. In the last two runs no other was slow inside the
mission. Start of the second mission, whose SPU code was not known: about a hundred regions made on the way, 184 ms at the longest while it loads.
What is slow there now are new graphics pipelines, which the drawing thread makes itself (50 to 60 ms each time).

Graphics pipelines were known in all four runs of the table. Without a limit the pictures came 169 times a second after the pause at the
start of the first mission, and 152 times after turning. The PPU program is ready after 0.22 to 0.27 s instead of 10 to 14 s. 9,618 kept SPU
states gave the same results as the interpreter with the code that can be moved, and it is as fast as before.

**A bug of the first version.** After 91 seconds an SPU ran into data, twice at the same place. A region that no longer fits memory
was marked as looked at, which did no harm as long as another one took its place at once. While the interpreter filled in, it stayed, and passed
for good at the next visit. The new test `replaced_code_is_forgotten_during_the_wait` failed before the correction.

**The first mission is won**, but not by playing: the script held the armour in memory. What follows works: the closing scene, the
report, saving, the news and three new areas. The second mission starts. **Open.** The picture was black for some 16 seconds between the closing
scene and the report. The trophy for all trophies is not given.

**The game stopped by itself after a lost mission**, in two of nine runs, with a message of its sound library: no room for 29,432 bytes. After
a defeat it asks for the sounds of the menus (1.3 MB) and frees those of the mission one picture later. Sound memory is 10 MB of the
graphics chip's, of which 1.1 MB are free in the second mission, so it only works if the disk takes longer than a picture. Reads already
took as long as from a disk with 50 MB per second, which is 26 ms here. The first read after a rest of 100 ms now takes 40 ms more. With a
disk made ten times faster (`MECH_DISK=500`) the same way stopped without the 40 ms and
reached the report with them, one run each. The same stop was seen on 2026-12-23 without any limit for the disk.

## 2026-12-24, evening: photos, saves, and the end of a mission

**The black picture before the report is the game's.** The first mission was won again by a script, with armour held in memory as before, and
a picture taken every two seconds. After the last scene the screen is black for about 2 seconds, shows "MISSION COMPLETE", and is black again
for about 4 while the report loads. The earlier run had only looked at the two black moments.

**Did.**
- The trophy for having all others is awarded. Which ones it needs is read from the list on the disc (`hle/trophy.rs`).
- Saves can be chosen from a list, written over after a question, and deleted (`hle/choose.rs`, `hle/save.rs`). Before, the four functions
  for that stopped the program. A save is only deleted after a question whose first answer is no.
- PNG pictures are written and read (`hle/picture.rs`). Taking a photo in the workshop had stopped the program.

**Photos were black at first.** The file was fine, but the game reads the picture from the graphics chip's local memory, where nothing of what the
host draws arrives. Copying every target there would be far too much. Now the copy is made when the game's graphics library locks a texture
(`look.rs`): an instruction without effect in that function becomes a call into the runtime. The first try missed locks of a whole texture,
which leave the function another way. The USA version has the function twice. There were 85 such locks in the 151 seconds up to the photo.
Seen in the game afterwards: the photo in the list, in full size, and removed again.

**Open.** The lists for choosing and deleting saves passed their tests but have not been seen in the game: "Remove" in the screenshots changes the
game's own file instead. The JPEG encoder is still missing. The menus have no sound except for the buttons; whether the console plays
something there has not been compared. Times on the screen are UTC. (Both corrected the same night, see below.)

## 2026-12-24, night: trophies for RecompLauncher, and new shaders without the long waits

**Trophies.** RecompLauncher takes the trophies of PS3 games. It names a pipe in `RL_SESSION`; `launcher.rs` sends the list of trophies
from the disc, those the player has, new ones as they are won, and that a save was loaded, as
[its description](https://github.com/elripalda/RecompAchievements/blob/main/docs/SPEC.md) asks. This is our own code: its library is not used, and
its license allows that. The platinum trophy is left out, as the description says. When the test tool holds a number in memory,
the launcher is told that the session does not count against others. Tried in the game with a script that plays the launcher and cuts the
connection once: the list came, the connection came back after 2.4 seconds, and trophy 18, won by taking a photo, arrived.

**New pipelines.** The drawing thread made each one itself, one after the other, and one picture can bring 34. Now up to eight threads make them
while drawing goes on. A draw whose pipeline is not ready keeps its place in a command buffer of its own, which gets the pipeline just before
the frame is handed over (`late.rs`). So no picture lacks anything, but it waits only for the slowest pipeline and not for the sum.

**Smaller shaders.** The console's registers can be read as one whole or as two halves. The translation kept both up to date after every
instruction, which in the largest program (1,547 instructions) made 2,986 conversions. It now converts only when the other name is read, or
where branches meet. All 65 fragment programs of this way that write colours were drawn with the old and the new translation, on random inputs,
and compared. Three explanations for the pixels that differed turned out wrong (rounding, joined multiplications, divisions). The real one was an error
of the old translation: writing one half also sent the neighbouring component through two short numbers and back, which changes some
values. With only that corrected in the old version, all 65 gave the same pixels.

First run with nothing kept, up to the photo in the workshop, one run each (development computer, RTX 5070 Laptop; other threads make SPU code at
the same time):

| | pictures over 50 ms | longest | the one with 34 pipelines | all slow pictures together |
|---|---|---|---|---|
| one pipeline after the other | 17 | 1,414 ms | 1,255 ms | 4.5 s |
| side by side | 14 | 969 ms | 258 ms | 2.5 s |
| and smaller shaders | 14 | 748 ms | 239 ms | 2.1 s |

In the test alone, the largest program takes 58 ms to translate and 286 ms in the driver, before 218 and 528. In the game its picture still takes
twice that; why is not known. Later runs have the pipelines before they need them.

**The menus had no music, and that was an error here.** RPCS3 plays music from the title on; here were only the buttons. The game asks the system
every so often whether the player listens to music of their own, and is silent if so. It looks at the first byte of the answer, where 0 means
yes; `cellSysutilGetBgmPlaybackStatus` put its number in the fourth. Now the title, the world menu and the workshop have their music, and its
loudness over time follows the recording from RPCS3 (12 seconds of the workshop, correlation 0.93).

**Loud moments crackled.** Joining the program's channels in two gave values above the limit, which were cut off: up to 1.8 % of the values in a
second of the first mission. Everything is now 3 dB quieter, about the level of RPCS3, and a limiter turns down what is still
too loud (`sound.rs`).

The same fight played in RPCS3 is as loud: its mix reaches 1.8 times the limit there, and about -10 dB over a second, ours -12 dB now. So the
loudness is the game's own, and only the cutting off was ours.

**Local time.** The clock follows the time zone of the host. Until now the console was set to UTC.

## 2026-12-25: parts of the SPU programs done natively, and objects that flickered

The aim is 90 pictures a second on a Steam Deck with an OLED screen, with some room above. The Deck was not at hand. All times here are from the
development computer with the game kept on its eight small cores. Earlier the Deck took about 1.4 times as long as that at the start of the
first mission, so 11.1 ms there would be about 7.7 ms here. That is an estimate, not a result.

**Places.** Some addresses in the game's SPU programs are known to the last instruction (`mech-spu/src/place.rs`): the instructions around them are
compared by a hash. When a program gets there, the runtime can do a part of its work and let it go on behind that. If the hash does not fit,
nothing is taken over. There are four, in `spu/unit/`:
- `commands.rs`: the loop of the graphics program that reads the game's commands. Runs of simple commands are done at once.
- `geometry.rs`, two in the job that sorts out triangles: the host's chip does not need that. Objects that are outside as a whole are left out, and
  the unpacked indices of all others are kept in the graphics chip's memory and not made again for every picture.
- `geometry.rs`, one in the graphics program: when the result of a job is known already, it is written directly and the job is not handed out.

`MECH_SPU_PLACES=check` runs the program's own code beside them. In the first mission: 180,000 geometry jobs
without a difference. Of 2.5 million results written ahead, 694 are reported: most likely jobs that the interpreter did itself
while their code was being made; it does not stop at places.

That was also behind an error. A list of indices could be kept from such a job, which had left out triangles, and the object then missed them
until the end. In one run nine small objects were like that. A list is now only kept if the job was told to leave nothing out.

**Tried and dropped:** the loop that compares the 16 texture units of a draw with those of the last one, and writes what differs. By hand it wrote the same
10 million words as the program, but was no faster than the translated code: 10.95 ms with it and 10.77 without, taking turns in one run.

**Drawing.** Commands for Vulkan are written by a thread of their own (`record.rs`), vertex constants are copied in two parts because nearly all changes are in the
first 64, and vertex programs and constants that come again unchanged are noticed by comparing them as a block.

**Far objects flickered**, in 13 of 90 pictures, also in earlier versions. The game draws a box around an object, counts its pixels, and draws the object only if there
are some. The reports for that come from a ring of about 950 places. Our counts arrive a picture later, and until then the place held the
count of another object. Now it gets a guess from a box at nearly the same place in the last pictures (`count.rs`). 0 of 176 pictures were wrong in two runs.

| on the small cores | before | now |
|---|---|---|
| start of the first mission | 19.3 ms | 10.2 to 11.3 ms |
| turned away | 8.4 ms | 5.4 to 5.8 ms |

Separate runs differ by a tenth, depending on what else the computer does. For comparisons the control file has `turns <rounds> <seconds> [record]`, which
switches the native parts (or the recording thread) off and on during one run; `native 0|1` and `record 0|1` do it by hand. The start is
still limited by the one SPU that runs the graphics program.

### Later that day: only one SPU counts, and code that writes less

**What holds the start back** was found out by slowing threads on purpose. One millisecond more per picture for the SPU with the graphics program
makes the picture one millisecond longer (10.64 to 11.64 ms). The same for the thread that draws changes nothing (10.22 and 10.20). So at that view all work
on drawing is in vain for now.

**Vertex inputs** (`spu/unit/inputs.rs`, a fifth place). For each draw the graphics program goes through the 16 inputs of the vertex programs and writes commands for what changed.
That is a loop with eight ways through it, and the translated code left its region about three times per draw. With `MECH_SPU_PLACES=check`,
more than 300,000 draws had no difference in the whole local store.

**Translated SPU code kept values too long.** What a program writes to its registers went back to memory only where paths meet or the region ends. With 128 registers on a
host with 16, nearly all of it went to the stack in between, came back from there, and was then written to its place; and each way out of a region had code to
write up to 60 registers. About 70 % of the instructions in the busiest regions only moved values. Now a value is written as soon as it is certain that
all ways on need it, and what nothing near reads is loaded again later. Loops stay as they were: there it was slower.

States from the running mission (3,789 of them, from all programs) replayed outside of the game all give what the interpreter gives. The code of the busiest regions is
about a third smaller.

Start of the first mission on the small cores, median time per picture, versions taking turns, two runs each:

| | first | second |
|---|---|---|
| last commit | 10.53 ms | 9.76 ms |
| with the vertex inputs, before the change to the translator | 8.50 ms | 8.55 ms |
| with both | 6.91 ms | 7.88 ms |

The middle row is from a separate series, where the same code with both had 6.91 and 7.88 ms too. The aim of 7.7 ms is reached in some runs and just missed in others, and
only a run on the Deck can tell what it is worth there.

Of 90 pictures none misses an object. The check reported one, which was drifting dust that lowered the contrast.

**Tried and dropped:**
- fetching the next region's entry, the data of the next object or the next lines of the output into the cache ahead of time. The first made no difference (8.94 and 8.94 ms), the others were
  slower (7.0 and 7.8 ms without, 8.3 and 8.3 with);
- one large region for the function that prepares a draw, instead of leaving it for each function it calls: 10.34 and 10.30 ms.

The reports of `MECH_SPU_PLACES=check` about results written ahead (568 and 812 in two runs) all come from the first two seconds of the mission, while code is being
made. None of the 1.2 to 1.7 million after that differs.

`turns` now prints the median and the quartiles of the time per picture.

## 2026-12-25, afternoon: through the story by script, and Vulkan's own checks

**A tour.** A script now opens every mission the map marks as new, takes pictures of the briefing, the start and some seconds of moving and
shooting, and then ends the mission as won, with the event that a debugging command of the game itself sends. Report, rewards, unlocked
missions and saves are the game's own. So this shows that missions load, draw, run and end; it does not show that they can be played through.
All of it ran with `MECH_RATE=60`. Over twenty missions of the first five chapters went by like this, and what could be seen of them looks right.

**The game stopped after one mission,** with the message of its sound library that there is no memory left. This had been seen before after a lost mission, and
was made unlikely by a disk as slow as the console's. The game keeps 10 MB of the graphics chip's memory for sounds, and those of the menus
come while those of the mission are still there, or the other way round. A first try gave them the two megabytes that the console has left. To provoke
the stop, the disk was made ten times faster (`MECH_DISK=500`) for a route of five missions. With 10 MB the game stopped at the fifth, and with 12 MB
already at the fourth, by the same message. So 12 were not enough. Now it is 18 MB, six of which no console has (`room.rs`). The same route
then went through, and at its fullest the memory held 12.2 MB.

**Vulkan's validation layers** were run on this renderer for the first time (`MECH_VALIDATE`), through the menus and the tour. They found two things:
- A draw that reads the depth it is also drawn over got the image itself instead of a copy, if it was the first one of its pass, or if copying for another
  texture had ended the pass. The image was then in the wrong state while it was read, which a driver may answer with anything, a lost device
  included. Whether that was the cause of the one lost device cannot be told. Now the targets of a draw are known before its textures are looked up.
- Programs without any output, for shadow maps, had one that did nothing and was declared in a way Vulkan does not allow. It is gone.
Nothing has been reported since, also not with the checks of synchronization, in the menus and two missions with everything below.

**Copies of depth.** Smoke and dust compare themselves with what is behind them, so they read the depth they are drawn over, and need a copy of it. Every such
draw made a new one, up to 97 in a picture, although none of them changes depth. The copy now stays until something writes depth. In a paused mission
with smoke that is 5 copies instead of 62 for each picture. The pause menu's noise moves by itself; all other points (766,720 of 921,600) are equal both ways, though
the pause darkens them. The time is the same on the development computer, 5.00 and 4.95 ms, and 5.54 and 5.50 ms on its small cores: neither limits
drawing. It may help a small graphics chip; that has to be seen on one.

The layers froze at first: the build of them that was tried has a fault in its locks. Another build works. Vulkan ignores such
layers for programs with an administrator's rights.

**Depth that nothing has drawn** (texture format 0x90) is now read from memory, and can be compared with like other shadow maps. The game asks for it once, for
the first picture after the menus appear; until now it got an empty texture there.

**An icon** for the programs and their windows, drawn by a few lines of code (`icon.rs`).

## 2026-12-25, evening: other sizes and shapes of the picture, and the Steam Deck again

**Resolution.** The game's targets can have any size now, from 480x360 to 7680x4320, and shadow maps too (`scale.rs`). Sizes were changed while the game ran, in the
world menu and in a test fight of a UNAC, from 854x480 to 3840x2160. The size of shadow maps is a setting of its own, and so is the texture filter.

**21:9, 32:9 and 16:10.** One function of the game sets up all cameras. It now gets the shape of the user's picture (`aspect.rs`), so the view is wider and nothing at the
sides is left out. For 16:10 it opens the view up and down instead. Flat things were stretched then. They are drawn into the middle, with these exceptions, each found by looking:
- Areas and patterns that touch an edge go on to the real edge. Some begin one pixel too late, which counts as touching.
- Movies keep their shape. They are told apart by the order of their colour channels.
- A machine in a frame of the workshop has a viewport of its own, which moves with the frame.
- Lines of the pause menu that the game keeps outside of the picture stay outside.

Frames around enemies follow the world but are drawn flat. Their place was found by looking for the numbers of one frame in memory: a function that turns a place in the
world into one in the picture. It is told that the picture is larger than the middle.

**A workshop that loaded forever.** On the Deck, choosing a UNAC got stuck in five of six tries, at a thread that waited for an SPU's message. The runtime looked for a free port and
then took it, without a lock over both. A log showed port 22 given to two queues within 1.7 microseconds; the first one never got its message. This could happen on
any computer. The search and the taking are one step now, and three of three tries went through to the fight.

Vulkan's validation layer had nothing to say about a test fight that went through 3440x1440, 5120x1440, 1280x800, 3840x2160 and 854x480 with shadows of 50, 200 and 300 %.

**Speed on the Steam Deck** (power limit 15 W, full screen, 5 seconds each, nothing but the desktop and Steam beside it):

| Start of the first mission | ms | Pictures/s |
|---|---|---|
| 854x480 | 9.9 | 101 |
| 1280x720 | 10.0 | 100 |
| 1280x800 | 10.7 | 94 |
| 1920x1080 | 11.1 | 90 |
| 1280x800, shadows 50 % | 10.8 | 93 |
| 1280x800, shadows 200 % | 10.8 | 93 |

On 2026-12-24 the same view took 26.8 ms. In a UNAC's test fight at 1280x800 it was 13.9, 13.7 and 13.5 ms in three runs (72 to 74 pictures/s), and 16.4 ms (61/s) in
one stretch at 854x480. The resolution hardly matters: the drawing thread waits for the game for 5 of those 14 ms, so the game's own work sets the limit in fights. 90 there needs 11.1 ms.

## 2026-12-25, night: controller, Steam, vibration

**The launcher with a controller.** Everything in it can be reached, with a file browser of its own because the system's dialogs do not know controllers. Tried on the
Deck with a virtual Xbox controller, up to buttons in the game.

**Add to Steam** (`steam.rs`), see the README. Not pressed with a real Steam yet.

**The screen went dark** on the Deck while the game ran, because nothing told the system that somebody was playing. The game does now (`awake.rs`). The Deck's speeds
in this journal up to here were measured without a look at whether its screen was on. With the screen on, a UNAC's test fight held 58.7 pictures/s at a limit of 60.

**Vibration** (`rumble.rs`). `cellPadSetActDirect` did nothing and reported success. The game calls it for every picture. It asked for vibration when its slider was moved
and when enemies hit the machine, in steps from 42 to 178 and back, but not for shots, jumps or walls in the AC test.

`gilrs` only lets controllers vibrate that also know sine, square and triangle waves. Steam's virtual controller, the one games see on a Deck, only knows plain motors, so
nothing would have been felt there. On Linux the runtime now speaks to the device itself. Three requests through a control file (light, half heavy, both) arrived at a
virtual controller's motors as 0/65535, 32896/0 and 65535/65535.

**A look for faults**, after the fourteenth commit. Found and corrected:
- **No sound without `flashMP3.pic`.** The game gives up all sound when this firmware file is missing, and the launcher neither asked for it nor said anything. The folder
  made for the launcher on the Deck lacked it, so every run through the launcher there was silent, also the fight at 58.7 pictures/s above. Now the launcher wants the file.
- **A black border on Wayland.** Vulkan does not know a window's size there, and the runtime took 1280x720 for every window. On the Deck's desktop the full-screen picture
  was 1152x720 instead of 1280x800. The window tells its size now; a picture of the screen is filled from edge to edge.
- Two controllers: any noise from one let go the buttons held on the other.
- Without any sound output at the start, or after losing the last one, sound never came back. The runtime looks for one every two seconds now. Tried on the Deck by giving ALSA
  an empty configuration first.
- After a long stop of the process, missed sound was played in a rush. Two sound threads could run if a program ended and started sound at once.
- Two games with one data folder would write the same saves. The second one is refused.
- Keys held while the window lost the focus stayed down. The list of trophies could be left half written.

No fault found in: a window that is minimised or gets odd sizes, damaged cache files and settings, an installation stopped at 300 MB and started again, a process stopped for 12 seconds.

**The pace at a limit**, after the fifteenth commit. Pictures that came late moved the plan for all later ones, so a limit of 90 cost speed whenever pictures took now a little more and
now a little less than 11.1 ms. A late picture is made up for now, up to one picture. Start of the first mission on the Deck, full screen, screen on, turned to the right, 4 seconds each,
limit 90 and no limit taking turns three times in one run:

| | Limit 90 | No limit |
|---|---|---|
| Before, one run | 85.2 | 88.8 |
| After, first run | 86.7 | 87.3 |
| After, second run | 88.8 | 93.9 |
| After, third run, through the launcher's program | 85.8 | 84.5 |

These are means in pictures/s. Runs differ among themselves by about as much as was gained. Not measured in a fight.

Tried without gain: missions that wait for no vertical blank at all instead of one of 120 per second. With warm caches it was 60.8 and 76.0 pictures/s against 59.5 and 77.5, so it was
taken out again. Three times as many blanks also made the menus too fast (73.5 instead of 60 pictures/s in the world menu). A first comparison had shown a large gain for it, but only
because the older version had to compile its SPU code during the measurement.

After the computer slept, or the process was stopped, the program got all vertical blanks of that time at once. It starts anew now. The user has since put
the Deck to sleep during the game, and it went on.

**What the user found on the Deck**, playing the first mission.

- *The sun flickered.* The game draws a box where the sun is, reads how many pixels of it were seen, and makes the glare as large as that says. It reads the number before the graphics
  chip is done, and got 65536 meanwhile instead of about 3600: a huge glare, and the right one whenever the number was there in time. It now gets the last known number of the same
  box. Among 80 pictures taken quickly, 2 and 13 differed before; none of about 600 does now, standing still and turning. RPCS3 shows the small sun with a faint ring too.
- *The language* could not be chosen. It is a setting of the launcher now. The American disc has English, French and Spanish.
- *The keyboard* for names was slow to use with a controller. It has a button for each frequent key now, holds repeat, and the letters are where the language has them.
- *Leaving the game* took a combination that nobody could know of. It is shown at the start, and asks before it ends the game.
- *Pauses in the first minutes.* After an update all SPU code was to be made again from the descriptions in the cache, but a fifth of it was thrown away: a region ends where the host's
  own code begins, and that was not there to be seen, so the new region went on into empty memory and was not the same. It was compiled during the mission instead. In the first
  mission after an update 283 regions are compiled during the game now, 1017 before. What was not made yet when the game was left is not forgotten any more either.
- *The Deck's file indexer takes part of the processor.* The first start of a new build stayed at 82 pictures/s where later ones hold 90, with the same code. During one such run KDE's
  `baloo_file` was working, and not during a fast one. Its index on that Deck has 10 GB, and any change of a file nearby costs it 25 to 90 % of a core for about ten seconds. Files in a
  hidden folder cost it nothing (0 in the same test), so the cache is in `.cache` now; an older `cache` is taken over. That this alone brings the first start to 90 is not shown: two
  attempts were spoilt, one by files copied right before it, one by another program on the Deck.
- Hidden objects were often drawn because the last answer about them was already forgotten. Answers are kept for 12 pictures instead of 6: 5 % and 2 % fewer draws in two views.

## 2026-12-26, evening: the European version, and fewer stores between functions

**The European version** starts from its own disc: installed by the launcher, then played by a script in French through the menus, saves, the first mission, the workshop, a trophy and the
UNAC test fight. German, Italian and Spanish were seen in one message each. The user confirmed "Add to Steam" and gaming mode on the Deck.

**Where the time goes in a fight on the Deck.** Three threads are busy about 80 % of the time each: the one that reads the chip's commands, the game's `DrawThread`, and one SPU. The native code of
`DrawThread` was 44 bytes per guest instruction in its hottest function, twice the average. Two reasons:

- `mfcr`, which saves the 32 flags at the start of about a thousand functions, was made of about 250 instructions, one flag after the other. It is two loads and two `pmovmskb` now.
- Every comparison leaves four flags, and all of them were stored at each call and return, though hardly anybody reads them there.

**Which registers matter to others** is found for the whole program now (`needs.rs`): what each function and all it may call read before writing it, and what is read after it returned. Code shrinks from
161 to 138 MB. Nothing is taken for granted but one thing: a word with all flags that is saved on the stack is saved for the fields that have to be preserved. 108 of the 1,104 `mfcr`
do not save but look at one flag, and are followed bit by bit.

**Four mistakes on the way,** each found by a check and not by looking:

1. A register that was changed before a call and not stored there no longer counted as changed at the return, where a caller could want it. `mech check` showed 4 such functions among 15,864.
2. The benchmark said 1.8 times as fast: it had dropped 78 of 81 functions. The real number is 1.15.
3. A stricter rule was tried: after a call through a pointer only results and preserved registers count, as the conventions say. To see whether that holds, `MECH_SPOIL=1` writes nonsense to every register that is
   said to be of no use. The game stopped within a second: a system call that the runtime puts into the program itself (`look.rs`) reads a register that the program has no use for any more.
4. With that repaired it stopped in the fight. The game calls a method with two arguments (0x10a1fd4 in the European version), the method reads a third and uses it as an address. It works because the call
   before left an address there. So the rule of the conventions does not hold in this game, and the stricter version, 4 % less code, was given up.

`mech check` now always compares with that nonsense in place, and once more with all registers kept.

**Measured** on the Deck, screen on, 1280x800, no limit, both versions taking turns with their own warm caches. "Before" is the sixteenth commit.

| | Before | After |
|---|---|---|
| UNAC test fight, 8 fights of 15 s each, pictures/s | 63.9 (60.0 to 69.5) | 69.3 (64.6 to 77.3) |
| Start of the first mission, 3 runs each | 92.9 | 97.8 |
| Memory in the fight, resident | 1.11 to 1.23 GB | 0.96 to 0.99 GB |
| Silent blocks in the sound of a fight, 2 fights each | 53 and 58 | 0 and 0 |

Fights differ a lot among themselves: after three pairs the gain looked like 15 %, after eight it is 8 % (5.4 pictures/s, standard error 1.9). `mech bench` runs 15 % faster. 90 in fights is not reached.

**The sound broke up,** which the user heard while these tests ran. The game mixes seven blocks of 5 ms ahead. When it falls behind by all of them, the block that is read is still empty, and that was played: up to
eight blocks of silence in a row, over 50 times in a fight of 15 s. That was the version before; with the new code none was found in six fights. What is left are single gaps while something loads. For those a block that
is still empty is now waited for, up to 16 ms, as the device has 40 ms in store. `MECH_STATS` counts late blocks and gaps. With that, single late blocks were caught in both runs, but gaps remain in the first
seconds (4 in one run) and one was left later in the other, so it helps and does not cure.

**Tried without gain.** The thread that reads the chip's commands got a faster loop for stores and asks less often whether there is more; SPU programs that wait look at the clock without a system call and sleep
after 10 instead of 50 microseconds. In an earlier comparison of these alone, with fights taking turns, they made no difference beyond 1 % (60.3 and 60.2 pictures/s). They stay, as they do less work.
A second copy of the native code, 153 MB, stayed in memory for the whole game and is freed now.

## 2026-12-27: profiles, reports about problems, and a repository for others

**Profiles** are the console's own idea: users, each with a numbered folder in `dev_hdd0/home` and a file `localusername`. The game is always told about user 1, and
`vfs.rs` gives it the folder of the one who was chosen. So saves from before there were profiles are those of the first one, and nothing had to be moved.

**Saves go out and in as a zip** with `saves/<folder>/<file>`. What comes in is from strangers, so only names that a save of this game can have are taken, sizes are
counted while unpacking instead of believed, and it always gets a new profile. `every_kind_has_a_form` and `takes_nothing_else_from_a_zip` hold the two ends together.

**A report** has the logs of three starts, the settings, facts about the computer, and the saves if the player wants. Folders of the user are replaced in all of it. The
picture album and the records of fights are left out, because no progress is in them.

**Found on the way.** Opening a shorter page stopped the launcher: rows were laid out before the key was handled and drawn after it. The tests had only called the
functions behind the keys. Now one draws each page while it changes.

**Branches** are as in the author's other project: `dev`, `beta`, `main`. Checks run on Windows and Linux without any file of the game. The workflows were checked with
actionlint 1.7, but have never run on GitHub, because the repository is not there yet.

## 2026-12-28: 0.1 diagnostics and the first street

**Method.** Steam Deck OLED, USA disc, RADV VANGOGH, 1280x800, headless. A private copy of the installation,
a new copy of the same post-setup save on each run, no writes to the original saves. Use the command file generated
by `python tools/street.py run1` with the variables in [Architecture](../ARCHITECTURE.md#investigating-slow-pictures).
The 20 ms threshold catches a 25 ms picture. The log reads thread CPU clocks at flips. No compiler or guest ABI
changes. Repeated the route with the same executable and its populated cache. This is a cache comparison, with
no performance claim between revisions. The second start took 2,013 SPU regions from disk.

**What did not work.** The first input sequence stayed on the help panels. A second sequence moved,
jumped and paused but did not establish combat. Both were discarded as fight benchmarks. Short L1 presses,
shooting with L2 and R2, clearing prompts and turning led to a visible hit on a helicopter on the longer route.
The game handled damage and progression. The scripts quit after about 237 seconds, without finishing a mission.
Later screenshots show different positions and some help panels. Do not average all 22 intervals as a fight.

| Same route, same build | Empty cache | Next start |
|---|---:|---:|
| Longest picture from 90 to 104 s, entering the street | 1,290.20 ms | 61.31 ms |
| Slow pictures with a new SPU region, shader or pipeline in that window | 90 of 112 | 5 of 39 |
| First movement, interval 0, pictures/s | 75.7 | 83.8 |
| Intervals 9, 10 and 11 around the first enemy, pictures/s | 74.6, 85.3, 83.6 | 82.6, 90.6, 85.7 |
| Pictures of at least 25 ms across those three intervals | 6 | 1 |
| Pictures of at least 25 ms in all 22 scripted segments, excluding gaps for screenshots | 18 | 8 |

**Reading the trace.** At 97.01 s in the first run, 168 SPU regions, 56 shaders, 38 pipelines and 231 textures
were made during the 1,290 ms picture. The command reader waited 981 ms. Completing delayed draws, including pipeline waits,
took only 4.2 ms. CPU and build times overlap. At the second visit none of the eight 25 ms outliers in the
marked segments coincided with shader, pipeline or SPU compilation. One at 171.32 s took 39.55 ms including
22.4 ms in commands. Another at 202.33 s took 35.65 ms with 23.4 ms idle. There was no sustained 40 fps
section here. A full-screen run at the player's location, cap and refresh rate is still needed. The headless
route changes the guest refresh to 240 and does not exercise presentation.

**Sound.** Scanned both 48 kHz stereo WAVs in aligned blocks of 256 frames. No completely silent block in
either street fight. Short silences around 85 s while loading, including 14 consecutive blocks on the first
run and 10 on the second. Headless output has no physical device buffer. This test cannot rule out underruns
on the speakers.

**First start.** Checked the 11 CPU flags requested by the compiler before loading even a cached program.
Vulkan checks the features and extensions requested at device creation before ranking adapters. Logs include
device and driver IDs and context at submission, fence waits and RSX failure. No new device loss observed.
The runtime used to report 32 GiB free even on a full disk. It now queries the data volume, bounds the signed
KB fields, and checks archive sizes against the disc before a game starts. It keeps partial files for recovery.
A Windows launcher run with a fresh data folder rejected a missing disc, a text file as a disc, absent and invalid
ELFs and the other region's ELF, accepted the matching European inputs, and rejected a synthetic interrupted
installation without changing its partial metadata. Zero available bytes were simulated in a unit test.
No real volume was filled.

**Release rehearsal.** Reviewed the local beta, checks and package workflows. Beta reads the workspace version,
increments a beta suffix from existing tags, runs checks and packaging for both systems, then creates a draft
and publishes it. Locally generated the beta notes and inspected the Windows zip and Linux tarball, including
the executable bit on Linux. Only the executable, launcher metadata and third-party notices were present.
Linux was cross-linked against the Deck sysroot here. The Ubuntu workflow, tag selection on the remote, uploads
and publication were not exercised. See the [0.1 checklist](beta-checklist.md) for missing imports and decisions.

**UNAC on Deck.** Used the USA post-setup UNAC save on the same isolated installation, with the mission cache
already populated. From the operation test, five consecutive three-second windows at rate 1000 and refresh 240.
The first fight still built some new effects. The second started with 2,329 SPU regions on disk. A separate
run used rate 60 and refresh 59.94 from the start of the fight. Screenshots before and after the intervals
showed combat on all three runs. An earlier attempt to test the cap after the uncapped windows reached the
end prompt and was discarded. No silent 256-frame block in the measured fights.

| 15 seconds per run | Pictures/s | Pictures at least 25 ms | Longest picture |
|---|---:|---:|---:|
| First uncapped fight | 69.7 | 11 | 104.64 ms |
| Second uncapped fight | 72.1 | 6 | 29.12 ms |
| Separate fight with cap at 60 | 59.9 | 1 | 27.48 ms |

The 104.64 ms outlier included two new pipelines and 90.5 ms completing delayed draws. In the second run all six
outliers included GPU fence waits of at least 2 ms. The 27.48 ms picture at 60 included 18.7 ms on a fence and
26.2 ms of SPU CPU time in parallel. Do not assign all that time to either the GPU or the SPU. Recommend 60 as
a starting cap. There is no evidence for sustained 90 in this fight, and a single capped run does not establish a
minimum. No eight-pair comparison or speedup claim.

After these Deck runs, separated the wait for an unresolved pipeline from recording delayed draws, added the
rate limiter's sleep, most recent PPU call and SPU names to slow lines, and labelled headless audio instead of
printing a maximum integer as the queue depth. Also checked swapchain usage and opaque presentation, made
file sync reach the host filesystem and rejected empty installation markers.

**European mission 03-1 on Windows.** The current renderer and launcher ran on an RTX 5070 Laptop.
The World Menu skipped its disabled Free Battle item on this offline save. Changed music volume from
80 to 79 in the Workshop, applied it and reopened Options, where 79 was still shown. The save operation
reported success. Launching the game again with that save was not tested here. Used scripted controller
inputs and screenshots to select 03-1, fight, retire through the mission menu, reach the report and select
Sortie Again. In the next sortie the enemy depleted armour without changes to game memory. The defeat
reached the report and Sortie Again returned to combat. The unattended process later reached the test
harness timeout. Defeat and retreat passed their screenshot checks. No win or full campaign was verified.

**Installation recovery, Windows and Deck.** Started the European game with an empty Windows data folder and
stopped it during the copy. The partial archive was 650,117,120 bytes and had no completion marker. The next
launch failed before startup and kept the partial archive as it was. Moved only the test installation directory
and retried. By 135 seconds after confirming the installation, both archives matched the sizes on disc
(5,519,660,202 and 290,304 bytes) and the completion marker existed. The offline startup screens appeared.
After a clean exit, the next launch reached the online notice directly. The Steam Deck refused to start a fresh
USA installation with 1,547,444,224 bytes free on a private temporary filesystem. It asked for 5,519,951,745
bytes for the two archives. This checks available space before the first copy. It does not simulate filling a volume
mid-write.

**Final checks.** Format, Windows and Linux-target Clippy with warnings denied, 150 Rust tests on Windows and
both release builds passed offline. The two log parser tests passed. The final Linux build started on the Deck
and logged named PPU calls, SPU workers and headless audio status. Performance figures above are from the
earlier instrumented build. The last smoke run covered startup.

## 2026-12-28: preparation for a PS5 build

The [PS5 port plan](ps5-port.md) targets a native homebrew title and uses RecompStore for installation
and Play. A separate PS5 setup app is the fallback if the store cannot supply all input files. Moved
the desktop input checks to `mech-disc::game_files` without changing their behavior. The Windows
launcher still accepts the European inputs and rejects the missing, invalid and wrong-region inputs.

Host memory commits now round to the host page size while the guest keeps its 4 KiB bookkeeping.
A regression test checks host alignment, adjacent guest pages, initial contents and the end of the
4 GiB range with a simulated 16 KiB host page. The SPU aliases and executable allocations still need
platform-specific implementations.

Clang compiled the synthetic CPU probe into a relocatable `x86_64-sie-ps5` object. The same source
ran through a Windows test library and reported that all 11 required features were available on this
PC. WSL is installed without a Linux distribution. The native SDK link, Vulkan sample, game and store
integration have not been run on PS5.

Format, Windows and Linux-target Clippy and 151 Rust tests on Windows passed. Rebuilt both desktop
archives and checked their contents and checksums locally. The complete release-set check reported
the missing PS5 ZIP. Its tests use synthetic ZIP contents. No PS5 release artifact was generated.

## 2026-12-28: frame-time overlay

Added an FPS overlay with Jura labels and angular digits. Both modes show the current FPS and the
worst completed frame interval over the last second. Detailed adds a time-based history graph,
average interval and draw count. It starts off by default. The launcher and the desktop RecompLauncher
manifest save the starting mode. F10 and Select + R3 cycle the modes during play.

The renderer uploads a small texture on updates and draws it in the top-left corner of the game
rectangle. The in-game dialog panel remains independent. Screenshots include the overlay separately
from the game image. Tests cover the one-second window, dimensions, settings and launcher controls.

A Windows session with the European disc reached the UNAC test fight on the RTX 5070 Laptop GPU.
Scripted Select + R3 cycled from Simple to Detailed at 1280x720 and from Detailed to Off at 3840x2160.
The saved screenshots confirmed each mode and the change in internal resolution. The detailed 720p
capture showed 60 FPS with a 32.2 ms maximum. The session recorded stereo at 48 kHz, and the audio
logs reported no gaps or increase in queue underruns during the fight and overlay changes.

Format, Windows and Linux-target Clippy, 154 Rust tests, five Python tests and both desktop builds
passed. Checked the rebuilt desktop archives and their SHA-256 manifest. The explicit Vulkan validation
layer could not load in the elevated Windows test. The next run used the regular Vulkan path.

WSL 2 setup failed with `HCS_E_HYPERV_NOT_INSTALLED`. Enabled the WSL 1 Windows feature with no
automatic restart and verified a local Ubuntu 24.04 archive against Canonical's published checksum.
Windows needs a restart before the WSL 1 import attempt. No test title or game binary ran on PS5.

Ubuntu archive SHA-256 `8251e27ffff381a4af5f41dcb94d867de3e0d9774a9241908ab34555d99315ea`.

## 2026-12-28, afternoon: a menu over the game, and an engine without a desktop

Codex worked on the entries above. Its changes were read and its tests repeated: 154 passed.

**Resolution while playing.** The engine could do it, but only a control file could ask. Now Select + L3 or F9 opens a panel for resolution, shadows and the FPS overlay (`menu.rs`). It offers
sizes of the shape that the game was started with, because the view of the world is made for that shape. The launcher's settings keep what was chosen when the menu closes, so a size that
stops the game is not kept. If the game asks for text or a save in the meantime, that comes first.

Tried by script in the UNAC fight of the European version: from 1280x720 to 3840x2160 with eight presses, on to 3200x1800 after that, and the pictures were saved in those sizes. The panel, the overlay
and the fight were right in them, and `settings.toml` held 3200x1800 at the end. The rates of this run (65 to 67 pictures/s in each size) say nothing about 4K: other programs were compiling on the PC, and the
renderer waited for the game most of the time.

**Without a desktop.** Window, controllers and sound output became the feature `desktop` of `mech-runtime`. The rest passes `cargo check` for `x86_64-unknown-freebsd`, after one flag that only Linux has.
What the PS5 allows was read in the guides of the tools for it, and is in the [plan](ps5-port.md). The most important answer: a title may run code that it makes itself.

## 2026-12-28, evening: the PS5's graphics driver, two titles, and the archives of 0.1

**Third run of the payload on the console:** all seven steps good, now also file sizes and numbers below the smallest usual one on a new thread.

**Driver and titles.** RADV was built from source, as an ordinary user of an Ubuntu below Windows. With it two titles link and are signed: a test (picture, controller, sound, end, and the steps of the
payload once more) and the game with its whole engine. Found on the way: the last link must keep the driver whole and still drop what Rust's library never uses, so the Rust part is sorted out in a link
of its own; optional functions of the driver need `--no-dynamic-linker`; stacks of threads must come from direct memory. **Neither title has run.** The thread code made 1,200 threads on Linux, three times without a fault.

**Archives.** Windows, Linux and PS5 pass `tools/check_release.py`. The program from the Windows archive ran for 45 seconds in a window at up to 60 pictures a second: no sound block late, no gap. The same build played the UNAC test
fight by script to its end, at 183 to 231 pictures a second on the development computer, without a window. The Linux one was only built this time.

**Absent functions.** Of those that are not for the network, the JPEG encoder is the only one with a known purpose that a player could reach. Nothing in the parts played so far calls it, so it stays a stop with a name.

## 2026-12-28, later: the whole game runs on a PS5

The user started the first title and then the whole game (PPSA99413, European version) on their console, firmware 14.00.
By their report picture, sound, rumble and controller work, and the tutorial at 3840x2160 is at 60 most of the time. The driver's own counts in the log give 53 to 59
pictures per second there, over windows of about ten seconds. Not measured yet: the first mission, and what limits those moments.

What stood in the way, one start after the other:

- A title may not lead its messages into a file with `dup2`. `tools/ps5/log.c` sends what Rust writes to the file instead.
- The platform layer's `readdir` gives neither an entry's number nor the length of its name, and Rust passes over entries
  without a number. The folder with the disc image looked empty. `std_gaps.c` fills in both.
- `current_exe` finds nothing there. The key of the compiled code now takes the size and time of `/app0/eboot.bin`.

**The keyboard that did not come back.** Confirming an empty pilot name left the game waiting forever, on every platform. We
answered with result 3, no text. The game's handler (0x150d950) knows only 0, 1 and 2. An empty text is now confirmed as
0, and the game says itself that the name is blank. Repeated on the PC before and after.

**New.** A picture with a bar during the preparation (`starting.rs`), where before there was only the system's first picture; the language in the
menu over the game, for the next start; and the console's own language at the first start. Tried on the PC in a run without a window;
on the console only built and copied so far.

## 2026-12-28, evening: the player's RPCS3 decrypts the files

The launcher's new page "Decrypted files" starts the player's own RPCS3 with `--decrypt`, once for each file, on copies in the data
folder (`decrypt.rs`). Both discs with firmware 4.46: about a second, and all files are the same as the ones used so far. The game
starts with them. Choosing the folder of RPCS3 instead of one with files does the same, also by way of RecompLauncher. Not tried:
Linux, with an AppImage or a Flatpak. This project still holds no keys. Other PlayStation 3 projects either ask for the same step by
hand, or bring or download the console's keys.

## 2026-12-28, evening: the first firmware file replaced by our own code

Goal: players should need no firmware files. The game imports 49 functions of `libsre` and `libspurs_jq` (35 cellSpurs, 13 cellSpursJq,
1 cellSync), and its sound library loads `flashMP3.pic`, an SPU program that decodes MP3. That one is done.

- **How it is called** was found from outside: registers and local store were recorded before and after each call of a real run. A
  frame goes in, 1152 or 576 samples of 16 bits come out, the second channel 0x1000 bytes behind the first.
- **Our decoder** (`crates/mech-mp3`) is adapted from nanomp3-core (MIT). Up to 16 kHz it gave the same sound at once. The
  console's decoder differs in two ways, both taken over: it leaves out the highest band of long blocks, which has no scale
  of its own, and it cuts samples to whole numbers instead of rounding.
- **Compared** with the firmware's decoder in the interpreter, on the first 40 frames of up to six sounds of each of the ten formats
  in the game (1, 2 and 6 channels, 16 to 48 kHz): 1771 frames, 2,787,840 samples, 0.6 % of them differ, none by more than 1.
  Two sounds recorded from the running game: 62 of 96,000 samples differ, by 1. The test fight ran to its end with music, voices and effects.
- The game now gets a file of our own, 632 bytes long, that hands each frame to the host. The launcher no longer asks for the
  firmware's.

## 2026-12-28, night: SPURS is our own, and no firmware file is left

All functions of `libsre` and `libspurs_jq` that the game imports are written here, and so is what ran on the SPUs below the game's
programs. The structures in main memory stay those of the console, as the game's own SPU programs read and change them.

- **Main side** (`hle/spurs.rs`): instances, event flags, task sets, queues, job chains, job queues. How each works was found by
  recording the calls with the memory they change (`MECH_WATCH`) and by reading what the game's programs do with it.
- **SPU side** (`spu/unit/kernel.rs`, `tasks.rs`, `jobs.rs`): the scheduler and the three modules run on the host. In the local store
  there are three stops with a jump behind each. Jobs always go to the same address, so each program is compiled once.
- `MECH_FIRMWARE=folder` still runs the firmware's modules, and `MECH_COMPARE=1` with it compares the simple functions.
- **RPCS3 needs no firmware** to decrypt the three files of the disc: a copy without `dev_flash` made the same files, byte for byte.
- **Checked:** both discs to the menu with only the three files; the European one also from nothing but the image and that RPCS3.
  The scripted UNAC fight to its end, no gaps in the sound. One pair of fights with nothing else running: 226 pictures/s with our
  code, 220 with the firmware's. Fights vary by 8 %, so this only says that nothing got visibly slower.
- **Then** the first mission of the USA version by script (walking and flying for 45 s, not played to its end) and three more fights,
  one with `MECH_SPOIL=1`: all to the end of the script, no gaps in the sound.
- **Not checked:** Steam Deck, PS5 (it only compiles), whole missions, a game of hours. **Not there:** exit codes of SPU tasks (noted in the log), and jobs
  that call the module of their queue (stops with a message); neither was seen in the game.

**Saves on Windows:** a run lost its way because a save was refused: another program held the new files when the folder got its name.
Renaming now waits up to 3 s, and a save that still fails puts the one from before back. Until now the next save would have
deleted that one, the only good copy, before the new one was complete. A test holds a file open meanwhile.

**A wrong recording:** the run `fight_peek` with the firmware was no fight, only menus (0.9 million draws instead of 6 to 12), so it
says nothing about what jobs of fights read. Look at the pictures of a run before using it.

## 2026-12-28, late: our SPURS on the Deck and the PS5

- **Steam Deck**, UNAC fight at 1280x800, versions taking turns, screen on. The same program with our SPURS 69.7 pictures/s (4 fights),
  with the firmware's 58.3 (5 fights). The new version 69.4, the one of 2026-12-26 54.8 (5 fights each). That one made 69.3 on its own
  day; why the Deck is slower now is not known. No gaps in the sound at the end of the new version's fights, 3 to 12 in the old one's.
- **PS5**, played by the user for 15 minutes, part of it in a mission, at 3840x2160: 52 to 60 pictures/s, no gaps in the sound.
- **Every save after the second failed there.** The console refuses the calls of `remove_dir_all` (EPERM), so the copy from before stayed
  in the way. Saves are now deleted file by file, and what cannot be deleted gets another name.
- **A picture took 90 to 125 ms every 10 s there**, always right after the driver's line of numbers: C wrote each piece of that line to the
  file by itself while the picture waited. A thread of its own writes the log now (`tools/ps5/log.c`, checked on Linux with `log_test.c`).
- Neither of the two fixes has run on the console yet.

### 2026-12-28, night: the fixes on the PS5, and more than 60 pictures

- Both fixes ran on the console: four saves in a row, and no more 90 ms stalls every 10 s.
- The driver shows pictures only one after the other, so the screen's 60 Hz held the game at 60. With a rate over 60, a picture that finds
  no free image is now not shown, and drawing goes on. At 4K with a limit of 120: 58 to 120 per second in one mission and 54 to 91 in a
  fuller one. The graphics chip was never waited for; the drawing thread is the limit, with about 10 of its 16 to 18 ms for comparing
  textures and uploading. 60 stays the setting until that is faster.
- **Open:** two of four starts stopped on a black screen after about a second, before the game asks for the network. The PC did not do it in
  78 starts, also with the console's saves, without a cache and with two processors. A title now follows `data/control.txt`, which can ask
  for the state of all threads (`state`).

### 2026-12-28, night: 0.1.0 is out, and an AppImage for 0.1.1

- `tools/appimage.py` makes it from the finished `.tar.gz` with AppImage's own runtime. RecompLauncher prefers an AppImage, unpacks it and
  starts its `AppRun`.
- In an AppImage the running program is in a folder that is gone afterwards. "Add to Steam", `portable.txt` and the start of the game now use
  the AppImage's own path. `APPIMAGE` alone is not enough for that: programs that another AppImage starts inherit it.
- On the Deck: 0.1.1 as an AppImage compiled the game and reached 266 pictures in 10 s, with `portable.txt` beside it. Unpacked, `--prepare`
  passed. **Not tried:** "Add to Steam" from an AppImage, and its launcher window.

### 2026-12-29: no installation, and one file for the PS5

- The two archives that the game copies to the hard disk (5.2 GB) are byte for byte those on the disc (compared for the European version). `vfs.rs` now
  answers that folder from the disc image. The game only checks a date in `install.dat`, which differs between the two versions.
- `mech-disc/src/pack.rs`: a copy of the disc image with the three decrypted files behind it, each with its SHA-256, and an end mark that a
  copy which was cut off lacks. Making it took 11 s on a PC. Launcher: **Tools > Prepare for PS5**, or `--ps5`.
- Started from empty data folders: European image, that one file alone, and the USA image. Each reached the menu with 50 MB in the data folder. The
  first mission of the USA version ran by script with data from the image, without gaps in the sound.
- **Not tried yet:** all of this on the console and on the Deck, and the new row in the launcher's window by hand.

### 2026-12-29: the PS5 asks for its file, and takes it from a USB drive

- 0.1.2 ran on the console from the one file: nothing installed, 57 to 60 pictures per second.
- A title sees `/data` and USB drives, as ShadowMountPlus mounts them for it. So the game file is looked for in `/data/mechanizedrecomp`, the
  title's `game` and on drives. Until it is there, the screen says what to do (`starting.rs`). A drive that was plugged in meanwhile was found.
- Copying from a hard disk to the console: about 2.6 GB fast, then 1.9 to 2.4 MB/s. After the title was started again it went on where it had
  stopped, and wrote some 2.5 GB fast once more, so the limit seems to count for each start (seen once). Hence the choice between playing from the drive and copying.
- The first start right after the copy was slow: 71 s for the SPU programs, and gaps in the sound for 15 s. The limit may still have held then. The
  next one, without the drive: 1.1 s and 3.3 s, 60 pictures per second, no gaps.
- `tools/ps5/presentation.py` makes the background for the home screen. Its size and header are like those of another title that shows one.
- **Not tried:** a mission played from the drive, and the row "Prepare for PS5" by hand.

### 2026-12-29: noticing writes where the system does not tell

- On the PS5, and on Linux before 6.7, nothing says which pages were written, so every texture in use was read again for each picture (some 23 MB) and
  vertices were copied for each draw. That was about 10 of the drawing thread's 16 to 18 ms at 4K.
- `mech-memory/src/protect.rs`: 64 KB pieces that are asked about become read-only. The first write faults, and the handler opens the piece and counts
  a new version. Pieces that are written again soon stay open for a while and are compared. The system's own writes (`read`) do not fault but fail, so
  the range is opened before them.
- A stress test on the Deck: 83,000 to 87,000 faults in each of six runs, no write missed, 5.5 us for each fault.
- Steam Deck, 1280x800, no limit, 12 s each, two rounds, pictures per second:

| | nobody tells (`MECH_PROTECT=0`) | read-only pages (`1`) | Linux tells |
|---|---|---|---|
| First mission, start | 77.6, 79.3 | 103.2, 104.8 | 101.8, 103.3 |
| UNAC fight | 74.8, 71.2 | 85.3, 85.1 | 95.4, 79.3 |

- Two rounds are too few for a number about fights. `0` is not quite 0.1.2 on a PS5: vertices are now compared for each piece instead of copied for each draw.
- **Not tried:** the PS5 itself, and whether it lets a title catch such writes.

### 2026-12-29: mouse, motion sensors, button pictures, FSR 1

- The game's own function for its pace (USA `0x1486928`) is called with 1 for menus and 2 for missions, and that is still in a register at its last system call.
  The title has the pace of missions too, before any menu. That tells when the mouse belongs to the game.
- Right stick, measured by a script in the first mission: 175 of 255 does nothing, 185 turns; 170 to both sides at once does nothing, so each way has a dead zone of
  its own, 0.375. Above it the speed grows evenly. Once around takes 5.4 s with a full stick: 67 degrees per second.
- What the hand moves is owed to the game as time of a full stick and paid with the next pictures, 0.12 s at most.
- All buttons are in one texture, 256x128, DXT5, known by its digest. `mech-video/src/swap.rs` shows another picture for such a digest; `icons.rs` draws it, as sharp as the picture is.
- FSR 1: both steps in WGSL after AMD's header. A test draws a slanted edge larger and compares it with the exact one.
- The launcher can download RPCS3 for a player who has none (`fetch.rs`): one build with a fixed checksum, by the system's curl. Tried on Windows 11 and a Steam Deck with
  `cargo test -p mech-launcher downloads -- --ignored`: files decrypted, nothing left. RPCS3 does not run from a folder for temporary files.

### 2026-12-29: the glowing AC in the workshop

- Two players (0.1.2, Windows 10, RTX 2060 and an AMD card) wrote that ACs glow in the workshop and when parts are chosen. The user saw it on a PS5 and a Steam Deck too: "too
  metallic", "a bit transparent at the edges". There were three faults, one behind the other. RPCS3 showed what the pictures have to look like.
- **Reflections.** The game draws what is around the AC into a cube of 128x128 with five levels, and makes each smaller level by sampling the cube itself. The unit has all five
  levels by then, but only the first is drawn. `assemble` wanted all of them and gave up, so levels 1 to 4 were black. Now those that are not there yet come from memory.
- **Light from around.** The program itself reads small copies of that cube (32, 16 and 8 pixels, and 128 to 8 in the workshop) from local memory, to calculate the light on the AC.
  We never wrote them there. Small square levels are written back now. That was the dark AC with bright edges.
- **Lost pieces of files.** Files are unpacked by tasks on the SPUs, 64 kB each, which get their work through a queue without locks with 16 places. `_cellSpursLFQueuePushBody` took
  the word at 4 for how far the queue is read. It is how far readers have *taken* places, which they also do before there is anything to read. So up to four entries that nobody had
  read were overwritten, and their 64 kB kept what was in memory before. The first half of the word at 0 is what is done.
  In the textures that say which of the six paints a pixel has, the old data gave paint 0, and that one is never set: the game leaves whatever was on its stack (RPCS3 has the
  same wrong number in memory, but no pixel that uses it). Hence black or sparkling patches, in other places at each start.
- How it was found: the textures `b880f00` and `ada7580` differed between runs, all others did not; each piece that arrived was unpacked correctly (checked with zlib); the wrong ones had
  not been written at all. With the fix, nine runs of the workshop in both versions had the same bytes.
- The small levels are read back with one wait for the GPU, not one for each of the 18: that had cost 5 to 7 ms each time, 38 times in the first three seconds of a fight.
- Speed in the UNAC fight (RTX 5070, 240 at most): about 205 pictures/s now, and between 162 and 240 with the version before, on a PC with other work. A few per cent may be lost;
  a better measurement is still to be made. Not measured on a Steam Deck.
- Wrong guesses on the way: rounding between passes, a half float copied through a full register, the driver, the liveness analysis.
- One run stopped earlier that day at guest address 0x24 in function 0x111f394, and none since. Lost data could do that, but it is **not proven**.
- A recorded frame (`frame folder`) now also has pictures of what earlier frames drew (`before-*.png`).

### 2026-12-29: controllers on Windows

- Issue 1 (0.1.2, Windows 11): a DualSense and an Xbox Series X controller do nothing on USB, and work badly through Steam. No such controller was here to see it. `gilrs` asks
  Windows.Gaming.Input, which only answers a process with a window in front, and its thread ends silently on some errors.
- Windows now uses SDL 3.4, built into the program without its other parts. It asks XInput and the controllers of Sony themselves, also has the motion sensors and the motors, and knows
  the controllers that Steam makes. Our own reading of Sony's sensors is gone. Linux stays with `gilrs`, which works on the Steam Deck.
- Tested only with a controller that SDL makes up. **No real one was tried.**

### 2026-12-30: a start that always crashes on one computer

- Issue 2 (0.1.2, Windows): a panic inside Cranelift ("inst888 has no results") on a compiler thread, then heap corruption (0xC0000374) after 4 s. With the `.cache` folder of a friend, the
  game runs. `.cache` is ours, not RPCS3's.
- `program.bin` is only taken if its key fits, and the key is made of the decrypted program and ours. So that computer had the same input as the friend's, where it compiled.
  At that point no code of the game runs yet and there is no window: it is analysis and Cranelift on all threads. An unstable processor or memory (all cores busy, AVX2) would look
  like this, and so would software that puts itself into the process. **Not proven**; the player's hardware is not known.
- `processor::gently` leaves a note while it works. If the note is still there at the next start, a quarter of the threads are used, then one. Tried by ending the program in the
  middle: 9.8 s on 6 threads for all 95182 functions, and the note was gone.

### 2026-12-30: the publisher's update

- Sony's list has 01.02 for BLUS31194, 01.01 for BLES01898 and 01.03 for BLJM61014. The two that matter here are the same: all 31 files that both packages have are equal, the others are
  texts of a language or region, and 99.995 % of the code, in pieces of 12 instructions without addresses, is in both (the discs: 99.991 %).
- All changes to the program (`look`, `aspect`, `rate`, `room`) are found again. Two patterns had a distance from `r2` in them, which moved; `rate` ignores such distances now.
- The package is unpacked by RPCS3 without a window (`--headless --installpkg`), as a copy in a folder of its own, because it installs into its own folder on Windows. The one of a player can
  be too old for that (0.0.40 on the Steam Deck here), and then the known build is downloaded. It took 11 s on the Deck with both downloads.
- Only files with known checksums are used: the program, `PARAM.SFO` and `patch.bnd`. They are in `update/<number>` of the data folder, or behind the disc image for the PS5.
- Tried by script on the PC: the USA version from an old save into the fighting of mission 1, and the European one through the UNAC fight. **Not tried:** a mission to its end, a new game, and the
  PS5.
- RecompLauncher installs full releases only, and runs `--prepare` again after each. The update is an optional input there; left out or empty, it comes from Sony. Tried as it would call it: with
  no file, the right one, and one of another region (`wrong-input update …`). Not tried inside RecompLauncher. Its rules forbid "a game download", but allow files that a project may not ship.

### 2026-12-30: first steps for online play

**Nothing of this can be used by players yet.** The game still runs as on a console without a network.

- 118 network functions of the updated program were missing. 35 of the 36 without a name got theirs by hashing likely names (`names.txt`).
- `mech-runtime/src/socket.rs` and `hle/net.rs`: all 26 functions of `sys_net`, on the computer's sockets. They are off unless `MECH_ONLINE=1` is set. The program uses TCP, UDP, and the console's own kind for players
  (type 6, UDP port 3658 with a virtual port). Tested on Windows and Linux among themselves. **Not compared with RPCS3 yet:** the six bytes before each packet between players. Not tried with the game.
- `mech-net`: a client for RPCN, written after its server's source. Password, login, ticket, servers, worlds and time work against RPCN 1.12.1 with OveredLink's patches on this PC, from Windows and Linux. It takes
  only a server whose certificate is known beforehand. It compiles for the PS5, which needs the small headers in `tools/ps5/include` and `CFLAGS_x86_64_unknown_freebsd="-ffreestanding -I…"`.
- The public server was not contacted. To do: rooms, friends, finding other players, the gate of the world mode, scores, voice, HTTP for the regulation, and accounts in the launcher.

### 2026-12-30: tasks read an entry before it was written

Two of seven scripted fights stopped, both while loading and on a PC with other work: once with "read of unmapped guest address 0x0" in `Unit::tell_port`, once with SPU instruction `0x28000000` at 0x9890.
The second is `stopd` in the game's own zlib: the packed data made no sense. Every release so far has this fault.

- **Cause:** in the queue that feeds the unpacking tasks (`_cellSpursLFQueuePushBody`), the half at 8 is how far it is **written**, and the word at 0xc the places that are **taken**. We had them the other way round,
  so an entry was announced before it was stored. A task that looked in between unpacked the piece of the round before, while its buffer was being filled again.
- **Shown** by a build that lets threads sleep at random (`work/online/stir`, not in the repository): 2 of 6 loads stopped. In the dump of one, the task's copy of the line has 10 at 8 and 9 at 0xc, and its entry
  is the old one. The game's code compares what readers have taken with the half at 8 and never looks at 0xc.
- **Corrected** by exchanging the two: take a place, store the entry, then announce it.
- The unpacked data was also wrong without a stop, for example a model with a wild pointer. So this can have been behind other rare crashes, freezes and wrong pictures. Not proven for any report by players.

A second fault, found first and taken for the cause: `take` read the entry of a **job** queue with two loads, the port first, so it could give the old port with the new description. The test `entries_are_seen_whole`
had 176,409 mixed reads of 20 million before and none now. It is a real fault, but the next fight stopped all the same. Whether the first stop came from it or from wrong data is not known.

Two faults of the new network code were found on the way: a wait did not end if the socket was closed just before it began, and the port for players could not be opened again within half a second.

The sockets need `accept4` and `gai_strerror` on the PS5, which the console does not have: both are in `std_gaps.c` now. Compiling alone does not show such gaps, only linking the title does.

### 2026-12-30: 0.1.3

The user played the PS5 build of beta 4 with the game's update for almost three minutes at 4K: workshop as it should look, mission 1 begun at 60 pictures/s, no stop. Not tried before the release: a mission to its end with the update,
and this version on a Steam Deck.
