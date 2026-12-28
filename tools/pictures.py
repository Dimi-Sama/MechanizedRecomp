"""Read the start_NAME and end_NAME markers from a MECH_STATS log.

Run python tools/pictures.py LOG ... . Check the screenshots separately.
"""
import argparse
import re
from pathlib import Path

MARK = re.compile(r"^(start|end)_(\w+): ([\d.]+) s, (\d+) pictures")
SLOW = re.compile(r"^slow picture at .*?: ([\d.]+) ms,")


def compilation(line):
    return bool(re.search(r"; \d+ new (pipelines|SPU regions|shaders) in ", line))


def sections(lines):
    opened = {}
    for line in lines:
        if slow := SLOW.match(line):
            ms = float(slow[1])
            for _, _, times in opened.values():
                times.append((ms, compilation(line)))
        if mark := MARK.match(line):
            kind, name, seconds, count = mark.groups()
            if kind == "start":
                if name in opened:
                    raise ValueError(f"duplicate start_{name}")
                opened[name] = float(seconds), int(count), []
            else:
                if name not in opened:
                    raise ValueError(f"unmatched end_{name}")
                start, before, times = opened.pop(name)
                elapsed = float(seconds) - start
                if elapsed <= 0 or int(count) <= before:
                    raise ValueError(f"invalid interval {name}")
                yield name, (int(count) - before) / elapsed, times
    if opened:
        raise ValueError(f"unfinished intervals: {list(opened)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logs", nargs="+")
    for path in parser.parse_args().logs:
        print(path)
        print("interval     fps  logged   >=25ms   with builds   max logged ms")
        with Path(path).open(encoding="utf-8", errors="replace") as log:
            for label, fps, events in sections(log):
                high = sum(ms >= 25 for ms, _ in events)
                builds = sum(built for _, built in events)
                worst = max((ms for ms, _ in events), default=None)
                print(f"{label:10} {fps:5.1f} {len(events):7} {high:8} {builds:13} {worst or '-'}")
