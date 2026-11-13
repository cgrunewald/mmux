"""Original sample art sent by the example build machines, rendered with librsvg."""

import math
import os
import subprocess
from pathlib import Path

out = Path(os.environ["VIDEO_WORK"]) / "assets"
for idx, (name, bg, start, end) in enumerate(
    [
        ("Swell", "#122452", "#34b6ff", "#a5feea"),
        ("Helix", "#1a0e33", "#805dff", "#ffc0ef"),
        ("Tidal", "#002c30", "#2e9c91", "#d7f589"),
        ("Solar", "#341025", "#e63934", "#ffda74"),
    ]
):
    svg = f'<svg width="1440" height="960" xmlns="http://www.w3.org/2000/svg"><defs><linearGradient id="m" x1=".1" y1=".1" x2=".8" y2=".8"><stop stop-color="{end}"/><stop offset=".51" stop-color="{start}"/><stop offset="1" stop-color="{bg}"/></linearGradient><radialGradient id="b"><stop stop-color="{start}" stop-opacity=".38"/><stop offset="1" stop-color="{bg}"/></radialGradient></defs><rect width="1440" height="960" fill="url(#b)"/>'
    for j in range(190):
        v = j / 189
        a = v * math.pi * 2
        x = 720 + 238 * math.sin(a)
        y = 480 + 151 * math.cos(a * (idx % 2 + 1))
        w = 338 + 45 * math.sin(a * 3 + idx)
        h = 162 + 47 * math.cos(a * 2)
        rot = round((v * (1.5 + idx * 0.5) + idx * 0.15) * 180)
        if idx % 2:
            el = f'<rect x="{x - w}" y="{y - h}" width="{2 * w}" height="{2 * h}" rx="{[28, 74, 36, 162][idx]}"'
        else:
            el = f'<ellipse cx="{x}" cy="{y}" rx="{w}" ry="{h}"'
        svg += (
            el
            + f' transform="rotate({rot} {x} {y})" stroke="{end}" stroke-opacity=".37" stroke-width="1.6" fill="url(#m)"/>'
        )
    svg += f'<g font-family="Helvetica Neue" fill="white"><text x="52" y="82" font-size="49" letter-spacing="-2">{name}</text><text x="1380" y="80" text-anchor="end" font-size="21" letter-spacing="4">FORM    /    0{idx + 1}</text><text x="58" y="901" font-size="19" letter-spacing="4">STUDY   IN   MOTION</text><path stroke="white" stroke-width="2" d="M1332 891h50M1357 865v50"/></g></svg>'
    subprocess.run(
        ["rsvg-convert", "-o", str(out / (name + ".png"))],
        input=svg.encode(),
        check=True,
    )
