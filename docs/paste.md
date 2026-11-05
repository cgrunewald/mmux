# mmux paste: images and files onto any machine

⌘V or drop an image or a file onto a pane, and mmux puts the file on **that pane's machine** and types
its path into the pane. It works for every program that takes a path: Claude Code, Codex, vim, a shell.
An opt-in clipboard bridge also lets Linux programs that read the clipboard with `xclip` / `wl-paste`
get the Mac's image (Claude Code's Ctrl+V). Seams: `harness/agents/CONTRACTS.md` §10–§12.

## 1. How a paste goes

```text
 ⌘V · drop · `paste image` · herdr Ctrl+V / terminal.paste_image · `mmux ctl paste-image`
   │  Swift collects the pasteboard: PNG, TIFF → PNG, image files, any files ([paste] max_edge downscales)
   ▼
 core: the pane's machine
   ├─ this Mac ──────────► copy into the local paste dir (no daemon call)
   ├─ mmuxd without files ► error toast "atlas: mmuxd can't receive files · update with `mmux host test atlas`"
   └─ mmuxd with files ──► sha256 → file.put.begin (same sha there? skip the bytes)
                           → 256 KiB chunks, ≤ 4 in flight, progress toast ≥ 512 KiB
                           → commit: the daemon checks size + sha256, then renames into place
   ▼
 the paths, joined by spaces, each shell-quoted only if needed, plus ONE trailing space,
 typed as ONE paste (bracketed when the program turned on bracketed paste, mode 2004)
```

1. **Text only** on the pasteboard: ⌘V types the text (bracketed when the pane asks). Rich text that
   also carries a TIFF rendering stays a text paste. A drop of an image always uploads.
2. The trailing space keeps two pastes in a row (or a path and what you type next) separate words,
   as Terminal.app and iTerm2 do for a dropped file. It is part of the paste, inside the brackets.
   Text ⌘V is typed exactly as copied, and the `agent_ctrl_v` path sends only Ctrl+V (`\x16`).
3. Nothing is typed until every file is committed. Pane closed or host gone mid-upload → the upload is
   aborted, the part file deleted, an error toast, nothing typed. A connection that drops mid-upload
   (daemon killed, network cut) reads `paste failed · lost connection to atlas`; the transport's own
   words are in the app log at debug.
4. The foreground program is `ssh` / `mosh` / `et` (a nested remote, not an mmux host): a warning toast
   "path is on atlas, the pane runs ssh", and the path is still typed.
5. A Codex pane gets the path too, with a warning: Codex documents image paste into its composer and
   `-i/--image`, not a typed path (learn.chatgpt.com, Codex image inputs).

## 2. Where files go, limits, cleanup

| | |
| --- | --- |
| Dir on the pane's machine | macOS `~/Library/Caches/mmux/paste`; Linux `$XDG_CACHE_HOME/mmux/paste` or `~/.cache/mmux/paste` (0700, files 0600) |
| Name | `<sha8>-<name>`: the name reduced to `[A-Za-z0-9._-]`, ≤ 64 B, extension from the type (`image/png` → `.png`) |
| Max file | 64 MiB; ≤ 8 open uploads per connection; an upload idle 60 s is aborted |
| Kept | 7 days (`daemon.toml` `[paste] keep_days`), then oldest first while the dir is over 512 MiB |
| Same file again | found by sha: no bytes sent, the same path typed |

`config.toml`:

```toml
[paste]
enabled = true            # false: ⌘V of an image does nothing special
max_edge = 0              # px; > 0 downscales images (long edge) before upload
clipboard_bridge = false  # §3
agent_ctrl_v = false      # claude on Linux with the bridge on: stage the image and send Ctrl+V instead of a path
```

## 3. The clipboard bridge (Linux, opt-in)

Some programs don't take a path: they read the clipboard. On a Linux host mmuxd puts a shim first on
every pane's `PATH` (`$XDG_DATA_HOME/mmux/shim/bin/{xclip,wl-paste}` → `mmux`). It answers exactly:

- `xclip -selection clipboard -t TARGETS -o`, `xclip -selection clipboard -t image/png -o`
- `wl-paste --list-types`, `wl-paste --type image/png` (and `-t`)

Anything else, and every "no" from the bridge (off, no Ctrl+V, rate limited, no image, timeout), runs the
real `xclip` / `wl-paste` further down `PATH`, so a Linux desktop's own clipboard keeps working; with no
real tool it exits 1 with nothing on stdout.

```text
 pane: xclip … -o ─► shim ─clip.get─► mmuxd ─clip.request─► app: gate? ─ yes ─► Mac pasteboard PNG
                                                                        └ no ─► the real xclip, else exit 1
       ◄── PNG bytes on stdout ◄── file (uploaded with file.put) ◄── clip.reply ◄──┘
```

The gate (app side): the bridge is on (`[paste] clipboard_bridge = true` or palette
`paste clipboard-bridge on`) **and** you pressed Ctrl+V in that pane in the last 3 s; at most one image per
pane per 2 s. A program can't read your clipboard on its own; a 5 s timeout ends any wait.

