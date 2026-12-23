@echo off
rem Starts the game from the folders that the README describes. Saves go to work\usa\data.
cd /d "%~dp0"
if not exist target\release\mech.exe cargo build --release || exit /b 1
target\release\mech.exe run "Iso\Armored Core - Verdict Day (USA).iso" work\usa\EBOOT.elf work\fw\prx work\usa\data work\usa\sdat
if errorlevel 1 pause
