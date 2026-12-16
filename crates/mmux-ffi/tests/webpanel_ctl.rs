//! GH #8: agents can test panel UI. `mmux ctl apps panel <app>/<panel> eval '<js>'` and `ctl keys` /
//! `ctl type` on a focused web pane (`ctl click` into the page is Swift's: EventSynth.swift, WebPane.swift).
//!
//! ```text
//!  ctl apps panel P eval JS ─► ctl.log line ─► [ctl] require_approval: read, pointer, keys, type, run
//!     (each asked like the driving command it stands for; a refusal stops it before the page) ─►
//!     Out::AppPanelReply {"panel": P, "eval": {id, js}} ─► (fake) Swift: the page's answer through
//!     mmux_app_panel_call(P, {op: "ctl.evalResult", args: {eval: id, ok, json | error}}) ─► the JSON value
//!  another panel answering, an unknown id: not_found, the eval keeps waiting · no page: timeout, nothing left pending
//!  ctl keys / type, focused web pane ─► CtlUiRequest::Keys per chord (Swift: core first, then the page)
//!     focused terminal ─► core as before (no Keys request)
//! ```
//!
//! The fake Swift here answers ctl UI requests (approve unless the group is refused) and plays the page
//! for evals. Every test holds [`LOCK`]: they set `MMUX_CONFIG`, and `mmux_app_panel_call` (Swift's
//! entry) reaches the newest live core.

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use mmux_ffi::ctl_client::Client;
use mmux_ffi::{Core, CoreMode, Observer};
use serde_json::{json, Value};

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// How the fake page answers an eval: `(panel, js)` → the `args` of its `ctl.evalResult` (without
/// `eval`), or None (no answer: the page is gone).
type Page = Box<dyn Fn(&str, &str) -> Option<Value> + Send + Sync>;

#[derive(Default)]
struct Swift {
    /// ctl UI requests, in order.
    ctl: Mutex<Vec<Value>>,
    /// `app_panel_reply` payloads that carried an eval.
    evals: Mutex<Vec<Value>>,
    /// Approval groups the "user" refuses.
    refuse: Mutex<Vec<String>>,
    /// Sent before the page's own answer (ids of the eval in flight): (panel, args).
    forge: Mutex<Vec<(String, Value)>>,
    page: Mutex<Option<Page>>,
    core: OnceLock<Weak<Core>>,
}

/// Swift's `WebPanelView.call` = `mmux_app_panel_call(panel, json)`.
fn panel_call(panel: &str, msg: &Value) {
    let (p, j) = (CString::new(panel).unwrap(), CString::new(msg.to_string()).unwrap());
    // SAFETY: two valid NUL-terminated strings for the duration of the call.
    assert_eq!(unsafe { mmux_ffi::apps::mmux_app_panel_call(p.as_ptr(), j.as_ptr()) }, 0);
}

impl Observer for Swift {
    fn on_state(&self, _j: &str) {}
    fn on_pane_frame(&self, _p: &str, _j: &str) {}
    fn on_ctl_request(&self, id: u64, j: &str) {
        let v: Value = serde_json::from_str(j).unwrap();
        self.ctl.lock().unwrap().push(v.clone());
        let refused = v["kind"] == "approve" && self.refuse.lock().unwrap().iter().any(|g| v["what"] == g.as_str());
        let reply = if refused { json!({"ok": false, "error": "denied by the user"}) } else { json!({"ok": true}) };
        if let Some(c) = self.core.get().and_then(|w| w.upgrade()) {
            assert!(c.ctl_reply(id, &reply.to_string()));
        }
    }
    fn on_toast(&self, _j: &str) {}
    fn on_open_url(&self, _u: &str) {}
    fn on_app_panel_reply(&self, j: &str) {
        let v: Value = serde_json::from_str(j).unwrap();
        let Some(ev) = v.get("eval") else { return };
        self.evals.lock().unwrap().push(v.clone());
        let panel = v["panel"].as_str().unwrap().to_owned();
        let id = ev["id"].as_str().unwrap().to_owned();
        let answer = self.page.lock().unwrap().as_ref().and_then(|f| f(&panel, ev["js"].as_str().unwrap()));
        let forged: Vec<(String, Value)> = self.forge.lock().unwrap().clone();
        // off the core's callback thread, like Swift's main-thread hop
        std::thread::spawn(move || {
            for (p, mut args) in forged {
                args["eval"] = json!(id);
                panel_call(&p, &json!({"id": "forged", "op": "ctl.evalResult", "args": args}));
            }
            std::thread::sleep(Duration::from_millis(50));
            if let Some(mut args) = answer {
                args["eval"] = json!(id);
                panel_call(&panel, &json!({"id": "ctl-eval-reply", "op": "ctl.evalResult", "args": args}));
            }
        });
    }
}

