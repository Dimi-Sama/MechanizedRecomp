# Third-party code and data

**This project has no license yet.** It should be chosen by its owner. Nothing below forces a choice: every dependency is
available under a permissive license.

## Rust dependencies (from `cargo metadata`, all platforms)

| License | Crates |
|---|---|
| MIT OR Apache-2.0 (any spelling) | 42 |
| Apache-2.0 WITH LLVM-exception | 15: Cranelift 0.139.1, regalloc2, target-lexicon |
| MIT | 4: generic-array, libm, region, zmij |
| Zlib | foldhash |
| BSD-2-Clause OR MIT OR Apache-2.0 | mach2 |
| Unlicense OR MIT | memchr |
| (MIT OR Apache-2.0) AND Unicode-3.0 | unicode-ident |

A binary release has to carry their notices.

## Data

`crates/mech-elf/data/names.txt` holds 437 names of system functions. An import is stored as the first bytes of a SHA-1 of
its name; candidates were collected from public repositories, one of them without a license, and only names whose hash
matches an import of this game were kept. No code came with them.

## Tools used, not included

RPCS3 0.0.44-20782 (GPL-2.0) decrypted the executables. Capstone 5.0.7 (BSD) checked the decoder.
