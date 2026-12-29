"""Makes a release archive: python tools/package.py <program> <system, like Windows-x64> <Rust target> <output folder> [version]

For the PS5 the program is the title's folder that tools/ps5/link_title.sh made, the system PS5 and the target x86_64-unknown-freebsd.

The archive holds the program, recomplauncher.json at its top, the licence, and the notices of everything that is built into the
program. Nothing of the game is in it. A .zip for Windows, a .tar.gz for others, where the program has to stay executable.
"""

import io
import json
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).parent.parent
FILES = ("license", "licence", "copying", "notice", "copyright", "unlicense", "ofl", "ufl")


def notices(target, manifest="Cargo.toml", program="mech-launcher"):
    """The license files of all crates that the program is built from."""
    command = ["cargo", "metadata", "--format-version=1", "--locked", "--filter-platform", target, "--manifest-path", manifest]
    data = json.loads(subprocess.run(command, cwd=ROOT, check=True, capture_output=True).stdout)
    packages = {p["id"]: p for p in data["packages"]}
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    todo = [i for i, p in packages.items() if p["name"] == program]
    version = packages[todo[0]]["version"]
    seen = set()
    while todo:
        n = todo.pop()
        if n in seen:
            continue
        seen.add(n)
        # Only what is linked: neither tests nor build scripts.
        todo += [d["pkg"] for d in nodes[n]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    parts, texts, without = [], {}, []
    for p in sorted((packages[i] for i in seen), key=lambda p: p["name"]):
        if p["source"] is None:
            # Ours, but parts may come from elsewhere.
            for f in sorted(Path(p["manifest_path"]).parent.glob("LICENSE-*")):
                texts.setdefault(f.read_text(encoding="utf-8").strip(), []).append(f"Parts of {p['name']}")
            continue
        folder = Path(p["manifest_path"]).parent
        found = [f for f in sorted(folder.rglob("*")) if f.is_file() and f.name.lower().startswith(FILES) and f.suffix != ".rs"]
        name = f"{p['name']} {p['version']}: {p['license']}, {p['repository'] or 'no address'}"
        if not found:
            without.append(name)
        for f in found:
            texts.setdefault(f.read_text(encoding="utf-8", errors="replace").strip(), []).append(name)
    for f in sorted((ROOT / "crates/mech-launcher/fonts").glob("*-OFL.txt")):
        texts.setdefault(f.read_text(encoding="utf-8").strip(), []).append(f"The font {f.name.removesuffix('-OFL.txt')}")
    for text, names in texts.items():
        parts.append("\n".join(dict.fromkeys(names)) + "\n\n" + text)
    if without:
        parts.append("These come without a license file of their own:\n" + "\n".join(without))
    return version, ("\n\n" + "=" * 100 + "\n\n").join(parts) + "\n"


def title(folder, target, out, version):
    """The archive for the PS5: the title's folder with the notices in it."""
    folder = Path(folder)
    own, text = notices(target, "tools/ps5/game_title/Cargo.toml", "mech-game-title")
    native = folder.with_name(f"{folder.name}-native-notices.txt").read_text(encoding="utf-8", errors="replace")
    path = Path(out) / f"MechanizedRecomp-v{version or own}-PS5.zip"
    Path(out).mkdir(parents=True, exist_ok=True)
    # By name, so that nothing gets in that was only lying there.
    files = ["eboot.bin", "sce_module/libc.prx", "sce_sys/icon0.png", "sce_sys/param.json"]
    # Not every title has a background and music.
    more = ["sce_sys/pic0.dds", "sce_sys/pic1.dds", "sce_sys/pic1.png", "sce_sys/snd0.at9"]
    files += [f for f in more if (folder / f).exists()]
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for f in files:
            z.write(folder / f, f"{folder.name}/{f}")
        z.write(ROOT / "docs/ps5-install.md", f"{folder.name}/README.txt")
        z.write(ROOT / "LICENSE", f"{folder.name}/LICENSE.txt")
        z.writestr(f"{folder.name}/THIRD-PARTY-NOTICES.txt", native + text)
    print(f"{path}: {path.stat().st_size} bytes, {len(native + text)} characters of notices")


def main(program, system, target, out, version=None):
    if system == "PS5":
        return title(program, target, out, version)
    own, text = notices(target)
    version = version or own
    program = Path(program)
    name = f"MechanizedRecomp-v{version}-{system}"
    files = [
        (program.name, program.read_bytes(), 0o755),
        ("recomplauncher.json", (ROOT / "recomplauncher.json").read_bytes(), 0o644),
        ("LICENSE.txt", (ROOT / "LICENSE").read_bytes(), 0o644),
        ("THIRD-PARTY-NOTICES.txt", text.encode(), 0o644),
    ]
    Path(out).mkdir(parents=True, exist_ok=True)
    if program.suffix == ".exe":
        path = Path(out) / f"{name}.zip"
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
            for n, data, _ in files:
                z.writestr(n, data)
    else:
        path = Path(out) / f"{name}.tar.gz"
        with tarfile.open(path, "w:gz") as t:
            for n, data, mode in files:
                i = tarfile.TarInfo(n)
                i.size, i.mode = len(data), mode
                t.addfile(i, io.BytesIO(data))
    print(f"{path}: {path.stat().st_size} bytes, {len(text)} characters of notices")


if __name__ == "__main__":
    if len(sys.argv) not in (5, 6):
        sys.exit(__doc__)
    main(*sys.argv[1:])
