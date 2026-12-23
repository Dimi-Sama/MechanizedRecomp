# Architecture

    disc image ──> mech-disc ──┐
    EBOOT.elf ───> mech-elf ───┴─> mech-analysis ──> mech-codegen ──> native code + dispatch table
                                                          │
             mech-ppu (decoder, reference interpreter) ───┴──> mech-validation

| Crate | Job |
|---|---|
| `mech-disc` | Disc regions, ISO 9660 with multi-extent files, PARAM.SFO, archive index (BHD5) |
| `mech-elf` | SELF header, ELF, imports and their names, embedded SPU programs |
| `mech-ppu` | PPU/VMX decoder and the reference interpreter |
| `mech-spu` | SPU decoder. No translation yet |
| `mech-analysis` | Functions, blocks, jump tables; pairing of functions between regions |
| `mech-codegen` | PPU code to x86-64 through Cranelift |
| `mech-memory` | 4 GB guest address reservation, committed on demand |
| `mech-validation` | Native code against the interpreter: single instructions and whole functions |
| `mech-cli` | The `mech` command |

## Generated code

- Guest registers live in a thread block. Inside a function, those it uses are SSA values; they are written back before
  calls and exits. Removing most of that traffic is the first planned optimisation.
- A guest address is a 32-bit offset from the reservation's base, so an access needs no lookup or bounds check.
- Direct calls are native calls. Guest tail jumps are native tail calls. Indirect ones go through a table with one entry
  per guest code word.
- An indirect jump to an address without code calls a handler that stops the program. It never returns silently.
- Rare instructions call the interpreter, one at a time, by design; `mech recompile` lists them. An instruction with no
  translation is a compile error for its function.
- Baseline: the Steam Deck's Zen 2 (AVX2, FMA, BMI, LZCNT). AVX-512 is never used.

## How correctness is checked

1. `cargo test`: every translated instruction kind on edge values, native against interpreter. No game data needed.
2. `mech check`: the same on instruction words from the game, then every function on random states, comparing registers and
   memory. It fails on any difference and on any branch or jump table leading to
   code the analysis missed.
3. Planted bugs: the tests were themselves tested by breaking the compiler on purpose (see the journal).

The interpreter and the compiler were written by the same hand. A misreading of the manual shared by both would pass. The
decoder was checked against Capstone; instruction *semantics* have not been checked against hardware or RPCS3.
