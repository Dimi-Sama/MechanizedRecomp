# MechanizedRecomp

A static recompiler, in Rust, for the PlayStation 3 version of *Armored Core: Verdict Day*. Targets: Windows and Linux on
x86-64, with the Steam Deck as the performance yardstick.

**The game does not run yet.** What exists: disc and executable inspection, whole-program analysis of the PPU code, a
compiler that turns all of it into x86-64 code in seconds, and checks of that code against an independent interpreter.
There is no runtime, no graphics, no audio and no SPU recompiler. See [known limitations](docs/known-limitations.md).

No game data, firmware or keys are included. You need your own disc image and a decrypted `EBOOT.elf` made from it.

## Use

Rust 1.100 or later. Inputs go in `Iso/` and `work/`, which Git ignores.

    cargo build --release
    mech audit <disc.iso> <EBOOT.elf> <manifest.json>
    mech compare <a.iso> <a.elf> <b.iso> <b.elf> <report.md>
    mech report <manifest.json>... <report directory>
    mech recompile <EBOOT.elf> <output file>
    mech check <EBOOT.elf> [every Nth function] [seed]
    mech bench <EBOOT.elf> [every Nth function] [seed]
    cargo test --release        # needs no game data

## Read more

[Architecture](ARCHITECTURE.md) · [Roadmap](ROADMAP.md) · [Prior art](docs/prior-art.md) ·
[Decision: compile directly with Cranelift](docs/adr/0001-direct-native-code.md) · [Journal](docs/journal.md) ·
[Third-party code](THIRD_PARTY.md) · [Contributing](CONTRIBUTING.md) · generated reports in `reports/`
