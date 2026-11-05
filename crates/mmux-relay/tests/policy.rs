//! 08-policy: relay.toml parsing, rule matching, edits (docs/relay.html "relay.toml").

use std::path::{Path, PathBuf};

use mmux_relay::policy::{self, default_path, edit_allow, edit_bridge, edit_push, load, parse};
use mmux_relay::{BridgeSpec, Cap, NodePat, Policy};

/// Every test holds this: `default_path_precedence` sets env vars, and the others
/// read env (`HOME` for `~`, `TMPDIR` in tempfile); concurrent set/get is unsound.
fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ENV.lock().unwrap_or_else(|e| e.into_inner())
}

fn policy_of(rules: &[&str], local: Option<&str>) -> Policy {
    let text = format!("allow = [{}]\n", rules.iter().map(|r| format!("{r:?}")).collect::<Vec<_>>().join(", "));
    Policy::new(&parse(&text).expect("parse"), local)
}

enum Q {
    T(&'static str),
    P(u16),
}

/// (rule, local, from, to, query, expected)
type Row = (&'static str, Option<&'static str>, &'static str, &'static str, Q, bool);

#[test]
fn rule_table() {
    let _g = env_lock();
    use Q::*;
    // (rule, local, from, to, query, expected)
    let rows: &[Row] = &[
        ("forge -> atlas topic:deploy.done", None, "forge", "atlas", T("deploy.done"), true),
        ("forge -> atlas topic:deploy.done", None, "atlas", "forge", T("deploy.done"), false), // edges are directed
        ("forge -> atlas topic:deploy.done", None, "forge", "atlas", T("deploy.start"), false),
        ("forge -> atlas topic:deploy.*", None, "forge", "atlas", T("deploy.start"), true),
        ("forge -> atlas topic:deploy.*", None, "forge", "atlas", T("deploy.a.b"), false),
        ("forge -> atlas topic:deploy.**", None, "forge", "atlas", T("deploy.a.b"), true),
        ("forge -> atlas topic:deploy.**", None, "forge", "atlas", T("deploy"), false),
        ("forge -> atlas topic:*", None, "forge", "atlas", T("ping"), true),
        ("forge -> atlas topic:*", None, "forge", "atlas", T("a.b"), false),
        ("* -> atlas topic:x", None, "anything", "atlas", T("x"), true),
        ("* -> atlas topic:x", None, "forge", "other", T("x"), false),
        ("forge -> * topic:x", None, "forge", "zed", T("x"), true),
        ("* -> * topic:x", None, "a", "b", T("x"), true),
        ("* -> mac topic:notify.*", Some("studio"), "atlas", "studio", T("notify.done"), true),
        ("* -> mac topic:notify.*", Some("studio"), "atlas", "mac", T("notify.done"), false), // mac means the local node
        ("* -> mac topic:notify.*", None, "atlas", "mac", T("notify.done"), true), // no local: literal node "mac"
        ("* -> mac topic:notify.*", None, "atlas", "studio", T("notify.done"), false),
        ("mac -> atlas topic:x", Some("studio"), "studio", "atlas", T("x"), true),
        ("* -> atlas topic:x", Some("studio"), "studio", "atlas", T("x"), true), // * includes the Mac
        ("atlas -> forge port:5432", None, "atlas", "forge", P(5432), true),
        ("atlas -> forge port:5432", None, "atlas", "forge", P(5433), false),
        ("atlas -> forge port:5432", None, "forge", "atlas", P(5432), false),
        ("atlas -> forge port:*", None, "atlas", "forge", P(1), true),
        ("atlas -> forge port:*", None, "atlas", "forge", P(65535), true),
        ("atlas -> forge port:*", None, "atlas", "forge", T("x"), false), // port caps don't grant topics
        ("atlas -> forge topic:**", None, "atlas", "forge", P(22), false), // topic caps don't grant ports
        ("atlas -> forge topic:**", None, "atlas", "forge", T("a.b.c"), true),
        ("* -> * port:*", Some("studio"), "studio", "atlas", P(80), true),
        ("atlas -> forge topic:a.*, port:22", None, "atlas", "forge", P(22), true),
        ("atlas -> forge topic:a.*, port:22", None, "atlas", "forge", T("a.b"), true),
        ("forge -> atlas topic:x", None, "atlas", "atlas", T("anything.at.all"), true), // self-edge
        ("forge -> atlas topic:x", None, "atlas", "atlas", P(22), false), // ports need a rule even to self
    ];
    let mut bad = vec![];
    for (i, (rule, local, from, to, q, want)) in rows.iter().enumerate() {
        let p = policy_of(&[rule], *local);
        let got = match q {
            T(t) => p.allows_topic(from, to, t),
            P(n) => p.allows_port(from, to, *n),
        };
        if got != *want {
            bad.push(format!("row {i}: {rule:?} local={local:?} {from}->{to} want {want} got {got}"));
        }
    }
    assert!(rows.len() >= 25);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn empty_policy_denies_everything_but_self() {
    let _g = env_lock();
    let p = Policy::new(&parse("").unwrap(), Some("mac"));
    assert!(!p.allows_topic("a", "b", "x"));
    assert!(!p.allows_port("a", "b", 1));
    assert!(p.allows_topic("a", "a", "x"));
}

/// CONTRACTS §13.2: `* -> mac topic:agent.*, topic:notify.agent` is built in, on by
/// default, not part of `allow`, and `builtin = { agents = false }` turns it off.
#[test]
fn builtin_agent_rule_is_on_by_default_and_can_be_turned_off() {
    let _g = env_lock();
    let on = parse("").unwrap();
    assert!(on.builtin.agents && on.allow.is_empty(), "built-in, not in allow: {on:?}");
    assert_eq!(on.builtin_rules().iter().map(|r| r.text.as_str()).collect::<Vec<_>>(), [policy::BUILTIN_AGENTS]);
    let p = Policy::new(&on, Some("studio"));
    for topic in ["agent.state", "agent.anything", "notify.agent"] {
        assert!(p.allows_topic("atlas", "studio", topic), "{topic}");
    }
    assert!(p.allows_topic("studio", "studio", "agent.state"), "the Mac itself");
    assert!(!p.allows_topic("atlas", "forge", "agent.state"), "only to the Mac");
    assert!(!p.allows_topic("studio", "atlas", "agent.state"), "not from the Mac");
    assert!(!p.allows_topic("atlas", "studio", "agent.a.b"), "agent.* is one segment");
    assert!(!p.allows_topic("atlas", "studio", "notify.other"));
    assert!(!p.allows_port("atlas", "studio", 22), "topics only");
    // no local node: `mac` is literal, as for user rules
    assert!(Policy::new(&on, None).allows_topic("atlas", "mac", "agent.state"));

    for text in ["builtin = { agents = false }
", "allow = [\"a -> b topic:x\"]\n\n[builtin]\nagents = false\n"] {
        let off = parse(text).unwrap();
        assert!(!off.builtin.agents && off.builtin_rules().is_empty(), "{text:?}");
        assert!(!Policy::new(&off, Some("studio")).allows_topic("atlas", "studio", "agent.state"), "{text:?}");
    }
    // an explicit allow still works with the built-in off
    let both = parse("allow = [\"* -> mac topic:agent.*\"]\nbuiltin = { agents = false }\n").unwrap();
    assert!(Policy::new(&both, Some("studio")).allows_topic("atlas", "studio", "agent.state"));
    assert!(parse("builtin = { agents = true }\n").unwrap().builtin.agents);

    for (text, line, msg) in [
        ("builtin = { agents = \"no\" }\n", 1, "true or false"),
        ("\nbuiltin = { agnets = false }\n", 2, "unknown builtin"),
        ("builtin = false\n", 1, "builtin must be a table"),
    ] {
        let e = parse(text).expect_err(text);
        assert_eq!(e.line, line, "{text:?}: {e}");
        assert!(e.message.contains(msg), "{text:?}: {e}");
    }
}

#[test]
fn parses_full_file() {
    let _g = env_lock();
    let text = r#"
# comment
allow = [
  "forge -> atlas topic:deploy.**",
  "atlas -> forge port:5432, port:*",
  "* -> mac topic:notify.*",
]

[[bridge]]
id = "pg"
from = "atlas:5432"
to = "forge:5432"

[[bridge]]
from = "a.b:1"
to = "c_d:65535"

[push]
atlas = ["~/mmux-hooks/db", "/abs/x", "rel"]
"#;
    let c = parse(text).unwrap();
    assert_eq!(c.source, text);
    assert_eq!(c.allow.len(), 3);
    assert_eq!(c.allow[0].src, NodePat::Name("forge".into()));
    assert_eq!(c.allow[2].src, NodePat::Any);
    assert_eq!(c.allow[1].caps, vec![Cap::Port(Some(5432)), Cap::Port(None)]);
    assert_eq!(c.allow[0].text, "forge -> atlas topic:deploy.**");
    assert_eq!(c.bridges[0], BridgeSpec { id: "pg".into(), from_node: "atlas".into(), from_port: 5432, to_node: "forge".into(), to_port: 5432 });
    assert_eq!(c.bridges[1].id, "a.b-1-c_d-65535");
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    assert_eq!(c.push["atlas"], vec![home.join("mmux-hooks/db"), PathBuf::from("/abs/x"), PathBuf::from("rel")]);
}

#[test]
fn parse_errors_carry_the_line() {
    let _g = env_lock();
    let cases: &[(&str, usize, &str)] = &[
        ("allow = [\n  \"a -> b topic:x\",\n  \"a -> b topic:BAD\",\n]\n", 3, "pattern"),
        ("allow = [\"a -> b\"]\n", 1, "capability"),
        ("allow = [\"a b topic:x\"]\n", 1, "rule"),
        ("\n\nallow = [\"Atlas -> b topic:x\"]\n", 3, "node"),
        ("allow = [\"a -> b port:0\"]\n", 1, "port"),
        ("allow = [\"a -> b port:65536\"]\n", 1, "port"),
        ("allow = [\"a -> b topic:x,\"]\n", 1, "capability"),
        ("allow = [\"a -> b topic:a.**.b\"]\n", 1, "pattern"),
        ("allow = [\"a -> b cap:x\"]\n", 1, "capability"),
        ("allow = [1]\n", 1, "string"),
        ("allow = \"a -> b topic:x\"\n", 1, "array"),
        ("allow = []\n\nalow = []\n", 3, "unknown key"),
        ("allow = []\n[[bridge]]\nfrom = \"a:1\"\nto = \"b:2\"\ncolour = \"red\"\n", 5, "unknown bridge key"),
        ("[[bridge]]\nfrom = \"a:1\"\nto = \"b:x\"\n", 3, "port"),
        ("[[bridge]]\nfrom = \"a\"\nto = \"b:2\"\n", 2, "endpoint"),
        ("[[bridge]]\nfrom = \"a:1\"\n", 1, "needs from and to"),
        ("[[bridge]]\nid = \"x\"\nfrom = \"a:1\"\nto = \"b:2\"\n\n[[bridge]]\nid = \"x\"\nfrom = \"a:3\"\nto = \"b:4\"\n", 6, "duplicate"),
        ("[[bridge]]\nfrom = \"a:1\"\nto = \"b:2\"\n[[bridge]]\nfrom = \"a:1\"\nto = \"b:2\"\n", 4, "duplicate"),
        ("[push]\natlas = \"~/x\"\n", 2, "array"),
        ("[push]\n\"Bad Node\" = [\"x\"]\n", 2, "node"),
        ("allow = [\n\"a -> b topic:x\"\n", 3, ""), // toml syntax error at EOF
        ("x = = 1\n", 1, ""),
    ];
    for (text, line, msg) in cases {
        let e = parse(text).expect_err(text);
        assert_eq!(e.line, *line, "{text:?}: {e}");
        assert!(e.message.contains(msg), "{text:?}: {e}");
    }
}

#[test]
fn allow_hints_have_the_exact_form() {
    let _g = env_lock();
    assert_eq!(Policy::allow_hint_topic("atlas", "forge", "deploy.done"), "mmux relay allow 'atlas -> forge topic:deploy.done'");
    assert_eq!(Policy::allow_hint_port("atlas", "forge", 5432), "mmux relay allow 'atlas -> forge port:5432'");
    // the hint, once applied, allows exactly that edge
    let hint = Policy::allow_hint_topic("atlas", "forge", "deploy.done");
    let rule = hint.trim_start_matches("mmux relay allow '").trim_end_matches('\'');
    let p = policy_of(&[rule], None);
    assert!(p.allows_topic("atlas", "forge", "deploy.done"));
    assert!(!p.allows_topic("atlas", "forge", "deploy.other"));
}

#[test]
fn load_missing_is_empty_and_load_reads() {
    let _g = env_lock();
    let d = tempfile::tempdir().unwrap();
    let c = load(&d.path().join("nope/relay.toml")).unwrap();
    assert!(c.allow.is_empty() && c.bridges.is_empty() && c.push.is_empty());
    let p = d.path().join("relay.toml");
    std::fs::write(&p, "allow = [\"a -> b topic:x\"]\n").unwrap();
    assert_eq!(load(&p).unwrap().allow.len(), 1);
    std::fs::write(&p, "allow = [\"a -> b\"]\n").unwrap();
    assert_eq!(load(&p).unwrap_err().line, 1);
}

fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn edit_allow_creates_file_0600_with_parent() {
    let _g = env_lock();
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("cfg/mmux/relay.toml");
    assert!(edit_allow(&p, "forge -> atlas topic:deploy.**", true).unwrap());
    assert_eq!(mode(&p), 0o600);
    let c = load(&p).unwrap();
    assert_eq!(c.allow.len(), 1);
    assert_eq!(c.allow[0].text, "forge -> atlas topic:deploy.**");
    // removing from a missing file / missing rule: no change, no file created
    let q = d.path().join("other/relay.toml");
    assert!(!edit_allow(&q, "a -> b topic:x", false).unwrap());
    assert!(!q.exists());
    // no tmp files left behind
    assert_eq!(std::fs::read_dir(p.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn edit_allow_preserves_comments_and_is_idempotent() {
    let _g = env_lock();
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("relay.toml");
    let orig = "# relay policy (hand written)\nallow = [\n  # deploys flow forge -> atlas\n  \"forge -> atlas topic:deploy.**\",\n  \"atlas -> forge port:5432\", # pg\n]\n\n[push]\n# hooks\natlas = [\"/x\"]\n";
    std::fs::write(&p, orig).unwrap();

    assert!(edit_allow(&p, "* -> mac   topic:notify.*", true).unwrap());
    let once = std::fs::read_to_string(&p).unwrap();
    assert!(!edit_allow(&p, "* -> mac topic:notify.*", true).unwrap(), "add twice is a no-op");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), once);
    for c in ["# relay policy (hand written)", "# deploys flow forge -> atlas", "# pg", "# hooks"] {
        assert!(once.contains(c), "lost {c:?}:\n{once}");
    }
    assert!(once.contains("\n  \"* -> mac topic:notify.*\""), "new rule indented like the others:\n{once}");
    let c = load(&p).unwrap();
    assert_eq!(c.allow.len(), 3);
    assert_eq!(c.push.len(), 1);

    // remove matches the canonical form, keeps the comment that sat above it
    assert!(edit_allow(&p, "forge->atlas topic:deploy.**", false).unwrap());
    let after = std::fs::read_to_string(&p).unwrap();
    assert!(!edit_allow(&p, "forge -> atlas topic:deploy.**", false).unwrap(), "remove twice is a no-op");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), after);
    for c in ["# relay policy (hand written)", "# deploys flow forge -> atlas", "# pg", "# hooks"] {
        assert!(after.contains(c), "lost {c:?}:\n{after}");
    }
    let rules: Vec<String> = load(&p).unwrap().allow.into_iter().map(|r| r.text).collect();
    assert_eq!(rules, ["atlas -> forge port:5432", "* -> mac topic:notify.*"]);

    // add then remove the same rule round-trips to the same bytes
    assert!(edit_allow(&p, "a -> b port:*", true).unwrap());
    assert!(edit_allow(&p, "a -> b port:*", false).unwrap());
    assert_eq!(std::fs::read_to_string(&p).unwrap(), after);
}

#[test]
fn edit_allow_keeps_existing_mode() {
    let _g = env_lock();
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("relay.toml");
    std::fs::write(&p, "allow = []\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert!(edit_allow(&p, "a -> b topic:x", true).unwrap());
    assert_eq!(mode(&p), 0o640);
}

#[test]
fn rejected_edits_leave_the_file_byte_identical() {
    let _g = env_lock();
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("relay.toml");
    let orig = "# keep me\nallow = [ \"a -> b topic:x\" ]   \n";
    std::fs::write(&p, orig).unwrap();
    let same = || assert_eq!(std::fs::read(&p).unwrap(), orig.as_bytes());

    assert!(edit_allow(&p, "a -> b topic:BAD", true).is_err());
    same();
    assert!(edit_allow(&p, "not a rule", true).is_err());
    same();
    assert!(edit_bridge(&p, Some(&BridgeSpec { from_node: "a".into(), from_port: 0, to_node: "b".into(), to_port: 1, ..Default::default() }), None).is_err());
    same();

    // a file that is already broken is never rewritten
    let broken = "allow = [\"a -> b\"]\n# x\n";
    std::fs::write(&p, broken).unwrap();
    let e = edit_allow(&p, "a -> b topic:x", true).unwrap_err();
    assert_eq!(e.line, 1);
    assert_eq!(std::fs::read_to_string(&p).unwrap(), broken);

    // allow of the wrong type
    let wrong = "allow = \"x\"\n";
    std::fs::write(&p, wrong).unwrap();
    assert!(edit_allow(&p, "a -> b topic:x", true).is_err());
    assert_eq!(std::fs::read_to_string(&p).unwrap(), wrong);
}

#[test]
fn edit_bridge_add_remove_replace() {
    let _g = env_lock();
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("relay.toml");
    std::fs::write(&p, "# top\nallow = [\"atlas -> forge port:5432\"]\n\n# bridges\n[[bridge]]\nid = \"pg\"\nfrom = \"atlas:5432\"\nto = \"forge:5432\"\n").unwrap();
    let spec = |id: &str, fp: u16| BridgeSpec { id: id.into(), from_node: "forge".into(), from_port: fp, to_node: "atlas".into(), to_port: 6379 };

    assert!(edit_bridge(&p, Some(&spec("", 6379)), None).unwrap());
    assert!(!edit_bridge(&p, Some(&spec("", 6379)), None).unwrap(), "same bridge twice is a no-op");
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(text.contains("# top") && text.contains("# bridges"), "{text}");
    assert!(!text.contains("id = \"forge-6379-atlas-6379\""), "default id is not written:\n{text}");
    let ids: Vec<String> = load(&p).unwrap().bridges.into_iter().map(|b| b.id).collect();
    assert_eq!(ids, ["pg", "forge-6379-atlas-6379"]);

    // same id, different endpoints → error, unchanged
    let before = std::fs::read(&p).unwrap();
    assert!(edit_bridge(&p, Some(&spec("pg", 1)), None).is_err());
    assert_eq!(std::fs::read(&p).unwrap(), before);
    // replace: remove + add in one edit
    assert!(edit_bridge(&p, Some(&spec("pg", 1)), Some("pg")).unwrap());
    let c = load(&p).unwrap();
    assert_eq!(c.bridges.iter().find(|b| b.id == "pg").unwrap().from_port, 1);

    // remove by default id and by explicit id; unknown id is a no-op
    assert!(edit_bridge(&p, None, Some("forge-6379-atlas-6379")).unwrap());
    assert!(!edit_bridge(&p, None, Some("nope")).unwrap());
    assert!(edit_bridge(&p, None, Some("pg")).unwrap());
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(load(&p).unwrap().bridges.is_empty());
    assert!(text.contains("# top"), "{text}");

    // new file
    let q = d.path().join("new/relay.toml");
    assert!(edit_bridge(&q, Some(&spec("r", 7)), None).unwrap());
    assert_eq!(mode(&q), 0o600);
    assert_eq!(load(&q).unwrap().bridges, vec![spec("r", 7)]);
}

#[test]
fn edit_push_add_remove_keeps_comments() {
    let _g = env_lock();
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("relay.toml");
    let orig = "# top\nallow = [\"a -> b topic:x\"]\n\n[push]\n# atlas hooks\natlas = [\n  # db first\n  \"/h/db\",\n  \"/h/web\", # web\n]\n\n[[bridge]]\nfrom = \"a:1\"\nto = \"b:2\"\n";
    std::fs::write(&p, orig).unwrap();
    let dirs = |p: &Path, n: &str| load(p).unwrap().push.get(n).cloned().unwrap_or_default();

    // add: multi-line array keeps its indent; twice is a no-op; the rest is untouched
    assert!(edit_push(&p, "atlas", Some(Path::new("/h/new")), None).unwrap());
    let once = std::fs::read_to_string(&p).unwrap();
    assert!(!edit_push(&p, "atlas", Some(Path::new("/h/new")), None).unwrap());
    assert_eq!(std::fs::read_to_string(&p).unwrap(), once);
    assert!(once.contains("\n  \"/h/new\""), "indented like the others:\n{once}");
    for c in ["# top", "# atlas hooks", "# db first", "# web"] {
        assert!(once.contains(c), "lost {c:?}:\n{once}");
    }
    assert_eq!(dirs(&p, "atlas"), [PathBuf::from("/h/db"), "/h/web".into(), "/h/new".into()]);
    let c = load(&p).unwrap();
    assert_eq!((c.allow.len(), c.bridges.len()), (1, 1));

    // a new node, dotted name quoted
    assert!(edit_push(&p, "db.lan", Some(Path::new("/h/x")), None).unwrap());
    assert_eq!(dirs(&p, "db.lan"), [PathBuf::from("/h/x")]);
    assert!(edit_push(&p, "db.lan", None, Some(Path::new("/h/x"))).unwrap());
    assert!(edit_push(&p, "atlas", None, Some(Path::new("/h/new"))).unwrap());
    assert_eq!(std::fs::read_to_string(&p).unwrap(), orig, "add then remove round-trips to the same bytes");

    // remove keeps the comment that sat above the removed dir; unknown dir/node is a no-op
    assert!(edit_push(&p, "atlas", None, Some(Path::new("/h/db"))).unwrap());
    assert!(!edit_push(&p, "atlas", None, Some(Path::new("/h/db"))).unwrap());
    assert!(!edit_push(&p, "zed", None, Some(Path::new("/h/db"))).unwrap());
    let t = std::fs::read_to_string(&p).unwrap();
    assert!(t.contains("# db first") && t.contains("# web"), "{t}");
    assert_eq!(dirs(&p, "atlas"), [PathBuf::from("/h/web")]);
    // removing the last dir drops the key and the emptied [push] table
    assert!(edit_push(&p, "atlas", None, Some(Path::new("/h/web"))).unwrap());
    let c = load(&p).unwrap();
    assert!(c.push.is_empty());
    assert_eq!((c.allow.len(), c.bridges.len()), (1, 1));
    assert!(!std::fs::read_to_string(&p).unwrap().contains("atlas ="));

    // replace in one edit: remove runs first
    assert!(edit_push(&p, "forge", Some(Path::new("/h/a")), None).unwrap());
    assert!(edit_push(&p, "forge", Some(Path::new("/h/b")), Some(Path::new("/h/a"))).unwrap());
    assert_eq!(dirs(&p, "forge"), [PathBuf::from("/h/b")]);
}

#[test]
fn edit_push_new_file_inline_tables_and_matching() {
    let _g = env_lock();
    let d = tempfile::tempdir().unwrap();
    // new file: 0600, parent created, no tmp files left
    let p = d.path().join("cfg/relay.toml");
    assert!(edit_push(&p, "atlas", Some(Path::new("/h/db")), None).unwrap());
    assert_eq!(mode(&p), 0o600);
    assert_eq!(load(&p).unwrap().push["atlas"], [PathBuf::from("/h/db")]);
    assert_eq!(std::fs::read_dir(p.parent().unwrap()).unwrap().count(), 1);
    // removing from a missing file: no change, no file created
    let q = d.path().join("none/relay.toml");
    assert!(!edit_push(&q, "atlas", None, Some(Path::new("/h/db"))).unwrap());
    assert!(!q.exists());

    // inline `push = {..}` (13's line editor refused these)
    let i = d.path().join("inline.toml");
    std::fs::write(&i, "push = { atlas = [\"/h/a\"] } # inline\n").unwrap();
    assert!(edit_push(&i, "atlas", Some(Path::new("/h/b")), None).unwrap());
    assert!(edit_push(&i, "forge", Some(Path::new("/h/c")), None).unwrap());
    let c = load(&i).unwrap();
    assert_eq!(c.push["atlas"], [PathBuf::from("/h/a"), "/h/b".into()]);
    assert_eq!(c.push["forge"], [PathBuf::from("/h/c")]);
    assert!(std::fs::read_to_string(&i).unwrap().contains("# inline"));

    // remove matches `~` entries and entries that name the same dir through a symlink
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let h = d.path().join("home.toml");
    std::fs::write(&h, "[push]\natlas = [\"~/mmux-hooks/db\"]\n").unwrap();
    assert!(!edit_push(&h, "atlas", None, Some(Path::new("/elsewhere/db"))).unwrap());
    assert!(edit_push(&h, "atlas", None, Some(&home.join("mmux-hooks/db"))).unwrap());
    assert!(load(&h).unwrap().push.is_empty());
    let real = d.path().join("bundle");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, d.path().join("link")).unwrap();
    let s = d.path().join("sym.toml");
    std::fs::write(&s, format!("[push]\natlas = [{:?}]\n", d.path().join("link").to_str().unwrap())).unwrap();
    assert!(edit_push(&s, "atlas", None, Some(&real)).unwrap());
    assert!(load(&s).unwrap().push.is_empty());

    // refused, file byte-identical: broken file, bad node, push of the wrong type
    for (text, node) in [("allow = [\"a -> b\"]\n", "atlas"), ("allow = []\n", "Bad Node"), ("push = 3\n", "atlas"), ("push = 3\nallow = []\n", "atlas")] {
        let b = d.path().join("bad.toml");
        std::fs::write(&b, text).unwrap();
        assert!(edit_push(&b, node, Some(Path::new("/h/x")), None).is_err(), "{text:?} {node}");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), text);
    }
}

