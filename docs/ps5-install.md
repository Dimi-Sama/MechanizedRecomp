# MechanizedRecomp on a PS5

**Experimental.** For a console that already runs homebrew. The game runs on one with firmware 14.00, tried with the first missions.
Nothing of the game is in here: you need your own disc image and your own decrypted files, the same as on a PC.

## Installing

1. Download `MechanizedRecomp-v…-PS5.zip` from the [releases](https://github.com/Dimi-Sama/MechanizedRecomp/releases) and unpack it. Copy the folder `PPSA99413` to `/data/homebrew/` with an FTP program. ShadowMountPlus then shows it on the home screen.
2. Make a folder `game` in it, and copy into that:
   - your decrypted disc image, `BLUS31194` or `BLES01898`, as one `.iso` file;
   - `EBOOT.elf`, `script.bhd.sdat.unedat` and `script.bdt.sdat.unedat` from the disc. The launcher on a PC makes them with your RPCS3 (**Decrypted files**), in the folder `decrypted` of its data folder.
3. Recommended: the game installs 5.2 GB at its first start, and the console lets a program write that much only very slowly, over half an hour. If the game is
   installed on your PC already, copy `dev_hdd0` from the data folder there (**Tools > Open data folder** in the launcher) to `PPSA99413/data/dev_hdd0`. This takes your saves along too.
4. Start it. The first start prepares the game and takes longer.

## Playing

- Select is the button of the touch pad. **Select + L3** opens the menu for resolution, shadows and the frame rate display. **Select + R3** changes that display directly.
- It starts with 3840x2160, up to 60 pictures per second, and the console's own language if the game has it (English otherwise). The
  menu changes resolution and language; frame rate and volume are in `data/settings.toml`.
- To update, replace `eboot.bin`, `sce_module` and `sce_sys` and leave `game` and `data` alone. To save a copy of your progress, copy `data/dev_hdd0/home`.

## If it does not start

**A black screen after the loading bar** is a [known problem](https://github.com/Dimi-Sama/MechanizedRecomp/blob/main/docs/known-limitations.md#playstation-5). Close the game and start it again.

Otherwise the reason appears as a notification. `data/last-run.txt` says more; add it to a [problem report](https://github.com/Dimi-Sama/MechanizedRecomp/issues), after looking whether it holds anything you do not want to share.
