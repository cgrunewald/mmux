#![allow(dead_code)]
//! Temp-repo fixtures driving the real `git` binary.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Once,
    time::Duration,
};

use mmux_git::{Config, GitService};
use mmux_proto::{events::EventData, methods::RepoAddParams, model::Repo};
use tokio::sync::mpsc::UnboundedReceiver;

static ENV: Once = Once::new();

/// Isolate git from the developer's global/system config.
pub fn isolate() {
    ENV.call_once(|| unsafe {
        std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        std::env::set_var("GIT_AUTHOR_NAME", "Test");
        std::env::set_var("GIT_AUTHOR_EMAIL", "test@example.com");
        std::env::set_var("GIT_COMMITTER_NAME", "Test");
        std::env::set_var("GIT_COMMITTER_EMAIL", "test@example.com");
    });
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    isolate();
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}{}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub fn git_ok(dir: &Path, args: &[&str]) -> bool {
    isolate();
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub struct Fixture {
    pub _tmp: tempfile::TempDir,
    /// Parent dir (worktrees go in `<base>/repo.worktrees`).
    pub base: PathBuf,
    /// Main worktree (canonical).
    pub repo: PathBuf,
}

impl Fixture {
    /// `repo/` with one commit containing `a.txt` (10 lines) and `.gitignore`.
    pub fn new() -> Self {
        isolate();
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let repo = base.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), lines(1..=10)).unwrap();
        std::fs::write(repo.join(".gitignore"), "ignored/\n*.tmp\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        Self {
            _tmp: tmp,
            base,
            repo,
        }
    }

    pub fn write(&self, rel: &str, content: &str) {
        let p = self.repo.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    pub fn git(&self, args: &[&str]) -> String {
        git(&self.repo, args)
    }
}

pub fn lines(r: std::ops::RangeInclusive<u32>) -> String {
    r.map(|i| format!("line {i}\n")).collect()
}

pub fn service(watch: bool) -> (GitService, UnboundedReceiver<EventData>) {
    GitService::new(Config {
        watch,
        ..Default::default()
    })
}

pub async fn add(svc: &GitService, path: &Path) -> Repo {
    svc.repo_add(RepoAddParams {
        path: path.to_string_lossy().into_owned(),
    })
    .await
    .unwrap()
}

/// Wait for the first event matching `f`, up to `timeout`.
pub async fn wait_event<T>(
    rx: &mut UnboundedReceiver<EventData>,
    timeout: Duration,
    mut f: impl FnMut(&EventData) -> Option<T>,
) -> Option<T> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let ev = tokio::time::timeout_at(deadline, rx.recv()).await.ok()??;
        if let Some(t) = f(&ev) {
            return Some(t);
        }
    }
}

pub fn drain(rx: &mut UnboundedReceiver<EventData>) -> Vec<EventData> {
    let mut v = Vec::new();
    while let Ok(e) = rx.try_recv() {
        v.push(e);
    }
    v
}
