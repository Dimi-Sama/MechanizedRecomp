"""Makes an AppImage from the Linux archive: python tools/appimage.py <MechanizedRecomp-...-Linux-x64.tar.gz> [runtime]

Runs on Linux with mksquashfs (squashfs-tools). The AppImage holds what the archive holds, with a desktop entry and an icon. In front of
it stands AppImage's runtime, a small program that opens the rest. It is downloaded, unless a file is given, and has to be exactly the one below.
"""

import hashlib
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

HERE = Path(__file__).parent / "appimage"
RUNTIME = "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64"
SHA256 = "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"
PROGRAM = "MechanizedRecomp"
DESKTOP = f"""[Desktop Entry]
Type=Application
Name=MechanizedRecomp
Comment=A native version of Armored Core: Verdict Day, from your own disc image
Exec={PROGRAM}
Icon=mechanizedrecomp
Terminal=false
Categories=Game;
"""


def main(archive, runtime=None):
    archive = Path(archive)
    if runtime:
        start = Path(runtime).read_bytes()
    else:
        with urllib.request.urlopen(RUNTIME, timeout=60) as r:
            start = r.read()
    if hashlib.sha256(start).hexdigest() != SHA256:
        sys.exit("the AppImage runtime is not the expected file")
    out = archive.with_name(archive.name.removesuffix(".tar.gz") + ".AppImage")
    with tempfile.TemporaryDirectory() as scratch:
        inside = Path(scratch) / "AppDir"
        with tarfile.open(archive) as t:
            t.extractall(inside, filter="data")
        # A link, so that the program is found beside its files, also where somebody only unpacked them.
        (inside / "AppRun").symlink_to(PROGRAM)
        (inside / "mechanizedrecomp.desktop").write_text(DESKTOP, encoding="utf-8")
        icon = (HERE / "icon.png").read_bytes()
        (inside / "mechanizedrecomp.png").write_bytes(icon)
        (inside / ".DirIcon").write_bytes(icon)
        with (inside / "THIRD-PARTY-NOTICES.txt").open("a", encoding="utf-8") as f:
            f.write("\n\n" + "=" * 100 + f"\n\nThe AppImage runtime in front of this file system, {RUNTIME}\n"
                    "Its source: https://github.com/AppImage/type2-runtime/tree/20251108\n\n")
            f.write((HERE / "runtime-license.txt").read_text(encoding="utf-8"))
        packed = Path(scratch) / "packed"
        subprocess.run(["mksquashfs", inside, packed, "-root-owned", "-noappend", "-no-xattrs", "-comp", "zstd", "-quiet", "-no-progress"], check=True)
        out.write_bytes(start + packed.read_bytes())
        out.chmod(0o755)
        # The runtime's own reader has to find the same files again. This needs no FUSE.
        subprocess.run([out.resolve(), "--appimage-extract"], cwd=scratch, check=True, stdout=subprocess.DEVNULL)
        back = Path(scratch) / "squashfs-root"
        names = sorted(p.name for p in inside.iterdir())
        if names != sorted(p.name for p in back.iterdir()) or any((inside / n).read_bytes() != (back / n).read_bytes() for n in names):
            sys.exit("the AppImage does not hold what was put in")
    print(f"{out}: {out.stat().st_size} bytes")


if __name__ == "__main__":
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    main(*sys.argv[1:])
