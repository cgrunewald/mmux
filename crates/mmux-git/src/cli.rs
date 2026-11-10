//! `git` CLI for writes (worktree add/remove, stage, commit, checkout, fetch)
//! so hooks and config apply exactly as they would in a terminal.

use std::{path::Path, process::Stdio};

use tokio::{io::AsyncWriteExt, process::Command};

use crate::err::{internal, Result};

/// Output of a successful git run.
#[derive(Debug, Clone)]
pub struct GitOut {
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl GitOut {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Non-zero exit as a structured error.
#[derive(Debug, Clone)]
pub struct GitFailure {
    pub code: Option<i32>,
    pub stderr: String,
}

fn command(cwd: &Path, args: &[&str]) -> Command {
    let mut c = Command::new("git");
    c.args(args)
        .current_dir(cwd)
        // Never block on a credential/ssh prompt; there is no tty.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    c
}

/// Run git; `Ok(Err(..))` = git ran and failed.
pub async fn try_git(
    cwd: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
) -> Result<std::result::Result<GitOut, GitFailure>> {
    let mut c = command(cwd, args);
    if stdin.is_some() {
        c.stdin(Stdio::piped());
    }
    // argv[0] + subcommand only: later args can carry paths, refs or messages
    let sub = args.first().copied().unwrap_or("");
    let started = std::time::Instant::now();
    let mut child = c.spawn().map_err(|e| {
        tracing::warn!(cmd = "git", sub, err = %e, "git spawn failed");
        internal(format!("spawn git: {e}"))
    })?;
    if let Some(input) = stdin {
        let mut si = child.stdin.take().expect("piped");
        si.write_all(input)
            .await
            .map_err(|e| internal(format!("git stdin: {e}")))?;
        drop(si);
    }
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| internal(format!("git wait: {e}")))?;
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    let dur_ms = started.elapsed().as_millis() as u64;
    if out.status.success() {
        tracing::trace!(cmd = "git", sub, dur_ms, "git ok");
    } else {
        tracing::debug!(cmd = "git", sub, argc = args.len(), code = ?out.status.code(), dur_ms, "git exited non-zero");
    }
    Ok(if out.status.success() {
        Ok(GitOut {
            stdout: out.stdout,
            stderr,
        })
    } else {
        Err(GitFailure {
            code: out.status.code(),
            stderr,
        })
    })
}

/// Run git; failure -> `Internal` error carrying git's stderr.
pub async fn git(cwd: &Path, args: &[&str]) -> Result<GitOut> {
    git_stdin(cwd, args, None).await
}

pub async fn git_stdin(cwd: &Path, args: &[&str], stdin: Option<&[u8]>) -> Result<GitOut> {
    try_git(cwd, args, stdin)
        .await?
        .map_err(|f| internal(format!("git {}: {}", args.join(" "), f.stderr)))
}
