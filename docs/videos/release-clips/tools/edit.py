"""Build new projects through Splice's supported editing commands only."""

import json
import os
import sys
from pathlib import Path

from plan import ctl, films

root = Path(os.environ["VIDEO_WORK"])
ed = root / "ed"


def score(name):
    # One theme, four arrangements. Notes are in quarter-note beats.
    parts = [[], [], [], [], []]

    def note(part, t, p, d, v):
        parts[part].append({"at": t, "pitch": p, "duration": d, "velocity": v})

    offset = {"skins": 0, "sonar": -2, "pinboard": 3, "parcel": 5}[name]
    for b in range(14):
        chord = [
            [48, 55, 59, 62],
            [45, 52, 55, 60],
            [41, 48, 55, 57],
            [43, 50, 57, 59],
        ][b % 4 if b < 12 else 0]
        a = [x + offset for x in chord]
        for p in a:
            note(0, b * 4, p, 4, 48)
        if b != 13:
            for i, k in enumerate([1, 3, 2, 1, 2, 0]):
                note(
                    1,
                    4 * b + [0, 0.75, 1.5, 2, 2.75, 3.5][i],
                    a[k] + 12,
                    0.46,
                    58 if i % 2 else 68,
                )
            note(2, b * 4, a[0] - 12, 2.9, 65)
        if 1 <= b < 12:
            note(3, b * 4, 36, 0.2, 56)
            note(3, b * 4 + 2.5, 36, 0.2, 44)
            for j in range(4):
                note(3, b * 4 + j + 0.5, 42, 0.18, 22 + j * 3)
        if b in (0, 4, 8, 12):
            for j in range(3):
                note(4, b * 4 + j * 0.5, a[[2, 3, 1][j]] + 24, 1.25, 64 - j * 6)
    inst = ["warm-pad", "electric-piano-1", "finger-bass", "drums", "celesta"]
    tracks = [
        {
            "id": n,
            "instrument": n,
            "gain": [0.6, 0.68, 0.68, 0.36, 0.5][i],
            "reverb": [0.63, 0.36, 0.08, 0.08, 0.62][i],
            "clips": [{"notes": parts[i]}],
        }
        for i, n in enumerate(inst)
    ]
    tracks[3]["drums"] = True
    return {
        "title": "Signal path · " + name,
        "tempo": 96,
        "meter": [4, 4],
        "tail": 2,
        "tracks": tracks,
    }


def scene(name, finish):
    f = films[name]
    a = f["accent"]

    def enter(t):
        return {"kind": "rise", "at": t, "duration": 0.48, "ease": "outCubic"}

    def label(y, words, size, at, mono=False, color="#f8f9ff"):
        return {
            "type": "text",
            "x": 960,
            "y": y,
            "text": words,
            "font": "Geist Mono" if mono else "Manrope",
            "bold": not mono,
            "size": size,
            "fill": color,
            "enter": enter(at),
        }

    layers = []
    for j, (x, y, w, h) in enumerate(
        [(929, 335, 56, 82), (993, 312, 52, 36), (993, 358, 52, 36)]
    ):
        layers.append(
            {
                "type": "rect",
                "x": x,
                "y": y,
                "width": w,
                "height": h,
                "radius": 9,
                "fill": ["#ffffff", a, "#ffffff88"][j],
                "enter": enter(0.08 + j * 0.07),
            }
        )
    layers.extend(
        [
            label(440, "mmux     /     " + f["title"].upper(), 26, 0.2, True, a),
            label(555, f["end"] if finish else f["hook"], 82, 0.35),
            label(
                686,
                "github.com/cgrunewald/mmux"
                if finish
                else "FIELD SERIES     /     0" + str(list(films).index(name) + 1),
                24,
                0.62,
                True,
            ),
            label(
                1011,
                (
                    "macOS    ·    Sample workspace"
                    if name == "skins"
                    else "Local test fleet    ·    Sample data"
                ),
                19,
                0.6,
                True,
                "#dee1ec",
            ),
        ]
    )
    dur = 3.5 if finish else 2.5
    return {
        "layers": [
            {
                "type": "group",
                "name": "Lockup",
                "exit": {"kind": "fade", "at": dur - 0.35, "duration": 0.35},
                "children": layers,
            }
        ]
    }


def build(n):
    f = films[n]

    def c(*args):
        return ctl(n, *args)

    r = c("read")
    assert r["duration"] == 0 and r["project"]["name"] == "mmux-" + n + "-20261212"

    def imp(p):
        for m in r["media"]:
            if m["file"] == str(p):
                return m["id"]
        reply = c("import", p)
        assert not reply["errors"], reply
        return reply["media"][0]["id"]

    def add(p, t, tr):
        return c("add", "--media", imp(p), "--at", t, "--track", tr)["clip"]["id"]

    bg = add(ed / (n + "-bg.png"), 0, 1)
    c("trim", "--clip", bg, "--start", 0, "--end", 34)
    vid = add(ed / (n + "-framed.mp4"), 2.5, 2)
    c(
        "look",
        "--clip",
        vid,
        "--enter",
        "fade",
        "--enter-for",
        0.38,
        "--exit",
        "fade",
        "--exit-for",
        0.35,
    )
    # One gentle push, around the action, returning before the final beat.
    x, y = (
        {"skins": -0.022, "sonar": -0.022, "pinboard": 0, "parcel": 0.019}[n],
        -0.008,
    )
    for t, s, dx, dy in [
        (2.5, 1, 0, 0),
        (11.6, 1, 0, 0),
        (15.6, 1.072, x, y),
        (19.45, 1.072, x, y),
        (23, 1, 0, 0),
    ]:
        c(
            "keyframe",
            "--clip",
            vid,
            "--at",
            t,
            "--scale",
            s,
            "--x",
            dx,
            "--y",
            dy,
            "--ease",
            "in-out",
        )
    for end in [False, True]:
        path = ed / (n + ("-close.json" if end else "-open.json"))
        path.write_text(json.dumps(scene(n, end)))
        c("scene", "check", "--file", path, "--duration", 3.5 if end else 2.5)
        c(
            "scene",
            "new",
            "--file",
            path,
            "--duration",
            3.5 if end else 2.5,
            "--at",
            30.5 if end else 0,
            "--name",
            "Outro" if end else "Opening",
            "--track",
            3,
            "--wait",
        )
    at = 2.5
    for i, (d, title, line, _) in enumerate(f["beats"], 1):
        add(root / "vo" / f"{n}-{i}.wav", at + 0.2, 5)
        c(
            "text",
            "--text",
            line,
            "--at",
            at + 0.08,
            "--duration",
            d - 0.16,
            "--track",
            4,
            "--font",
            "Manrope",
            "--size",
            29,
            "--bold",
            "--y",
            0.45,
            "--color",
            "#ffffff",
            "--box",
            "#0a101ded",
            "--enter",
            "fade",
            "--enter-for",
            0.24,
            "--exit",
            "fade",
            "--exit-for",
            0.22,
        )
        at += d
    p = ed / (n + "-score.json")
    p.write_text(json.dumps(score(n)))
    music = c("score", "new", "--file", p, "--at", 0, "--track", 6, "--wait")["clip"]
    c("trim", "--clip", music, "--start", 0, "--end", 34)
    c("volume", "--clip", music, "--value", 0.18)
    c("look", "--clip", music, "--exit", "fade", "--exit-for", 1.6)
    for s in (1.5, 5.5, 16, 26, 32):
        c("frame", s, ed / f"{n}-{s}.png")
    print(n, c("status")["duration"], flush=True)


for name in sys.argv[1:]:
    build(name)
