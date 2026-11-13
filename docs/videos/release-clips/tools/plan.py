import json
import subprocess
from pathlib import Path

here = Path(__file__).resolve().parent
films = json.loads((here / "films.json").read_text())


def ctl(name, *args):
    p = subprocess.run(
        ["splice", "ctl", "--project", "mmux-" + name + "-20261212", *map(str, args)],
        capture_output=True,
        check=False,
        text=True,
    )
    try:
        r = json.loads(p.stdout)
    except ValueError:
        raise RuntimeError(p.stderr or p.stdout)
    if not r.get("ok"):
        raise RuntimeError((args, r))
    return r


if __name__ == "__main__":
    for name, f in films.items():
        folder = here.parent / ("mmux-" + name)
        (folder / "runs").mkdir(parents=True, exist_ok=True)
        env = (
            "Native mmux 0.5.1 in the macOS VM with the sample workspace."
            if name == "skins"
            else "Real panel code in an isolated browser connected to five local mmux daemons. The transport adapter forwards requests to the Mac UI API. Data and node names are illustrative."
        )
        (folder / "scenario.md").write_text(
            "# "
            + f["title"]
            + "\n\n"
            + f["hook"]
            + " A 16:9 product reel for developers working across several machines. "
            + env
            + "\n\n## Storyboard\n\n"
            + "\n".join(
                f"{i}. **{title}** · {s}s — {detail}"
                for i, (s, title, _, detail) in enumerate(f["beats"], 1)
            )
            + "\n\nOpening title 2.5 seconds. Closing card 3.5 seconds. End on “"
            + f["end"]
            + "”\n"
        )
        (folder / "script.md").write_text(
            "# Screen take\n\n"
            + env
            + " Start with a fresh fixture. Capture at 16:9 output with room for captions below the picture.\n\n"
            + "\n".join(
                f"{i}. {title} — {detail}"
                for i, (_, title, _, detail) in enumerate(f["beats"], 1)
            )
            + "\n"
        )
        (folder / "transcript.md").write_text(
            "# "
            + f["title"]
            + " · narration\n\nLocal synthetic voice, Qwen3 TTS stock Aiden.\n\n"
            + "\n".join(
                f"{i}. {line}" for i, (_, _, line, _) in enumerate(f["beats"], 1)
            )
            + "\n"
        )
        status = ctl(name, "status")
        assert (
            status["duration"] == 0
            and status["project"]["name"] == "mmux-" + name + "-20261212"
        )
        ctl(name, "canvas", "--size", "1920x1080", "--fps", 60)
        beats = ctl(name, "story", "read")["story"]["beats"]
        for i, (s, title, line, detail) in enumerate(f["beats"], 1):
            if i <= len(beats):
                continue
            ctl(
                name,
                "story",
                "add",
                "--title",
                f"{i:02d}  {title}",
                "--duration",
                s + (2.5 if i == 1 else 3.5 if i == 5 else 0),
                "--story",
                f"L{i} {line}",
                "--capture",
                detail,
            )
        print(name, ctl(name, "story", "read")["story"]["length"], flush=True)
