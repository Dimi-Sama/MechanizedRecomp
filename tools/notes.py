"""Writes the notes of a release from CHANGELOG.md: python tools/notes.py beta|release

A beta gets what is under "Not released yet". A release gets what is under the version of Cargo.toml.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).parent.parent
BETA = """This is a beta: it was built from the branch `beta` and has been tried less than a release. Please report what goes wrong with
**Tools > Report a problem** in the launcher.
"""
BRING = """
You need your own disc image and decrypted files. Nothing of the game is in these archives. See the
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
