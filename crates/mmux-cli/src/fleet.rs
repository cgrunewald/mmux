//! `mmux fleet …` (harness/apps/CONTRACTS.md §0 planner 1, §9.1, §9.2, §9.8; bead f30).
//!
//! ```text
//! mmux fleet enroll <host>…               pin the fleet key on each machine, add it to the signed roster
//!   [--replace-key [--yes]]               the machine drops the fleet key it trusts (lost), its docs and placed apps (GH #6)
//! mmux fleet label <host> <label>… [--rm] add (or remove) placement labels; a new roster version
//! mmux fleet network <network.toml>       validate (line:col errors), sign, push to every machine
//! mmux fleet docs [--json]                the signed docs this controller holds
//! ```
//!
//! Headless: `ctx::Headless` (fleet key `$XDG_CONFIG_HOME/mmux/fleet/fleet.key`,
//! state `$XDG_DATA_HOME/mmux/fleet/`). Through the running app: ctl verbs
//! `apps.fleet.enroll|label|network|docs`.

use std::collections::BTreeSet;

use mmux_fleet::DocKind;
use mmux_fleetctl::{Controller, CtlError};
use mmux_proto::fleet::exit;
use serde_json::json;

use crate::apps::ctx::{self, fail, parse_args, usage, Args, Headless, Mode};

pub const VERBS: &[&str] = &["enroll", "label", "network", "docs"];

pub const USAGE: &str = "usage: mmux fleet <verb> …   the machines, their labels and the network of the fleet
  enroll <host>… [--replace-key]  pin the fleet key on each host (config.toml names), add it to the signed roster
                                  --replace-key: the host trusts another (lost) fleet key (fleet_mismatch): it drops
                                  that key, the docs it signed and the apps they placed, then enrolls here; asks on a
                                  tty, needs --yes without one
  label <host> <label>… [--rm]    add placement labels to a machine (--rm: remove them); signs a new roster
  network <network.toml>          validate (file:line:col errors), sign and push the network doc
  docs [--json]                   the signed roster, policy, placement and network this controller holds
