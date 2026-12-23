# Prior art

Read on 2026-12-23 from shallow clones. "Claims" are the authors' and were not reproduced. No code was copied.

| Project | Commit | License | Method |
|---|---|---|---|
| [sp00nznet/ps3recomp](https://github.com/sp00nznet/ps3recomp) | e85647a33ce5f9391788f0e3f52ab395a7fe6a89 | MIT | Python lifters for PPU and SPU to C/C++; system libraries in C; D3D12, Metal, Vulkan |
| [soyjxck/dod3-recomp](https://github.com/soyjxck/dod3-recomp) (Drakengard 3) | 6a3386f2246e323e311c79f7d0071872ffe87fca | MIT | ps3recomp, plus hand-written native functions |
| [shameless-vibecoder/OveredV](https://github.com/shameless-vibecoder/OveredV) | c4155953806d04a419aa1137ff388a5264982479 | MIT | AC V, and AC Verdict Day in alpha |
| [Mskfreddy67/ACVD-Port](https://github.com/Mskfreddy67/ACVD-Port) | 56b2539b06044f77af9db214cd5ecd68e04b7fc8 | MIT | PPU and SPU to C++; Direct3D 11; Windows |
| [stiben7/…-Android-Recomp](https://github.com/stiben7/ArmoredCore-VerdictDay-Android-Recomp) | 3358eb33e239c5b827305a75cdb43013d780f348 | none found | Verdict Day, European disc, Android |
| [ninjagodino/ArmoredCoreRustRewrite](https://github.com/ninjagodino/ArmoredCoreRustRewrite) | 7c508296397aa4560e2b71a39e151a49f84f3b40 | none found | From the Xbox 360 version |
| [InfinityMP/FriendsOfDuty](https://github.com/InfinityMP/FriendsOfDuty) | 5e8fc04794c44bcc69faaf254a85ca66d95cc7b7 | GPL-3.0 | Rust, direct to native with Cranelift |
| [arnaldolima1/gow-ascension-pc](https://github.com/arnaldolima1/gow-ascension-pc) | 9a4bffefb00124603d45e23cef91859847d94833 | MIT | Only build and license notes read |
| [bhuiyah/infamous2-recomp](https://github.com/bhuiyah/infamous2-recomp) | 6d41ba80c178f61900cf353649824ab54cbc084c | MIT | About 5 GB to build |
| [ThiagoFraga761/infamous2-pc](https://github.com/ThiagoFraga761/infamous2-pc) | f60eace718a0b49967c40a48c5a12a4c24395d73 | MIT | About 14 GB of memory and 3 GB of disk to build |

## What they show

- **The reference result.** Drakengard 3 Recompiled claims about 114 frames per second on a Steam Deck in the chapter 1
  battle, uncapped, and about 72 without its hand-written native functions. Lifting alone did not reach 114. Each
  native function is run against the lifted one, on separate copies of memory, before it is trusted.
- **Build cost of C++.** The same project: 30,134 functions, about 600 MB of C++, about 2.2 GB of memory per file.
  Verdict Day has three times as many functions.
- **Verdict Day today.** ACVD-Port reports 17 to 22 fps in heavy fights and names SPU work as the bottleneck. OveredV's
  changelog calls the Steam Deck CPU-bound at roughly 17 to 30 fps in its test scenes.
- **Silent gaps.** ps3recomp's PPU lifter writes a comment where it does not support some instructions, and the program
  carries on. Here that is an error.
- **Verdict Day facts to recheck ourselves,** from the Android project's notes: SPU programs fill RSX command buffers, and
  the game uses the SPURS job queue, for which RPCS3 has no high-level implementation.

## Reuse

None of the code. ps3recomp's system libraries (MIT) are a candidate reference for the runtime. FriendsOfDuty is GPL-3.0:
ideas only. The two projects without a license: facts only.