struct H {
    core: Arc<Core>,
    swift: Arc<Swift>,
    dir: tempfile::TempDir,
}

impl H {
    fn client(&self) -> Client {
        let c = Client::connect(Path::new(&self.core.ctl_socket_path().unwrap())).unwrap();
        c.set_timeout(Some(Duration::from_secs(60)));
        c
    }
    fn ctl_log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("data/ctl.log")).unwrap_or_default()
    }
    fn approvals_asked(&self) -> Vec<String> {
        self.swift.ctl.lock().unwrap().iter().filter(|r| r["kind"] == "approve").map(|r| r["what"].as_str().unwrap().to_owned()).collect()
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(name)
}

/// A fixture core with `config` as its config.toml, ctl on a short socket path.
fn start(fixture_file: &str, config: &str) -> H {
    let dir = tempfile::Builder::new().prefix("mmwe").tempdir_in("/tmp").unwrap();
    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, config).unwrap();
    std::env::set_var("MMUX_CONFIG", &cfg);
    let sock = dir.path().join("c.sock").display().to_string();
    let swift = Arc::new(Swift::default());
    let core = Arc::new(
        Core::new(
            dir.path().join("cfg"),
            dir.path().join("data"),
            CoreMode::fixture(fixture(fixture_file).display().to_string()).with_ctl(Some(sock), true),
            swift.clone(),
        )
        .expect("core"),
    );
    let _ = swift.core.set(Arc::downgrade(&core));
    H { core, swift, dir }
}

