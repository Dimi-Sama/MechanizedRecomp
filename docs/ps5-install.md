# MechanizedRecomp on a PS5

**Experimental.** For a console that already runs homebrew. The game runs on one with firmware 14.00, tried with the first missions.
Nothing of the game is in here: you need your own disc image, and a PC with RPCS3 to prepare one file from it.

## Installing

1. **On a PC**, start [MechanizedRecomp](https://github.com/Dimi-Sama/MechanizedRecomp/releases) and choose your decrypted disc image. Then take **Tools > Prepare for PS5**. It makes one file,
   `MechanizedRecomp-PS5-….iso`, beside your disc image, which stays as it is. If the decrypted files are not there yet, your RPCS3 makes them.
2. **The game's folder:** download `MechanizedRecomp-v…-PS5.zip` from the [releases](https://github.com/Dimi-Sama/MechanizedRecomp/releases), unpack it, and copy the folder `PPSA99413` to `/data/homebrew/` with an FTP
   program. ShadowMountPlus then shows it on the home screen. RecompStore can do this step.
3. Make a folder `game` in `PPSA99413`, and copy **that one file** into it.
4. Start it. The first start prepares the game and takes longer.

To take your saves from a PC along, copy `dev_hdd0/home` from the data folder there (**Tools > Open data folder**) to `PPSA99413/data/dev_hdd0/home`.

**Coming from 0.1.1?** Your files in `game` still work. The folder `data/dev_hdd0/game` is not needed any more.

## Playing

- Select is the button of the touch pad. **Select + L3** opens the menu for resolution, shadows and the frame rate display. **Select + R3** changes that display directly.
- It starts with 3840x2160, up to 60 pictures per second, and the console's own language if the game has it (English otherwise). The
  menu changes resolution and language; frame rate and volume are in `data/settings.toml`.
- To update, replace `eboot.bin`, `sce_module` and `sce_sys` and leave `game` and `data` alone. To save a copy of your progress, copy `data/dev_hdd0/home`.

## If it does not start

**A black screen after the loading bar** is a [known problem](https://github.com/Dimi-Sama/MechanizedRecomp/blob/main/docs/known-limitations.md#playstation-5). Close the game and start it again.

Otherwise the reason appears as a notification. `data/last-run.txt` says more; add it to a [problem report](https://github.com/Dimi-Sama/MechanizedRecomp/issues), after looking whether it holds anything you do not want to share.
