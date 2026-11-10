//! Fleet app manifests (`app.toml`): the parser + validation, the cron grammar and next-fire search of
//! scheduled jobs, durations, jitter, placement on a small fleet and the consent sheet text. Invariants: no
//! panic (overflow included), bounded time.
#![no_main]

use std::collections::{BTreeMap, BTreeSet};

use libfuzzer_sys::fuzz_target;
use mmux_fleet::manifest::{failover_after_ms, parse_duration_ms, valid_name};
use mmux_fleet::placement::{self, SolveInput};
use mmux_fleet::{consent, schedule, AppManifest, Facts, Machine, Roster, Topology};

/// 2026-01-01T00:00:00Z and a few instants around DST changes / leap days / the far future.
const NOW: &[i64] = &[1_767_225_600_000, 1_772_323_200_000, 1_793_491_200_000, 4_102_444_800_000, 0];

fn fleet() -> (Roster, BTreeMap<String, Facts>) {
    let mut roster = Roster::default();
    let mut facts = BTreeMap::new();
    for (n, labels) in [("mac", vec!["ui"]), ("devbox", vec!["devbox", "gpu"]), ("pi", vec![])] {
        roster.machines.insert(n.into(), Machine { labels: labels.into_iter().map(String::from).collect(), ..Default::default() });
        facts.insert(
            n.to_string(),
            Facts { os: "linux".into(), arch: "x86_64".into(), cpus: 4, mem_bytes: 8 << 30, caps: ["fleet", "apps", "bundles2"].map(String::from).into(), ..Default::default() },
        );
    }
    (roster, facts)
}

fn cron(c: &str, tz: Option<&str>) {
    let _ = schedule::describe(c, tz);
    let Ok(cron) = schedule::parse(c) else { return };
    let _ = cron.words();
    let _ = cron.min_period_ms();
    if let Ok(z) = schedule::time_zone(tz) {
        for now in NOW {
            if let Some(t) = cron.next_after(*now, &z) {
                assert!(t > *now, "next fire {t} not after {now}");
                let _ = schedule::clock_text(t.max(0) as u64, &z);
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    // the text as a bare cron line / duration too (the grammar on its own)
    if text.len() < 200 {
        cron(text, None);
        cron(text, Some("America/Denver"));
        let _ = parse_duration_ms(text);
        let _ = schedule::time_zone(Some(text));
        let _ = valid_name(text);
    }
    let Ok(m) = AppManifest::parse(text) else { return };
    let nodes = vec!["mac".to_string(), "devbox".to_string()];
    for (name, role) in &m.roles {
        let _ = failover_after_ms(role);
        let _ = consent::schedule_words(role, &nodes);
        if let Some(s) = &role.schedule {
            cron(&s.cron, s.tz.as_deref());
            if let Some(j) = s.jitter.as_deref().and_then(parse_duration_ms) {
                let _ = schedule::jitter_offset_ms(&m.name, name, "devbox", j);
            }
            if let Some(t) = s.timeout.as_deref().and_then(parse_duration_ms) {
                let _ = schedule::dur_words(t);
            }
        }
    }
    let (roster, facts) = fleet();
    let manifests: BTreeMap<String, (AppManifest, String)> = [(m.name.clone(), (m.clone(), "tree".to_string()))].into();
    let reachable: BTreeSet<String> = roster.machines.keys().cloned().collect();
    let topo = Topology::default();
    let down = BTreeMap::new();
    let input = SolveInput { manifests: &manifests, roster: &roster, facts: &facts, topology: &topo, current: None, reachable: &reachable, down_since: &down, now_ms: NOW[0] as u64 };
    if let Ok(p) = placement::solve(&input) {
        if let Some(ap) = p.apps.get(&m.name) {
            let plan = consent::plan(&m, ap, &roster, None);
            let c = consent::approve(&plan, &[]);
            for n in &nodes {
                let _ = consent::grants_for(&c, n);
            }
        }
    }
    let _ = consent::talk_diff(&m, &m);
});
