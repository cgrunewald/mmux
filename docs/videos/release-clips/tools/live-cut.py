#!/usr/bin/env python3
"""Cut a live take (tools/live.sh) into a field-series film with no narration.

  python3 live-cut.py <pinboard|sonar|parcel> <take dir> <out.mp4> [--ss 1.0]

The take dir holds take.mov (a screencapture of the guest's whole 3200x1800 screen) and beats.tsv
(seconds from the first beat, label). The Signal edition's Splice project supplies the opening and
end scenes, the background and the score (read from the project and Splice's media cache, never
written). The mmux window is cut out of the screen as it is: no retiming, no retouching. Each beat
gets a caption under the window naming the machine it happens on.
"""
import json, os, sqlite3, subprocess, sys, tempfile
from pathlib import Path
from xml.sax.saxutils import escape

SIGNAL = Path.home() / "Movies/Splice/videos/release-clips/signal"
CACHE = Path.home() / "Library/Caches/Splice/media"
W, H, FPS = 1920, 1080, 60
OPEN, OUTRO = 2.5, 3.5
# the window inside the 2x screen recording (live.sh: WIN=1560x860 at the guest's 1600x900 points)
CROP = (3120, 1564, 40, 61)
WIN_W = 1760
WIN_H = round(WIN_W * CROP[1] / CROP[0] / 2) * 2
WIN_X, WIN_Y = (W - WIN_W) // 2, 46
RADIUS = 12
# the sidebar's machine colors
NODE = {"mac": "#3d9bff", "atlas": "#e8833a", "omarchy": "#7cc04a", "beads-hub": "#e0559b", "devbox-7": "#a98bff"}


def assets(name):
    db = sqlite3.connect(f"file:{SIGNAL / f'mmux-{name}-signal.splice'}?mode=ro", uri=True)
    project = json.loads(db.execute("select project from versions order by id desc limit 1").fetchone()[0])
    by = {m["name"]: CACHE / f"{m['hash']}.{m['ext']}" for m in project["media"]}
    score = next(v for k, v in by.items() if k.startswith("Signal path"))
    out = {"bg": by[f"{name}-bg.png"], "open": by["Opening"], "outro": by["Outro"], "score": score}
    if name == "skins":
        out["framed"] = by["skins-framed.mp4"]
    for k, p in out.items():
        if not p.exists():
            sys.exit(f"{k}: {p} is not in Splice's cache (open the project in Splice once)")
    return out


# skins has no live take: the Signal project's framed screen recording of the three skins
# (already on the background), with these beats
SKINS = [(0.08, "Atlas: every machine and every session in one sidebar"),
         (5.08, "Focus: one pane takes the whole workspace"),
         (11.08, "Proof: the diff beside the code"),
         (16.08, "Orbit: which agents are working, which are done"),
         (22.08, "Same sessions, three skins")]


def beats(take):
    rows = [l.split("\t", 1) for l in (take / "beats.tsv").read_text().splitlines() if l.strip()]
    rows = [(float(t), s.strip()) for t, s in rows]
    end = next(t for t, s in rows if s == "end")
    steps = [(t, s) for t, s in rows if s not in ("start", "end")]
    return steps, end


def svg_png(svg, path, tmp):
    src = tmp / (path.stem + ".svg")
    src.write_text(svg)
    subprocess.run(["rsvg-convert", "-o", str(path), str(src)], check=True)


def label_svg(text, i, n):
    who, _, what = text.partition(": ")
    who = who.lower() if who.lower() in NODE else who
    color = NODE.get(who, "#e8e6e3")
    y = 52
    return f"""<svg xmlns="http://www.w3.org/2000/svg" xml:space="preserve" width="{W}" height="90">
  <text x="{WIN_X + 4}" y="{y}" font-family="Geist Mono" font-size="30" font-weight="500" fill="#e8e6e3"><tspan fill="{color}">{escape(who)}</tspan><tspan fill="#8b8f98"> · </tspan><tspan>{escape(what)}</tspan></text>
  <text x="{WIN_X + WIN_W - 4}" y="{y}" text-anchor="end" font-family="Geist Mono" font-size="24" fill="#8b8f98">{i:02d} / {n:02d}</text>
</svg>"""