flags: --headless (never the running app) · -v
exit: 0 ok · 1 error · 2 usage / invalid · 3 denied · 4 unreachable · 8 verification failed (another fleet's key)";

const NOUN: &str = "fleet";

/// `--replace-key` (only `fleet enroll` takes it), taken out of `args` before the shared parser.
const REPLACE_KEY: &str = "--replace-key";

/// `args` without `--replace-key` (flags end at `--`), and whether it was given.
fn take_replace_key(args: &[String]) -> (Vec<String>, bool) {
    let mut out = Vec::with_capacity(args.len());
    let (mut flags, mut found) = (true, false);
    for x in args {
        if flags && x == "--" {
            flags = false;
        } else if flags && x == REPLACE_KEY {
            found = true;
            continue;
        }
        out.push(x.clone());
    }
    (out, found)
}

/// The recovery hint for a machine that trusts another fleet key.
fn mismatch_hint(host: &str) -> String {
    format!("  {host} trusts another fleet key (fleet_mismatch). If that key is lost, run: mmux fleet enroll {host} --replace-key\n  ({host} then drops the old fleet key, the docs it signed and the apps they placed there)")
}

/// `--replace-key`: confirmed on a tty, or `--yes`. `Err(exit code)` when not.
fn confirm_replace(hosts: &[String], yes: bool) -> Result<(), i32> {
    let what = format!(
        "Replace the fleet key on {}? Each drops the fleet key it trusts now, every doc signed by it and the app instances they placed, then trusts this controller's key.",
        hosts.join(", ")
    );
    if yes {
        return Ok(());
    }
    if !ctx::stdin_tty() {
        eprintln!("mmux {NOUN}: {what}\nmmux {NOUN}: --replace-key needs --yes without a tty; nothing was changed");
        return Err(exit::CONSENT_DECLINED);
    }
    if ctx::confirm(&what) {
        Ok(())
    } else {
        eprintln!("mmux {NOUN}: declined; nothing was changed");
        Err(exit::CONSENT_DECLINED)
    }
}

/// `mmux fleet <verb> …` (`args` start after `fleet`).
pub fn run(args: &[String]) -> i32 {
    let (args, replace_key) = take_replace_key(args);
    let a = match parse_args(&args) {
        Ok(a) => a,
        Err(m) => return usage(NOUN, USAGE, &m),
    };
    let verb = a.pos.first().cloned().unwrap_or_default();
    if a.help || verb == "help" {
        println!("{USAGE}");
        return exit::OK;
    }
    let n = a.pos.len().saturating_sub(1);
    match verb.as_str() {
        "" => return usage(NOUN, USAGE, ""),
        "enroll" if n == 0 => return usage(NOUN, USAGE, "fleet enroll <host>…"),
        "label" if n < 2 => return usage(NOUN, USAGE, "fleet label <host> <label>… [--rm]"),
        "network" if n != 1 => return usage(NOUN, USAGE, "fleet network <network.toml>"),
        "docs" if n != 0 => return usage(NOUN, USAGE, "fleet docs [--json]"),
        v if !VERBS.contains(&v) => return usage(NOUN, USAGE, &format!("unknown verb {v:?}")),
        v if replace_key && v != "enroll" => return usage(NOUN, USAGE, "--replace-key is a flag of fleet enroll"),
        _ => {}
    }
    if replace_key {
        if let Err(code) = confirm_replace(&a.pos[1..], a.yes) {
            return code;
        }
    }
    match ctx::mode(a.headless) {
        Mode::Ctl(sock) => {
            let args = match verb.as_str() {
                "enroll" => json!({"hosts": a.pos[1..], "replace_key": replace_key}),
                "label" => json!({"host": a.pos[1], "labels": a.pos[2..], "rm": a.rm}),
                "network" => match std::fs::read_to_string(&a.pos[1]) {
                    Ok(text) => json!({"text": text, "path": a.pos[1]}),
                    Err(e) => {
                        eprintln!("mmux fleet: {}: {e}", a.pos[1]);
                        return exit::USAGE;
                    }
                },
                _ => json!({}),
            };
            if verb == "enroll" && !a.json {
                // the same lines as the headless enroll, not the ctl reply's JSON
                return match ctx::ctl(&sock, "apps.fleet.enroll", args) {
                    Ok(v) => {
                        print!("{}", enroll_lines(&v));
                        exit::OK
                    }
                    Err(e) => {
                        eprintln!("mmux {NOUN}: {e}");
                        ctx::ctl_exit(&e)
                    }
                };
            }
            ctx::ctl_print(NOUN, &sock, &format!("apps.fleet.{verb}"), args, a.json)
        }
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
                    "enroll" => enroll(&h, &a, replace_key).await,
                    "label" => label(&h, &a).await,
                    "network" => network(&h, &a.pos[1]).await,
                    _ => docs(&h.ctl, a.json),
                };
                h.close();
                code
            })
        }
    }
}

/// One enrolled machine, as both enroll paths print it.
fn enroll_line(host: &str, fingerprint: &str, version: &str, caps: &[String]) -> String {
    format!("enrolled {host}  machine key {fingerprint}  mmuxd {}  caps {}", if version.is_empty() { "?" } else { version }, caps.join(","))
}

/// The app's `apps.fleet.enroll` reply as the headless enroll prints it.
fn enroll_lines(v: &serde_json::Value) -> String {
    let s = |x: &serde_json::Value| x.as_str().unwrap_or_default().to_owned();
    let mut out = String::new();
    for e in v["enrolled"].as_array().into_iter().flatten() {
        let caps: Vec<String> = e["caps"].as_array().into_iter().flatten().map(s).collect();
        out += &enroll_line(&s(&e["host"]), &s(&e["fingerprint"]), &s(&e["version"]), &caps);
        out.push('\n');
    }
    let machines: Vec<String> = v["machines"].as_array().into_iter().flatten().map(s).collect();
    out += &format!("roster v{}: {}\n", v["roster_version"].as_u64().unwrap_or(0), machines.join(", "));
    out
}

