//! Skins on/off in the engine: a disabled skin's layout does not load, its own mods do not open (a mod an
//! enabled skin also uses still does), and turning it back on needs no restart. Temp homes only; the on/off
//! store is written as the CLI writes it (`.state/skins.json`), so these tests read the file format, not an API.

use std::path::Path;
use std::sync::Arc;

use mmux_herdr::{DataSnapshot, Engine, ExecReq, ExecResult, HerdrData, Home, Input, MonoMeasure};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::oneshot;

struct Fake;
impl HerdrData for Fake {
    fn snapshot(&self) -> DataSnapshot {
        DataSnapshot::default()
    }
    fn run(&self, _: &str, _: Value) -> Result<Value, String> {
        Ok(Value::Null)
    }
    fn exec(&self, _: ExecReq) -> oneshot::Receiver<ExecResult> {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(ExecResult::default());
        rx
    }
    fn hc(&self, _: Vec<String>) -> oneshot::Receiver<ExecResult> {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(ExecResult::default());
        rx
    }
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

const VIEW: &str = r#"import { View, div } from "gpui-kit";
export default class V extends View { render(cx) { return div(); } }
"#;

/// Skin `office` (a bundle: layout office + mods desk, lobby) and skin `plain` (a layout no bundle lists) that
/// also shows `lobby`.
fn home() -> TempDir {
    let d = TempDir::new().unwrap();
    let r = d.path();
    write(
        r,
        "layouts/office.json",
        r#"{"id":"root","type":"row","children":[
        {"id":"a","type":"block","content":{"mod":"desk"}},
        {"id":"b","type":"block","content":{"mod":"lobby"}}]}"#,
    );
    write(
        r,
        "layouts/plain.json",
        r#"{"id":"root","type":"row","children":[
        {"id":"b","type":"block","content":{"mod":"lobby"}}]}"#,
    );
    write(r, "mods/desk/main.js", VIEW);
    write(r, "mods/lobby/main.js", VIEW);
    write(
        r,
        ".state/approvals.json",
        &json!({"version": 1, "migrated": true, "bundles": {"office": {
            "status": "approved", "mods": {"desk": "sha256:x", "lobby": "sha256:y"},
            "layouts": ["office"], "kinds": []}}})
        .to_string(),
    );
    d
}

fn off(root: &Path, skins: &[&str]) {
    let d: serde_json::Map<String, Value> = skins
        .iter()
        .map(|s| (s.to_string(), json!({"at": 1})))
        .collect();
    write(
        root,
        ".state/skins.json",
        &json!({"version": 1, "disabled": d}).to_string(),
    );
}

fn engine(root: &Path) -> Engine {
    let mut e = Engine::new(Home::new(root), Arc::new(Fake), Arc::new(MonoMeasure));
    e.runtime().set_watch_interval(0);
    e.input(Input::Resize {
        w: 800.0,
        h: 600.0,
        scale: 1.0,
    });
    e
}

fn shown(e: &mut Engine) -> Vec<String> {
    for t in 1..4 {
        e.frame(t * 16);
    }
    let mut v: Vec<String> = e.views().into_iter().map(|(m, _)| m).collect();
    v.sort();
    v.dedup();
    v
}

#[test]
fn a_disabled_skins_layout_and_own_mods_do_not_load_and_enable_needs_no_restart() {
    let d = home();
    let r = d.path();
    off(r, &["office"]);
    let mut e = engine(r);

    // its layout is refused, with the way back in the message
    let err = e
        .set_layout(Some("office"))
        .expect_err("a disabled skin's layout must not load");
    let msg = format!("{err:?}");
    assert!(msg.contains("mmux herdr enable office"), "{msg}");
    assert!(e.layout_name().is_none());

    // its own mod does not open (a key's mod.open, an overlay); mmux's engine never ran its code
    let open = e.runtime().open("desk", Value::Null);
    assert!(open.is_err(), "the engine must skip a disabled skin's mods");
    assert!(!e.runtime().loaded_mods().contains(&"desk".to_string()));

    // a mod an enabled skin also shows keeps working there
    e.set_layout(Some("plain")).expect("an enabled skin loads");
    assert_eq!(shown(&mut e), vec!["lobby"]);

    // on again (the CLI rewrites the file): the same engine loads it, no restart
    off(r, &[]);
    e.set_layout(Some("office")).expect("enabled again: loads");
    assert_eq!(shown(&mut e), vec!["desk", "lobby"]);
}

#[test]
fn with_nothing_disabled_or_no_store_everything_loads_as_before() {
    let d = home();
    let r = d.path();
    let mut e = engine(r);
    e.set_layout(Some("office"))
        .expect("no skins.json: every skin on");
    assert_eq!(shown(&mut e), vec!["desk", "lobby"]);
    // a store that does not parse turns nothing off (the engine never fails closed on it)
    write(r, ".state/skins.json", "not json");
    let mut e = engine(r);
    e.set_layout(Some("office"))
        .expect("bad skins.json: every skin on");
    assert_eq!(shown(&mut e), vec!["desk", "lobby"]);
}