def main():
    a = sys.argv[1:]
    ss = 1.0
    if "--ss" in a:
        i = a.index("--ss"); ss = float(a[i + 1]); del a[i:i + 2]
    name, take, out = a[0], Path(a[1]), Path(a[2])
    src = assets(name)
    framed = name == "skins"
    steps, end = (SKINS, 27.4) if framed else beats(take)
    L = round(end + 0.6, 2)
    total = OPEN + L + OUTRO
    tmp = Path(tempfile.mkdtemp(prefix=f"cut-{name}-"))

    svg_png(f"""<svg xmlns="http://www.w3.org/2000/svg" width="{WIN_W}" height="{WIN_H}">
  <rect width="{WIN_W}" height="{WIN_H}" fill="black"/>
  <rect width="{WIN_W}" height="{WIN_H}" rx="{RADIUS}" fill="white"/></svg>""", tmp / "mask.png", tmp)
    svg_png(f"""<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}">
  <defs><filter id="b" x="-10%" y="-10%" width="120%" height="120%"><feGaussianBlur stdDeviation="18"/></filter></defs>
  <rect x="{WIN_X}" y="{WIN_Y + 14}" width="{WIN_W}" height="{WIN_H}" rx="{RADIUS}" fill="black" fill-opacity="0.55" filter="url(#b)"/></svg>""",
            tmp / "shadow.png", tmp)
    labels = []
    for i, (t, text) in enumerate(steps):
        nxt = steps[i + 1][0] if i + 1 < len(steps) else end + 0.6
        p = tmp / f"label{i}.png"
        svg_png(label_svg(text, i + 1, len(steps)), p, tmp)
        labels.append((p, OPEN + t, OPEN + nxt))

    inp = ["-loop", "1", "-framerate", str(FPS), "-t", f"{total}", "-i", str(src["bg"]),
           "-i", str(src["open"]), "-i", str(src["outro"]),
           *(["-t", f"{L}", "-i", str(src["framed"])] if framed else ["-ss", f"{ss}", "-t", f"{L}", "-i", str(take / "take.mov")]),
           "-loop", "1", "-framerate", str(FPS), "-t", f"{L}", "-i", str(tmp / "mask.png"),
           "-loop", "1", "-framerate", str(FPS), "-t", f"{total}", "-i", str(tmp / "shadow.png")]
    for p, t0, t1 in labels:
        inp += ["-loop", "1", "-framerate", str(FPS), "-t", f"{t1 - t0:.3f}", "-i", str(p)]
    inp += ["-i", str(src["score"])]
    score_i = 6 + len(labels)

    cw, ch, cx, cy = CROP
    fades = f"fade=in:st=0:d=0.35:alpha=1,fade=out:st={L - 0.35:.3f}:d=0.35:alpha=1,setpts=PTS+{OPEN}/TB[win]"
    if framed:  # full canvas, its own matte and window shadow
        win = [f"[3]scale={W}:{H},fps={FPS},format=rgba,{fades}", "[4]nullsink", "[5]nullsink", "[bg]null[b0]"]
        at, label_y = (0, 0), H - 104
    else:  # the window cut out of the screen, rounded, on a shadow
        win = [f"[3]crop={cw}:{ch}:{cx}:{cy},scale={WIN_W}:{WIN_H}:flags=lanczos,fps={FPS},format=rgba[w]",
               "[4]format=gray[m]", f"[w][m]alphamerge,{fades}",
               f"[5]format=rgba,fade=in:st={OPEN}:d=0.35:alpha=1,fade=out:st={OPEN + L - 0.35:.3f}:d=0.35:alpha=1[sh]",
               "[bg][sh]overlay=0:0[b0]"]
        at, label_y = (WIN_X, WIN_Y), WIN_Y + WIN_H + 14
    f = [f"[0]scale={W}:{H},format=rgba[bg]", *win,
         f"[b0][win]overlay={at[0]}:{at[1]}:eof_action=pass[b1]",
         "[b1][1]overlay=0:0:eof_action=pass[b2]",
         f"[2]setpts=PTS+{OPEN + L}/TB[ou]",
         "[b2][ou]overlay=0:0:eof_action=pass[v0]"]
    last = "v0"
    for i, (p, t0, t1) in enumerate(labels):
        d = t1 - t0
        f.append(f"[{6 + i}]format=rgba,fade=in:st=0:d=0.25:alpha=1,fade=out:st={max(0, d - 0.25):.3f}:d=0.25:alpha=1,setpts=PTS+{t0:.3f}/TB[l{i}]")
        f.append(f"[{last}][l{i}]overlay=0:{label_y}:eof_action=pass[v{i + 1}]")
        last = f"v{i + 1}"
    f.append(f"[{last}]format=yuv420p,trim=0:{total:.3f}[v]")
    f.append(f"[{score_i}]atrim=0:{total:.3f},afade=in:d=0.4,afade=out:st={total - 2.5:.3f}:d=2.5,loudnorm=I=-20:TP=-2:LRA=11,aresample=48000[a]")

    out.parent.mkdir(parents=True, exist_ok=True)
    cmd = ["ffmpeg", "-loglevel", "error", "-y", *inp, "-filter_complex", ";".join(f), "-map", "[v]", "-map", "[a]",
           "-r", str(FPS), "-c:v", "libx264", "-preset", "slow", "-crf", "18", "-pix_fmt", "yuv420p",
           "-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart", "-t", f"{total:.3f}", str(out)]
    subprocess.run(cmd, check=True)
    print(f"{out}: {total:.1f} s, {len(steps)} beats, {L:.1f} s of {src['framed'] if framed else take / 'take.mov'}")


if __name__ == "__main__":
    main()
