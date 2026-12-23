# Third-party code and data

**This project has no license yet.** It should be chosen by its owner. Nothing below forces a choice: every dependency is
available under a permissive license.

## Rust dependencies (from `cargo metadata`, all platforms)

| License | Crates |
|---|---|
| MIT OR Apache-2.0 (any spelling, also with Zlib or BSD as a further choice) | 180 |
| MIT | 62 |
| Apache-2.0 WITH LLVM-exception | 15: Cranelift 0.139.1, regalloc2, target-lexicon |
| Apache-2.0 | 8: ab_glyph, ab_glyph_rasterizer, codespan-reporting, cpal, gethostname, owned_ttf_parser, spirv, winit |
| ISC | 3: inotify, inotify-sys, libloading |
| BSD-3-Clause | tiny-skia, tiny-skia-path |
| BSD-2-Clause | arrayref |
| Zlib | foldhash |
| Others with MIT or Apache-2.0 as a choice | 6: linux-raw-sys (2), rustix (2), memchr, r-efi |
| Apache-2.0 AND MIT; (MIT OR Apache-2.0) AND Unicode-3.0 | dpi; unicode-ident |

The largest ones used directly: ash and ash-window (Vulkan), naga (shaders), winit (window), gilrs (gamepads), cpal (sound).
The Apache-2.0 crates cannot be combined with GPL-2.0-only code.

A binary release has to carry their notices.

## Data

`crates/mech-elf/data/names.txt` holds 470 names of system functions. An import is stored as the first bytes of a SHA-1 of
its name; candidates were collected from public repositories, one of them without a license, and only names whose hash
matches an import of this game were kept. No code came with them.

## Tools used, not included

RPCS3 0.0.44-20782 (GPL-2.0) decrypted the executables, and runs the game to compare pictures. No code was taken from it.
Capstone 5.0.7 (BSD) checked the decoder.
