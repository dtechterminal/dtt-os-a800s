#!/usr/bin/env python3
"""Find a node in a uiautomator dump by its text or content description.

    ui.py DUMP 'Library'          centre "x y" of the last node whose text or desc is exactly that
    ui.py DUMP '~speed cam'       the same, matching a case-insensitive substring
    ui.py --top DUMP 'Library'    "x y top" (top edge too, for scrolling a node into place)
    ui.py --list DUMP             every node with a text or desc, with its bounds
    ui.py --grep DUMP REGEX       the first regex match in any text or desc (group 1 if any)

Exit status 1 when nothing matches. The last match wins: in a dump that is the top-most node,
the one a user sees. Standard library only; run it with `python3 -I`.
"""
import re
import sys
import xml.etree.ElementTree as ET


def nodes(path):
    for n in ET.parse(path).iter("node"):
        b = re.findall(r"\d+", n.get("bounds", ""))
        if len(b) == 4:
            yield n.get("text", ""), n.get("content-desc", ""), tuple(map(int, b))


def find(path, want):
    sub = want.startswith("~")
    key = want[1:].lower() if sub else want
    hits = [b for t, d, b in nodes(path)
            if any((sub and key in v.lower()) or (not sub and v == key) for v in (t, d))]
    return hits[-1] if hits else None


def main(argv):
    if len(argv) >= 3 and argv[1] == "--list":
        for t, d, b in nodes(argv[2]):
            if t or d:
                print(f"{b} text={t!r} desc={d!r}")
        return 0
    if len(argv) >= 4 and argv[1] == "--grep":
        rx = re.compile(argv[3])
        for t, d, _ in nodes(argv[2]):
            for v in (t, d):
                m = rx.search(v)
                if m:
                    print(m.group(1) if m.groups() else m.group(0))
                    return 0
        return 1
    top = argv[1] == "--top"
    if top:
        argv = argv[1:]
    if len(argv) < 3:
        print(__doc__, file=sys.stderr)
        return 2
    hit = find(argv[1], argv[2])
    if hit is None:
        return 1
    x1, y1, x2, y2 = hit
    print((x1 + x2) // 2, (y1 + y2) // 2, *([y1] if top else []))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
