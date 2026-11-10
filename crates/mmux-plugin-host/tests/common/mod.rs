#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mmux_plugin_host::{HostChannels, HostConfig, PluginHost};
use mmux_proto::model::GitSummary;
use mmux_proto::{ErrorCode, EventData, RpcError};
use tokio::sync::mpsc;

/// Fixture plugin binary. `MMUX_TEST_PLUGIN_BIN` overrides (cross-built runs). Warmed (executed once, no
/// deadline) so the OS's first-exec scan is not paid inside a timed `initialize` handshake.
pub fn fixture_bin() -> PathBuf {
    let p = std::env::var_os("MMUX_TEST_PLUGIN_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_mmux-plugin-fixture")));
    mmux_testkit::warm(&p);
    p
}

/// Repo root. `MMUX_REPO_ROOT` overrides (cross-built runs).
pub fn repo_root() -> PathBuf {
    std::env::var_os("MMUX_REPO_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

pub struct Spec<'a> {
    pub name: &'a str,
    pub mode: &'a str,
    pub permissions: &'a [&'a str],
    pub activation: &'a [&'a str],
    pub limits: &'a str,
    /// `[bus] serve` patterns.
    pub serve: &'a [&'a str],
}

impl Default for Spec<'_> {
    fn default() -> Self { Spec { name: "fx", mode: "normal", permissions: &[], activation: &[], limits: "", serve: &[] } }
}

pub fn manifest(s: &Spec<'_>) -> String {
    let q = |v: &[&str]| v.iter().map(|x| format!("{x:?}")).collect::<Vec<_>>().join(", ");
    let n = s.name;
    let mut t = format!(
        "name = {n:?}\nversion = \"0.0.1\"\nexec = [{:?}, {:?}]\nactivation = [{}]\npermissions = [{}]\n",
        fixture_bin().display().to_string(),
        s.mode,
        q(s.activation),
        q(s.permissions)
    );
    for c in ["init", "echo", "call", "hang", "crash", "notify", "events", "burst", "flood"] {
        t += &format!("\n[[contributes.commands]]\nid = \"{n}.{c}\"\ntitle = \"{c}\"\n");
    }
    for (v, k) in [("good", "markdown"), ("bad", "tree"), ("wrongkind", "tree")] {
        t += &format!("\n[[contributes.views]]\nid = \"{n}.{v}\"\ntitle = \"{v}\"\nlocation = \"sidebar.worktree\"\nkind = \"{k}\"\n");
    }
    if !s.serve.is_empty() {
        t += &format!("\n[bus]\nserve = [{}]\n", q(s.serve));
    }
    if !s.limits.is_empty() {
        t += &format!("\n[limits]\n{}\n", s.limits);
    }
    t
}

pub fn write_plugin(dir: &Path, s: &Spec<'_>) -> PathBuf {
    let d = dir.join(s.name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("plugin.toml"), manifest(s)).unwrap();
    d
}

/// Calls the fake daemon received (method names).
pub type Log = Arc<Mutex<Vec<String>>>;

pub struct Env {
    pub tmp: tempfile::TempDir,
    pub host: PluginHost,
    pub events: mpsc::UnboundedReceiver<EventData>,
    pub log: Log,
}

pub fn plugins_dir(tmp: &tempfile::TempDir) -> PathBuf { tmp.path().join("plugins") }

/// Test host config. `rpc_timeout` (which also bounds a plugin's start + `initialize`) is a cap that only a
/// broken plugin reaches: on a loaded machine a fresh plugin can take seconds to start. Tests about the
/// timeout itself set their own.
pub fn config(tmp: &tempfile::TempDir) -> HostConfig {
    let mut c = HostConfig::new(plugins_dir(tmp));
    c.rpc_timeout = Duration::from_secs(30);
    c.watchdog_interval = Duration::from_millis(50);
    c
}

/// Fake daemon: answers `git.status` with branch `feature`, everything else NotFound.
pub fn serve_daemon(ch: HostChannels) -> (mpsc::UnboundedReceiver<EventData>, Log) {
    let log: Log = Arc::default();
    let l = log.clone();
    let mut req = ch.requests;
    tokio::spawn(async move {
        while let Some(r) = req.recv().await {
            l.lock().unwrap().push(r.method.clone());
            if r.method == "pane.decorate" {
                let src = json(&r.params)["source"].as_str().unwrap_or_default().to_owned();
                l.lock().unwrap().push(format!("source={src}"));
            }
            let res = match r.method.as_str() {
                "git.status" => Ok(mmux_proto::value::to_value(&GitSummary {
                    branch: Some("feature".into()),
                    ahead: 1,
                    ..Default::default()
                })
                .unwrap()),
                m => Err(RpcError::new(ErrorCode::NotFound, format!("fake daemon: {m}"))),
            };
            let _ = r.reply.send(res);
        }
    });
    (ch.events, log)
}

pub async fn env_with(tmp: tempfile::TempDir, cfg: HostConfig) -> Env {
    let (host, ch) = PluginHost::new(cfg);
    let (events, log) = serve_daemon(ch);
    host.load_dir().await;
    Env { tmp, host, events, log }
}

pub async fn env(specs: &[Spec<'_>]) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    for s in specs {
        write_plugin(&plugins_dir(&tmp), s);
    }
    let cfg = config(&tmp);
    env_with(tmp, cfg).await
}

/// Wait for an event matching `pred` (skipping others). `secs` is a cap (at least 30 s, times
/// `MMUX_TEST_TIME_SCALE`) that only a missing event reaches: the wait ends as soon as the event comes.
pub async fn wait_event(rx: &mut mpsc::UnboundedReceiver<EventData>, secs: u64, pred: impl Fn(&EventData) -> bool) -> EventData {
    let fut = async {
        loop {
            let e = rx.recv().await.expect("event channel open");
            if pred(&e) {
                return e;
            }
        }
    };
    tokio::time::timeout(mmux_testkit::scaled(Duration::from_secs(secs.max(30))), fut).await.expect("timed out waiting for event")
}

pub fn notify_text(e: &EventData) -> Option<&str> {
    match e {
        EventData::PluginNotify(n) => Some(n.text.as_str()),
        _ => None,
    }
}

pub fn json(v: &mmux_proto::Value) -> serde_json::Value { mmux_plugin_host::convert::mp_to_json(v) }
pub fn mp(v: serde_json::Value) -> mmux_proto::Value { mmux_plugin_host::convert::json_to_mp(&v) }
