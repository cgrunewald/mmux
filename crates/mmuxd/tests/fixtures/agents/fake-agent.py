#!/bin/sh
''''exec python3 -I "$0" "$@" # sh runs this; python3 sees a string (BusyBox env has no -S)'''
"""A stand-in for a coding agent CLI (claude, codex) in mmuxd tests.

Tests copy this file into a temp bin/ as `claude` or `codex`; the app name
is the basename it runs as. Steps of --script, comma separated:

  work:N   OSC working, then spinner lines for N seconds
  ask      OSC blocked, print "Do you want to proceed? (y/n)", read a line
  done     OSC done, print "? for shortcuts"
  idle     OSC idle, print "? for shortcuts"
  sleep:N  nothing for N seconds (quiet; no OSC)

After the script it waits on stdin (EOF ends it), like an agent at its
prompt. --osc emits OSC 7501 `state=<s>:app=<app>` at every step;
--hook-cmd runs `<cmd> <state>` through /bin/sh at every step with
FAKE_AGENT_STATE and FAKE_AGENT_APP set (a stand-in for agent hooks).
"""

import argparse
import os
import subprocess
import sys
import time

APP = os.path.basename(sys.argv[0]).split(".")[0] or "agent"
SPIN = "|/-\\"


def out(s):
    sys.stdout.write(s)
    sys.stdout.flush()


def state(args, s):
    if args.osc:
        out("\033]7501;state=%s:app=%s\007" % (s, APP))
    if args.hook_cmd:
        env = dict(os.environ, FAKE_AGENT_STATE=s, FAKE_AGENT_APP=APP)
        subprocess.run(["/bin/sh", "-c", args.hook_cmd + " " + s], env=env, check=False)


def main():
    p = argparse.ArgumentParser(prog=APP)
    p.add_argument("--osc", action="store_true")
    p.add_argument("--hook-cmd", default=None)
    p.add_argument("--script", default="")
    args = p.parse_args()

    for step in [s for s in args.script.split(",") if s]:
        name, _, arg = step.partition(":")
        if name == "work":
            state(args, "working")
            end = time.monotonic() + float(arg or "1")
            i = 0
            while time.monotonic() < end:
                out("%s Working... (%d)\r\n" % (SPIN[i % len(SPIN)], i))
                i += 1
                time.sleep(0.1)
        elif name == "ask":
            state(args, "blocked")
            out("Do you want to proceed? (y/n)\r\n")
            sys.stdin.readline()
        elif name == "sleep":
            time.sleep(float(arg or "1"))
        elif name in ("done", "idle"):
            state(args, name)
            out("? for shortcuts\r\n")
        else:
            sys.stderr.write("%s: unknown step %r\n" % (APP, step))
            return 2

    while sys.stdin.readline():
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
