"""Frame real captures without changing their layout or playback speed."""

import os
import subprocess
import sys
from pathlib import Path

from plan import films

root = Path(os.environ["VIDEO_WORK"])
raw = root / "raw"
ed = root / "ed"


def vector(file, w, h, body):
    source = f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">{body}</svg>'
    subprocess.run(["rsvg-convert", "-o", str(file)], input=source.encode(), check=True)


def run(*args):
    subprocess.run(["ffmpeg", "-v", "error", "-y", *map(str, args)], check=True)


def design(n):
    color = films[n]["accent"]
    alt = {
        "pinboard": "#9a3b45",
        "parcel": "#d34937",
        "sonar": "#126ac7",
        "skins": "#6340b4",
    }[n]
    art = f'''<defs>
 <radialGradient id="halo"><stop stop-color="{color}" stop-opacity=".57"/><stop offset=".45" stop-color="{alt}" stop-opacity=".47"/><stop offset="1" stop-color="{alt}" stop-opacity="0"/></radialGradient>
 <linearGradient id="fill" x2="1" y2="1"><stop stop-color="#080d19"/><stop offset=".52" stop-color="#151b32"/><stop offset="1" stop-color="#070912"/></linearGradient>
 <filter id="blur" x="-.2" y="-.2" width="1.4" height="1.4"><feGaussianBlur stdDeviation="30"/></filter></defs>
 <rect width="1920" height="1080" fill="url(#fill)"/>
 <ellipse cx="255" cy="815" rx="1110" ry="640" fill="url(#halo)"/>
 <ellipse cx="1810" cy="249" rx="1040" ry="900" fill="url(#halo)"/>'''
    for j in range(96):
        art += f'<path d="M-40 {550 + j * 4} C 570 {1290 + j * 9} 1470 {130 - j * 11} 1970 {635 - j * 5}" stroke="{color}" opacity=".11" fill="none"/>'
    vector(ed / (n + "-bg.png"), 1920, 1080, art)
    art += '<rect x="184" y="61" width="1552" height="933" rx="35" filter="url(#blur)" fill="#000000" opacity=".68"/><rect x="188" y="47" width="1544" height="932" rx="25" stroke="#ffffff" opacity=".39" fill="none"/>'
    vector(ed / (n + "-shadow.png"), 1920, 1080, art)
    vector(
        ed / (n + "-mask.png"),
        1540,
        924,
        '<rect width="1540" height="924" fill="black"/><rect width="1540" height="924" rx="23" fill="white"/>',
    )


def native():
    tracks = []
    for skin, secs in [("atlas", 11), ("proof", 5), ("orbit", 12)]:
        frames = [l.split() for l in (raw / skin / "take.tsv").read_text().splitlines()]
        assert len(frames) > 20
        text = "ffconcat version 1.0\n"
        for i, (ts, img) in enumerate(frames[:-1]):
            text += f"file '{raw / skin / img}'\nduration {float(frames[i + 1][0]) - float(ts):.5f}\n"
        text += f"file '{raw / skin / frames[-1][1]}'\n"
        ff = ed / (skin + ".txt")
        ff.write_text(text)
        out = ed / (skin + ".mp4")
        run(
            "-f",
            "concat",
            "-safe",
            0,
            "-i",
            ff,
            "-vf",
            "fps=30,scale=2040:1224:flags=lanczos,format=yuv420p",
            "-t",
            secs,
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            12,
            out,
        )
        tracks.append(f"file '{out}'")
    (ed / "list.txt").write_text("\n".join(tracks))
    run(
        "-f",
        "concat",
        "-safe",
        0,
        "-i",
        ed / "list.txt",
        "-c",
        "copy",
        raw / "skins-1.mp4",
    )


for n in sys.argv[1:]:
    if n == "skins":
        native()
    design(n)
    take = 2 if n == "pinboard" else 1
    run(
        "-i",
        raw / f"{n}-{take}.mp4",
        "-loop",
        1,
        "-framerate",
        30,
        "-i",
        ed / (n + "-shadow.png"),
        "-loop",
        1,
        "-framerate",
        30,
        "-i",
        ed / (n + "-mask.png"),
        "-filter_complex",
        "[0:v]scale=1540:924:flags=lanczos,setsar=1,format=rgba[p];[2:v]format=gray[m];[p][m]alphamerge[win];[1:v][win]overlay=190:51:format=rgb,format=yuv420p",
        "-t",
        28,
        "-an",
        "-c:v",
        "libx264",
        "-crf",
        13,
        "-preset",
        "veryfast",
        "-movflags",
        "+faststart",
        ed / (n + "-framed.mp4"),
    )
    print(n, "framed", flush=True)
