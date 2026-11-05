#!/usr/bin/env python3
"""Attach to an mmux pane in a pty, resize it, and print when output arrived after the resize.

  resize.py TARGET COLSxROWS COLSxROWS [SECONDS]   e.g. resize.py local:cl 100x30 132x44 6
Prints `resized +<ms>: <bytes> B` per output chunk after the size change, then detaches (C-\\ d).
"""
import fcntl, os, pty, select, signal, struct, sys, termios, time

target, a, b = sys.argv[1], sys.argv[2], sys.argv[3]
secs = float(sys.argv[4]) if len(sys.argv) > 4 else 6.0


def size(fd, s):
    c, r = (int(x) for x in s.split("x"))
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", r, c, 0, 0))


pid, fd = pty.fork()
if pid == 0:
    os.execvp("mmux", ["mmux", "attach", target])
size(fd, a)
os.kill(pid, signal.SIGWINCH)


def drain(t, log=None, t0=0.0):
    end = time.time() + t
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            try:
                n = len(os.read(fd, 65536))
            except OSError:
                return
            if log is not None:
                log.append((int((time.time() - t0) * 1000), n))


drain(3.0)
log = []
t0 = time.time()
size(fd, b)
os.kill(pid, signal.SIGWINCH)
drain(secs, log, t0)
for ms, n in log:
    print("resized +%dms: %d B" % (ms, n))
print("total %d B, last at +%dms" % (sum(n for _, n in log), log[-1][0] if log else -1))
os.write(fd, b"\x1c" + b"d")
drain(1.0)
