//! `mmux net …` (harness/apps/CONTRACTS.md §0 planner 1, §6.6.4; bead f30).
//!
//! ```text
//! mmux net status [--on a,b] [--json]   link state per fabric on each machine (net.status)
//! mmux net path <a> <b> [--json]        omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops
//! mmux net wait <node> [--fabric f] [--timeout 30s] [--json]
//!                                       exit 0 once the node's fabrics (or --fabric) are attached
//! ```
//!
//! `wait` polls the node's `net.status` until every wanted fabric reads `attached` (the
//! router's up set: a send right after routes), not merely `up` (the link transport).
//!
//! `status` asks the daemons (every roster machine, or `--on`); `path` is
//! computed from the controller's signed network doc + roster (no live hub
//! needed). Through the running app: ctl verbs `apps.net.status|path`.

use mmux_fleet::network::format_path;
use mmux_fleetctl::Controller;
use std::time::Duration;

use mmux_proto::fleet::{exit, reason, NetStatus};
use serde_json::json;

use crate::apps::ctx::{self, fail, parse_args, usage, Args, Headless, Mode};

pub const VERBS: &[&str] = &["status", "path", "wait"];

/// `net wait` without `--timeout`.
pub const WAIT_DEFAULT: Duration = Duration::from_secs(30);
/// `net wait` asks the node this often.
const WAIT_POLL: Duration = Duration::from_millis(50);

pub const USAGE: &str = "usage: mmux net <verb> …   the network layer below the apps
  status [--on a,b] [--json]   link state per fabric on each enrolled machine (or --on): hub, up/down, rtt, durable queued;
                               `up (attaching)`: the link is up but the hub has not attached over it yet (sends: no_route)
  wait <node> [--fabric f,g] [--timeout 30s] [--json]
                               until <node>'s fabrics (all, or --fabric) are attached, i.e. sends route; exit 4 if not in time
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
        ("status", 1) | ("path", 3) | ("wait", 2) => {}
        ("", _) => return usage(NOUN, USAGE, ""),
        (v, _) if VERBS.contains(&v) => return usage(NOUN, USAGE, &format!("wrong arguments for net {verb}")),
        _ => return usage(NOUN, USAGE, &format!("unknown verb {verb:?}")),
    }
    let timeout = match a.timeout.as_deref().map(|t| mmux_fleet::manifest::parse_duration_ms(t).ok_or(t)) {
        None => WAIT_DEFAULT,
        Some(Ok(ms)) => Duration::from_millis(ms),
        Some(Err(t)) => return usage(NOUN, USAGE, &format!("--timeout {t:?}: want e.g. 500ms, 30s, 2m")),
    };
    match ctx::mode(a.headless) {
        Mode::Ctl(sock) if verb == "wait" => {
            let rt = match ctx::runtime() {
                Ok(r) => r,
                Err(c) => return c,
            };
            let node = a.pos[1].clone();
            rt.block_on(wait(&node, &a, timeout, || {
                let r = ctx::ctl(&sock, "apps.net.status", json!({"on": [node.clone()]})).and_then(|v| app_status(v, &node));
                std::future::ready(r)
            }))
        }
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
                    "wait" => wait_headless(&h, &a, timeout).await,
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
        // this Mac → the machine: quic, or ssh and why (transport.json, the last connect)
        if let Some(t) = mmux_core::connector::transport::Store::default().get(&s.node).describe() {
            println!("  transport: {t}");
        }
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

/// One node's entry of the app's `apps.net.status` answer.
fn app_status(v: serde_json::Value, node: &str) -> Result<NetStatus, String> {
    let e = v.as_array().and_then(|a| a.iter().find(|e| e.get("node").and_then(|n| n.as_str()) == Some(node))).cloned().ok_or_else(|| format!("{node}: no net.status"))?;
    if let Some(err) = e.get("error").and_then(|e| e.as_str()) {
        return Err(format!("{node}: {err}"));
    }
    serde_json::from_value(e).map_err(|e| format!("{node}: net.status: {e}"))
}

async fn wait_headless(h: &Headless, a: &Args, timeout: Duration) -> i32 {
    let node = a.pos[1].clone();
    h.connect([node.clone()]).await;
    if let Some(e) = h.failures().get(&node) {
        eprintln!("mmux net: {node} is unreachable: {e}");
        return exit::RELAY_DOWN;
    }
    wait(&node, a, timeout, || async {
        let v = h.ctl.link().call(&node, "net.status", json!({})).await.map_err(|e| e.to_string())?;
        serde_json::from_value::<NetStatus>(v).map_err(|e| format!("{node}: net.status: {e}"))
    })
    .await
}

/// `net wait`: 0 once routable (prints the status), 4 when the time runs out.
async fn wait<F, Fut>(node: &str, a: &Args, timeout: Duration, fetch: F) -> i32
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<NetStatus, String>>,
{
    match mmuxd::net::wait_routable(fetch, &a.fabrics, timeout, WAIT_POLL).await {
        Ok(s) if a.json => {
            println!("{}", serde_json::to_string(&s).unwrap_or_default());
            exit::OK
        }
        Ok(s) => {
            let which: Vec<&str> = s.fabrics.iter().filter(|f| a.fabrics.is_empty() || a.fabrics.contains(&f.fabric)).map(|f| f.fabric.as_str()).collect();
            println!("{node}: attached ({})", which.join(", "));
            exit::OK
        }
        Err(why) => {
            eprintln!("mmux net: {node} not routable within {} ms: {why} (reason {})", timeout.as_millis(), reason::NO_ROUTE);
            exit::RELAY_DOWN
        }
    }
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
