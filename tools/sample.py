#!/usr/bin/env python3
"""Writes a sample snapshot and made-up shots for `lineside-board --shot`.

    python3 tools/sample.py /tmp/lineside-sample
    lineside-board --shot drawer.png /tmp/lineside-sample/snapshot.json today

The shots are flat drawings (a title bar and a few blocks in the suite's
colours), never a real screen, so nothing private lands in a picture.
"""

import json
import os
import struct
import sys
import time
import zlib

PALETTE = {
    "panel": (0x1E, 0x20, 0x24),
    "tile": (0x2A, 0x2D, 0x32),
    "frost": (0x88, 0xC0, 0xD0),
    "go": (0xA3, 0xBE, 0x8C),
    "caution": (0xEB, 0xCB, 0x8B),
    "stop": (0xEA, 0x85, 0x8E),
    "violet": (0xB4, 0x8E, 0xAD),
    "fg": (0xC5, 0xC8, 0xC6),
}


def png(path, w, h, blocks, bg):
    rows = []
    for y in range(h):
        row = bytearray()
        for x in range(w):
            c = bg
            for (bx, by, bw, bh, colour) in blocks:
                if bx <= x < bx + bw and by <= y < by + bh:
                    c = colour
            row += bytes(c)
        rows.append(b"\x00" + bytes(row))
    raw = zlib.compress(b"".join(rows), 6)

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n")
        f.write(chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)))
        f.write(chunk(b"IDAT", raw))
        f.write(chunk(b"IEND", b""))


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else "/tmp/lineside-sample"
    os.makedirs(out, exist_ok=True)
    now = int(time.time() * 1000)
    m = 60_000
    shots = [
        (733, 2 * m, "kitty", "plos-origins: make test", "/home/you/Sites/plos-origins", "frost", "region", None),
        (732, 31 * m, "godot", "Jackpot Science (DEBUG)", None, "caution", "window", "liner-notes"),
        (731, 74 * m, "google-chrome", "Pull request #12", None, "violet", "region", None),
        (730, 3 * 60 * m, "lineside-board", "Lineside", None, "go", "region", None),
        (729, 26 * 60 * m, "Slack", "Slack", None, "stop", "monitor", None),
        (728, 50 * 60 * m, "kitty", "nvim", "/home/you/Sites/telegraph", "frost", "region", None),
    ]
    out_shots = []
    for i, (sid, ago, app, title, repo, accent, mode, asked) in enumerate(shots):
        w, h = (320, 180) if mode != "window" else (300, 200)
        path = os.path.join(out, f"{sid}.png")
        a = PALETTE[accent]
        png(path, w, h, [
            (0, 0, w, 14, PALETTE["tile"]),
            (12, 28, w // 2, 10, a),
            (12, 48, w - 40, 6, PALETTE["fg"]),
            (12, 62, w - 80, 6, PALETTE["fg"]),
            (12, 76, w - 60, 6, PALETTE["fg"]),
            (w // 2 + 20, 100, w // 3, h // 3, a),
        ], PALETTE["panel"])
        out_shots.append({
            "id": sid, "path": path, "at": now - ago, "width": w * 4, "height": h * 4,
            "mode": mode, "app": app, "title": title, "workspace": str(1 + i % 3),
            "monitor": "DP-2", "repo": repo, "windows": [{"class": app, "title": title}],
            "asked": asked,
        })
    snapshot = {
        "level": "amber", "today": 4, "kept": 733, "shots": out_shots,
        "asks": [{"id": 9, "what": "the Telegraph drawer after the fix, with the agents lane open",
                  "cwd": "/home/you/Sites/liner-notes", "at": now - 2 * m, "until": now + 8 * m}],
        "picking": False, "now": now,
    }
    with open(os.path.join(out, "snapshot.json"), "w") as f:
        json.dump(snapshot, f, indent=1)
    print(os.path.join(out, "snapshot.json"))


if __name__ == "__main__":
    main()
