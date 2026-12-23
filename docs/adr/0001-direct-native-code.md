# 1. Compile PPU code directly to native code with Cranelift

2026-12-23. Accepted for the PPU; to be confirmed for the SPU by the first SPU experiment.

## Context

The existing PS3 ports of this kind emit C++ and hand it to Clang. Drakengard 3 Recompiled documents 14 files of 35 to
50 MB, about 2.2 GB of memory and 1.5 to 3 minutes for each. Our constraints put storage and the Steam Deck first.

## Options

| | For | Against |
|---|---|---|
| Emit C++, compile with Clang | Best optimiser; readable output; proven | Gigabytes of intermediates, a toolchain on the user's machine, long builds |
| Emit LLVM IR | Same optimiser, no C++ | Large dependency; most of the compile time remains |
| **Cranelift, in process** | Seconds; no intermediate files; pure Rust; permissive license | Weaker optimiser: no auto-vectorisation, little loop work |
| Emulator-style JIT | Handles unknown code | Compile pauses during play |

## Decision

Cranelift. Measured on an i7-14650HX, whole USA executable, 95,181 functions:

| | |
|---|---|
| Analysis and compilation, 24 threads | 4.8 s, 624 MB peak |
| The same, limited to 8 hardware threads | 10.6 s, 562 MB peak |
| Native code | 161 MB, 57 MB after gzip |
| Intermediate files | none |

## Consequences

- The user's own machine can compile from their own disc, so no generated game code is ever distributed.
- Compiler experiments take seconds, which is what makes checking every function practical.
- Peak speed may be below Clang's. **This has not been measured.** Hot functions can be replaced by Rust ones. If a
  measurement on a Deck shows that is not enough, `mech-analysis` can feed another backend.
- For SPU code the plan is the same, one compiled program per image, chosen by content hash. SPU code is loaded into local
  store at run time, so the runtime must check what is there before running compiled code, and stop on unknown code.
