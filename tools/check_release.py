"""Verify local release archives and print the SHA-256 manifest.

Run this on the finished archives. By default all three platforms must be present.
Use --desktop-only to check the Windows and Linux builds before the PS5 port is ready.
"""

import argparse
import hashlib
import json
import re
import stat
import tarfile
import zipfile
from pathlib import Path, PurePosixPath


DESKTOP_METADATA = {"recomplauncher.json", "LICENSE.txt", "THIRD-PARTY-NOTICES.txt"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def zip_files(archive):
    files = {}
    seen = set()
    for member in archive.infolist():
        name = member.filename
        parts = name.rstrip("/").split("/")
        require(
            not any(part in ("", ".", "..") or ":" in part or "\\" in part for part in parts),
            f"unsafe archive path {name!r}",
        )
        key = "/".join(parts).casefold()
        require(key not in seen, f"duplicate archive path {name!r}")
        seen.add(key)
        require(not stat.S_ISLNK(member.external_attr >> 16), f"symbolic link in archive: {name}")
        if not member.is_dir():
            files[name] = member
    require(archive.testzip() is None, "corrupt ZIP member")
    return files


def launcher_metadata(data):
    metadata = json.loads(data)
    require(isinstance(metadata, dict) and metadata.get("format") == 1, "invalid launcher metadata")


def check_windows(path):
    with zipfile.ZipFile(path) as archive:
        files = zip_files(archive)
        executable = "MechanizedRecomp.exe"
        require(set(files) == DESKTOP_METADATA | {executable}, "unexpected Windows archive contents")
        with archive.open(executable) as binary:
            require(binary.read(2) == b"MZ", "Windows executable has no MZ header")
        launcher_metadata(archive.read("recomplauncher.json"))
        require(files["THIRD-PARTY-NOTICES.txt"].file_size > 0, "missing third-party notices")


def check_linux(path):
    with tarfile.open(path, "r:gz") as archive:
        members = archive.getmembers()
        executable = "MechanizedRecomp"
        require(len(members) == 4, "unexpected number of Linux archive members")
        require({m.name for m in members} == DESKTOP_METADATA | {executable}, "unexpected Linux archive contents")
        require(all(m.isfile() and m.size > 0 for m in members), "expected non-empty regular files")
        require(bool(archive.getmember(executable).mode & 0o111), "Linux executable has no execute bit")
        with archive.extractfile(executable) as binary:
            require(binary.read(4) == b"\x7fELF", "Linux executable has no ELF header")
        with archive.extractfile("recomplauncher.json") as metadata:
            launcher_metadata(metadata.read())


def check_appimage(path):
    data = path.read_bytes()
    require(data[:4] == b"\x7fELF" and data[8:11] == b"AI\x02", "no AppImage of type 2")
    # The file system follows the runtime's section headers, which are its last part.
    table, size, count = (int.from_bytes(data[a:b], "little") for a, b in ((40, 48), (58, 60), (60, 62)))
    require(data[table + size * count :][:4] == b"hsqs", "no file system in the AppImage")


def check_ps5(path):
    with zipfile.ZipFile(path) as archive:
        files = zip_files(archive)
        title_files = [name for name in files if name.endswith("/sce_sys/param.json")]
        require(len(title_files) == 1, "expected one title folder with sce_sys/param.json")
        params = title_files[0]
        title = params.split("/", 1)[0]
        require(
            re.fullmatch(r"[A-Z]{4}[0-9]{5}", title) and params == f"{title}/sce_sys/param.json",
            "expected a top-level title ID folder",
        )
        metadata = json.loads(archive.read(params))
        require(isinstance(metadata, dict) and metadata.get("titleId") == title, "title ID and folder differ")
        executable = files.get(f"{title}/eboot.bin")
        require(executable and executable.file_size > 0, "missing title executable")
        notices = files.get(f"{title}/THIRD-PARTY-NOTICES.txt")
        require(notices and notices.file_size > 0, "missing third-party notices in title folder")
        require(files.get(f"{title}/LICENSE.txt"), "missing licence in title folder")
        for name in files:
            member = PurePosixPath(name)
            require(member.parts[0] == title or name == "recomplauncher.json", f"unexpected archive path: {name}")
            require(
                member.suffix.lower() not in {".iso", ".elf", ".sprx", ".sdat", ".unedat", ".rap", ".rif", ".pup"}
                and member.name.lower() not in {
                    "flashmp3.pic", "libsre.prx", "libspurs_jq.prx", "program.bin", "spu.bin", "graphics.bin",
                }
                and not ({"dev_hdd0", ".cache"} & {part.casefold() for part in member.parts}),
                f"game input, save or cache in PS5 archive: {name}",
            )
        if "recomplauncher.json" in files:
            launcher_metadata(archive.read("recomplauncher.json"))


def manifest(directory, version, desktop_only=False):
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?", version), "invalid release version")
    suffixes = [("Windows-x64.zip", check_windows), ("Linux-x64.tar.gz", check_linux), ("Linux-x64.AppImage", check_appimage)]
    if not desktop_only:
        suffixes.append(("PS5.zip", check_ps5))
    lines = []
    for suffix, check in suffixes:
        path = directory / f"MechanizedRecomp-v{version}-{suffix}"
        try:
            check(path)
            with path.open("rb") as binary:
                digest = hashlib.file_digest(binary, "sha256").hexdigest()
        except (OSError, ValueError, tarfile.TarError, zipfile.BadZipFile) as error:
            raise ValueError(f"{path.name}: {error}") from error
        lines.append(f"{digest}  {path.name}")
    return "\n".join(sorted(lines, key=lambda line: line.split("  ", 1)[1]))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("version")
    parser.add_argument("--desktop-only", action="store_true")
    args = parser.parse_args()
    try:
        print(manifest(args.directory, args.version, args.desktop_only))
    except ValueError as error:
        parser.exit(1, f"{error}\n")
