//! f64: `mmux js` headless (CONTRACTS §19.5, §18) as the built binary, against two in-process
//! mmuxd daemons named in a temp config.toml (temp HOME, XDG_*, CLAUDE_CONFIG_DIR, CODEX_HOME;
//! nothing real is touched; no real harness: sessions are `generic` `sh -c 'exec cat'`).
//!
//! ```text
//!   alpha, beta (in-process) + gone (no socket)     config.toml [hosts.*] = `mmux daemon bridge`
//!   mmux js 'await mmux.machine("beta").agents.list({tags})'  ─▶ beta's control socket, as the user
//!   mmux js 'await mmux.machines("*").agents.list()'          ─▶ alpha ok, beta ok, gone unreachable
//!   mmux js 'mmux.state()' / 'mmux.prompt()'                  ─▶ ui_only;  commands.run ─▶ no_ui
//! ```

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use mmuxd::{server, testclient::TestClient, Config, Daemon};
use serde_json::{json, Value};

const MMUX: &str = env!("CARGO_BIN_EXE_mmux");
/// Ceiling for one `mmux js` (returns as soon as it exits).
const WAIT: Duration = Duration::from_secs(90);

fn tmp(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").unwrap()
}

struct D {
    dir: tempfile::TempDir,
    sock: PathBuf,
    _daemon: Arc<Daemon>,
}

impl D {
    fn start() -> D {
        let dir = tmp("mjd");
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

    async fn user(&self, method: &str, params: Value) -> Value {
        let mut c = TestClient::connect(&self.sock).await.unwrap();
        c.hello().await.unwrap();
        let p = mmux_proto::value::to_value(&params).unwrap();
        let r = c.call_raw(method, p).await.unwrap().unwrap_or_else(|e| panic!("{method}: {e:?}"));
        mmux_proto::value::from_value::<Value>(&r).unwrap()
    }
}

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new(hosts: &[(&str, &D)]) -> Home {
        let home = Home { dir: tmp("mjh") };
        let mut cfg = String::from("[js]\nbudget_ms = 400\n\n");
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
        add("gone", &home.dir.path().join("nothing.sock"), home.dir.path());
        std::fs::write(home.dir.path().join("config.toml"), cfg).unwrap();
        home
    }

    async fn run(&self, args: &[&str]) -> (i32, String, String) {
        let mut c = tokio::process::Command::new(MMUX);
        c.arg("js").args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        for k in ["XDG_RUNTIME_DIR", "XDG_STATE_HOME", "MMUXD_SOCKET", "MMUX_PANE", "MMUX_VERBOSE"] {
            c.env_remove(k);
        }
        let p = self.dir.path();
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
        let o = tokio::time::timeout(WAIT, c.output()).await.expect("mmux js hung").unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    }

    async fn json(&self, snippet: &str) -> Value {
        let (code, out, err) = self.run(&[snippet, "--json"]).await;
        assert_eq!(code, 0, "{snippet}: {err}");
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{snippet}: not JSON ({e}): {out}\n{err}"))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn machine_calls_reach_other_nodes_as_the_user() {
    let (alpha, beta) = (D::start(), D::start());
    let home = Home::new(&[("alpha", &alpha), ("beta", &beta)]);
    let s = beta.user("agents.start", json!({"harness": "generic", "args": ["/bin/sh", "-c", "exec cat"], "tags": {"job": "7"}})).await;
    let id = s["id"].as_str().unwrap().to_owned();

    // one machine (§18): agents on beta, filtered by tag; tag it as the user (bare keys)
    let v = home.json(r#"const s = await mmux.machine("beta").agents.list({tags: {job: "7"}}); const t = await mmux.machine("beta").agents.tag(s[0].id, {by: "js"}); return {ids: s.map(x => x.id), tags: t.tags}"#).await;
    assert_eq!(v, json!({"ids": [id], "tags": {"job": "7", "by": "js"}}));
    assert_eq!(home.json(r#"return (await mmux.machine("alpha").agents.list()).length"#).await, json!(0));

    // fan-out: every config host, the unreachable one reported, never dropped
    let v = home.json(r#"const m = mmux.machines("*"); return {nodes: m.nodes, r: (await m.agents.list({tags: {by: "js"}})).map(x => [x.node, x.ok, x.ok ? x.value.length : x.error.code])}"#).await;
    assert_eq!(v, json!({"nodes": ["alpha", "beta", "gone"], "r": [["alpha", true, 0], ["beta", true, 1], ["gone", false, "unreachable"]]}));

    // raw control-socket call + errors with codes
    let v = home.json(r#"const r = await mmux.machine("beta").call("agents.sessions.get", {session: "as-01JZZZZZZZZZZZZZZZZZZZZZZZ"}).catch(e => e.code); return r"#).await;
    assert_eq!(v, json!("not_found"));

    // UI-only bits are clear errors headless; commands.run needs the app
    let v = home.json(r#"const out = []; try { mmux.state() } catch (e) { out.push(e.code) } try { await mmux.prompt("x") } catch (e) { out.push(e.code) } try { await mmux.commands.run("split") } catch (e) { out.push(e.code) } try { await mmux.sh.run("id") } catch (e) { out.push(e.code) } try { mmux.ui.sheet({}) } catch (e) { out.push(e.code) } try { mmux.ui.toast("x") } catch (e) { out.push(e.code) } return out"#).await;
    // no shell nor sheets headless: mmux.sh is for the app's own config (hooks, keys)
    assert_eq!(v, json!(["ui_only", "ui_only", "no_ui", "ui_only", "ui_only", "ui_only"]));
    assert!(home.json("return mmux.commands.list().map(c => c.name)").await.as_array().unwrap().contains(&json!("js-cancel")));

    // output, exit codes, the [js] budget from config.toml (400 ms)
    let (code, out, err) = home.run(&["console.log('to stderr'); return 'plain'"]).await;
    assert_eq!((code, out.as_str(), err.as_str()), (0, "plain\n", "to stderr\n"));
    let t = Instant::now();
    let (code, _, err) = home.run(&["for (;;) {}"]).await;
    assert_eq!(code, 5, "{err}");
    assert!(err.contains("400 ms CPU budget"), "{err}");
    assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
    let (code, _, err) = home.run(&["throw new Error('boom')"]).await;
    assert_eq!((code, err.as_str()), (1, "mmux js: Error: boom\n"));
    let (code, _, _) = home.run(&[]).await;
    assert_eq!(code, 2);
    // -f reads a file the user names on the command line
    let f = home.dir.path().join("s.js");
    std::fs::write(&f, "return await mmux.machine('beta').agents.list().then(l => l.length)").unwrap();
    let (code, out, err) = home.run(&["-f", f.to_str().unwrap()]).await;
    assert_eq!((code, out.as_str()), (0, "1\n"), "{err}");

    beta.user("agents.stop", json!({"session": id})).await;
}
