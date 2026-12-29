"""Writes the notes of a release from CHANGELOG.md: python tools/notes.py beta|release

A beta gets what is under "Not released yet". A release gets what is under the version of Cargo.toml.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).parent.parent
BETA = """**0.1 testing build for Windows and Linux x86-64, including Steam Deck.** A PS5 archive, if there is one below, is experimental.

Back up saves before testing. The campaign has not been played through. Please try losing and retrying a mission,
saving and reloading. The European test save showed Free Battle disabled offline. On Deck, start at 60 fps.
When reporting a slowdown, include the mission, location, hardware and whether it repeats on a second visit. Use **Tools > Report a problem** and review the zip before attaching it.
"""
BRING = """
You need your own disc image. RPCS3 decrypts files from it once; the launcher can download it for that. Nothing of the game is in these archives. See the
[guide](https://github.com/Dimi-Sama/MechanizedRecomp#getting-started).
"""


def section(text, title):
    parts = re.split(r"(?m)^## (.+)$", text)
    for name, body in zip(parts[1::2], parts[2::2]):
        if name.split(",")[0].strip() == title:
            return body.strip()
    return None


def main(kind):
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    version = re.search(r'(?m)^version = "(.+)"$', (ROOT / "Cargo.toml").read_text(encoding="utf-8"))[1]
    title = "Not released yet" if kind == "beta" else version
    body = section(text, title)
    if not body:
        sys.exit(f'CHANGELOG.md has nothing under "## {title}"')
    print((BETA + "\n" if kind == "beta" else "") + body + "\n" + BRING)


if __name__ == "__main__":
    if sys.argv[1:] not in (["beta"], ["release"]):
        sys.exit(__doc__)
    main(sys.argv[1])
