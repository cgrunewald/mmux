"""Frame real captures without changing their layout or playback speed."""

import base64
import os
import subprocess
import sys
from pathlib import Path

root = Path(os.environ["VIDEO_WORK"])
raw = root / "raw"
ed = root / "ed"


def vector(file, w, h, body):
    source = f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">{body}</svg>'
    subprocess.run(["rsvg-convert", "-o", str(file)], input=source.encode(), check=True)


def run(*args):
    subprocess.run(["ffmpeg", "-v", "error", "-y", *map(str, args)], check=True)


def design(n):
    # The same three lights and placement as app/Resources/brand/icon.svg.
    art = """<defs>
    <linearGradient id="field" x2="0" y2="1"><stop stop-color="#151926"/><stop offset="1" stop-color="#06070c"/></linearGradient>
    <filter id="blur" x="-.3" y="-.5" width="1.6" height="2"><feGaussianBlur stdDeviation="32"/></filter></defs>
    <rect width="1920" height="1080" fill="url(#field)"/>"""
    for key, color, x, y, rx, ry in [
        ("blue", "#3d95ff", 34, 460, 820, 870),
        ("amber", "#ffa04a", 1870, 130, 620, 550),
        ("green", "#62d66c", 1890, 970, 660, 650),
    ]:
        art += f"""<radialGradient id="{key}"><stop stop-color="{color}" stop-opacity=".56"/>
        <stop offset=".46" stop-color="{color}" stop-opacity=".19"/>
        <stop offset="1" stop-color="{color}" stop-opacity="0"/></radialGradient>
        <ellipse cx="{x}" cy="{y}" rx="{rx}" ry="{ry}" fill="url(#{key})"/>"""
    # Machined, softly lit tracks follow the three edges of the app icon.
    for j in range(32):
        for color, path in [
            (
                "#77c2ff",
                f"M-40 {190 + 8 * j} C 195 {205 + j * 9} 147 {800 + j * 8} 540 {1150 + j * 6}",
            ),
            (
                "#ffb261",
                f"M{1400 + 9 * j} -20 Q {1660 + 3 * j} {327 + j * 4} 1950 {300 + j * 7}",
            ),
            (
                "#83eb8a",
                f"M{1170 + 9 * j} 1120 Q {1580 + 3 * j} {935 - j * 6} 1960 {844 - j * 7}",
            ),
        ]:
            art += f'<path d="{path}" stroke="{color}" stroke-opacity=".13" stroke-width="1" fill="none"/>'
    icon = Path(__file__).resolve().parents[4] / "site/public/media/icon.png"
    image = base64.b64encode(icon.read_bytes()).decode("ascii")
    lockup = f'<image xmlns:xlink="http://www.w3.org/1999/xlink" xlink:href="data:image/png;base64,{image}" x="844" y="170" width="232" height="232"/>'
    vector(ed / (n + "-bg.png"), 1920, 1080, art + lockup)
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
