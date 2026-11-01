#!/usr/bin/env python3
"""Drive an interactive shell in a real PTY and report the OSC sequences it emits."""
import os, pty, re, select, sys, time
D = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
shell = sys.argv[1]
env = dict(os.environ, MMUX_SHELL_INTEGRATION_DIR=D, TERM="xterm-256color", HOME=os.environ["HOME"])
argv = {"zsh": ["zsh", "-i"], "bash": ["bash", "--rcfile", f"{D}/bash/mmux.bash", "-i"],
        "fish": ["fish", "-i", "--init-command", f"source {D}/fish/vendor_conf.d/mmux.fish"]}[shell]
if shell == "zsh":
    env["MMUX_ORIG_ZDOTDIR"] = os.environ.get("ZDOTDIR", "")
    env["ZDOTDIR"] = f"{D}/zsh"
pid, fd = pty.fork()
if pid == 0:
    os.execvpe(argv[0], argv, env)
buf = b""
def pump(t):
    global buf
    end = time.time() + t
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            try: chunk = os.read(fd, 65536)
            except OSError: return
            buf += chunk
            # answer primary device attributes so shells that wait on terminal queries (fish 4) proceed
            if b"\x1b[0c" in chunk or b"\x1b[c" in chunk:
                os.write(fd, b"\x1b[?62;22c")
pump(float(os.environ.get("WAIT","2")))
for cmd in [b"cd /tmp\r", b"false\r", b"echo hi\r", b"exit\r"]:
    os.write(fd, cmd); pump(1.0)
seqs = re.findall(rb"\x1b\](7|133|1337|2);([^\x1b\x07]*)", buf)
for k, v in seqs:
    print(k.decode(), v.decode(errors="replace")[:60])
