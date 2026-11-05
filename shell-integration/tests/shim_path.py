#!/usr/bin/env python3
"""Clipboard shim on PATH (CONTRACTS §12 item 1): an rc file that sets PATH=/usr/bin:/bin
must not drop $MMUX_SHIM_DIR; after startup it is first on PATH, exactly once.

Usage: shim_path.py [bash|zsh|fish ...]   (default: every one installed). Exit 0 = pass.
Runs each shell interactively in a PTY, as mmuxd injects it, with a temp HOME."""
import os, pty, re, select, shutil, sys, tempfile, time

D = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RC = {"bash": (".bashrc", "PATH=/usr/bin:/bin\n"),
      "zsh": (".zshrc", "PATH=/usr/bin:/bin\n"),
      "fish": (".config/fish/config.fish", "set -gx PATH /usr/bin /bin\n")}
SHOW = {"bash": 'echo "MMUXPATH=$PATH"\r', "zsh": 'echo "MMUXPATH=$PATH"\r',
        "fish": 'echo MMUXPATH=(string join : $PATH)\r'}


def drive(shell, home, shim):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("MMUX", "ZDOTDIR", "XDG_CONFIG_HOME"))}
    env.update(HOME=home, TERM="xterm-256color", MMUX_SHELL_INTEGRATION_DIR=D,
               PATH=f"{shim}:/usr/bin:/bin", XDG_CONFIG_HOME=os.path.join(home, ".config"))
    if shim:
        env["MMUX_SHIM_DIR"] = shim
    exe = shutil.which(shell)
    argv = {"zsh": [exe, "-i"], "bash": [exe, "--rcfile", f"{D}/bash/mmux.bash", "-i"],
            "fish": [exe, "-i", "--init-command", f"source {D}/fish/vendor_conf.d/mmux.fish"]}[shell]
    if shell == "zsh":
        env["MMUX_ORIG_ZDOTDIR"] = ""
        env["ZDOTDIR"] = f"{D}/zsh"
    pid, fd = pty.fork()
    if pid == 0:
        os.execve(exe, argv, env)
    buf = b""

    def pump(t, until=None):
        nonlocal buf
        end = time.time() + t
        while time.time() < end:
            r, _, _ = select.select([fd], [], [], 0.05)
            if r:
                try:
                    chunk = os.read(fd, 65536)
                except OSError:
                    return
                buf += chunk
                if b"\x1b[0c" in chunk or b"\x1b[c" in chunk:
                    os.write(fd, b"\x1b[?62;22c")  # fish 4 waits for device attributes
            if until and re.search(until, buf):
                return
    pump(float(os.environ.get("WAIT", "2")))
    os.write(fd, SHOW[shell].encode())
    pump(5, rb"MMUXPATH=[^\r\n]*\r?\n")
    os.write(fd, b"exit\r")
    pump(1)
    try:
        os.kill(pid, 9)
    except OSError:
        pass
    os.waitpid(pid, 0)
    # the echoed command line has `$PATH` / `(string`; the output line has the value
    m = [x for x in re.findall(rb"MMUXPATH=([^\r\n\x1b]*)", buf) if b"$" not in x and b"(" not in x]
    return m[-1].decode() if m else None


def main():
    shells = sys.argv[1:] or [s for s in RC if shutil.which(s)]
    fails = 0
    for shell in shells:
        with tempfile.TemporaryDirectory(prefix="mmsh") as t:
            home, shim = os.path.join(t, "home"), os.path.join(t, "shim dir")
            os.makedirs(shim)
            rc, body = RC[shell]
            os.makedirs(os.path.dirname(os.path.join(home, rc)), exist_ok=True)
            with open(os.path.join(home, rc), "w") as f:
                f.write(body)
            got = drive(shell, home, shim)
            ok = got is not None and got.split(":")[0] == shim and got.split(":").count(shim) == 1 \
                and got.split(":")[1:] == ["/usr/bin", "/bin"]
            print(f"{'ok  ' if ok else 'FAIL'} {shell}: rc resets PATH, shim set   -> {got!r}")
            fails += not ok
            # control: without MMUX_SHIM_DIR the rc's PATH stands
            got = drive(shell, home, "")
            ok = got == "/usr/bin:/bin"
            print(f"{'ok  ' if ok else 'FAIL'} {shell}: rc resets PATH, no shim   -> {got!r}")
            fails += not ok
    sys.exit(1 if fails or not shells else 0)


if __name__ == "__main__":
    main()
