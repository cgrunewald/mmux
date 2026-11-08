//! f52: `mmux agents ls --sessions | tag | release | events | watch --sessions` (CONTRACTS §17,
//! §18.5) as the built binary, against two in-process mmuxd daemons named in a temp config.toml
//! (temp HOME, XDG_*, CLAUDE_CONFIG_DIR, CODEX_HOME; nothing real is touched).
//!
//! ```text
//!   test process: mmuxd alpha + beta (in-process, /tmp sockets), TestClient per daemon (= the user)
//!   sessions:     agents.start{generic, sh -c 'exec cat', tags} on the control socket (no real harness)
//!   config.toml:  [hosts.alpha|beta|gone] command connector = `mmux daemon bridge --socket …`
//!   mmux agents ls --sessions --json [--tag k=v] [--node n] ─▶ records + machine
//!   mmux agents tag <id> k=v --rm k   ─▶ (finds the machine) agents.tag ─▶ record
//!   human types into the pane ─▶ mode human ─▶ mmux agents release <id> ─▶ mode auto (+ events)
//! ```
//! Every wait is a condition wait with a generous ceiling ([`WAIT`]); no fixed sleeps.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_proto::methods::{m, PaneAttachParams};
use mmuxd::{server, testclient::TestClient, Config, Daemon};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};

const MMUX: &str = env!("CARGO_BIN_EXE_mmux");
/// Ceiling for condition waits (returns as soon as the condition holds).
const WAIT: Duration = Duration::from_secs(45);

fn tmp(prefix: &str) -> tempfile::TempDir { tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").unwrap() }

/// One in-process daemon.
struct D {
    dir: tempfile::TempDir,
    sock: PathBuf,
    _daemon: Arc<Daemon>,
}

impl D {
    fn start() -> D {
        let dir = tmp("mas");
        let sock = dir.path().join("d.sock");
        let mut cfg = Config::new(sock.clone());
        cfg.state_dir = dir.path().join("state");
        cfg.shell_integration_dir = Some(dir.path().join("si"));
        cfg.plugins_dir = Some(dir.path().join("plugins"));
        let daemon = Daemon::new(cfg);
        tokio::spawn(server::serve(daemon.clone(), server::bind(&sock).unwrap()));
        std::fs::create_dir_all(dir.path().join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(MMUX, dir.path().join(".local/bin/mmuxd")).unwrap();
        D { dir, sock, _daemon: daemon }
    }

    async fn client(&self) -> TestClient {
        let mut c = TestClient::connect(&self.sock).await.unwrap();
        c.hello().await.unwrap();
        c
    }
}

/// The user's call on the control socket.
async fn user(c: &mut TestClient, method: &str, params: Value) -> Result<Value, mmux_proto::RpcError> {
    let p = mmux_proto::value::to_value(&params).unwrap();
    c.call_raw(method, p).await.unwrap().map(|v| mmux_proto::value::from_value::<Value>(&v).unwrap())
}

/// A generic session (`sh -c 'exec cat'`) with `tags`: its record.
async fn start(c: &mut TestClient, tags: Value) -> Value {
    user(c, "agents.start", json!({"harness": "generic", "args": ["/bin/sh", "-c", "exec cat"], "tags": tags})).await.unwrap_or_else(|e| panic!("agents.start: {e:?}"))
}

async fn get(c: &mut TestClient, id: &str) -> Value { user(c, "agents.sessions.get", json!({"session": id})).await.unwrap() }

async fn wait_for<T>(what: &str, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    let end = Instant::now() + WAIT;
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(Instant::now() < end, "{what}: not within {WAIT:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Temp home with config.toml naming the daemons (and `gone`, a machine whose socket is not there).
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new(hosts: &[(&str, &D)], gone: bool) -> Home {
        let home = Home { dir: tmp("mhs") };
        let mut cfg = String::new();
        let mut add = |n: &str, sock: &Path, h: &Path| {
            cfg += &format!(
                "[hosts.{n}]\nconnect = \"{n}\"\n[connectors.{n}]\nkind = \"command\"\nstream = \"'{MMUX}' daemon bridge --socket '{}'\"\nexec = \"HOME='{}' sh -c {{cmd}}\"\n",
                sock.display(),
                h.display()
            );
        };
        for (n, d) in hosts {
            add(n, &d.sock, d.dir.path());
        }
        if gone {
            add("gone", &home.p().join("nothing.sock"), home.p());
        }
        std::fs::write(home.p().join("config.toml"), cfg).unwrap();
        home
    }

    fn p(&self) -> &Path { self.dir.path() }

    fn cmd(&self, args: &[&str]) -> tokio::process::Command {
        let mut c = tokio::process::Command::new(MMUX);
        c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        for k in ["XDG_RUNTIME_DIR", "XDG_STATE_HOME", "MMUXD_SOCKET", "MMUX_PANE", "MMUX_VERBOSE"] {
            c.env_remove(k);
        }
        let p = self.p();
        for (k, v) in [
            ("HOME", p.to_path_buf()),
            ("XDG_CONFIG_HOME", p.join("cfg")),
            ("XDG_CACHE_HOME", p.join("cache")),
            ("XDG_DATA_HOME", p.join("data")),
            ("CLAUDE_CONFIG_DIR", p.join("claude")),
            ("CODEX_HOME", p.join("codex")),
            ("MMUX_CONFIG", p.join("config.toml")),
            ("MMUX_CTL", p.join("no-app.sock")),
            ("MMUX_SOCKET", p.join("no-local.sock")),
        ] {
            c.env(k, v);
        }
        c.env("MMUX_BOOTSTRAP", "never").env("MMUX_AGENTS_TTY", "0");
        c
    }

    /// (exit code, stdout, stderr)
    async fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = tokio::time::timeout(WAIT * 2, self.cmd(args).output()).await.expect("mmux hung").unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    }

    /// Exit 0 and a JSON stdout.
    async fn json(&self, args: &[&str]) -> Value {
        let (code, out, err) = self.run(args).await;
        assert_eq!(code, 0, "{args:?}: {err}");
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?}: not JSON ({e}): {out}\n{err}"))
    }
}

fn ids(rows: &Value) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = rows.as_array().unwrap().iter().map(|r| (r["machine"].as_str().unwrap().to_owned(), r["id"].as_str().unwrap().to_owned())).collect();
    v.sort();
    v
}