fn until(what: &str, t: Duration, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + t;
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

/// ctl request → `Ok(result)` / `Err(error)`.
fn ctl(c: &mut Client, cmd: &str, args: Value) -> Result<Value, String> {
    let r = c.call(cmd, args).expect("ctl transport");
    if r["ok"] == true {
        Ok(r["result"].clone())
    } else {
        Err(r["error"].as_str().unwrap_or_default().to_owned())
    }
}

/// `mmux ctl apps panel <panel> eval <js>` as the CLI sends it.
fn eval(c: &mut Client, panel: &str, js: &str) -> Result<Value, String> {
    ctl(c, "apps", json!({"words": ["panel", panel, "eval", js]}))
}

const BOARD: &str = "beads-fleet/board";

/// A page that evaluates a few known scripts the way WebPanel.swift reports them.
fn fake_page() -> Page {
    Box::new(|_panel, js| match js {
        "document.title" => Some(json!({"ok": true, "json": "\"Board\""})),
        "({n: probe.raf, keys: probe.keys})" => Some(json!({"ok": true, "json": r#"{"n":42,"keys":["a","b"]}"#})),
        "undefined" => Some(json!({"ok": true})),
        "huge" => Some(json!({"ok": true, "json": format!("\"{}\"", "x".repeat(mmux_ffi::webpanel::MAX_EVAL_RESULT))})),
        "not json" => Some(json!({"ok": true, "json": "{nope"})),
        "throw new Error('boom')" => Some(json!({"ok": false, "error": "Error: boom"})),
        _ => None,
    })
}

#[test]
fn eval_returns_the_pages_json_and_only_its_panel_can_answer() {
    let _l = lock();
    let h = start("apps.json", "");
    *h.swift.page.lock().unwrap() = Some(fake_page());
    let mut c = h.client();
    until("fixture apps", Duration::from_secs(30), || h.core.with_state(|s| s.apps.app("beads-fleet").is_some()));

    assert_eq!(eval(&mut c, BOARD, "document.title").unwrap(), json!("Board"));
    let r = eval(&mut c, BOARD, "({n: probe.raf, keys: probe.keys})").unwrap();
    assert_eq!(r, json!({"n": 42, "keys": ["a", "b"]}), "the result is the page's JSON, not a wrapper");
    assert_eq!(eval(&mut c, BOARD, "undefined").unwrap(), Value::Null);
    // `ctl call` form {"panel", "eval"}
    assert_eq!(ctl(&mut c, "apps", json!({"panel": BOARD, "eval": "document.title"})).unwrap(), json!("Board"));

    // what Swift got: the panel and the script, an id it can't make up
    let sent = h.swift.evals.lock().unwrap()[0].clone();
    assert_eq!((sent["panel"].as_str(), sent["eval"]["js"].as_str()), (Some(BOARD), Some("document.title")), "{sent}");
    let id = sent["eval"]["id"].as_str().unwrap();
    assert!(id.starts_with("ctl-eval:") && id.len() > "ctl-eval:1:".len() + 8, "nonce in {id}");

    // page errors, oversized and non-JSON results are ctl errors naming the panel
    let e = eval(&mut c, BOARD, "throw new Error('boom')").unwrap_err();
    assert!(e.contains(BOARD) && e.contains("Error: boom"), "{e}");
    assert!(eval(&mut c, BOARD, "huge").unwrap_err().contains("max"), "oversized result");
    assert!(eval(&mut c, BOARD, "not json").unwrap_err().contains("not JSON"));

    // another panel (or a guessed id) can't answer: the real page's answer still wins
    *h.swift.forge.lock().unwrap() = vec![("fleet-health/x".into(), json!({"ok": true, "json": "\"forged\""}))];
    assert_eq!(eval(&mut c, BOARD, "document.title").unwrap(), json!("Board"), "a forged answer from another panel was taken");
    h.swift.forge.lock().unwrap().clear();
    let mut t = Client::connect(Path::new(&h.core.ctl_socket_path().unwrap())).unwrap();
    let r = ctl(&mut t, "apps", json!({"words": ["panel", BOARD, "call", json!({"id": 1, "op": "ctl.evalResult", "args": {"eval": "ctl-eval:1:0", "ok": true, "json": "1"}}).to_string()]})).unwrap();
    assert_eq!(r["value"]["code"], "not_found", "an unknown eval id: {r}");

    // no page answers: a bounded wait, then nothing left pending
    let t0 = Instant::now();
    let e = ctl(&mut c, "apps", json!({"words": ["panel", BOARD, "eval", "no such page"], "timeout_ms": 300})).unwrap_err();
    assert!(e.contains("no answer"), "{e}");
    assert!(t0.elapsed() < Duration::from_secs(20));
    assert_eq!(mmux_ffi::webpanel::evals_pending(), 0, "a timed-out eval stays registered");

    // bad requests never reach Swift
    let before = h.swift.evals.lock().unwrap().len();
    assert!(eval(&mut c, "noslash", "1").is_err());
    assert!(eval(&mut c, BOARD, "  ").is_err());
    assert!(eval(&mut c, BOARD, &"x".repeat(mmux_ffi::webpanel::MAX_EVAL_SOURCE + 1)).is_err());
    assert_eq!(h.swift.evals.lock().unwrap().len(), before);

    // logged like every input command (ctl.log), with the agent
    let log = h.ctl_log();
    let line = log.lines().find(|l| l.contains("apps.panel.eval")).unwrap_or_else(|| panic!("no eval in ctl.log: {log}"));
    let l: Value = serde_json::from_str(line).unwrap();
    assert_eq!((l["args"]["panel"].as_str(), l["args"]["js"].as_str()), (Some(BOARD), Some("document.title")), "{l}");
    // and `apps panel … call` is unchanged
    let r = ctl(&mut c, "apps", json!({"words": ["panel", BOARD, "call", json!({"id": 7, "op": "status"}).to_string()]})).unwrap();
    assert_eq!(r["ok"], true, "{r}");
}

/// The eval is approved exactly as ctl driving is (`[ctl] require_approval`, ctl.rs `approve`): for each
/// group a driving command uses, eval asks the same question, and the user's refusal stops it before
/// the page; `act` covers it; no groups configured = no questions (as for click / keys today).
#[test]
fn eval_is_gated_like_ctl_driving() {
    let _l = lock();
    for (group, driving) in [("pointer", Some(("click", json!({"x": 5, "y": 5})))), ("keys", Some(("keys", json!({"keys": "x"})))), ("type", Some(("type", json!({"text": "x"})))), ("run", Some(("run", json!({"command": "say hi"})))), ("read", Some(("state", json!({})))), ("act", None)] {
        let cfg = format!("[ctl]\nrequire_approval = [\"{group}\"]\n");
        // refused: an error naming the group, nothing sent to the page
        let h = start("apps.json", &cfg);
        *h.swift.page.lock().unwrap() = Some(fake_page());
        let asked = if group == "act" { "pointer" } else { group };
        h.swift.refuse.lock().unwrap().push(asked.into());
        let mut c = h.client();
        let e = eval(&mut c, BOARD, "document.title").unwrap_err();
        assert!(e.contains(&format!("{asked} not approved")), "[{group}] {e}");
        assert!(h.swift.evals.lock().unwrap().is_empty(), "[{group}] the page got a refused eval");
        // the driving command it stands for is refused by the same rule
        if let Some((cmd, args)) = driving {
            assert!(ctl(&mut c, cmd, args).unwrap_err().contains("not approved"), "[{group}] {cmd} not gated the same way");
        }
        drop(c);
        drop(h);

        // allowed: asked once, then it runs
        let h = start("apps.json", &cfg);
        *h.swift.page.lock().unwrap() = Some(fake_page());
        let mut c = h.client();
        assert_eq!(eval(&mut c, BOARD, "document.title").unwrap(), json!("Board"), "[{group}]");
        assert_eq!(eval(&mut c, BOARD, "document.title").unwrap(), json!("Board"), "[{group}]");
        let asked_groups = h.approvals_asked();
        let want: Vec<String> = if group == "act" { ["pointer", "keys", "type", "run"].map(String::from).to_vec() } else { vec![group.to_owned()] };
        assert_eq!(asked_groups, want, "[{group}] approvals asked (once per group per run)");
    }
    // nothing configured: no questions (the default, as for every ctl command)
    let h = start("apps.json", "");
    *h.swift.page.lock().unwrap() = Some(fake_page());
    let mut c = h.client();
    assert_eq!(eval(&mut c, BOARD, "document.title").unwrap(), json!("Board"));
    assert!(h.approvals_asked().is_empty());
}

/// `apps panel … call` (the panel's bridge, as the panel) and the `apps.*` verbs that change the fleet are
/// the `apps` approval group: asked once when `[ctl] require_approval` lists `apps` (or `act`), never by
/// default; listing and the read-only verbs are `read`. Each is logged to ctl.log, a secret's value never.
#[test]
fn panel_call_and_app_changes_are_gated_by_the_apps_group() {
    let _l = lock();
    let call = |c: &mut Client| ctl(c, "apps", json!({"words": ["panel", BOARD, "call", json!({"id": 7, "op": "status"}).to_string()]}));

    // refused: the call never reaches the panel, a change verb is refused the same way, reading is not asked
    let h = start("apps.json", "[ctl]\nrequire_approval = [\"apps\"]\n");
    h.swift.refuse.lock().unwrap().push("apps".into());
    let mut c = h.client();
    let e = call(&mut c).unwrap_err();
    assert!(e.contains("apps not approved"), "{e}");
    assert!(ctl(&mut c, "apps.stop", json!({"target": "beads-fleet/worker"})).unwrap_err().contains("apps not approved"));
    ctl(&mut c, "apps", json!({})).expect("listing is read, not asked");
    drop(c);
    drop(h);

    // allowed: asked once for both, then it runs; logged; a secret value stays out of ctl.log
    for cfg in ["[ctl]\nrequire_approval = [\"apps\"]\n", "[ctl]\nrequire_approval = [\"act\"]\n"] {
        let h = start("apps.json", cfg);
        let mut c = h.client();
        assert_eq!(call(&mut c).unwrap()["ok"], true, "{cfg}");
        assert_eq!(call(&mut c).unwrap()["ok"], true, "{cfg}");
        let _ = ctl(&mut c, "apps.secret.set", json!({"app": "beads-fleet", "name": "token", "value": "s3cr3t-value"})); // fixture mode: no controller
        assert_eq!(h.approvals_asked(), vec!["apps".to_owned()], "{cfg}");
        let log = h.ctl_log();
        assert!(log.lines().any(|l| l.contains("\"cmd\":\"apps\"") && l.contains("\"panel\"")), "{log}");
        assert!(log.contains("apps.secret.set") && !log.contains("s3cr3t"), "{log}");
    }

    // `read` alone, or nothing configured: a panel call asks nothing
    for cfg in ["[ctl]\nrequire_approval = [\"read\"]\n", ""] {
        let h = start("apps.json", cfg);
        let mut c = h.client();
        assert_eq!(call(&mut c).unwrap()["ok"], true, "{cfg}");
        assert!(!h.approvals_asked().contains(&"apps".to_owned()), "{cfg}");
    }
}

/// `ctl keys` / `ctl type` with a web pane focused: every chord goes to Swift (a Keys request, which the
/// app routes through the page's web view: core first, then the page), never straight to core, where a
/// passed-through key reached nothing. A terminal pane keeps the core path.
#[test]
fn keys_and_type_on_a_focused_web_pane_reach_swift() {
    let _l = lock();
    let h = start("apps-typer.json", "");
    let mut c = h.client();
    until("typer", Duration::from_secs(30), || h.core.with_state(|s| s.apps.app("typer").is_some()));
    // the fixture opens a connect sheet first (it owns the keyboard): close it, as a user would
    h.core.dispatch(mmux_model::store::Intent::ConnectCancel);
    until("pane area focused", Duration::from_secs(30), || h.core.with_state(|s| s.focus == mmux_model::store::FocusArea::Pane));
    let fp = |c: &mut Client| ctl(c, "state", json!({"path": "focused_pane"})).unwrap().as_str().unwrap_or_default().to_owned();
    let term = fp(&mut c);
    assert!(!term.starts_with("web/"), "{term}");
    let keys = |h: &H| -> Vec<Value> { h.swift.ctl.lock().unwrap().iter().filter(|r| r["kind"] == "keys").cloned().collect() };

    // terminal focused: core, as before
    let r = ctl(&mut c, "keys", json!({"keys": "x"})).unwrap();
    assert_ne!(r["results"][0]["result"], "web_pane", "{r}");
    assert!(keys(&h).is_empty());

    ctl(&mut c, "run", json!({"command": "open app:typer/form --split down"})).unwrap();
    until("web pane focused", Duration::from_secs(30), || fp(&mut c).starts_with("web/"));

    let r = ctl(&mut c, "keys", json!({"keys": "ab<CR>"})).unwrap();
    let res: Vec<&str> = r["results"].as_array().unwrap().iter().map(|x| x["result"].as_str().unwrap()).collect();
    assert_eq!(res, ["web_pane"; 3], "{r}");
    let k = keys(&h);
    assert_eq!(k.len(), 3, "one Keys request per chord: {k:?}");
    let chars: Vec<&str> = k.iter().map(|r| r["events"][0]["chars"].as_str().unwrap()).collect();
    assert_eq!(&chars[..2], ["a", "b"]);
    assert_eq!(k[2]["events"][0]["keycode"], 36, "<CR> is Return: {}", k[2]);

    let r = ctl(&mut c, "type", json!({"text": "hi!"})).unwrap();
    assert_eq!(r["hit"], format!("pane:{}", fp(&mut c)), "{r}");
    let k = keys(&h);
    let typed: Vec<&str> = k[3]["events"].as_array().unwrap().iter().map(|e| e["text"].as_str().unwrap()).collect();
    assert_eq!(typed, ["h", "i", "!"], "{}", k[3]);

    // focus back on the terminal: core again
    ctl(&mut c, "run", json!({"command": "focus up"})).unwrap();
    until("terminal focused", Duration::from_secs(30), || fp(&mut c) == term);
    let n = keys(&h).len();
    let r = ctl(&mut c, "keys", json!({"keys": "y"})).unwrap();
    assert_ne!(r["results"][0]["result"], "web_pane", "{r}");
    assert_eq!(keys(&h).len(), n);
}
