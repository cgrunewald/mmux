//! `mmux net …` (harness/apps/CONTRACTS.md §0 planner 1, §6.6.4; bead f30).
//!
//! ```text
//! mmux net status [--on a,b] [--json]   link state per fabric on each machine (net.status)
//! mmux net path <a> <b> [--json]        omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops
//! ```
//!
//! `status` asks the daemons (every roster machine, or `--on`); `path` is
//! computed from the controller's signed network doc + roster (no live hub
//! needed). Through the running app: ctl verbs `apps.net.status|path`.

use mmux_fleet::network::format_path;
use mmux_fleetctl::Controller;
use mmux_proto::fleet::{exit, reason, NetStatus};
use serde_json::json;

use crate::apps::ctx::{self, fail, parse_args, usage, Args, Headless, Mode};

pub const VERBS: &[&str] = &["status", "path"];

pub const USAGE: &str = "usage: mmux net <verb> …   the network layer below the apps
  status [--on a,b] [--json]   link state per fabric on each enrolled machine (or --on): hub, up/down, rtt, durable queued
  path <a> <b> [--json]        the route between two machines from the signed network doc, e.g.
                               omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops
flags: --headless (never the running app) · -v
exit: 0 ok · 1 error · 2 usage · 4 unreachable / no route";

const NOUN: &str = "net";

/// `mmux net <verb> …` (`args` start after `net`).
pub fn run(args: &[String]) -> i32 {
    let a = match parse_args(args) {
        Ok(a) => a,
        Err(m) => return usage(NOUN, USAGE, &m),
    };
    let verb = a.pos.first().cloned().unwrap_or_default();
    if a.help || verb == "help" {
        println!("{USAGE}");
        return exit::OK;
    }
    match (verb.as_str(), a.pos.len()) {
        ("status", 1) | ("path", 3) => {}
        ("", _) => return usage(NOUN, USAGE, ""),
        (v, _) if VERBS.contains(&v) => return usage(NOUN, USAGE, &format!("wrong arguments for net {verb}")),
        _ => return usage(NOUN, USAGE, &format!("unknown verb {verb:?}")),
    }
    match ctx::mode(a.headless) {
        Mode::Ctl(sock) => match verb.as_str() {
            "status" => ctx::ctl_print(NOUN, &sock, "apps.net.status", json!({"on": a.on}), a.json),
            _ => ctx::ctl_print(NOUN, &sock, "apps.net.path", json!({"from": a.pos[1], "to": a.pos[2]}), a.json),
        },
        Mode::Headless => {
            let rt = match ctx::runtime() {
                Ok(r) => r,
                Err(c) => return c,
            };
            rt.block_on(async {
                let h = match Headless::open(a.verbose) {
                    Ok(h) => h,
                    Err(e) => return fail(NOUN, &e),
                };
                let code = match verb.as_str() {
                    "status" => status(&h, &a).await,
                    _ => path(&h.ctl, &a.pos[1], &a.pos[2], a.json),
                };
                h.close();
                code
            })
        }
    }
}

async fn status(h: &Headless, a: &Args) -> i32 {
    let nodes: Vec<String> = if a.on.is_empty() { h.ctl.roster().map(|r| r.1.machines.keys().cloned().collect()).unwrap_or_default() } else { a.on.clone() };
    if nodes.is_empty() {
        eprintln!("mmux net: no machine enrolled (`mmux fleet enroll <host>…`), and no --on");
        return exit::USAGE;
    }
    h.connect(nodes.iter().cloned()).await;
    let fails = h.failures();
    let mut all = Vec::new();
    let mut code = exit::OK;
    for n in &nodes {
        if let Some(e) = fails.get(n) {
            eprintln!("mmux net: {n} is unreachable: {e}");
            code = exit::RELAY_DOWN;
            continue;
        }
        match h.ctl.link().call(n, "net.status", json!({})).await.and_then(|v| serde_json::from_value::<NetStatus>(v).map_err(|e| mmux_fleetctl::CtlError::Other(format!("{n}: net.status: {e}")))) {
            Ok(mut s) => {
                if s.node.is_empty() {
                    s.node = n.clone();
                }
                all.push(s);
            }
            Err(e) => code = fail(NOUN, &e),
        }
    }
    if a.json {
        println!("{}", serde_json::to_string(&all).unwrap_or_default());
        return code;
    }
    let now = ctx::now_ms();
    for s in &all {
        let v = if s.network_version == 0 { "no network doc (legacy: the Mac relay only)".to_owned() } else { format!("network v{}", s.network_version) };
        println!("{} · {v} · {} durable queued", s.node, s.queued);
        let text = mmuxd::net::status_text(s, now);
        for l in text.lines() {
            println!("  {l}");
        }
        if s.fabrics.is_empty() {
            println!("  no fabric links");
        }
    }
    code
}

/// `net path a b` from the held network doc and roster.
fn path(ctl: &Controller, a: &str, b: &str, json_out: bool) -> i32 {
    if ctl.network().is_none() {
        eprintln!("mmux net: no network doc yet: `mmux fleet network <network.toml>` signs and pushes one");
        return exit::USAGE;
    }
    match ctl.topology().path(a, b) {
        Ok(hops) => {
            let text = format_path(&hops, None);
            if json_out {
                println!("{}", json!({"hops": hops.iter().map(|h| json!({"node": h.node, "via": h.via, "fabric": h.fabric})).collect::<Vec<_>>(), "text": text}));
            } else {
                println!("{text}");
            }
            exit::OK
        }
        Err(e) => {
            eprintln!("mmux net: {e} (reason {}): no fabric or gateway chain joins them in the network doc", reason::NO_ROUTE);
            ctx::reason_exit(reason::NO_ROUTE)
        }
    }
}