#[tokio::test(flavor = "multi_thread")]
async fn ls_lists_sessions_on_every_machine_with_filters_and_json_shape() {
    let (alpha, beta) = (D::start(), D::start());
    let home = Home::new(&[("alpha", &alpha), ("beta", &beta)], false);
    let (mut ca, mut cb) = (alpha.client().await, beta.client().await);
    let a = start(&mut ca, json!({"job": "7", "team": "web"})).await;
    let b = start(&mut cb, json!({"job": "8"})).await;
    let (ia, ib) = (a["id"].as_str().unwrap().to_owned(), b["id"].as_str().unwrap().to_owned());

    // every machine, the record + machine
    let rows = home.json(&["agents", "ls", "--sessions", "--json"]).await;
    assert_eq!(ids(&rows), [("alpha".to_owned(), ia.clone()), ("beta".to_owned(), ib.clone())], "{rows}");
    let ra = rows.as_array().unwrap().iter().find(|r| r["id"] == ia.as_str()).unwrap();
    for k in ["id", "node", "pane", "address", "harness", "cwd", "argv_hint", "started_by", "controller", "mode", "state", "tags", "created_ms", "updated_ms", "seq", "machine"] {
        assert!(ra.get(k).is_some(), "row lacks `{k}`: {ra}");
    }
    assert_eq!((ra["harness"].as_str(), ra["started_by"]["kind"].as_str(), ra["mode"].as_str(), &ra["controller"]), (Some("generic"), Some("human"), Some("auto"), &Value::Null), "{ra}");
    assert_eq!(ra["tags"], json!({"job": "7", "team": "web"}));
    assert!(ia.starts_with("as-") && ra["address"].as_str().unwrap().starts_with('t'), "{ra}");

    // filters (AND; `--tag k` = any value); `json` + flags is the same path
    assert_eq!(ids(&home.json(&["agents", "ls", "--tag", "job=7", "--json"]).await), [("alpha".to_owned(), ia.clone())]);
    assert_eq!(ids(&home.json(&["agents", "json", "--tag", "job"]).await).len(), 2);
    assert_eq!(ids(&home.json(&["agents", "ls", "--tag", "team", "--tag", "job=8", "--json"]).await), []);
    assert_eq!(ids(&home.json(&["agents", "ls", "--harness", "generic", "--started-by", "human", "--json"]).await).len(), 2);
    assert_eq!(home.json(&["agents", "ls", "--harness=claude", "--json"]).await, json!([]));
    assert_eq!(home.json(&["agents", "ls", "--controller", "beads-fleet", "--json"]).await, json!([]));
    // --node narrows to one machine; --all-nodes is every machine (the default)
    assert_eq!(ids(&home.json(&["agents", "ls", "--sessions", "--node", "beta", "--json"]).await), [("beta".to_owned(), ib.clone())]);
    assert_eq!(ids(&home.json(&["agents", "sessions", "--all-nodes", "--json"]).await).len(), 2);
    assert_eq!(home.run(&["agents", "ls", "--sessions", "--all-nodes", "--node", "beta"]).await.0, 2);

    // table: header + one row per session, tags as k=v
    let (code, out, err) = home.run(&["agents", "ls", "--sessions"]).await;
    assert_eq!(code, 0, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0].split_whitespace().collect::<Vec<_>>(), ["MACHINE", "SESSION", "HARNESS", "STATE", "MODE", "BY", "CONTROLLER", "PANE", "AGE", "TAGS"], "{out}");
    assert_eq!(lines.len(), 3, "{out}");
    let la = lines.iter().find(|l| l.contains(&ia)).unwrap();
    assert!(la.starts_with("alpha") && la.contains("generic") && la.contains("human") && la.ends_with("job=7 team=web"), "{la}");
    let (code, out, _) = home.run(&["agents", "ls", "--tag", "nope"]).await;
    assert_eq!((code, out.as_str()), (0, "no agent sessions\n"));
    // the old agent list is untouched without session flags (no agents running: "no agents")
    let (code, out, _) = home.run(&["agents", "ls"]).await;
    assert_eq!((code, out.as_str()), (0, "no agents\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn tag_release_and_events_find_the_machine_and_map_errors() {
    let (alpha, beta) = (D::start(), D::start());
    let home = Home::new(&[("alpha", &alpha), ("beta", &beta)], false);
    let mut cb = beta.client().await;
    let rec = start(&mut cb, json!({"job": "8"})).await;
    let (id, pane) = (rec["id"].as_str().unwrap().to_owned(), rec["pane"].as_str().unwrap().to_owned());

    // tag: no --node, the CLI finds beta; set + remove in one call
    let r = home.json(&["agents", "tag", &id, "team=api", "prio=high", "--rm", "job", "--json"]).await;
    assert_eq!((r["machine"].as_str(), &r["tags"]), (Some("beta"), &json!({"team": "api", "prio": "high"})), "{r}");
    assert_eq!(get(&mut cb, &id).await["tags"], json!({"team": "api", "prio": "high"}));
    let (code, out, err) = home.run(&["agents", "tag", &id, "--rm", "prio", "--node", "beta"]).await;
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with(&format!("beta  {id}")) && out.contains("team=api") && !out.contains("prio"), "{out}");
    // bad input / no such session / usage (§13: 2 usage or bad input, 6 not found)
    let (code, _, err) = home.run(&["agents", "tag", &id, "Bad Key=1"]).await;
    assert_eq!(code, 2, "bad tag key: {err}");
    assert!(err.contains("bad_tag"), "{err}");
    let (code, _, err) = home.run(&["agents", "tag", "as-01ARZ3NDEKTSV4RRFFQ69G5FAV", "a=b"]).await;
    assert_eq!(code, 6, "{err}");
    assert!(err.contains("no agent session"), "{err}");
    assert_eq!(home.run(&["agents", "tag", &id]).await.0, 2, "nothing to change");
    assert_eq!(home.run(&["agents", "tag", &id, "novalue"]).await.0, 2);
    // asking the wrong machine is "not there", not a hang
    assert_eq!(home.run(&["agents", "release", &id, "--node", "alpha"]).await.0, 6);

    // a human types into the pane → mode human; `release` gives control back
    let mut human = beta.client().await;
    let att = human.ok::<m::PaneAttach>(&PaneAttachParams { pane: pane.parse().unwrap(), resume_seq: None }).await;
    human.credit(att.channel, human.window).await.unwrap();
    human.input(att.channel, b"typed by a human\r").await.unwrap();
    wait_for("mode human", async || (get(&mut cb, &id).await["mode"] == "human").then_some(())).await;
    let rows = home.json(&["agents", "ls", "--sessions", "--json"]).await;
    assert_eq!(rows[0]["mode"], "human", "ls shows the takeover: {rows}");
    let r = home.json(&["agents", "release", &id, "--json"]).await;
    assert_eq!((r["mode"].as_str(), r["machine"].as_str()), (Some("auto"), Some("beta")), "{r}");
    assert_eq!(get(&mut cb, &id).await["mode"], "auto");

    // events: the replay in order, kinds and seq; --since skips
    let (code, out, err) = home.run(&["agents", "events", &id, "--json"]).await;
    assert_eq!(code, 0, "{err}");
    let evs: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let seqs: Vec<u64> = evs.iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "in order, no gaps: {seqs:?}");
    let kinds: Vec<String> = evs.iter().map(|e| if e["kind"] == "mode" { format!("mode:{}", e["mode"].as_str().unwrap()) } else { e["kind"].as_str().unwrap().to_owned() }).collect();
    let at = |k: &str| kinds.iter().position(|x| x == k).unwrap_or_else(|| panic!("no {k} in {kinds:?}"));
    assert!(at("started") < at("tagged") && at("tagged") < at("human_input") && at("human_input") < at("mode:human") && at("mode:human") < at("mode:auto"), "{kinds:?}");
    assert!(!out.contains("typed by a human"), "events carry no input text");
    let since = seqs[seqs.len() - 2].to_string();
    let (_, tail, _) = home.run(&["agents", "events", &id, "--since", &since, "--json"]).await;
    assert_eq!(tail.lines().count(), 1, "{tail}");
    let (code, text, _) = home.run(&["agents", "events", &id]).await;
    assert!(code == 0 && text.lines().any(|l| l.contains("#1") && l.contains("started")) && text.contains("tagged") && text.contains("+team=api"), "{text}");

    // --follow: the replay, then live events as they happen
    let mut child = home.cmd(&["agents", "events", &id, "--follow", "--json"]).spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let last = *seqs.last().unwrap();
    tokio::time::timeout(WAIT, async {
        while let Some(l) = lines.next_line().await.unwrap() {
            if serde_json::from_str::<Value>(&l).unwrap()["seq"] == last {
                return;
            }
        }
        panic!("events --follow ended before the replay was out");
    })
    .await
    .expect("replay");
    user(&mut cb, "agents.tag", json!({"session": id, "set": {"live": "yes"}})).await.unwrap();
    // (other live events, e.g. a state change, may come first: in order, never a replayed one)
    let ev: Value = tokio::time::timeout(WAIT, async {
        let mut prev = last;
        loop {
            let ev: Value = serde_json::from_str(&lines.next_line().await.unwrap().expect("follow ended")).unwrap();
            let seq = ev["seq"].as_u64().unwrap();
            assert_eq!(seq, prev + 1, "live events in order after the replay: {ev}");
            prev = seq;
            if ev["kind"] == "tagged" {
                return ev;
            }
        }
    })
    .await
    .expect("live event");
    assert_eq!(ev["set"], json!({"live": "yes"}), "{ev}");
    child.kill().await.ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn watch_sessions_prints_matching_changes_and_unreachable_is_reported() {
    let (alpha, beta) = (D::start(), D::start());
    let home = Home::new(&[("alpha", &alpha), ("beta", &beta)], true);
    let mut ca = alpha.client().await;
    let a = start(&mut ca, json!({"job": "7"})).await;
    let ia = a["id"].as_str().unwrap().to_owned();

    // an unreachable machine is reported, never dropped; the others still answer
    let (code, out, err) = home.run(&["agents", "ls", "--sessions", "--json"]).await;
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("gone: unreachable"), "{err}");
    assert_eq!(ids(&serde_json::from_str(&out).unwrap()), [("alpha".to_owned(), ia.clone())]);
    let (code, _, err) = home.run(&["agents", "ls", "--sessions", "--node", "gone"]).await;
    assert_eq!(code, 4, "only machine unreachable: {err}");

    let mut child = home.cmd(&["agents", "watch", "--tag", "job=7", "--json", "--node", "alpha", "--node", "beta"]).spawn().unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut out = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = tokio::time::timeout(WAIT, async {
        while let Some(l) = err.next_line().await.unwrap() {
            if l.contains("watching") {
                return l;
            }
        }
        panic!("watch exited");
    })
    .await
    .expect("watch never got ready");
    assert!(ready.contains("watching sessions on 2 of 2"), "{ready}");
    // a non-matching change prints nothing; the matching one prints
    let mut cb = beta.client().await;
    start(&mut cb, json!({"job": "8"})).await;
    user(&mut ca, "agents.tag", json!({"session": ia, "set": {"seen": "1"}})).await.unwrap();
    // (a state change of the matching session may print first; beta's job=8 never does)
    let next = async |out: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>, until: &dyn Fn(&Value) -> bool| -> Value {
        tokio::time::timeout(WAIT, async {
            loop {
                let l: Value = serde_json::from_str(&out.next_line().await.unwrap().expect("watch ended")).unwrap();
                assert_eq!(l["id"].as_str(), Some(ia.as_str()), "only the matching session prints: {l}");
                if until(&l) {
                    return l;
                }
            }
        })
        .await
        .expect("a line")
    };
    let line = next(&mut out, &|l| l["tags"]["seen"] == "1").await;
    assert_eq!((line["machine"].as_str(), line["matches"].as_bool()), (Some("alpha"), Some(true)), "{line}");
    assert_eq!(line["tags"], json!({"job": "7", "seen": "1"}));
    // leaving the filter prints one last line
    user(&mut ca, "agents.tag", json!({"session": ia, "remove": ["job"]})).await.unwrap();
    let line = next(&mut out, &|l| l["matches"] == false).await;
    assert!(line["tags"].get("job").is_none(), "{line}");
    child.kill().await.ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_and_bad_flags() {
    let home = Home::new(&[], false);
    let (code, out, _) = home.run(&["agents", "--help"]).await;
    assert_eq!(code, 0);
    for verb in ["sessions", "tag", "release", "events"] {
        assert!(out.contains(&format!("  {verb} ")), "{verb}: {out}");
    }
    assert!(out.contains("--tag k[=v]") && out.contains("--all-nodes"), "{out}");
    for args in [&["agents", "ls", "--state", "sleepy"][..], &["agents", "ls", "--sessions", "extra"], &["agents", "release"], &["agents", "events"], &["agents", "tag"], &["agents", "events", "as-1", "--since", "x"]] {
        assert_eq!(home.run(args).await.0, 2, "{args:?}");
    }
    // no machines at all: unreachable (4)
    let (code, _, err) = home.run(&["agents", "ls", "--sessions"]).await;
    assert_eq!(code, 4, "{err}");
}
