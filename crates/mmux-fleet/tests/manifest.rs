//! app.toml parse + validate, plugin.toml compat (bead f03, CONTRACTS §0.9,
//! §7.1, §7.3, §8.3, §9.3.2). Fixtures: tests/fixtures/manifests/{good,bad}.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use mmux_fleet::{
    manifest::{self, load_any, MAX_MANIFEST},
    AppManifest, CommandDecl, ConfigField, ConfigType, Diag, Failover, Grant, Health, Need, NetworkNeeds, PanelDecl, Place, Restart, Role, Runtime, Service,
    StatusDecl, UiDecl,
};

fn fixtures() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/manifests") }

fn read(rel: &str) -> String { std::fs::read_to_string(fixtures().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}")) }

fn s(v: &[&str]) -> Vec<String> { v.iter().map(|x| (*x).to_owned()).collect() }

/// The design's beads-fleet example (made valid: `beads.ping` served).
fn beads_fleet_expected() -> AppManifest {
    let mut roles = BTreeMap::new();
    roles.insert(
        "server".to_owned(),
        Role {
            place: Place { count: Some(1), every: false, where_: vec![], prefer: s(&["label:always-on"]) },
            service: Service { exec: s(&["bd", "serve"]), restart: Restart::Always, health: Health::Req("beads.ping".into()), ..Service::default() },
            serve: s(&["beads.claim", "beads.done", "beads.list", "beads.ping"]),
            queue: Some("work".into()),
            ..Role::default()
        },
    );
    roles.insert(
        "worker".to_owned(),
        Role {
            place: Place { count: None, every: true, where_: s(&["label:agents", "!role:server"]), prefer: vec![] },
            service: Service { exec: s(&["node", "worker.mjs"]), restart: Restart::OnFailure, ..Service::default() },
            grants: vec![Grant::PaneSpawn, Grant::AgentsRead],
            ..Role::default()
        },
    );
    let mut talk = BTreeMap::new();
    talk.insert("worker -> server".to_owned(), s(&["topic:beads.*"]));
    talk.insert("server -> mac".to_owned(), s(&["topic:app.beads-fleet.**"]));
    let mut config = BTreeMap::new();
    config.insert("max_agents".to_owned(), ConfigField { ty: ConfigType::Int, default: Some(serde_json::json!(2)), per_machine: true, ..ConfigField::default() });
    AppManifest {
        name: "beads-fleet".into(),
        version: "0.1.0".into(),
        description: None,
        roles,
        talk,
        network: NetworkNeeds { needs: vec![Need::Request, Need::Durable, Need::Stream] },
        ui: UiDecl {
            panel: vec![PanelDecl { id: "board".into(), kind: "web".into(), entry: Some("ui/index.html".into()), where_: Some("inspector".into()), title: None }],
            status: Some(StatusDecl { command: "beads.summary".into(), role: None, every: None }),
            ..UiDecl::default()
        },
        config,
        secrets: vec![],
        driver: vec![],
        commands: Vec::new(), // f63
        blobs: None,
    }
}

#[test]
fn beads_fleet_parses_to_the_exact_struct() {
    let m = AppManifest::parse(&read("good/beads-fleet.toml")).unwrap();
    assert_eq!(m, beads_fleet_expected());
    // §0 planner 8: the queue host does not fail over, the stateless worker does (control)
    assert_eq!(m.roles["server"].failover, None);
    assert_eq!(m.roles["server"].effective_failover(), Failover::None);
    assert_eq!(m.roles["worker"].effective_failover(), Failover::Control);
    assert_eq!(manifest::failover_after_ms(&m.roles["server"]), 120_000);
    assert!(m.validate().is_ok());
}

#[test]
fn the_design_example_as_written_fails_only_on_its_health_check() {
    // health = "req:beads.ping" but the server's serve lacks beads.ping
    let e = AppManifest::parse(&read("good/beads-fleet-design.toml")).unwrap_err();
    assert_eq!(e, vec![Diag::new(14, 66, "role `server`: health req:beads.ping is not in this role's serve")]);
    assert_eq!(e[0].to_string(), "14:66: role `server`: health req:beads.ping is not in this role's serve");
}

#[test]
fn fleet_health_parses() {
    let m = AppManifest::parse(&read("good/fleet-health.toml")).unwrap();
    assert_eq!(m.name, "fleet-health");
    assert_eq!(m.description.as_deref(), Some("Every machine reports health; one board aggregates it for the Mac"));
    assert_eq!(m.roles.keys().collect::<Vec<_>>(), ["board", "reporter"]);
    let (rep, board) = (&m.roles["reporter"], &m.roles["board"]);
    assert!(rep.place.every && rep.place.count.is_none());
    assert_eq!(rep.on, ["health.tick"]);
    assert_eq!(rep.service.restart, Restart::Always);
    assert_eq!(board.place.count, Some(1));
    assert_eq!(board.place.prefer, ["label:always-on", "power:ac"]);
    assert!(board.kv);
    assert_eq!(board.service.health, Health::Req("health.get".into()));
    assert_eq!(board.service.limits.memory_mb, Some(256));
    // explicit `control` wins over the kv default (`none`)
    assert_eq!(board.effective_failover(), Failover::Control);
    assert_eq!(manifest::failover_after_ms(board), 90_000);
    assert_eq!(m.talk["reporter -> board"], ["topic:health.report"]);
    assert_eq!(m.network.needs, [Need::Request, Need::Signal, Need::Durable]);
    assert_eq!(m.ui.panel, [PanelDecl { id: "board".into(), kind: "web".into(), entry: Some("web/index.html".into()), where_: None, title: Some("Fleet health".into()) }]);
    assert_eq!(m.ui.status, Some(StatusDecl { command: "health.summary".into(), role: Some("board".into()), every: Some("30s".into()) }));
    assert_eq!(m.ui.notifications, ["health.alert"]);
    assert_eq!(m.config["stale_after_s"].min, Some(10.0));
    assert_eq!(m.config["report_every"].ty, ConfigType::String);
}

/// Every validation rule has a failing fixture: (file, line, col, message
/// substring). Line/col point at the offending key or value.
const BAD: &[(&str, u32, u32, &str)] = &[
    ("bad-name", 1, 8, "bad app name `Demo_App`"),
    ("empty-version", 2, 11, "version is empty"),
    ("no-roles", 0, 0, "an app needs at least one [roles.<name>]"),
    ("too-many-roles", 4, 2, "17 roles (max 16)"),
    ("bad-role-name", 4, 8, "bad role name `Server`"),
    ("count-and-every", 5, 22, "place has both count and every"),
    ("count-zero", 5, 19, "count must be ≥ 1"),
    ("place-missing", 4, 8, "place needs count = <n> or every = true"),
    ("bad-selector", 5, 43, "bad selector `zone:eu`: unknown kind `zone`"),
    ("selector-unknown-role", 5, 31, "bad selector `!role:db`: no role `db` in this app"),
    ("selector-bad-os", 5, 32, "bad selector `os:windows`: os is linux or macos"),
    ("selector-bad-mem", 5, 31, "bad selector `mem>=lots`"),
    ("serve-reserved", 7, 22, "serve pattern `mmux.kv.get` is reserved"),
    ("serve-bad-pattern", 7, 10, "bad serve pattern `Demo.Get`"),
    ("on-reserved", 8, 7, "on pattern `mmux.**` is reserved"),
    ("talk-unknown-role", 14, 1, "talk `worker -> db`: unknown role `db`"),
    ("talk-port-cap", 14, 39, "talk cap `port:8080`: ports are not talk caps, use exposes"),
    ("talk-reserved", 14, 23, "talk pattern `mmux.secret.get` is reserved"),
    ("talk-bad-rule", 14, 1, "bad talk rule `worker to server`"),
    ("talk-to-any", 14, 1, "the target must be a role or mac, not *"),
    ("talk-too-many", 13, 2, "65 talk rules (max 64)"),
    ("bad-queue-name", 8, 9, "bad queue name `Work Queue`"),
    ("health-not-served", 6, 43, "health req:demo.ping is not in this role's serve"),
    ("bad-failover-after", 8, 18, "bad failover_after `soon`"),
    ("bad-failover", 8, 12, "unknown variant `auto`"),
    ("unknown-grant", 8, 10, "unknown grant `root`"),
    ("secret-grant-undeclared", 8, 11, "grant `secrets:DB_TOKEN` names no declared [[secrets]]"),
    ("typo-grant-key", 12, 1, "unknown key `grnats` in [roles.worker] (did you mean `grants`?)"),
    ("unknown-top-key", 3, 1, "unknown key `descripton` in the top level (did you mean `description`?)"),
    ("unknown-service-key", 6, 34, "unknown key `restarts` in roles.server.service (did you mean `restart`?)"),
    ("unknown-panel-key", 10, 39, "unknown key `file` in ui.panel"),
    ("exec-empty", 6, 1, "service.exec must name a program"),
    ("two-kv-roles", 13, 6, "fleet KV is already hosted by role `server`"),
    ("exposes-port-zero", 8, 18, "exposes `ui` port 0"),
    ("config-default-type", 10, 40, "default \"two\" is not an int"),
    ("config-min-max", 10, 49, "min 10 > max 1"),
    ("config-enum-default", 10, 37, "default \"fast\" is not one of the enum values"),
    ("config-bad-type", 10, 18, "unknown variant `list`"),
    ("config-too-many", 9, 2, "65 config fields (max 64)"),
    ("driver-missing-sha", 9, 1, "driver `corp-proxy` needs sha256 (64 hex)"),
    ("driver-bad-sha", 12, 10, "sha256 must be 64 hex chars"),
    ("panel-entry-dotdot", 10, 47, "entry `web/../../secret.html` must be a relative path inside the bundle (no `..`)"),
    ("panel-entry-absolute", 10, 47, "entry `/etc/passwd` must be a relative path"),
    ("panel-web-no-entry", 9, 1, "kind web needs entry"),
    ("ui-status-unknown-role", 10, 45, "no role `db` in this app"),
    ("secret-unknown-role", 11, 10, "secret `DB_TOKEN`: no role `db` in this app"),
    ("syntax-error", 4, 14, "invalid table header"),
    // scheduled jobs (docs/apps.md §15)
    ("job-service-and-schedule", 6, 1, "role `backup`: has both service and schedule/run"),
    ("job-no-run", 6, 1, "role `backup`: schedule needs run = { exec = [...] }"),
    ("job-bad-cron", 6, 21, "schedule.cron: hour `25` is out of range (0-23)"),
    ("job-bad-tz", 6, 39, "schedule.tz: unknown time zone `Mars/Olympus`"),
    ("job-jitter-over-period", 6, 46, "schedule.jitter `1h` is longer than the schedule's period (15 minutes)"),
    ("job-serve", 8, 1, "role `backup`: a scheduled job cannot use `serve`"),
    ("job-unknown-schedule-key", 6, 31, "unknown key `timezone` in roles.backup.schedule"),
    ("job-bad-overlap", 6, 41, "unknown variant `parallel`"),
];

#[test]
fn every_rule_has_a_failing_fixture_with_its_position() {
    let mut failures = Vec::new();
    for (name, line, col, needle) in BAD {
        let text = read(&format!("bad/{name}.toml"));
        match AppManifest::parse(&text) {
            Ok(_) => failures.push(format!("{name}: parsed OK, want {line}:{col} {needle}")),
            Err(diags) => {
                if !diags.iter().any(|d| d.line == *line && d.col == *col && d.msg.contains(needle)) {
                    failures.push(format!("{name}: want {line}:{col} `{needle}`, got {diags:?}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // every fixture on disk is in the table (and vice versa)
    let mut on_disk: Vec<String> = std::fs::read_dir(fixtures().join("bad")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().trim_end_matches(".toml").to_owned()).collect();
    on_disk.sort();
    let mut listed: Vec<String> = BAD.iter().map(|b| b.0.to_owned()).collect();
    listed.sort();
    assert_eq!(on_disk, listed);
    assert!(BAD.len() >= 25);
}

#[test]
fn a_typo_in_a_role_never_drops_a_grant_silently() {
    let text = read("bad/typo-grant-key.toml");
    // serde alone would accept it and the worker would have no grants
    let lax: AppManifest = toml::from_str(&text).unwrap();
    assert!(lax.roles["worker"].grants.is_empty());
    let e = AppManifest::parse(&text).unwrap_err();
    assert_eq!(e, vec![Diag::new(12, 1, "unknown key `grnats` in [roles.worker] (did you mean `grants`?)")]);
}

#[test]
fn diagnostics_collect_and_sort() {
    let text = "name = \"Bad\"\nversion = \"\"\nbogus = 1\n\n[roles.server]\nplace = { count = 0 }\nservice = { exec = [\"x\"] }\n";
    let e = AppManifest::parse(text).unwrap_err();
    let pos: Vec<(u32, u32)> = e.iter().map(|d| (d.line, d.col)).collect();
    assert_eq!(pos, [(1, 8), (2, 11), (3, 1), (6, 19)], "{e:?}");
}

#[test]
fn manifest_size_limit() {
    let base = read("good/beads-fleet.toml");
    let pad = "#".repeat(MAX_MANIFEST - base.len() - 1);
    let ok = format!("{base}{pad}\n");
    assert_eq!(ok.len(), MAX_MANIFEST);
    assert!(AppManifest::parse(&ok).is_ok());
    let big = format!("{base}{pad}#\n");
    let e = AppManifest::parse(&big).unwrap_err();
    assert_eq!(e, vec![Diag::whole(format!("manifest is {} bytes (max 65536)", MAX_MANIFEST + 1))]);
}

#[test]
fn validate_without_text_has_no_positions() {
    let mut m = beads_fleet_expected();
    assert!(m.validate().is_ok());
    m.roles.get_mut("worker").unwrap().serve.push("mmux.bundle.put".into());
    m.talk.insert("worker -> db".into(), s(&["port:22"]));
    let e = m.validate().unwrap_err();
    assert!(e.iter().all(|d| d.line == 0 && d.col == 0), "{e:?}");
    let msgs: Vec<&str> = e.iter().map(|d| d.msg.as_str()).collect();
    assert!(msgs.iter().any(|m| m.contains("`mmux.bundle.put` is reserved")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("unknown role `db`")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("use exposes")), "{msgs:?}");
}

#[test]
fn durations_and_failover_after() {
    assert_eq!(manifest::parse_duration_ms("90s"), Some(90_000));
    assert_eq!(manifest::parse_duration_ms("2m"), Some(120_000));
    assert_eq!(manifest::parse_duration_ms("1h"), Some(3_600_000));
    assert_eq!(manifest::parse_duration_ms("250ms"), Some(250));
    for bad in ["", "90", "s", "0s", "1d", "-1s", "1.5s"] {
        assert_eq!(manifest::parse_duration_ms(bad), None, "{bad}");
    }
    let role = Role { failover_after: Some("2m".into()), ..Role::default() };
    assert_eq!(manifest::failover_after_ms(&role), 120_000);
    assert_eq!(manifest::failover_after_ms(&Role::default()), manifest::DEFAULT_FAILOVER_AFTER_MS);
}

#[test]
fn a_kv_or_queue_role_defaults_to_no_failover() {
    let text = read("good/beads-fleet.toml").replace("queue  = \"work\"", "kv = true");
    let m = AppManifest::parse(&text).unwrap();
    assert_eq!(m.roles["server"].effective_failover(), Failover::None);
    let text = read("good/beads-fleet.toml").replace("queue  = \"work\"", "queue = \"work\"\nfailover = \"app\"");
    assert_eq!(AppManifest::parse(&text).unwrap().roles["server"].effective_failover(), Failover::App);
}

// ------------------------------------------------------------------ plugin.toml

fn plugin_dirs() -> Vec<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples");
    let mut v: Vec<PathBuf> = std::fs::read_dir(root).unwrap().map(|e| e.unwrap().path()).filter(|p| p.join("plugin.toml").is_file()).collect();
    v.sort();
    v
}

#[test]
fn every_example_plugin_converts_and_validates() {
    let dirs = plugin_dirs();
    assert!(dirs.len() >= 3, "{dirs:?}");
    for dir in &dirs {
        let pm = mmux_plugin_host::manifest::Manifest::load(dir).unwrap();
        let app = AppManifest::from_plugin(&pm);
        assert_eq!(app.validate(), Ok(()), "{}", dir.display());
        assert_eq!(app.name, pm.name);
        assert_eq!(app.roles.keys().collect::<Vec<_>>(), ["main"]);
        let main = &app.roles["main"];
        assert!(main.place.every && main.place.count.is_none());
        assert_eq!(main.service.runtime, Runtime::Plugin);
        assert_eq!(main.service.exec, pm.exec);
        assert_eq!(load_any(dir).unwrap(), app, "load_any reads plugin.toml");
    }
}

#[test]
fn plugin_bus_activation_and_permissions_map() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples");
    let echo = AppManifest::from_plugin(&mmux_plugin_host::manifest::Manifest::load(&root.join("bus-echo")).unwrap());
    let main = &echo.roles["main"];
    assert_eq!(main.serve, ["echo.**"]);
    assert_eq!(main.on, ["deploy.**"]);
    assert!(main.grants.is_empty(), "bus.publish needs no grant");
    assert_eq!(echo.description.as_deref(), Some("Answers bus requests on echo.** with their input; logs deploy.** signals (example bus plugin)"));

    let pr = AppManifest::from_plugin(&mmux_plugin_host::manifest::Manifest::load(&root.join("pr-status")).unwrap());
    assert_eq!(pr.roles["main"].grants, [Grant::FsRead, Grant::Net]);
    assert_eq!(
        pr.ui.commands,
        [
            CommandDecl { title: "Open PR in browser".into(), topic: "pr-status.open".into(), role: Some("main".into()) },
            CommandDecl { title: "Refresh PR status".into(), topic: "pr-status.refresh".into(), role: Some("main".into()) },
        ]
    );
    assert_eq!(pr.ui.panel, [PanelDecl { id: "pr-status.panel".into(), kind: "tree".into(), entry: None, where_: Some("sidebar.worktree".into()), title: Some("Pull request".into()) }]);

    let all = mmux_plugin_host::manifest::Manifest::parse(
        "name = \"all\"\nversion = \"1\"\nexec = [\"plugin.wasm\"]\nruntime = \"wasm\"\npermissions = [\"pane.spawn\", \"pane.read\", \"pane.write\", \"git.read\", \"fs.read\", \"git.write\", \"net\", \"bus.publish\"]\nlimits = { memory_mb = 64 }\n",
    )
    .unwrap();
    let app = AppManifest::from_plugin(&all);
    let main = &app.roles["main"];
    assert_eq!(main.service.runtime, Runtime::Wasm);
    assert_eq!(main.service.limits.memory_mb, Some(64));
    assert_eq!(main.grants, [Grant::PaneSpawn, Grant::PaneRead, Grant::PaneWrite, Grant::FsRead, Grant::Net]);
    assert_eq!(app.validate(), Ok(()));
}

// ------------------------------------------------------------------ load_any

fn tmp() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap() }

fn copy_plugin(to: &Path) { std::fs::copy(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples/bus-echo/plugin.toml"), to.join("plugin.toml")).unwrap(); }

#[test]
fn load_any_prefers_app_toml() {
    let d = tmp();
    copy_plugin(d.path());
    std::fs::write(d.path().join("app.toml"), read("good/beads-fleet.toml")).unwrap();
    assert_eq!(load_any(d.path()).unwrap(), beads_fleet_expected());
    assert_eq!(AppManifest::load(d.path()).unwrap(), beads_fleet_expected());
}

#[test]
fn load_any_reports_a_bad_app_toml_instead_of_falling_back() {
    let d = tmp();
    copy_plugin(d.path());
    std::fs::write(d.path().join("app.toml"), read("bad/typo-grant-key.toml")).unwrap();
    let e = load_any(d.path()).unwrap_err();
    assert_eq!((e[0].line, e[0].col), (12, 1), "{e:?}");
}

#[test]
fn load_any_plugin_only_and_empty_dirs() {
    let d = tmp();
    copy_plugin(d.path());
    let app = load_any(d.path()).unwrap();
    assert_eq!(app.name, "bus-echo");
    assert_eq!(app.roles["main"].serve, ["echo.**"]);

    let bad = tmp();
    std::fs::write(bad.path().join("plugin.toml"), "name = \"x\"\nversion = \"1\"\nexec = [\"a\"]\nbogus = 1\n").unwrap();
    let e = load_any(bad.path()).unwrap_err();
    assert_eq!(e[0].line, 4, "plugin.toml syntax/unknown keys keep their line: {e:?}");

    let empty = tmp();
    let e = load_any(empty.path()).unwrap_err();
    assert!(e[0].msg.contains("no app.toml or plugin.toml"), "{e:?}");

    let big = tmp();
    std::fs::write(big.path().join("app.toml"), "#".repeat(MAX_MANIFEST + 1)).unwrap();
    assert!(load_any(big.path()).unwrap_err()[0].msg.contains("max 65536"));
}

/// A scheduled job role parses with its schedule and run; `validate()` (no text) runs the same
/// job rules: a role with both a service and a schedule is refused.
#[test]
fn scheduled_job_role() {
    use mmux_fleet::{CatchUp, Overlap};
    let m = AppManifest::parse(&read("good/backup-job.toml")).unwrap();
    let r = &m.roles["backup"];
    assert!(r.is_job());
    let sch = r.schedule.as_ref().unwrap();
    assert_eq!((sch.cron.as_str(), sch.tz.as_deref(), sch.jitter.as_deref(), sch.timeout.as_deref()), ("0 3 * * *", Some("local"), Some("5m"), Some("30m")));
    assert_eq!((sch.catch_up, sch.overlap), (CatchUp::Once, Overlap::Skip));
    assert_eq!(r.run.as_ref().unwrap().exec, s(&["./backup.sh"]));
    assert_eq!(r.service, Service::default(), "no service on a job role");
    // defaults: catch_up once, overlap skip
    let d = AppManifest::parse("name = \"d\"\nversion = \"1\"\n[roles.j]\nplace = { count = 1 }\nschedule = { cron = \"@every 15m\" }\nrun = { exec = [\"x\"] }\n").unwrap();
    let dj = d.roles["j"].schedule.as_ref().unwrap();
    assert_eq!((dj.catch_up, dj.overlap, dj.tz.as_deref()), (CatchUp::Once, Overlap::Skip, None));
    // built in code: both → error, without positions
    let mut both = m.clone();
    both.roles.get_mut("backup").unwrap().service = Service { exec: s(&["./server"]), ..Service::default() };
    let e = both.validate().unwrap_err();
    assert!(e.iter().any(|d| d.line == 0 && d.msg.contains("has both service and schedule/run")), "{e:?}");
    // a service role without exec still says so (and how to make it a job)
    let mut none = m.clone();
    let rr = none.roles.get_mut("backup").unwrap();
    rr.schedule = None;
    rr.run = None;
    assert!(none.validate().unwrap_err().iter().any(|d| d.msg.contains("service.exec must name a program")));
}

/// `[blobs]` (docs/apps.md §16): defaults, bounds, the grant it needs, its consent line; the
/// shipped example apps/shot-feed parses.
#[test]
fn blobs_section() {
    let base = "name = \"shots\"\nversion = \"0.1.0\"\n[roles.cam]\nplace = { every = true }\nservice = { exec = [\"sh\", \"x.sh\"] }\n";
    let m = AppManifest::parse(&format!("{base}grants = [\"blobs\"]\n")).unwrap();
    assert!(m.uses_blobs() && m.blobs.is_none());
    assert_eq!(m.blob_limits(), (manifest::BLOB_DEFAULT_QUOTA_MB, 7 * 86_400_000));
    let m = AppManifest::parse(&format!("{base}grants = [\"blobs\"]\n[blobs]\nquota_mb = 64\nttl = \"12h\"\n")).unwrap();
    assert_eq!(m.blob_limits(), (64, 12 * 3_600_000));
    assert_eq!(mmux_fleet::consent::blob_words(&m).as_deref(), Some("blobs: up to 64 MB per machine · unpinned blobs kept 12h after last use"));
    let bad = |extra: &str| AppManifest::parse(&format!("{base}{extra}")).unwrap_err().iter().map(|d| d.msg.clone()).collect::<Vec<_>>().join("; ");
    assert!(bad("grants = [\"blobs\"]\n[blobs]\nquota_mb = 0\n").contains("blobs.quota_mb = 0"));
    assert!(bad("grants = [\"blobs\"]\n[blobs]\nttl = \"5s\"\n").contains("blobs.ttl"));
    assert!(bad("grants = [\"blobs\"]\n[blobs]\nreplicas = 2\n").contains("replicas"), "strict keys");
    assert!(bad("[blobs]\nquota_mb = 8\n").contains("blobs"), "[blobs] without the grant");
    let shot = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/shot-feed/app.toml")).unwrap();
    let m = AppManifest::parse(&shot).unwrap_or_else(|e| panic!("apps/shot-feed/app.toml: {e:?}"));
    assert_eq!(m.blob_limits(), (256, 86_400_000));
}
