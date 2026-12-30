# MechanizedRecomp on a PS5

**Experimental.** For a console that already runs homebrew. The game runs on one with firmware 14.00, tried with the first missions.
Nothing of the game is in here: you need your own disc image, and a PC with RPCS3 to prepare one file from it.

## Installing

1. **On a PC**, start [MechanizedRecomp](https://github.com/Dimi-Sama/MechanizedRecomp/releases) and choose your decrypted disc image. Then take **Tools > Prepare for PS5**. It makes one file,
   `MechanizedRecomp-PS5-….iso`, beside your disc image, which stays as it is. If the decrypted files or the game's update are not there yet, they are made and downloaded first.
2. **The game's folder:** download `MechanizedRecomp-v…-PS5.zip` from the [releases](https://github.com/Dimi-Sama/MechanizedRecomp/releases), unpack it, and copy the folder `PPSA99413` to `/data/homebrew/` with an FTP
   program. ShadowMountPlus then shows it on the home screen. RecompStore can do this step.
3. Put **that one file** in one of these places:
   - **a USB drive**, formatted as exFAT because the file is larger than FAT32 allows, at its top or in a folder
     `mechanizedrecomp`. The game asks whether you play from the drive, which then stays plugged in, or copy
     the file to the console. The copy can take over half an hour, as the console lets a game write only about 2 MB per second after the first few GB.
   - **`/data/mechanizedrecomp/`** on the console, with an FTP program. That took 4 minutes here. It stays there when you delete the title.
   - the folder `game` in `PPSA99413`, as before.
4. Start it. As long as the file is missing, the screen says so, and the game goes on by itself when it finds it. The first start prepares
   the game and takes longer.

Saves are in `PPSA99413/data`, wherever the file is. **Deleting the title deletes them.**

To take your saves from a PC along, copy `dev_hdd0/home` from the data folder there (**Tools > Open data folder**) to `PPSA99413/data/dev_hdd0/home`.

**Coming from 0.1.2?** The game now needs the publisher's update. Take **Prepare for PS5** again, with the new launcher. Or, without copying the large file once more, copy the folder `update`
from the launcher's data folder (**Tools > Open data folder**) beside the game file on the console, for example to `/data/mechanizedrecomp/update`.

**Coming from 0.1.1?** Your files in `game` still work. The folder `data/dev_hdd0/game` is not needed any more.

## Playing

- Select is the button of the touch pad. **Select + L3** opens the menu for resolution, shadows and the frame rate display. **Select + R3** changes that display directly.
- It starts with 3840x2160, up to 60 pictures per second, and the console's own language if the game has it (English otherwise). The
  menu changes resolution and language; frame rate and volume are in `data/settings.toml`.
- To update, replace `eboot.bin`, `sce_module` and `sce_sys` and leave `game` and `data` alone. To save a copy of your progress, copy `data/dev_hdd0/home`.

## If it does not start

**A black screen after the loading bar** is a [known problem](https://github.com/Dimi-Sama/MechanizedRecomp/blob/main/docs/known-limitations.md#playstation-5). Close the game and start it again.

Otherwise the reason appears as a notification. `data/last-run.txt` says more; add it to a [problem report](https://github.com/Dimi-Sama/MechanizedRecomp/issues), after looking whether it holds anything you do not want to share.
