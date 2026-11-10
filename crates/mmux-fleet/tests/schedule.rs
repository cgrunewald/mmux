//! Scheduled jobs in the consent plan: each job role in plain words, with where it runs now.
//!
//! cargo test -p mmux-fleet --test schedule

use std::collections::BTreeMap;

use mmux_fleet::{consent, AppManifest, AppPlacement, Machine, RolePlacement, Roster};

const APP: &str = include_str!("fixtures/manifests/good/backup-job.toml");

fn roster(nodes: &[&str]) -> Roster {
    let mut r = Roster::default();
    for n in nodes {
        r.machines.insert((*n).to_owned(), Machine { control: *n == "mac", ..Machine::default() });
    }
    r
}

fn placed(role: &str, nodes: &[&str]) -> AppPlacement {
    let mut roles = BTreeMap::new();
    roles.insert(role.to_owned(), RolePlacement { nodes: nodes.iter().map(|n| (*n).to_owned()).collect(), ..RolePlacement::default() });
    AppPlacement { roles, ..AppPlacement::default() }
}

#[test]
fn consent_plan_says_each_schedule_in_plain_words() {
    let m = AppManifest::parse(APP).unwrap();
    let p = consent::plan(&m, &placed("backup", &["devbox-1", "devbox-2", "devbox-3"]), &roster(&["mac", "devbox-1", "devbox-2", "devbox-3"]), None);
    assert_eq!(p.schedules.len(), 1, "{p:#?}");
    let s = &p.schedules[0];
    assert_eq!(s.role, "backup");
    assert_eq!(s.text, "every day at 03:00 local on machines labelled devbox (3 now)");
    assert_eq!(s.detail, "runs ./backup.sh · up to 5m late per machine · stopped after 30m · missed while off: run once · still running: skip");
    assert_eq!(s.nodes, ["devbox-1", "devbox-2", "devbox-3"]);
    // the JSON the sheet reads
    let v = serde_json::to_value(&p).unwrap();
    assert_eq!(v["schedules"][0]["text"], "every day at 03:00 local on machines labelled devbox (3 now)");

    // other shapes: an IANA zone, a count placement, an interval
    let text = APP
        .replace("place    = { every = true, where = [\"label:devbox\"] }", "place    = { count = 1, prefer = [\"label:gh\"] }")
        .replace("cron = \"0 3 * * *\", tz = \"local\", jitter = \"5m\"", "cron = \"30 9 * * mon-fri\", tz = \"America/Denver\"")
        .replace("overlap = \"skip\"", "overlap = \"queue\"");
    let m2 = AppManifest::parse(&text).unwrap();
    let p2 = consent::plan(&m2, &placed("backup", &["atlas"]), &roster(&["mac", "atlas"]), None);
    assert_eq!(p2.schedules[0].text, "every weekday at 09:30 America/Denver on 1 machine (now atlas)");
    assert!(p2.schedules[0].detail.ends_with("still running: queue one"), "{}", p2.schedules[0].detail);
    let m3 = AppManifest::parse(&APP.replace("cron = \"0 3 * * *\"", "cron = \"@every 15m\"").replace("where = [\"label:devbox\"]", "where = []")).unwrap();
    let p3 = consent::plan(&m3, &placed("backup", &[]), &roster(&["mac"]), None);
    assert_eq!(p3.schedules[0].text, "every 15 minutes on every machine (none now)");
    // a service-only app has no schedules (and none in its JSON)
    let svc = AppManifest::parse("name = \"s\"\nversion = \"1\"\n[roles.server]\nplace = { count = 1 }\nservice = { exec = [\"x\"] }\n").unwrap();
    let ps = consent::plan(&svc, &placed("server", &["mac"]), &roster(&["mac"]), None);
    assert!(ps.schedules.is_empty() && serde_json::to_value(&ps).unwrap().get("schedules").is_none());
}
