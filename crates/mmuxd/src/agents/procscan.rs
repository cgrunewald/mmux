//! A pane's foreground program from the OS (CONTRACTS §2, a04): macOS libproc,
//! Linux `/proc`. Port of `mmux-cli` `hc::proc` (tty foreground process group,
//! then down through wrappers).

/// The program in front of a pane's terminal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fg {
    pub pid: u32,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
}

/// The foreground program of the pane whose root (shell) process is `root_pid`.
pub fn foreground(root_pid: u32) -> Option<Fg> {
    // stub: a04
    let _ = root_pid;
    None
}
