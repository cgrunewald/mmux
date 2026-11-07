#!/usr/bin/env python3
"""Output rates of a real agent CLI per phase (scripts/agents-real.sh, test only, stdlib only).

Runs CMD… in a pty (100x30), types PROMPT once the idle screen shows READY, answers every
permission prompt (BLOCKED) with KEY after HOLD seconds, and logs every output chunk. Then
prints, per phase, the byte rate in 1 s windows (the screen heuristic's active window):

  idle      before the prompt (after the first 3 s of drawing)
  working   from the prompt to the first permission prompt, and between prompts
  blocked   a permission prompt on screen, before its key (what a blinking glyph costs)

  rates.py READY BLOCKED KEY DONE -- CMD…      (regexes on the escape-stripped output)

Output: `phase <name>: windows=<n> min=<B/s> median=<B/s> max=<B/s>` lines, then
`threshold 160 B/s: …` saying which side of the threshold (screen.rs LOW_RATE_BPS) each sits on.
"""
import os
import pty
import re
import select
import signal
import struct
import sys
import fcntl
import termios
import time

ANSI = re.compile(rb"\x1b\[[0-9;?<>=]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(\x07|\x1b\\)|\x1b[P^_][^\x1b]*\x1b\\|\x1b[()][0-9A-Za-z]|\x1b[=>78DEHMNOZc]")
MOVE = re.compile(rb"\x1b\[[0-9;]*[CHfABDG]")
HOLD = float(os.environ.get("HOLD", "8"))
PROMPT = os.environ.get("PROMPT", "create the files")


def main():
    a = sys.argv[1:]
    sep = a.index("--")
    ready, blocked, key, done = re.compile(a[0].encode()), re.compile(a[1].encode()), a[2].encode().decode("unicode_escape").encode(), re.compile(a[3].encode())
    cmd = a[sep + 1:]
    pid, fd = pty.fork()
    if pid == 0:
        os.execvp(cmd[0], cmd)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))
    t0 = time.time()
    chunks = []  # (t, n, phase)
    phase = "launch"
    text = b""  # escape-stripped output since the last phase change
    blocked_at = None
    since = t0
    answered = 0
    end = t0 + 240
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.05)
        now = time.time()
        if r:
            try:
                b = os.read(fd, 65536)
            except OSError:
                break
            if not b:
                break
            chunks.append((now - t0, len(b), phase))
            # cursor moves separate words; every other escape is dropped
            text += ANSI.sub(b"", MOVE.sub(b" ", b))
        if phase == "launch" and ready.search(text) and now - t0 > 3:
            phase, text = "idle", b""
            idle_from = now
        elif phase == "idle" and now - idle_from > 6:
            os.write(fd, PROMPT.encode())
            time.sleep(0.4)
            os.write(fd, b"\r")
            phase, text, since = "working", b"", now
        elif phase == "working" and now - since > 1.5 and blocked.search(text):
            phase, text, blocked_at = "blocked", b"", now
        elif phase == "working" and done.search(text):
            phase, text = "after", b""
            after_from = now
        elif phase == "blocked" and now - blocked_at > HOLD:
            os.write(fd, key)
            answered += 1
            phase, text, since = "working", b"", now
        elif phase == "after" and now - after_from > 6:
            break
    try:
        os.kill(pid, signal.SIGTERM)
    except OSError:
        pass
    total = time.time() - t0
    print("prompts answered: %d, run %.1f s" % (answered, total))
    rates = {}
    # phase spells from the chunk stream's phase tags; 1 s windows sliding by 0.25 s, wholly
    # inside a spell, skipping the spell's first 0.5 s (the key's echo / the change's redraw)
    spells, cur = [], None
    for t, n, ph in chunks:
        if cur is None or cur[0] != ph:
            if cur:
                cur[2] = t
                spells.append(cur)
            cur = [ph, t, t]
        cur[2] = t
    if cur:
        spells.append(cur)
    for ph in ("idle", "working", "blocked", "after"):
        w = []
        for name, a0, a1 in spells:
            if name != ph:
                continue
            t = a0 + 0.5
            while t + 1 <= a1 + 0.001:
                w.append(sum(n for tt, n, _ in chunks if t <= tt < t + 1))
                t += 0.25
        if w:
            ws = sorted(w)
            rates[ph] = ws
            print("phase %-8s windows=%3d min=%5d median=%5d max=%5d B/s" % (ph, len(ws), ws[0], ws[len(ws) // 2], ws[-1]))
    lo = int(os.environ.get("LOW_RATE_BPS", "160"))  # crates/mmuxd/src/agents/screen.rs
    b = rates.get("blocked", [])
    wk = rates.get("working", [])
    print("threshold %d B/s: blocked windows above it: %d of %d; working windows below it: %d of %d" % (
        lo, sum(1 for x in b if x >= lo), len(b), sum(1 for x in wk if x < lo), len(wk)))


if __name__ == "__main__":
    main()
