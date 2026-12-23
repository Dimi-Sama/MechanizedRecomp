# Contributing

- Never commit disc images, executables, firmware, keys, extracted assets or generated game code. Check `git status`.
- Nothing unsupported may pass silently: return an error or stop, and say what is missing. No fake success values.
- Do not copy code from the projects in `docs/prior-art.md`. Some have no license, one is GPL.
- Every `unsafe` block states why it is sound.
- Before sending a change: `cargo fmt --all`, `cargo clippy --release --all-targets`, `cargo test --release`. If you touched
  the analysis or the compiler, also `mech check` on each executable you own.
- A changed instruction needs a test that fails without the change.
- Figures in documents come from a command that anyone with the same inputs can run.
