"""Make a MECH_CONTROL file for the USA tutorial, starting with setup done and no pilot.

Run python tools/street.py OUTPUT_DIR. Use a fresh directory per run. Start the
game with a disposable copy of the save and MECH_CONTROL=OUTPUT_DIR/control.txt.
The script enters a pilot name and can cause the game to autosave.
"""
import argparse
from pathlib import Path


def route(folder, rate):
    yield "wait 9"
    yield "rate 60"
    yield "refresh 240"
    # Count flips before each button, through the pilot and team screens.
    for count, button in [
        (120, "cross"), (93, "right"), (31, "cross"), (372, "start"),
        (310, "cross"), (310, "start"), (248, "cross"), (310, "right"),
        (25, "cross"), (74, "left"), (25, "cross"), (74, "left"),
        (25, "cross"), (434, "cross"), (248, "down"), (31, "cross"),
        (93, "name"), (93, "up"), (25, "cross"), (372, "cross"),
        (124, "cross"), (248, "down"), (25, "down"), (25, "right"),
        (25, "cross"), (155, "left"), (25, "cross"), (558, "cross"),
    ]:
        yield f"pictures {count}"
        yield "text Mecha" if button == "name" else f"press {button} 0.07"

    yield from ("rate 60", "refresh 119.88", "wait 17", f"rate {rate}", "refresh 240")
    yield from ("press cross", "wait 1", f"shot {folder}/begin.png", "wait 1")
    yield from ("say start_view", "wait 4", "say end_view", "press cross", "wait .4")
    for step in range(22):
        if step in (0, 1, 2, 3, 4, 5, 6, 8, 10, 12, 15, 18, 20):
            yield from ("press cross", "wait .3")
        yield f"say start_{step}"
        yield from ("press ly-&l1 .15", "press ly-&l2&r2 2.5")
        if step in (0, 2, 4):
            yield "press ly-&cross .35"
        if step in (7, 11, 15, 19):
            yield "press ly-&rx+ .2"
        yield "press ly-&r2&l2 2"
        yield f"say end_{step}"
        if step % 2:
            yield from (f"shot {folder}/step{step:02}.png", "wait .7")
    yield from (f"shot {folder}/end.png", "wait 1", "quit")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("--rate", type=int, default=1000, choices=(30, 60, 90, 120, 1000))
    args = parser.parse_args()
    if any(c.isspace() for c in str(args.folder)):
        parser.error("MECH_CONTROL needs screenshot paths without spaces")
    args.folder.mkdir(parents=True)
    (args.folder / "control.txt").write_text(
        "\n".join(route(args.folder.as_posix(), args.rate)) + "\n", encoding="utf-8"
    )
