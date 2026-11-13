import os
import sys
from pathlib import Path

from plan import ctl

dest = Path(os.environ["DEST"])
root = Path(os.environ["VIDEO_WORK"])
for n in sys.argv[1:]:

    def c(*args, n=n):
        return ctl(n, *args)

    r = c("read")
    assert r["duration"] == 34
    vid = next(
        c["id"]
        for t in r["tracks"]
        for c in t["clips"]
        if c["kind"] == "video" and c["start"] == 2.5
    )
    x = {"skins": -0.022, "sonar": -0.022, "pinboard": 0, "parcel": 0.019}[n]
    for t in [15.6, 19.45]:
        c(
            "keyframe",
            "--clip",
            vid,
            "--at",
            t,
            "--scale",
            1.072,
            "--x",
            x,
            "--y",
            -0.008,
            "--ease",
            "in-out",
        )
    c("frame", 16, root / "ed" / f"{n}-16.png")
    c("seek", 4)
    print(c("save", "--label", "Field series · final"), flush=True)
    print(
        c("export", dest / "exports" / ("mmux-" + n + ".mp4"), "--high", "--wait"),
        flush=True,
    )
