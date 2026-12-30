# Changelog

What a player notices. The details are in the [journal](docs/journal.md). What is not released yet stands under "Not released yet".

## Not released yet

- **The publisher's last update of the game is supported, and needed from now on**: 1.02 for the USA disc, 1.01 for the European one. Online play, which is being worked on, will only
  meet players who have it. In the launcher, **Setup game > Game update** downloads it from Sony's server or takes your own `.pkg` file. On a PS5, take **Prepare for PS5** again, or copy the
  small folder `update` beside the game file. Your saves stay.
- **The launcher is tidier:** the first page is short, and disc image, decrypted files and update are under **Setup game**, language, volume and FPS overlay under **Game options**,
  frame rate and window under **Graphics**.
- **ACs look as they should in the workshop and before a mission.** They were dark there, with edges like glowing metal, and had black or sparkling patches. They
  did not get the light of what is around them, and parts of their paint were lost while loading. Reported by two players.
- **A rare crash while loading is gone.** Pieces of files could be unpacked wrongly, mostly on a busy computer: the game stopped, or went on with wrong data. All versions before had
  this, betas too.
- **Loading no longer loses data.** When much was unpacked at once, pieces of 64 kB could go missing, and what was in memory before stayed in their place. That hit textures most
  visibly, but could have been anything.
- **Windows: controllers go through SDL3 now.** A player's DualSense and Xbox controller did nothing without Steam. That player says that it works now.
  A DualSense or DualShock 4 can vibrate on Windows now too.
- **A crash while the game prepares itself does not have to come back.** On one player's computer, the first start ended with an error each time. After such a crash, the
  next start now prepares with fewer processor threads, which takes longer but asks less of the computer. The cause there is **not known for sure**.
- **The launcher updates itself.** When there is a newer version, a row **Update** gets it, puts it in the place of the old one and starts it; saves, settings and shortcuts stay.
  Only stable versions, unless you choose betas under **Tools > Updates**, where it can be turned off too. Under RecompLauncher it leaves this to RecompLauncher.
- **No RPCS3? The launcher gets it.** Under **Decrypted files**, "Make them with RPCS3" downloads it from its project's GitHub page if you have none (36 MB on Windows, 84 MB on
  Linux), decrypts the files and removes it again. Nothing is downloaded without that click. An RPCS3 in a downloads folder with a name in another language is found now too.
- **Mouse and keyboard:** the mouse aims in missions, and its buttons fire. In menus, left is Cross, right is Circle, and the wheel goes up and down. All
  keys can be changed in `keys.toml` (launcher: **Controls > Keys**). The game turns no faster than its machine can, so a very quick move is cut short.
- **Motion aiming,** off by default: DualShock 4 and DualSense on Windows, and controllers whose sensors Linux knows. With Steam Input, set the sensors to mouse instead.
  **Not tried with a real controller yet.**
- **The game shows the buttons that you have:** keyboard and mouse, Xbox, Nintendo, Steam Deck or PlayStation, after what you touched last. The launcher can fix one.
- **FSR 1** (launcher: **Graphics > Upscaling**): a picture that is smaller than the screen is made larger with sharper edges.
- The launcher has pages of their own for graphics and controls. The small menu in the game (Select + L3) has upscaling, motion aiming and the mouse too.
- PS5 and Linux before 6.7: only the textures and vertices that the game has changed are read again, instead of all of them for each picture. **Not tried
  on a PS5 yet.** A Steam Deck that was made to work like a PS5 drew the first mission about a third faster. Windows and newer Linux did this already.

## 0.1.2

- **No more installation.** The game reads its data from your disc image, so 5.2 GB are not copied any more, and the first start on a PS5 does not take over
  half an hour. An installation from before is still used. You can delete it: `dev_hdd0/game/…_INSTALL` in the data folder, not `dev_hdd0/home`.
- **PS5: one file to copy.** In the launcher on a PC, **Tools > Prepare for PS5** makes it from your disc image, and lets your RPCS3 decrypt what is needed.
  The launcher on a PC and a Steam Deck takes that file as a disc image too, without RPCS3.
- **PS5: the screen says what to do when the game file is missing,** in the console's language, and the game starts by itself as soon as the file is there.
- **PS5: no FTP program needed.** Put the game file on a USB drive (exFAT) and plug it in, also while the game waits for it. You
  can play from the drive at once, or let the game copy the file to the console. That copy can take over half an hour. By FTP, it goes to
  `/data/mechanizedrecomp/`; the folder `game` of the title still works.
- PS5: a background and music on the home screen.

## 0.1.1

- Linux and Steam Deck: an AppImage beside the `.tar.gz`, one file that needs no unpacking. "Add to Steam" and `portable.txt` are meant to work with it.
- **PlayStation 5, experimental:** an archive for consoles that already run homebrew. It was played on one console with firmware 14.00, only the first
  missions. **A start can stop on a black screen:** two of four starts did on one day. Close the game and start it again. Your files are prepared on a
  PC first: see [how to install it](https://github.com/Dimi-Sama/MechanizedRecomp/blob/main/docs/ps5-install.md).

## 0.1.0

The first release, for Windows, Linux and the Steam Deck. The game starts and can be played, but has not been played from start to end.

- Both discs, USA and Europe, with menus, saves, movies, workshop, missions, sound and trophies. No online play.
- Up to 60, 90 or 120 pictures per second, resolutions from 854x480 to 3840x2160, 16:10, 21:9 and 32:9, sharper shadows and textures.
- The launcher can let your own RPCS3 decrypt what the game needs, so that you only choose your disc image.
- Nothing of the console's firmware is needed any more: the project has its own MP3 decoder and its own scheduler for the SPUs.
- Saving no longer fails, on Windows, when another program reads the new files at that moment.
- The language can be changed in the menu over the game, for the next start.
- Confirming an empty pilot name no longer stops the game.
- A launcher that works with mouse, keyboard and controller, and adds itself to Steam.
- Resolution and shadows can be changed while you play: Select + L3, or F9.
- An optional in-game FPS overlay with the slowest frame of the last second and a detailed frame-time graph. Set it in the launcher or cycle it with F10 or Select + R3.
- Profiles with saves of their own. Saves can be exported to and imported from a zip.
- "Report a problem" makes a zip with logs, settings and facts about the computer.
- On a Steam Deck the first mission still falls into the 40s at some places, and eight earlier UNAC test fights averaged 69 fps.
- PS5, experimental and not in this release: it runs on one console with firmware 14.00. A start can stop on a black screen (a [known limitation](https://github.com/Dimi-Sama/MechanizedRecomp/blob/main/docs/known-limitations.md#playstation-5)). See [how to install it](https://github.com/Dimi-Sama/MechanizedRecomp/blob/main/docs/ps5-install.md).
- Startup checks CPU features, Vulkan features and extensions, available space for the archives and incomplete installation files.
- Graphics errors include the command offset and flip count. Diagnostic logs can include CPU time by guest thread.