**Who may ask (mmuxd side).** `$MMUX_PANE` is only a claim: any process of your user (another pane, cron,
a script) can set it to the pane you're pasting into. So mmuxd serves `clip.get` only to **a process of
that pane**. It takes the caller's pid from the unix socket at accept (Linux `SO_PEERCRED`, macOS
`LOCAL_PEEREPID`) together with that process's start time, and at the request:

1. the pid must still name the process that connected (same start time: macOS `proc_pidinfo`, Linux
   `/proc/<pid>/stat` field 22), else "exited (or its pid now names another process)";
2. and the process must be the pane's: its session is the pane shell's session, **or** its controlling
   terminal is the pane's pty, **or** the pane's shell is among its ancestors (ppid chain, so a pane
   program's `setsid` child still counts).

None of these can be faked by another process of the same user (a session is joined only by being born
into it, a controlling terminal can't be taken without root, the parent is set by the kernel). Anything
else gets `PermissionDenied` before the app is asked, even right after your Ctrl+V there, and the shim
falls through to the real tool as for any "no". QUIC callers and plugins never can. A pane process that
`setsid`s **and** double-forks so init/launchd adopts it loses all three and is refused.

`agent.report` (hooks, `mmux agents report`) uses the same check with one addition, so a forged
`$MMUX_PANE` can't fake or hide another pane's needs-you:

| caller | `agent.report` on pane B | `clip.get` on pane B |
| --- | --- | --- |
| a process of pane B (Claude/Codex hooks are children of the agent) | ok | served |
| a process of pane A with `$MMUX_PANE` (or the address) of B | `PermissionDenied` | `PermissionDenied` |
| a local process outside every pane of this mmuxd: the app on this Mac, the `mmuxd bridge` the app's ssh starts, `mmux ctl` tooling | ok (the app's connection) | `PermissionDenied` |
| no local process: the app over QUIC (mTLS-pinned) | ok | `PermissionDenied` |
| a plugin | `PermissionDenied` | `PermissionDenied` |
| a pid that exited / was reused since it connected | `PermissionDenied` | `PermissionDenied` |

Limits, on purpose: a process of your user outside every pane (cron, another ssh login, a pane process
that escaped as above) still counts as "the app" for `agent.report`; the daemon can't tell it from the
app's own bridge, and it could write OSC 7501 to the pane's pty device (owner-writable) anyway. A report
only sets a chip/alert; no data leaves. The clipboard (data leaves the Mac) has no such exception.

**Covered:** Claude Code on Linux hosts when its Ctrl+V reads the clipboard with `xclip` or `wl-paste`
(public docs: code.claude.com/docs/en/interactive-mode "Ctrl+V pastes an image"; CHANGELOG 2.0.52 falls back
to `wl-paste`, 2.1.332 names `wl-clipboard`/`xclip` when it can't read an image).

**Not covered** (use path paste, the default, which works for all of these):

1. Codex: its clipboard library talks to X11/Wayland directly, not through `xclip`.
2. macOS remote hosts (`osascript` / NSPasteboard there).
3. Programs that need `DISPLAY` / `WAYLAND_DISPLAY` before they try; mmux never sets them.
4. Claude Code builds that read the clipboard with their native image-paste add-on (CHANGELOG 2.1.239:
   native image paste add-ons, also on Alpine/musl) instead of running `xclip` / `wl-paste`.
5. Claude Code taking its "over SSH" path (CHANGELOG 2.1.314: pasting an image over SSH to a Linux machine
   now says to copy the file over and paste its path). See §4.
6. Nested ssh: a pane that runs `ssh other-box` reads other-box's clipboard, not this shim.

## 4. SSH_CONNECTION in panes (decision)

When mmuxd was started over ssh (the usual remote host), its panes inherit `SSH_CONNECTION` / `SSH_TTY`
(checked on a Linux mmuxd: the pane printed the daemon's `SSH_CONNECTION`). Claude Code's docs don't say
how it decides it is "over SSH"; if it uses these variables it skips `xclip` and the bridge is not asked.

**Decision: mmux leaves them as they are.** Removing them would change every other program in the pane
(prompts, git, tmux, scripts that branch on SSH) for one undocumented heuristic, and Claude Code's own
advice for that case — copy the file over, paste its path — is exactly what path paste does by default.
If the bridge doesn't answer for an agent, path paste still works.

## 5. Try it, prove it

- `scripts/paste-demo.sh`: two real daemons (mac, atlas); a 4 MiB PNG + a TIFF land on atlas with the
  same sha and the claude pane gets one bracketed paste of both quoted paths; an old daemon refuses;
  the bridge on a real Linux mmuxd (docker), and `MMUX_PANE` forged right after Ctrl+V from another
  pane and from `docker exec` getting nothing; herdr's `terminal.paste_image`; the VM toasts.
  `MMUX_PASTE_NEGATIVE=corrupt` flips one byte and must fail at step 1 (`sha256 mismatch`, nothing typed).
- `scripts/vm-run.sh 'scripts/os-e2e.sh'` part 4: real ⌘V key events: text → the text, an image → the
  upload's path.
- `harness/agents/check` runs the demo and its negative control.
