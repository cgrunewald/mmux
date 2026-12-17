//! Live app settings (docs/apps.md "Settings"): `AppPlacement.config` / `config_on` in the signed
//! placement doc, the effective value per machine (bundle ← app-wide ← machine), the type checks
//! (`--set` rules + min/max/enum), all-or-nothing edits, and carry-over across re-placement.
//!
//! cargo test -p mmux-fleet --test config

use std::collections::{BTreeMap, BTreeSet};

use mmux_fleet::{
    config::{self, Edit, Source},
    placement::{self, SolveInput},
    signed, AppManifest, AppPlacement, DocKind, Facts, FleetKey, Machine, Placement, RolePlacement, Roster, Topology,
};
use serde::Deserialize;
use serde_json::json;

const APP: &str = r#"
name = "cfgapp"
version = "0.1.0"

[roles.show]
place = { every = true }
service = { exec = ["sh", "show.sh"] }

[config]
greeting = { type = "string", default = "hello" }
workers = { type = "int", default = 2, min = 1, max = 8, per_machine = true }
ratio = { type = "float", default = 0.5, min = 0.0, max = 1.0 }
loud = { type = "bool", default = false }
mode = { type = "string", default = "fast", enum = ["fast", "safe"] }
token = { type = "string" }
"#;

fn manifest(text: &str) -> AppManifest { AppManifest::parse(text).expect("manifest") }

fn ap() -> AppPlacement { AppPlacement { bundle: "t1".into(), roles: [("show".to_owned(), RolePlacement { nodes: vec!["atlas".into(), "forge".into()], ..Default::default() })].into(), ..Default::default() } }

fn edit(on: Option<&str>, set: &[(&str, &str)], unset: &[&str]) -> Edit {
    Edit { on: on.map(str::to_owned), set: set.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(), unset: unset.iter().map(|k| (*k).to_owned()).collect() }
}

/// The placement an mmuxd from before live settings decodes (no `config`, no `config_on`).
#[derive(Debug, Deserialize)]
struct OldPlacement {
    apps: BTreeMap<String, OldApp>,
}
#[derive(Debug, Deserialize)]
struct OldApp {
    bundle: String,
    roles: BTreeMap<String, RolePlacement>,
}

#[test]
fn doc_round_trip_and_old_readers() {
    // no overrides: the doc is byte-for-byte what it was (no new keys)
    let plain = Placement { frozen_ms: 0, apps: [("cfgapp".to_owned(), ap())].into() };
    let v = serde_json::to_value(&plain).unwrap();
    assert!(v["apps"]["cfgapp"].get("config").is_none() && v["apps"]["cfgapp"].get("config_on").is_none(), "{v}");
    let old: Placement = serde_json::from_value(json!({"apps": {"cfgapp": {"bundle": "t1", "roles": {"show": {"nodes": ["atlas"]}}}}})).unwrap();
    assert!(old.apps["cfgapp"].config.is_empty() && old.apps["cfgapp"].config_on.is_empty());

    // with overrides: signed, verified, decoded equal; an old reader ignores them
    let mut a = ap();
    a.config.insert("greeting".into(), json!("hi"));
    a.config_on.insert("forge".into(), [("workers".to_owned(), json!(6)), ("ratio".to_owned(), json!(0.25))].into());
    let p = Placement { frozen_ms: 0, apps: [("cfgapp".to_owned(), a)].into() };
    let key = FleetKey::generate().unwrap();
    let doc = signed::sign_doc(DocKind::Placement, 7, &p, &key, 1).unwrap();
    let back: Placement = signed::verify_doc(&doc, &key.public()).unwrap();
    assert_eq!(back, p);
    let old: OldPlacement = signed::decode_body(&doc.body).unwrap();
    assert_eq!((old.apps["cfgapp"].bundle.as_str(), old.apps["cfgapp"].roles["show"].nodes.len()), ("t1", 2));
}

#[test]
fn effective_value_is_bundle_then_app_wide_then_machine() {
    let m = manifest(APP);
    let mut a = ap();
    let all = |a: &AppPlacement, n: &str| config::effective(&m, Some(a), n);
    // the bundle's values; a key without a default has none
    assert_eq!(serde_json::Value::Object(all(&a, "atlas")), json!({"greeting": "hello", "workers": 2, "ratio": 0.5, "loud": false, "mode": "fast"}));
    assert!(config::apply(&m, &mut a, &edit(None, &[("workers", "4"), ("token", "abc")], &[])).unwrap());
    assert!(config::apply(&m, &mut a, &edit(Some("forge"), &[("workers", "6")], &[])).unwrap());
    let (atlas, forge) = (config::resolve(&m, Some(&a), "atlas"), config::resolve(&m, Some(&a), "forge"));
    assert_eq!(atlas["workers"], (json!(4), Source::App));
    assert_eq!(forge["workers"], (json!(6), Source::Machine));
    assert_eq!(forge["greeting"], (json!("hello"), Source::Bundle));
    assert_eq!(atlas["token"], (json!("abc"), Source::App));
    // an override the bundle does not accept (a hand-made doc, another version) is ignored there
    a.config.insert("mode".into(), json!("turbo"));
    a.config_on.get_mut("forge").unwrap().insert("gone".into(), json!(1));
    let f = all(&a, "forge");
    assert_eq!((f["mode"].clone(), f.get("gone")), (json!("fast"), None));
    // no placement entry: the bundle's values
    assert_eq!(config::effective(&m, None, "atlas")["workers"], json!(2));
}

