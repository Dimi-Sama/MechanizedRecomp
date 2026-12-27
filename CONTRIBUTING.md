# Contributing

## Rules

- Never commit disc images, executables, firmware, keys, extracted assets or generated game code. Check `git status`.
- Nothing unsupported may pass silently: return an error or stop, and say what is missing. No fake success values.
- Do not copy code from the projects in `docs/prior-art.md`. Some have no license, one is GPL.
- Every `unsafe` block states why it is sound.
- Before sending a change: `cargo fmt --all`, `cargo clippy --release --all-targets`, `cargo test --release`. If you touched
  the analysis or the compiler, also `mech check` on each executable you own.
- A changed instruction needs a test that fails without the change.
- Figures in documents come from a command that anyone with the same inputs can run.
- Pictures in `docs/images` show the game running with this project, and only as many as the README needs. No textures, models, sounds or texts taken out of the game,
  and no pictures from emulators or videos of others.

## Branches

| Branch | What it is | What happens on a push |
|---|---|---|
| `dev` | Where work comes together. Pull requests go here | Format, clippy and tests on Windows and Linux |
| `beta` | What is being tried before a release. It only moves forward to a commit of `dev` | The same, then a pre-release `v<version>-beta.<n>` for Windows and Linux |
| `main` | The last release | The same checks. A release is started by hand |

Branches for one change begin at `dev` and are called `fix/...` or `feature/...`. Never push to `beta` or `main` directly.

**A beta:** write what is new under "Not released yet" in `CHANGELOG.md`, then

    git push origin dev:beta

**A release:** on `dev`, set the version in `Cargo.toml` and rename "Not released yet" in `CHANGELOG.md` to that version. Then

    git push origin dev:main

and start the workflow **Release** on `main`. It publishes the version of `Cargo.toml` with that part of the changelog. Afterwards raise the version on `dev` and
begin a new "Not released yet". `tools/package.py` makes the same archives without GitHub.

## Reports about problems

A zip from the launcher has the logs, `issue.md`, and maybe saves. To play from the same place:

    MechanizedRecomp --import=<zip>

or drop it on the launcher. It gets a new profile. Only files that look like saves of this game are taken, but the game's own code reads them, so be careful with zips
from people you do not know.
