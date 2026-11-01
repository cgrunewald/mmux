# mmux shell integration (clean-room, MIT)

Written from the public OSC 7 (cwd as file:// URL) and OSC 133 (FinalTerm semantic prompt)
conventions. Emits:

| Sequence | When |
|---|---|
| `OSC 7 ; file://HOST/PATH ST` | every prompt (cwd) |
| `OSC 133 ; A ST` | prompt start |
| `OSC 133 ; B ST` | prompt end / input start |
| `OSC 133 ; C ST` | command output start (preexec) |
| `OSC 133 ; D ; EXIT ST` | command finished with exit status |
| `OSC 2 ; TITLE ST` | window title = running command / cwd |
| `OSC 1337 ; MmuxCmd=BASE64 ST` | the command line being run (used for "was running" on restore) |

mmuxd injects these by pointing `ZDOTDIR` (zsh), `--rcfile` (bash) or `XDG_DATA_DIRS`/`--init-command`
(fish) at this directory; each file sources the user's own config first.
Disable with `MMUX_SHELL_INTEGRATION=0`.