/// `fleet enroll <host>… [--replace-key]`: one at a time (each bumps the roster), then the roster.
async fn enroll(h: &Headless, a: &Args, replace_key: bool) -> i32 {
    let hosts: Vec<String> = a.pos[1..].to_vec();
    // already enrolled machines get the new roster too
    h.connect_roster().await;
    h.connect(hosts.iter().cloned()).await;
    let fails = h.failures();
    let mut code = exit::OK;
    for host in &hosts {
        if let Some(e) = fails.get(host) {
            eprintln!("mmux fleet: {host} is unreachable: {e}");
            code = code.max(exit::RELAY_DOWN);
            continue;
        }
        let r = if replace_key { h.ctl.enroll_replacing_key(host).await } else { h.ctl.enroll(host).await };
        match r {
            Ok(id) => println!("{}", enroll_line(host, &id.fingerprint, &id.version, &id.caps)),
            Err(e) => {
                let c = fail(NOUN, &e);
                if e.reason().as_deref() == Some(mmux_proto::fleet::reason::FLEET_MISMATCH) {
                    match &e {
                        CtlError::Rpc { .. } => eprintln!("{}", mismatch_hint(host)),
                        // the controller's own docs were signed by another key: this key is not theirs
                        _ => eprintln!(
                            "  this controller's fleet docs ({}) were signed by another fleet key. If that key is lost, run: mmux fleet enroll {host} --replace-key",
                            h.ctl.state_dir().display()
                        ),
                    }
                }
                code = code.max(c);
            }
        }
    }
    if let Some((v, roster)) = h.ctl.roster() {
        println!("roster v{v}: {}", roster.machines.keys().cloned().collect::<Vec<_>>().join(", "));
    }
    code
}

/// `fleet label <host> <label>… [--rm]`.
async fn label(h: &Headless, a: &Args) -> i32 {
    let host = &a.pos[1];
    let given: BTreeSet<String> = a.pos[2..].iter().cloned().collect();
    let current = h.ctl.roster().and_then(|r| r.1.machines.get(host).map(|m| m.labels.clone())).unwrap_or_else(|| h.ctl.labels_for(host));
    let labels: BTreeSet<String> = if a.rm { current.difference(&given).cloned().collect() } else { current.union(&given).cloned().collect() };
    if h.ctl.roster().is_none_or(|r| !r.1.machines.contains_key(host)) {
        // GH #5: labels on a machine that never enrolled would place nothing
        eprintln!("mmux {NOUN}: {host} is not enrolled: run mmux fleet enroll {host}");
        return 1;
    }
    h.connect_roster().await;
    let moved = match h.ctl.set_labels(host, labels.clone()).await {
        Ok(r) => r,
        Err(e) => return fail(NOUN, &e),
    };
    let list = if labels.is_empty() { "none".to_owned() } else { labels.into_iter().collect::<Vec<_>>().join(", ") };
    println!("{host}: labels {list} (roster v{})", h.ctl.roster().map_or(0, |r| r.0));
    crate::apps::print_replaced(&moved);   // GH #13: placement follows the labels
    exit::OK
}

/// `fleet network <file>`: validate, sign, push.
async fn network(h: &Headless, file: &str) -> i32 {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("mmux fleet: {file}: {e}");
            return exit::USAGE;
        }
    };
    let before = h.ctl.network().map_or(0, |n| n.0);
    h.connect_roster().await;
    match h.ctl.set_network(&text).await {
        Ok(()) => {}
        Err(CtlError::Invalid(diags)) => {
            eprintln!("mmux fleet: {file} is invalid; nothing was signed or pushed:");
            for d in diags {
                if d.line > 0 {
                    eprintln!("  {file}:{}:{}: {}", d.line, d.col, d.msg);
                } else {
                    eprintln!("  {file}: {}", d.msg);
                }
            }
            return exit::USAGE;
        }
        Err(e) => return fail(NOUN, &e),
    }
    let Some((v, net)) = h.ctl.network() else { return exit::OK };
    let what = if v == before { "unchanged" } else { "signed" };
    let fabrics: Vec<String> = net.fabric.iter().map(|f| format!("{} (hub {})", f.name, f.hub)).collect();
    let gateways: Vec<String> = net.gateway.iter().map(|g| format!("{} ({})", g.on, g.fabrics.join(" + "))).collect();
    println!("network v{v} {what}: fabrics {}; gateways {}", fabrics.join(", "), if gateways.is_empty() { "none".into() } else { gateways.join(", ") });
    match h.ctl.push_docs().await {
        Ok(r) if !r.nodes.is_empty() => {
            let ok: Vec<&str> = r.nodes.iter().filter(|(_, n)| n.error.is_none()).map(|(k, _)| k.as_str()).collect();
            println!("pushed to {}", if ok.is_empty() { "no machine yet".into() } else { ok.join(", ") });
            crate::apps::report_push(&r.nodes);
        }
        Ok(_) => println!("no machine enrolled yet: machines get it when they enroll"),
        Err(e) => return fail(NOUN, &e),
    }
    exit::OK
}