/// Env is process-global: the only env writes in this binary, under [`env_lock`].
#[test]
fn default_path_precedence() {
    let _g = env_lock();
    let keys = ["MMUX_RELAY_CONFIG", "XDG_CONFIG_HOME", "HOME"];
    let saved: Vec<_> = keys.iter().map(std::env::var_os).collect();
    let set = |k: &str, v: Option<&str>| {
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    };
    let home = saved[2].clone().map(PathBuf::from).unwrap();
    set("MMUX_RELAY_CONFIG", Some("/tmp/x/relay.toml"));
    set("XDG_CONFIG_HOME", Some("/xdg"));
    assert_eq!(default_path(), PathBuf::from("/tmp/x/relay.toml"));
    set("MMUX_RELAY_CONFIG", Some(""));
    assert_eq!(default_path(), PathBuf::from("/xdg/mmux/relay.toml"));
    set("MMUX_RELAY_CONFIG", None);
    assert_eq!(default_path(), PathBuf::from("/xdg/mmux/relay.toml"));
    set("XDG_CONFIG_HOME", None);
    assert_eq!(default_path(), home.join(".config/mmux/relay.toml"));
    for (k, v) in keys.iter().zip(saved) {
        set(k, v.as_deref().map(|v| v.to_str().unwrap()));
    }
    assert!(policy::parse_rule("a -> b topic:x").is_ok());
}