#[test]
fn values_are_type_checked_like_set() {
    let m = manifest(APP);
    let f = |k: &str| m.config[k].clone();
    assert_eq!(config::parse_text("workers", &f("workers"), " 5 "), Ok(json!(5)));
    assert_eq!(config::parse_text("ratio", &f("ratio"), "0.75"), Ok(json!(0.75)));
    assert_eq!(config::parse_text("loud", &f("loud"), "true"), Ok(json!(true)));
    assert_eq!(config::parse_text("greeting", &f("greeting"), " spaced "), Ok(json!(" spaced ")), "strings as given");
    for (k, v, want) in [
        ("workers", "many", "`workers` is an int"),
        ("workers", "2.5", "`workers` is an int"),
        ("workers", "9", "above max 8"),
        ("workers", "0", "below min 1"),
        ("ratio", "nan", "`ratio` is a float"),
        ("ratio", "1.5", "above max"),
        ("loud", "yes", "`loud` is a bool (true or false)"),
        ("mode", "turbo", "not one of \"fast\", \"safe\""),
    ] {
        let e = config::parse_text(k, &f(k), v).unwrap_err();
        assert!(e.contains(want), "{k}={v}: {e}");
    }
    assert!(config::check("workers", &f("workers"), &json!("2")).is_err(), "a string is no int");
}

#[test]
fn an_edit_is_all_or_nothing() {
    let m = manifest(APP);
    let mut a = ap();
    let before = a.clone();
    let errs = config::apply(&m, &mut a, &edit(None, &[("greeting", "ok"), ("nope", "1"), ("workers", "99")], &["also_nope"])).unwrap_err();
    assert_eq!(errs.len(), 3, "{errs:?}");
    assert!(errs[0].contains("app cfgapp has no config `nope` (config: greeting, loud, mode, ratio, token, workers)"), "{errs:?}");
    assert_eq!(a, before, "nothing kept");
    // the same value again: no change; unset of a value never set: no change
    assert!(config::apply(&m, &mut a, &edit(None, &[("greeting", "hi")], &[])).unwrap());
    assert!(!config::apply(&m, &mut a, &edit(None, &[("greeting", "hi")], &[])).unwrap());
    assert!(!config::apply(&m, &mut a, &edit(Some("forge"), &[], &["workers"])).unwrap());
    // unset the last per-machine value: the machine's entry goes
    assert!(config::apply(&m, &mut a, &edit(Some("forge"), &[("workers", "3")], &[])).unwrap());
    assert!(config::apply(&m, &mut a, &edit(Some("forge"), &[], &["workers"])).unwrap());
    assert!(a.config_on.is_empty());
    // set and unset in one edit
    assert!(config::apply(&m, &mut a, &edit(None, &[("loud", "true")], &["greeting"])).unwrap());
    assert_eq!(a.config, BTreeMap::from([("loud".to_owned(), json!(true))]));
}

#[test]
fn changes_name_keys_and_short_values() {
    let old = json!({"workers": 2, "greeting": "hello", "blob": "x"}).as_object().cloned().unwrap();
    let new = json!({"workers": 6, "greeting": "hello", "blob": "y".repeat(100), "loud": true}).as_object().cloned().unwrap();
    assert_eq!(config::changes(&old, &new), vec!["blob".to_owned(), "loud (none) → true".to_owned(), "workers 2 → 6".to_owned()]);
    assert!(config::changes(&old, &old).is_empty());
}

#[test]
fn re_placement_carries_settings_and_drops_what_a_new_version_refuses() {
    let m1 = manifest(APP);
    let mut roster = Roster::default();
    let (mut facts, mut reach) = (BTreeMap::new(), BTreeSet::new());
    for n in ["atlas", "forge"] {
        roster.machines.insert(n.into(), Machine::default());
        facts.insert(n.to_owned(), Facts { caps: vec!["fleet".into(), "apps".into(), "bundles2".into()], ..Default::default() });
        reach.insert(n.to_owned());
    }
    let (topo, down) = (Topology::default(), BTreeMap::new());
    let solve = |m: &AppManifest, tree: &str, cur: Option<&Placement>| {
        let ms = BTreeMap::from([(m.name.clone(), (m.clone(), tree.to_owned()))]);
        placement::solve(&SolveInput { manifests: &ms, roster: &roster, facts: &facts, topology: &topo, current: cur, reachable: &reach, down_since: &down, now_ms: 0 }).expect("solve")
    };
    let mut p = solve(&m1, "t1", None);
    let a = p.apps.get_mut("cfgapp").unwrap();
    config::apply(&m1, a, &edit(None, &[("mode", "safe"), ("greeting", "hi")], &[])).unwrap();
    config::apply(&m1, a, &edit(Some("forge"), &[("workers", "7")], &[])).unwrap();
    // the same version (a re-install, a roster change): kept as is
    let again = solve(&m1, "t1", Some(&p));
    assert_eq!((&again.apps["cfgapp"].config, &again.apps["cfgapp"].config_on), (&p.apps["cfgapp"].config, &p.apps["cfgapp"].config_on));
    // a version without `greeting` and with workers ≤ 4: those overrides go, `mode` stays
    let m2 = manifest(&APP.replace("greeting = { type = \"string\", default = \"hello\" }\n", "").replace("max = 8", "max = 4"));
    let next = solve(&m2, "t2", Some(&p));
    assert_eq!(next.apps["cfgapp"].config, BTreeMap::from([("mode".to_owned(), json!("safe"))]));
    assert!(next.apps["cfgapp"].config_on.is_empty(), "{:?}", next.apps["cfgapp"].config_on);
    let mut keep = p.apps["cfgapp"].clone();
    let dropped = config::retain_valid(&m2, &mut keep);
    assert_eq!(dropped, vec!["greeting".to_owned(), "workers on forge".to_owned()]);
}
