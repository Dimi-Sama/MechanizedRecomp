# Third-party code and data

**This project is under the AGPL-3.0** (`LICENSE`), chosen by its owner on 2026-12-28. Every Rust dependency is available under a
permissive license that agrees with it.

## Rust dependencies (from `cargo metadata`, all platforms)

| License | Crates |
|---|---|
| MIT OR Apache-2.0 (any spelling, also with others as a further choice) | 262 |
| MIT | 75 |
| Apache-2.0 WITH LLVM-exception | 15: cranelift-assembler-x64, cranelift-assembler-x64-meta, cranelift-bforest, cranelift-bitset, cranelift-codegen, cranelift-codegen-meta, cranelift-codegen-shared, cranelift-control, cranelift-entity, cranelift-frontend, cranelift-isle, cranelift-srcgen, regalloc2, target-lexicon, wasmtime-internal-core |
| Apache-2.0 | 17: lzma-rust2, sevenz-rust2, ab_glyph, ab_glyph_rasterizer, codespan-reporting, cpal, gethostname, gl_generator, glutin, glutin_egl_sys, glutin_glx_sys, glutin_wgl_sys, khronos_api, owned_ttf_parser, spirv, unicode-general-category, winit |
| Unicode-3.0 | 4: yoke, yoke-derive, zerofrom, zerofrom-derive |
| Zlib | 4: foldhash, foldhash, slotmap, zlib-rs |
| ISC | 3: inotify, inotify-sys, libloading |
| BSD-3-Clause | 2: tiny-skia, tiny-skia-path |
| BSL-1.0 | 2: clipboard-win, error-code |
| BSD-2-Clause | 1: arrayref |
| Others with MIT or Apache-2.0 as a choice | 6: byteorder-lite, constant_time_eq, memchr, moxcms, pxfm, self_cell |
| More than one at once | 4: dpi, epaint_default_fonts, unicode-ident, unicode-properties |

The largest ones used directly: ash and ash-window (Vulkan), naga (shaders), winit (window), gilrs and, on Windows, SDL3 (gamepads), cpal (sound), egui and
eframe (launcher), rfd (file dialogs), ab_glyph (letters over the game), png, zip (saves and reports).
The Apache-2.0 crates cannot be combined with GPL-2.0-only code.

A binary release has to carry their notices. `tools/package.py` collects them from the crates that the launcher is built from.

## Picture and music on the PS5's home screen

`tools/ps5/game_title/background.jpg` and `snd0.at9` are not from the game. The project's owner made them for it with AI services, the music
with Suno. `snd0.at9` was encoded with https://github.com/blackbearreloaded/ps5-at9-converter (GPL-3.0-or-later), which is not part of any archive.

## The AppImage

`tools/appimage.py` puts the [AppImage runtime](https://github.com/AppImage/type2-runtime) in front of the Linux files, unchanged and with a fixed checksum. It is
under the MIT licence and holds musl, squashfuse, zstd, zlib and libfuse (LGPL-2.1). Its notices are added to those in the AppImage.

## The PS5 archive

It is linked with parts that the other archives do not have: PS5_PayloadSDK's platform layer and PS5_Vulkan's start code and `libc.prx` (**GPL-3.0-or-later**), RADV from Mesa (MIT and
others for each file), and LLVM's C++ runtime (Apache-2.0 WITH LLVM-exception). So this archive can only be given to others under terms that agree with GPL-3.0, with
its source. AGPL-3.0 does (section 13 of both licenses). `tools/ps5/link_title.sh` collects their notices with the exact revisions.

## Code taken over

`crates/mech-mp3` is adapted from nanomp3-core 0.2.0 by Robert B. Langer, a port of minimp3 (CC0) to Rust. It is used under the MIT
license, whose text is in `crates/mech-mp3/LICENSE-MIT`. What was changed is described at the top of `src/layer3.rs`.

`crates/mech-video/src/fsr.rs` holds the two steps of AMD FidelityFX Super Resolution 1.0, written anew in WGSL after AMD's `ffx_fsr1.h` (MIT license, text in
`crates/mech-video/LICENSE-FSR`).

The pictures of buttons in `crates/mech-runtime/src/icons.rs` are drawn by this program. No picture from the game or from a maker of controllers is in it.

## Fonts

`crates/mech-launcher/fonts` holds Michroma and Jura (the game uses Jura too, for its keyboard and questions), unchanged, under the SIL Open Font License 1.1; its text lies beside them.
`epaint_default_fonts` adds Ubuntu Light, Hack and two symbol fonts for letters that these do not have.

## The game's pictures

The launcher shows a picture and the logo of the game. It reads them from the user's own disc image each time. They are neither
in this repository nor in a release, and pictures of the launcher that show them do not belong here either.

`docs/images` holds a few pictures of the game running with this project, for the README. The art in them belongs to its owners.

## Data

`crates/mech-elf/data/names.txt` holds 470 names of system functions. An import is stored as the first bytes of a SHA-1 of
its name; candidates were collected from public repositories, one of them without a license, and only names whose hash
matches an import of this game were kept. No code came with them.

## Tools used, not included

RPCS3 0.0.44-20782 (GPL-2.0) decrypted the executables, and runs the game to compare pictures. No code was taken from it.
If the player asks for it, the launcher downloads one build of RPCS3 from https://github.com/RPCS3, starts it as a program of its own and deletes it. It is in no archive of ours.
Capstone 5.0.7 (BSD) checked the decoder.
