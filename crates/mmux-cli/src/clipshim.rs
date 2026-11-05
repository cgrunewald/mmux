//! Clipboard shim (CONTRACTS §12): this binary under the names `xclip` and
//! `wl-paste`, first on `PATH` in mmux panes (`$MMUX_SHIM_DIR`), so programs
//! that read the clipboard image by shelling out get the Mac's.
//!
//! ```text
//! xclip -selection clipboard -t TARGETS -o     ─┐
//! xclip -selection clipboard -t image/png -o   ─┤ clip.get{pane: $MMUX_PANE} on $MMUXD_SOCKET
//! wl-paste --list-types | --type image/png     ─┘   ─▶ types / PNG bytes on stdout
//! anything else ─▶ exec the next real xclip / wl-paste on PATH (skipping $MMUX_SHIM_DIR), else exit 1
//! ```
//!
//! Stub until p06 fills it (`// stub: p06`).

/// `name` = `xclip` | `wl-paste` (argv\[0\]'s file name); `args` after argv\[0\]. Exit code.
pub fn run(name: &str, args: &[String]) -> i32 {
    let _ = args;
    eprintln!("{name}: no clipboard (mmux clipboard shim not implemented yet)"); // stub: p06
    1
}