/// `fleet docs`: what this controller holds.
fn docs(ctl: &Controller, json_out: bool) -> i32 {
    let versions = ctl.doc_versions();
    let v = |k: DocKind| versions.get(&k).copied().unwrap_or(0);
    let roster = ctl.roster().map(|r| r.1).unwrap_or_default();
    let policy = ctl.policy().map(|p| p.1).unwrap_or_default();
    let placement = ctl.placement().map(|p| p.1).unwrap_or_default();
    let net = ctl.network().map(|n| n.1);
    if json_out {
        println!(
            "{}",
            json!({
                "versions": versions.iter().map(|(k, v)| (k.as_str().to_owned(), *v)).collect::<std::collections::BTreeMap<_, _>>(),
                "roster": roster,
                "policy": {"rules": policy.rules.iter().map(|r| r.text.clone()).collect::<Vec<_>>(), "consent": policy.consent},
                "placement": placement,
                "network": net,
            })
        );
        return exit::OK;
    }
    println!("controller state {}", ctl.state_dir().display());
    println!("roster v{}: {} machine(s)", v(DocKind::Roster), roster.machines.len());
    for (n, m) in &roster.machines {
        let mut flags = Vec::new();
        if m.control {
            flags.push("control");
        }
        if m.hub {
            flags.push("hub");
        }
        let labels = if m.labels.is_empty() { "-".to_owned() } else { m.labels.iter().cloned().collect::<Vec<_>>().join(",") };
        println!("  {n}  labels {labels}{}", if flags.is_empty() { String::new() } else { format!("  ({})", flags.join(", ")) });
    }
    println!("policy v{}: {} rule(s), consent for {}", v(DocKind::Policy), policy.rules.len(), if policy.consent.is_empty() { "no app".into() } else { policy.consent.keys().cloned().collect::<Vec<_>>().join(", ") });
    println!("placement v{}: {}", v(DocKind::Placement), if placement.apps.is_empty() { "no app".into() } else { placement.apps.iter().map(|(a, ap)| format!("{a} {}", ctx::short(&ap.bundle))).collect::<Vec<_>>().join(", ") });
    match net {
        Some(n) => println!("network v{}: fabrics {}", v(DocKind::Network), n.fabric.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ")),
        None => println!("network: none (every machine on the Mac relay)"),
    }
    exit::OK
}

#[cfg(test)]
mod enroll_print {
    use super::*;

    #[test]
    fn app_reply_prints_like_headless() {
        let v = json!({"enrolled": [{"host": "devbox-7", "fingerprint": "sha256:57bc", "version": "0.6.0", "caps": ["apps", "fleet"]}],
                       "roster_version": 6, "machines": ["atlas", "devbox-7", "mac"]});
        assert_eq!(enroll_lines(&v), "enrolled devbox-7  machine key sha256:57bc  mmuxd 0.6.0  caps apps,fleet\nroster v6: atlas, devbox-7, mac\n");
    }

    #[test]
    fn replace_key_flag_is_taken_before_dashdash_only() {
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(take_replace_key(&v(&["enroll", "--replace-key", "atlas", "--yes"])), (v(&["enroll", "atlas", "--yes"]), true));
        assert_eq!(take_replace_key(&v(&["enroll", "atlas"])), (v(&["enroll", "atlas"]), false));
        assert_eq!(take_replace_key(&v(&["enroll", "--", "--replace-key"])), (v(&["enroll", "--", "--replace-key"]), false));
    }
}
