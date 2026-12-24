@echo off
rem Opens the launcher with the folders that the README describes. Saves go to work\usa\data.
cd /d "%~dp0"
if not exist target\release\MechanizedRecomp.exe cargo build --release || exit /b 1
start "" target\release\MechanizedRecomp.exe "--game=Iso\Armored Core - Verdict Day (USA).iso" --files=work --data=work\usa\data
