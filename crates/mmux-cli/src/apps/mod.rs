//! `mmux apps …` (harness/apps/CONTRACTS.md §0 planner 1, §9.4, §9.9, §13;
//! bead f30): fleet apps from a terminal, headless or through the running app.
//!
//! ```text
//!  mmux apps <verb> ─► ctx::mode ─┬─ Ctl(sock): `apps.<verb>` ctl verbs ─► the app's controller (f34)
//!                                 └─ Headless: Controller in this process (ctx::Headless)
//!
//!  install <src>  stage ─► plan ─► print the consent plan ─► needs consent?
//!                   no ─► apply          --yes ─► "approved with --yes" ─► apply
//!                   tty ─► [y/N] ─► apply | exit 7     not a tty, no --yes ─► exit 7, nothing changed
//!                 apply ─► push bundles ─► sign + push docs ─► activate ─► wait running ─► report
//!  status / logs  Controller::status / logs / follow_logs over the roster machines
//!  rollout / rollback / rm / revoke / secret set     Controller (f28) / update_docs (f27) / FileSecrets (f26)
//!  stop / start <app>/<role> [--node N]   GH #13: Controller::hold: an operator hold in the signed placement
//!                 (survives daemon restarts, re-installs, failover) ─► the role placed again
//!  config <app> [k=v…] [--unset k] [--on N]   live [config] values in the signed placement (settings.rs)
//!  new <name>     templates/ (embedded) ─► app.toml + service in an empty dir (scaffold.rs)
//!  dev <dir>      install (auto-approve) on --on nodes, re-push on change ≤ 1/s, stream logs (dev.rs)
//! ```

pub mod ctx;
mod dev;
mod scaffold;
mod settings;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use ctx::{fail, parse_args, short, usage, Args, Headless, Mode, ERROR};
use mmux_fleet::{consent, AppManifest, ConsentPlan, Grant, Placement};
use mmux_fleetctl::{
    docs::DocUpdate,
    install::{Hold, Replaced},
    stage::{InstallRecord, INSTALL_DIR, STAGE_DIR},
    status::format_status_at,
    Approval, Controller, CtlError, FleetStatus, InstallPlan, InstallReport,
};
use mmux_proto::fleet::{exit, InstanceState, InstanceStatus};
use serde_json::{json, Value};

/// The verbs, in usage order.
pub const VERBS: &[&str] = &["new", "dev", "install", "status", "jobs", "run", "logs", "stop", "start", "config", "rollout", "rollback", "rm", "revoke", "secret"];

/// Usage text (`mmux apps --help`).
pub const USAGE: &str = "usage: mmux apps <verb> …   fleet apps: roles placed on machines, supervised services and scheduled jobs
  new <name> [--role R]… [--ts|--rust] [--dir D]   scaffold app.toml + a service into an empty dir (default ./<name>)
  new <name> --template cli-tool [--role R]       one role wrapping a CLI tool (execFile, cache, panel, test; see apps/gh-prs)
  new <name> --template job [--role R]            one scheduled job role (job.sh nightly on machines labelled <name>, README)
  dev <dir> [--on a,b]                           install on those machines (auto-approved), re-push on change, stream logs
  install <dir|git+…#sha> [--yes] [--json]       print the consent plan, ask y/N (a tty), --yes approves it; else exit 7
          owner/repo[/path][@ref] | GitHub link      = `mmux install` (kept checkout, sources.json, mmux update)
          [--set k=v]…                           override [config] defaults at install (checked against app.toml; part of the bundle)
  status [<app>] [--node N] [--json]             every instance on every machine (--node: only N's)
  jobs [<app>] [--node N] [--json]               scheduled jobs per machine: schedule, next run, last run, result, time taken
  jobs <app>[.<role>] --history [--role R] [--on N] [-n 20] [--json]
                                                 stored run history per machine: why, slot, started, result, time, output size
  jobs <app>.<role> --log [<run-id>|last] [--on N] [--json]
                                                 one run's stored stdout/stderr (secrets shown as ***); live output: apps logs
  run <app>.<role> [--on N]                      fire a scheduled job now on its machines (--on: only N; overlap applies)
  logs <app>[/<role>] [--node N] [-f]            instance logs (-f: follow; --node = --on)
  stop <app>/<role> [--node N] [--json]          stop that role on N (else everywhere) and keep it stopped: restarts,
                                                 re-installs and failover leave it so; status shows `stopped (held)`
  start <app>/<role> [--node N] [--json]         undo stop: the role is placed there again
  config <app> [--json]                          live settings: each [config] key, its default, overrides, value per machine
  config <app> k=v… [--unset k]… [--on N]        change them (app-wide, or on machine N): only instances whose values
                                                 change restart; jobs use them from their next run. No re-install
  rollout <app> --on a,b [<src>] [--yes]         canary the newest staged version (or <src>) on those machines
  rollback <app> [<tree>]                        activate an earlier version (default: the one before)
  rm <app>                                       stop it and remove its bundles everywhere
  revoke <app> <grant> --on <node>               withdraw one granted permission on one machine
  secret set <app> <name>                        the value is read from stdin, never from argv
flags: --headless (never the running app) · --json · -v · --all-nodes (every machine: the default)
the running app's controller is used when its ctl socket answers ($MMUX_CTL); else this process is the controller:
  keys + secrets $XDG_CONFIG_HOME/mmux/fleet/ · state $XDG_DATA_HOME/mmux/fleet/ · machines from config.toml
exit: 0 ok · 1 error · 2 usage · 3 denied · 4 unreachable · 5 timeout · 6 no instance · 7 consent declined · 8 verification failed";

const NOUN: &str = "apps";

/// `mmux apps <verb> …` (`args` start after `apps`).
pub fn run(args: &[String]) -> i32 {
    // `apps install owner/repo[@ref]` / a GitHub link: the `mmux install` front door (its flags: --all, --path, …)
    if args.first().map(String::as_str) == Some("install") && args[1..].iter().find(|s| !s.starts_with('-')).is_some_and(|s| crate::sources::spec::is_remote_shorthand(s)) {
        return crate::sources::apps_install(args);
    }
    let a = match parse_args(args) {
        Ok(a) => a,
        Err(m) => return usage(NOUN, USAGE, &m),
    };
    let Some(verb) = a.pos.first().cloned() else {
        if a.help {
            println!("{USAGE}");
            return exit::OK;
        }
        return usage(NOUN, USAGE, "");
    };
    if a.help || verb == "help" {
        println!("{USAGE}");
        return exit::OK;
    }
    if !VERBS.contains(&verb.as_str()) {
        return usage(NOUN, USAGE, &format!("unknown verb {verb:?}"));
    }
    if verb == "new" {
        return scaffold::run(&a);
    }
    // check the arguments before choosing a controller
    if let Err(m) = check_args(&verb, &a) {
        return usage(NOUN, USAGE, &m);
    }
    match ctx::mode(a.headless) {
        Mode::Ctl(sock) => run_ctl(&verb, &a, &sock),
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
                let code = headless(&verb, &a, &h).await;
                h.close();
                code
            })
        }
    }
}

/// Positional counts and required flags.
fn check_args(verb: &str, a: &Args) -> Result<(), String> {
    let n = a.pos.len() - 1;
    let bad = |m: &str| Err(m.to_owned());
    match verb {
        "dev" if n != 1 => bad("apps dev <dir> [--on a,b]"),
        "install" if n != 1 => bad("apps install <dir|git+…#sha> [--yes] [--set k=v]…"), // f43
        v if v != "install" && !a.sets.is_empty() => bad("--set applies to `apps install` only"), // f43
        "status" if n > 1 => bad("apps status [<app>] [--node N|--all-nodes] [--json]"), // f55
        "logs" if n != 1 => bad("apps logs <app>[/<role>] [--node N|--all-nodes] [-f]"), // f55
        "jobs" if n > 1 => bad("apps jobs [<app>] [--node N] [--json]"),
        "jobs" if a.log.is_some() && (n != 1 || split_job(&a.pos[1]).is_none()) => bad("apps jobs <app>.<role> --log [<run-id>|last] [--on N]"),
        "jobs" if a.history && n != 1 => bad("apps jobs <app> --history [--role R] [--on N] [-n 20] [--json]"),
        "jobs" if a.history && a.log.is_some() => bad("apps jobs: --history or --log, not both"),
        _ if (a.history || a.log.is_some() || a.n.is_some()) && verb != "jobs" => bad("--history, --log and -n go with apps jobs"),
        "run" if n != 1 || split_job(&a.pos[1]).is_none() => bad("apps run <app>.<role> [--on N]   (e.g. apps run backup.nightly)"),
        "rollout" if !(1..=2).contains(&n) || a.on.is_empty() => bad("apps rollout <app> --on a,b [<src>]"),
        "rollback" if !(1..=2).contains(&n) => bad("apps rollback <app> [<tree>]"),
        "stop" | "start" if n != 1 || split_job(&a.pos[1]).is_none() => bad(&format!("apps {verb} <app>/<role> [--node N]   (e.g. apps {verb} demo/worker --node forge)")),
        "stop" | "start" if a.on.len() > 1 => bad(&format!("apps {verb}: one --node at a time (or none: every machine)")),
        "config" if n < 1 || split_job(&a.pos[1]).is_some() => bad("apps config <app> [k=v…] [--unset k]… [--on <machine>] [--json]"),
        "config" if a.pos[2..].iter().any(|kv| !kv.contains('=') || kv.starts_with('=')) => bad(&format!("apps config {}: want key=value, got {:?}", a.pos[1], a.pos[2..].iter().find(|kv| !kv.contains('=') || kv.starts_with('=')).cloned().unwrap_or_default())),
        "config" if a.on.len() > 1 => bad("apps config: one --on machine at a time (or none: every machine)"),
        "config" if a.on.len() == 1 && n == 1 && a.unsets.is_empty() => bad("apps config: --on goes with k=v or --unset k (the table shows every machine)"),
        v if v != "config" && !a.unsets.is_empty() => bad("--unset applies to `apps config` only"),
        "rm" if n != 1 => bad("apps rm <app>"),
        "rm" if a.purge => bad("apps rm --purge: deleting app state on the machines is not supported by mmuxd yet; `apps rm <app>` keeps it"),
        "revoke" if n != 2 || a.on.len() != 1 => bad("apps revoke <app> <grant> --on <node>"),
        "revoke" => a.pos[2].parse::<Grant>().map(|_| ()).map_err(|e| format!("{e} (grants: pane.spawn, pane.read, pane.write, agents.read, fs.read, net, kv, queue, stream, secrets:<name>)")),
        "secret" if a.pos.get(1).map(String::as_str) != Some("set") => bad("apps secret set <app> <name>   (the value comes from stdin)"),
        "secret" if n > 3 => bad("apps secret set <app> <name>: secret values are read from stdin, never from argv (they would land in shell history and `ps`)"),
        "secret" if n != 3 => bad("apps secret set <app> <name>   (the value comes from stdin)"),
        "secret" => secret_name_ok(&a.pos[3]),
        _ => Ok(()),
    }
}

fn secret_name_ok(name: &str) -> Result<(), String> { format!("secrets:{name}").parse::<Grant>().map(|_| ()) }

// ------------------------------------------------------------------ headless

async fn headless(verb: &str, a: &Args, h: &Headless) -> i32 {
    let p = |i: usize| a.pos.get(i).map(String::as_str).unwrap_or_default();
    match verb {
        "install" => {
            h.connect_roster().await;
            h.warn_failures(NOUN);
            install(h, p(1), a).await
        }
        "dev" => dev::run(h, p(1), a).await,
        "status" => {
            h.connect_roster().await;
            status(&h.ctl, (!p(1).is_empty()).then(|| p(1)), &a.on, a.json).await // f55
        }
        "logs" => {
            h.connect_roster().await;
            logs(h, p(1), a).await
        }
        "jobs" if a.log.is_some() => {
            h.connect_roster().await;
            job_log(&h.ctl, p(1), a.log.as_deref().unwrap_or("last"), &a.on, a.json).await
        }
        "jobs" if a.history => {
            h.connect_roster().await;
            job_history(&h.ctl, p(1), &a.roles, &a.on, a.n.unwrap_or(20), a.json).await
        }
        "jobs" => {
            h.connect_roster().await;
            match h.ctl.status().await {
                Ok(mut s) => {
                    on_nodes(&mut s, &a.on);
                    jobs(s, (!p(1).is_empty()).then(|| p(1)), a.json)
                }
                Err(e) => fail(NOUN, &e),
            }
        }
        "run" => {
            h.connect_roster().await;
            run_job(&h.ctl, p(1), &a.on, a.json).await
        }
        "rollout" => {
            h.connect_roster().await;
            h.warn_failures(NOUN);
            rollout(h, p(1), (!p(2).is_empty()).then(|| p(2)), a).await
        }
        "rollback" => {
            h.connect_roster().await;
            h.warn_failures(NOUN);
            rollback(h, p(1), (!p(2).is_empty()).then(|| p(2)), a).await
        }
        "rm" => {
            h.connect_roster().await;
            h.warn_failures(NOUN);
            match h.ctl.remove(p(1)).await {
                Ok(()) => {
                    println!("removed {}: instances stopped, bundles and job run history removed (app state on the machines is kept)", p(1));
                    exit::OK
                }
                Err(e) => fail(NOUN, &e),
            }
        }
        "revoke" => {
            h.connect_roster().await;
            revoke(&h.ctl, p(1), p(2), &a.on[0]).await
        }
        "stop" | "start" => {
            h.connect_roster().await;
            h.warn_failures(NOUN);
            hold(&h.ctl, verb, p(1), a.on.first().map(String::as_str), a.json).await
        }
        "secret" => secret_set(&h.ctl, p(2), p(3)),
        "config" => settings::headless(h, a).await,
        _ => usage(NOUN, USAGE, ""),
    }
}

/// `apps install`: stage, plan, consent, apply.
async fn install(h: &Headless, source: &str, a: &Args) -> i32 {
    let mut staged = match h.ctl.stage_with(source, &a.sets).await { // f43: --set k=v
        Ok(s) => s,
        Err(e) => return fail(NOUN, &e),
    };
    if !a.sets.is_empty() && !a.json { // f43
        let cfg = &staged.manifest.config; // f43
        println!("config set at install: {}", a.sets.iter().map(|(k, _)| format!("{k} = {}", cfg.get(k).and_then(|f| f.default.as_ref()).map(ToString::to_string).unwrap_or_default())).collect::<Vec<_>>().join(", ")); // f43
    } // f43
    if let Some(l) = &a.label {
        staged.source = l.clone(); // `mmux install`: the plan names the repo and commit, not the checkout
    }
    let plan = match h.ctl.plan(&staged).await {
        Ok(p) => p,
        Err(e) => return fail(NOUN, &e),
    };
    let approval = match approve(&plan, a) {
        Ok(ap) => ap,
        Err(code) => return code,
    };
    let report = match h.ctl.apply(&plan, approval).await {
        Ok(r) => r,
        Err(e) => return fail(NOUN, &e),
    };
    finish(&report, a.json, Some(&plan), "installed")
}

/// The consent plan as JSON (stable: `--json`).
pub fn plan_json(plan: &InstallPlan) -> Value {
    let app = &plan.staged.manifest.name;
    json!({
        "app": app,
        "version": plan.staged.manifest.version,
        "tree": plan.staged.tree,
        "source": plan.staged.source,
        "files": plan.staged.files.len(),
        "bytes": plan.staged.bytes,
        "nodes": plan.nodes,
        "placement": plan.placement.apps.get(app),
        "consent": plan.consent,
        "warnings": plan.warnings,
        "config": plan.staged.manifest.config.iter().filter_map(|(k, f)| Some((k.clone(), f.default.clone()?))).collect::<serde_json::Map<String, Value>>(), // f43: the values the services get (after --set)
    })
}

/// The consent plan for a human: what each machine runs and allows.
pub fn print_plan(plan: &InstallPlan) {
    let s = &plan.staged;
    println!("{} {} · tree {} · {} file(s) · {} · from {}", s.manifest.name, s.manifest.version, short(&s.tree), s.files.len(), bytes(s.bytes), s.source);
    print_consent(&plan.consent);
}

/// The app's `apps.plan` reply for a human, as [`print_plan`] prints a headless plan.
fn print_ctl_plan(plan: &Value, src: &str) {
    match serde_json::from_value::<ConsentPlan>(plan["consent"].clone()) {
        Ok(cp) => {
            let s = |k: &str| plan[k].as_str().unwrap_or_default().to_owned();
            let from = Some(s("source")).filter(|f| !f.is_empty()).unwrap_or_else(|| src.to_owned());
            println!("{} {} · tree {} · from {from}", s("app"), s("version"), short(&s("tree")));
            print_consent(&cp);
        }
        Err(_) => ctx::print_value(plan, false),
    }
}

fn print_consent(cp: &ConsentPlan) {
    let w = cp.machines.keys().map(|n| n.chars().count()).max().unwrap_or(0);
    for (node, mc) in &cp.machines {
        let grants = if mc.grants.is_empty() { "none".to_owned() } else { mc.grants.iter().map(|g| g.to_string()).collect::<Vec<_>>().join(", ") };
        println!("  {node:<w$}  roles {}  ·  grants {grants}", mc.roles.join(", "));
        for t in &mc.talk {
            println!("  {:<w$}    talk {t}", "");
        }
        for (name, sha) in &mc.drivers {
            println!("  {:<w$}    link driver {name} (sha256 {}…)", "", short(sha));
        }
        if !mc.secrets.is_empty() {
            println!("  {:<w$}    secrets {}", "", mc.secrets.join(", "));
        }
    }
    if let Some(b) = &cp.blobs {
        println!("  {b}"); // docs/apps.md §16
    }
    for sc in &cp.schedules {
        println!("  scheduled job {}: {}", sc.role, sc.text);
        println!("    {}", sc.detail);
    }
    if !cp.added.is_empty() {
        println!("  new since the installed version: {}", cp.added.join("; "));
    }
    if !cp.removed.is_empty() {
        println!("  dropped since the installed version: {}", cp.removed.join("; "));
    }
    for wn in &cp.warnings {
        // reasons outside §13 (unreachable, driver, secret_missing) print as they are
        println!("  warning [{}] {}", wn.reason, wn.text);
    }
}

fn bytes(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{:.1} KiB", n as f64 / 1024.0),
        _ => format!("{:.1} MiB", n as f64 / 1_048_576.0),
    }
}

/// Print the plan and get the answer. A `--yes` approves exactly the plan
/// printed above it; without one only a terminal can say yes (a pipe or
/// /dev/null never approves): `Err(7)`, nothing changed.
fn approve(plan: &InstallPlan, a: &Args) -> Result<Approval, i32> {
    if !a.json {
        print_plan(plan);
    }
    decide(plan.consent.needs_prompt, &plan.staged.manifest.name, a, || plan_json(plan))
}

/// The consent decision (see [`approve`]); `plan` = what `--json` prints on a decline.
fn decide(needs_prompt: bool, app: &str, a: &Args, plan: impl Fn() -> Value) -> Result<Approval, i32> {
    let yes = Approval { approved: true, deselected: Vec::new() };
    if !needs_prompt {
        if !a.json {
            println!("no new permissions: nothing to approve");
        }
        return Ok(yes);
    }
    if a.yes {
        if !a.json {
            println!("approved with --yes: the plan above");
        }
        return Ok(yes);
    }
    if ctx::stdin_tty() {
        if ctx::confirm(&format!("approve {app} as planned above?")) {
            return Ok(yes);
        }
        eprintln!("mmux apps: declined (reason consent_required): nothing was changed");
    } else {
        eprintln!("mmux apps: consent required (reason consent_required): stdin is not a terminal; review the plan above and rerun with --yes to approve it. Nothing was changed.");
    }
    if a.json {
        println!("{}", json!({"plan": plan(), "approved": false}));
    }
    Err(exit::CONSENT_DECLINED)
}

/// Print an install report; exit 0 when every node is ok.
fn finish(r: &InstallReport, json_out: bool, plan: Option<&InstallPlan>, what: &str) -> i32 {
    let failed: Vec<(&String, &mmux_fleetctl::NodeOutcome)> = r.nodes.iter().filter(|(_, o)| !o.ok).collect();
    if json_out {
        let mut v = json!({"approved": true, "report": r});
        if let Some(p) = plan {
            v["plan"] = plan_json(p);
        }
        println!("{v}");
    } else {
        println!("{what} {} {} (tree {}): {} machine(s), {} chunk(s) sent", r.app, r.version, short(&r.tree), r.nodes.len(), r.chunks_sent);
        let w = r.nodes.keys().map(|n| n.chars().count()).max().unwrap_or(0);
        for (n, o) in &r.nodes {
            if o.ok {
                println!("  {n:<w$}  ok");
            } else {
                let rs = o.reason.as_deref().map(|x| format!(" (reason {x})")).unwrap_or_default();
                println!("  {n:<w$}  FAILED: {}{rs}", o.error.as_deref().unwrap_or("failed"));
            }
        }
        print!("{}", instance_lines(&r.instances));
    }
    match failed.first() {
        None => exit::OK,
        Some((_, o)) => o.reason.as_deref().map_or(ERROR, ctx::reason_exit),
    }
}

fn instance_lines(is: &[InstanceStatus]) -> String {
    if is.is_empty() {
        return String::new();
    }
    let fs = FleetStatus { apps: vec![mmux_fleetctl::AppStatus { instances: is.to_vec(), ..Default::default() }], nodes: Vec::new() };
    format_status_at(&fs, ctx::now_ms()).lines().map(|l| format!("  {l}\n")).collect()
}

/// `apps status [<app>]`.
async fn status(ctl: &Controller, app: Option<&str>, on: &[String], json_out: bool) -> i32 { // f55
    let mut s = match ctl.status().await {
        Ok(s) => s,
        Err(e) => return fail(NOUN, &e),
    };
    on_nodes(&mut s, on); // f55
    if let Some(app) = app {
        s.apps.retain(|a| a.name == app);
    }
    // a removed app's stopped instances linger in the daemons' supervisors: not an app any more
    let placed = ctl.placement().map(|p| p.1.apps.keys().cloned().collect::<BTreeSet<_>>()).unwrap_or_default();
    s.apps.retain(|a| placed.contains(&a.name) || a.instances.iter().any(|i| !matches!(i.state, InstanceState::Stopped | InstanceState::Unknown)));
    if json_out {
        println!("{}", serde_json::to_string(&s).unwrap_or_default());
    } else if s.apps.is_empty() {
        match app {
            Some(app) => eprintln!("mmux apps: {app} is not installed"),
            None => println!("no apps installed"),
        }
    } else {
        for a in &s.apps {
            println!("{} {} · tree {} · {}", a.name, a.version, short(&a.tree), format!("{:?}", a.health).to_lowercase());
        }
        print!("{}", format_status_at(&s, ctx::now_ms()));
        let down: Vec<&str> = s.nodes.iter().filter(|n| !n.reachable).map(|n| n.name.as_str()).collect();
        if !down.is_empty() {
            println!("unreachable: {}", down.join(", "));
        }
    }
    if app.is_some() && s.apps.is_empty() {
        return exit::NO_INSTANCE;
    }
    exit::OK
}

/// `app.role` or `app/role` (app names have no `.` or `/`).
pub fn split_job(spec: &str) -> Option<(&str, &str)> {
    let (a, r) = spec.split_once(['.', '/'])?;
    (!a.is_empty() && !r.is_empty()).then_some((a, r))
}

/// `apps jobs [<app>]`: every scheduled job instance (see `format_jobs_at`).
fn jobs(mut s: FleetStatus, app: Option<&str>, json_out: bool) -> i32 {
    if let Some(app) = app {
        s.apps.retain(|a| a.name == app);
    }
    for a in &mut s.apps {
        a.instances.retain(|i| i.job.is_some());
    }
    s.apps.retain(|a| !a.instances.is_empty());
    if json_out {
        let rows: Vec<Value> = s.apps.iter().flat_map(|a| a.instances.iter()).map(|i| json!({"app": i.app, "role": i.role, "node": i.node, "state": i.state, "version": i.version, "job": i.job})).collect();
        println!("{}", Value::Array(rows));
    } else if s.apps.is_empty() {
        match app {
            Some(app) => eprintln!("mmux apps: {app} has no scheduled jobs (a job role has schedule = {{ cron = … }} and run = {{ exec = […] }})"),
            None => println!("no scheduled jobs"),
        }
    } else {
        print!("{}", mmux_fleetctl::status::format_jobs_at(&s, ctx::now_ms(), &mmux_fleet::schedule::TimeZone::system()));
    }
    if app.is_some() && s.apps.is_empty() {
        return exit::NO_INSTANCE;
    }
    exit::OK
}

/// `(app, Option<role>)` of `app`, `app.role` or `app/role`.
fn app_role<'a>(spec: &'a str, roles: &'a [String]) -> (&'a str, Option<&'a str>) {
    match split_job(spec) {
        Some((a, r)) => (a, Some(r)),
        None => (spec, roles.first().map(String::as_str)),
    }
}

/// The `(role, node)` pairs of `app`'s job roles (or `role`) in the placement, limited to `on`
/// (a machine named in `on` that the job has left is still asked: its history stays there).
fn job_targets(ctl: &Controller, app: &str, role: Option<&str>, on: &[String]) -> Result<Vec<(String, String)>, String> {
    let m = ctl.apps().get(app).cloned().ok_or_else(|| format!("{app} is not installed"))?;
    let jobs: Vec<String> = m.roles.iter().filter(|(r, d)| d.is_job() && role.is_none_or(|x| x == r.as_str())).map(|(r, _)| r.clone()).collect();
    if jobs.is_empty() {
        return Err(match role {
            Some(r) => format!("{app}.{r} is not a scheduled job"),
            None => format!("{app} has no scheduled jobs"),
        });
    }
    let placement: Placement = ctl.placement().map(|p| p.1).unwrap_or_default();
    let mut out = Vec::new();
    for r in &jobs {
        let placed: Vec<String> = placement.apps.get(app).and_then(|ap| ap.roles.get(r)).map(|rp| rp.nodes.clone()).unwrap_or_default();
        let nodes: Vec<String> = if on.is_empty() { placed } else { on.to_vec() };
        out.extend(nodes.into_iter().map(|n| (r.clone(), n)));
    }
    if out.is_empty() {
        return Err(format!("{app} jobs run nowhere{}", if on.is_empty() { String::new() } else { format!(" on {}", on.join(", ")) }));
    }
    Ok(out)
}

/// `apps jobs <app> --history`: `app.job_runs` on each machine the jobs are placed on.
async fn job_history(ctl: &Controller, spec: &str, roles: &[String], on: &[String], n: u32, json_out: bool) -> i32 {
    let (app, role) = app_role(spec, roles);
    let targets = match job_targets(ctl, app, role, on) {
        Ok(t) => t,
        Err(m) => {
            eprintln!("mmux apps: {m}");
            return exit::NO_INSTANCE;
        }
    };
    let mut nodes: Vec<&String> = targets.iter().map(|(_, n)| n).collect();
    nodes.dedup();
    let (mut runs, mut code) = (Vec::new(), exit::OK);
    for node in nodes {
        match ctl.job_history(app, role, node, n).await {
            Ok(v) => runs.extend(v),
            Err(e) => code = fail(NOUN, &e),
        }
    }
    runs.sort_by(|a, b| (a.started_ms, &a.id).cmp(&(b.started_ms, &b.id)));
    if json_out {
        println!("{}", serde_json::to_string(&runs).unwrap_or_default());
    } else if runs.is_empty() {
        println!("{app}: no runs recorded yet");
    } else {
        print!("{}", mmux_fleetctl::status::format_history_at(&runs, app, ctx::now_ms(), &mmux_fleet::schedule::TimeZone::system()));
    }
    code
}

/// `apps jobs <app>.<role> --log [run]`: the stored output of one run, from the first machine
/// (in `--on` order, else placement order) that has it.
async fn job_log(ctl: &Controller, spec: &str, run: &str, on: &[String], json_out: bool) -> i32 {
    let Some((app, role)) = split_job(spec) else { return usage(NOUN, USAGE, "apps jobs <app>.<role> --log") };
    let targets = match job_targets(ctl, app, Some(role), on) {
        Ok(t) => t,
        Err(m) => {
            eprintln!("mmux apps: {m}");
            return exit::NO_INSTANCE;
        }
    };
    let mut best: Option<mmux_proto::fleet::AppLogsResult> = None;
    let mut last_err = None;
    for (_, node) in &targets {
        match ctl.job_run_log(app, role, node, run).await {
            // `last` over several machines: the newest run
            Ok(r) => {
                let newer = best.as_ref().is_none_or(|b| r.run.as_ref().map(|x| x.started_ms) > b.run.as_ref().map(|x| x.started_ms));
                if newer {
                    best = Some(r);
                }
                if run != "last" {
                    break;
                }
            }
            Err(e) => last_err = Some(e),
        }
    }
    match best {
        Some(r) if json_out => {
            println!("{}", serde_json::to_string(&r).unwrap_or_default());
            exit::OK
        }
        Some(r) => {
            print!("{}", mmux_fleetctl::status::format_run_log(&r, app, &mmux_fleet::schedule::TimeZone::system()));
            exit::OK
        }
        None => match last_err {
            Some(e) => fail(NOUN, &e),
            None => {
                eprintln!("mmux apps: {app}.{role}: no stored run {run}");
                exit::NO_INSTANCE
            }
        },
    }
}

/// `apps run <app>.<role> [--on N]`: `app.run` on every machine the job is placed on (or N).
async fn run_job(ctl: &Controller, spec: &str, on: &[String], json_out: bool) -> i32 {
    let Some((app, role)) = split_job(spec) else { return usage(NOUN, USAGE, "apps run <app>.<role>") };
    let (app, targets) = match targets(ctl, &format!("{app}/{role}"), on) {
        Ok(t) => t,
        Err(m) => {
            eprintln!("mmux apps: {m}");
            return exit::NO_INSTANCE;
        }
    };
    if !ctl.apps().get(&app).and_then(|m| m.roles.get(role).map(|r| r.is_job())).unwrap_or(true) {
        eprintln!("mmux apps: {app}.{role} is a service, not a scheduled job (restart it with the app's Restart, or `mmux apps rollout`)");
        return exit::USAGE;
    }
    let mut code = exit::OK;
    let mut out = Vec::new();
    for (_, node) in &targets {
        match ctl.run_job(&app, role, node).await {
            Ok(r) => {
                if !json_out {
                    let why = r.reason.as_deref().map(|w| format!(": {w}")).unwrap_or_default();
                    match r.outcome.as_str() {
                        "started" | "restarted" => println!("{app}.{role}@{node}: {} run {}{why}", r.outcome, r.run),
                        other => println!("{app}.{role}@{node}: {other}{why}"),
                    }
                }
                out.push(serde_json::to_value(&r).unwrap_or_default());
            }
            Err(e) => {
                out.push(json!({"node": node, "error": e.to_string()}));
                code = fail(NOUN, &e);
            }
        }
    }
    if json_out {
        println!("{}", Value::Array(out));
    }
    code
}

/// `--node`/`--on`: only those machines' instances and node rows (empty: every machine). // f55
fn on_nodes(s: &mut FleetStatus, on: &[String]) { // f55
    if on.is_empty() { // f55
        return; // f55
    } // f55
    s.nodes.retain(|n| on.contains(&n.name)); // f55
    for a in &mut s.apps { // f55
        a.instances.retain(|i| on.contains(&i.node)); // f55
    } // f55
} // f55

/// `(role, node)` pairs of `app[/role]` in the newest placement, `--on` filtered.
fn targets(ctl: &Controller, spec: &str, on: &[String]) -> Result<(String, Vec<(String, String)>), String> {
    let (app, role) = match spec.split_once('/') {
        Some((a, r)) => (a, Some(r)),
        None => (spec, None),
    };
    let placement: Placement = ctl.placement().map(|p| p.1).unwrap_or_default();
    let Some(ap) = placement.apps.get(app) else { return Err(format!("{app} is not installed")) };
    let mut out = Vec::new();
    for (r, rp) in &ap.roles {
        if role.is_some_and(|x| x != r) {
            continue;
        }
        for n in &rp.nodes {
            if on.is_empty() || on.contains(n) {
                out.push((r.clone(), n.clone()));
            }
        }
    }
    if let Some(r) = role {
        if !ap.roles.contains_key(r) {
            return Err(format!("{app} has no role {r} (roles: {})", ap.roles.keys().cloned().collect::<Vec<_>>().join(", ")));
        }
    }
    if out.is_empty() {
        return Err(format!("{spec} runs nowhere{}", if on.is_empty() { String::new() } else { format!(" on {}", on.join(", ")) }));
    }
    Ok((app.to_owned(), out))
}

/// `apps logs <app>[/<role>] [--on N] [-f]`.
async fn logs(h: &Headless, spec: &str, a: &Args) -> i32 {
    let (app, targets) = match targets(&h.ctl, spec, &a.on) {
        Ok(t) => t,
        Err(m) => {
            eprintln!("mmux apps: {m}");
            return exit::NO_INSTANCE;
        }
    };
    let tag = targets.len() > 1;
    let mut code = exit::OK;
    let mut follows = Vec::new();
    for (role, node) in &targets {
        match h.ctl.logs(&app, role, node, 0, 0).await {
            Ok(r) => {
                print_lines(&app, role, node, &r.lines, tag, a.json);
                follows.push(h.ctl.follow_logs(&app, role, node, r.next_seq));
            }
            Err(e) => code = fail(NOUN, &e),
        }
    }
    if !a.follow || follows.is_empty() {
        return code;
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(String, String, Vec<mmux_proto::fleet::LogLine>)>(64);
    for (mut f, (role, node)) in follows.into_iter().zip(targets.iter().cloned()) {
        let tx = tx.clone();
        tokio::spawn(async move {
            loop {
                match f.next().await {
                    Ok(r) => {
                        if tx.send((role.clone(), node.clone(), r.lines)).await.is_err() {
                            return;
                        }
                    }
                    Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
                }
            }
        });
    }
    drop(tx);
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return exit::OK,
            m = rx.recv() => match m {
                Some((role, node, lines)) => print_lines(&app, &role, &node, &lines, tag, a.json),
                None => return code,
            },
        }
    }
}

fn print_lines(app: &str, role: &str, node: &str, lines: &[mmux_proto::fleet::LogLine], tag: bool, json_out: bool) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    for l in lines {
        let r = if json_out {
            writeln!(out, "{}", json!({"app": app, "role": role, "node": node, "seq": l.seq, "t_ms": l.t_ms, "stream": l.stream, "text": l.text}))
        } else if tag {
            writeln!(out, "[{role}@{node}] {}", l.text)
        } else {
            writeln!(out, "{}", l.text)
        };
        if r.is_err() {
            return;
        }
    }
    let _ = out.flush();
}

/// The install record of `app` (newest staged tree, installed history).
fn record(ctl: &Controller, app: &str) -> InstallRecord {
    std::fs::read(ctl.state_dir().join(INSTALL_DIR).join(format!("{app}.json"))).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// `apps rollback <app> [<tree>]`: default = the version installed before the current one.
async fn rollback(h: &Headless, app: &str, tree: Option<&str>, a: &Args) -> i32 {
    let tree = match tree {
        Some(t) => t.to_owned(),
        None => {
            let rec = record(&h.ctl, app);
            let current = h.ctl.placement().and_then(|p| p.1.apps.get(app).map(|ap| ap.bundle.clone())).unwrap_or_default();
            match rec.history.iter().rev().find(|t| **t != current) {
                Some(t) => t.clone(),
                None => {
                    eprintln!("mmux apps: {app} has no earlier version to roll back to (installed: {})", rec.history.iter().map(|t| short(t)).collect::<Vec<_>>().join(", "));
                    return ERROR;
                }
            }
        }
    };
    match h.ctl.rollback(app, &tree).await {
        Ok(r) => finish(&r, a.json, None, "rolled back"),
        Err(CtlError::ConsentRequired) => {
            eprintln!("mmux apps: {app} {} needs permissions that are not granted now; install that version with `mmux apps install` to review them", short(&tree));
            exit::CONSENT_DECLINED
        }
        Err(e) => fail(NOUN, &e),
    }
}

/// `apps rollout <app> --on a,b [<src>]`.
async fn rollout(h: &Headless, app: &str, source: Option<&str>, a: &Args) -> i32 {
    if let Some(src) = source {
        match h.ctl.stage(src).await {
            Ok(s) if s.manifest.name != app => {
                eprintln!("mmux apps: {src} is app {}, not {app}", s.manifest.name);
                return exit::USAGE;
            }
            Ok(s) => println!("staged {app} {} (tree {})", s.manifest.version, short(&s.tree)),
            Err(e) => return fail(NOUN, &e),
        }
    }
    let r = match h.ctl.rollout(app, &a.on).await {
        Err(CtlError::ConsentRequired) => {
            // the canary needs new grants: show them, then ask like install
            let cp = match canary_consent(&h.ctl, app, &a.on) {
                Ok(cp) => cp,
                Err(m) => {
                    eprintln!("mmux apps: {m}");
                    return ERROR;
                }
            };
            if !a.json {
                println!("rollout {app} {} on {}", cp.version, a.on.join(", "));
                print_consent(&cp);
            }
            let approval = match decide(true, app, a, || json!({"consent": cp})) {
                Ok(ap) => ap,
                Err(c) => return c,
            };
            h.ctl.rollout_with(app, &a.on, approval).await
        }
        other => other,
    };
    match r {
        Ok(r) => finish(&r, a.json, None, "rolled out"),
        Err(e) => fail(NOUN, &e),
    }
}

/// The consent plan of the staged version on the canary nodes (as f28's rollout computes it).
fn canary_consent(ctl: &Controller, app: &str, nodes: &[String]) -> Result<ConsentPlan, String> {
    let rec = record(ctl, app);
    let dir = ctl.state_dir().join(STAGE_DIR).join(app).join(&rec.staged);
    let m: AppManifest = mmux_fleet::manifest::load_any(&dir).map_err(|d| format!("staged {app}: {}", d.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("; ")))?;
    let mut sub = ctl.placement().and_then(|p| p.1.apps.get(app).cloned()).ok_or_else(|| format!("{app} is not installed"))?;
    for rp in sub.roles.values_mut() {
        rp.nodes.retain(|n| nodes.contains(n));
    }
    sub.roles.retain(|_, rp| !rp.nodes.is_empty());
    let roster = ctl.roster().map(|r| r.1).unwrap_or_default();
    let previous = ctl.policy().and_then(|p| p.1.consent.get(app).cloned());
    let mut cp = consent::plan(&m, &sub, &roster, previous.as_ref());
    if let (Some(old), Some(_)) = (ctl.apps().get(app), previous.as_ref()) {
        let (added, removed) = consent::talk_diff(old, &m);
        cp.added.extend(added);
        cp.removed.extend(removed);
    }
    Ok(cp)
}

/// `apps stop|start <app>/<role> [--node N]` (GH #13): the hold, then what moved.
async fn hold(ctl: &Controller, verb: &str, spec: &str, node: Option<&str>, json_out: bool) -> i32 {
    let Some((app, role)) = split_job(spec) else { return usage(NOUN, USAGE, &format!("apps {verb} <app>/<role> [--node N]")) };
    let how = if verb == "stop" { Hold::Stop } else { Hold::Start };
    let r = match ctl.hold(app, role, node, how).await {
        Ok(r) => r,
        Err(e) => return fail(NOUN, &e),
    };
    let held: Vec<String> = ctl.placement().and_then(|p| p.1.apps.get(app).and_then(|ap| ap.held.get(role).cloned())).unwrap_or_default().into_iter().collect();
    if json_out {
        println!("{}", json!({"app": app, "role": role, "node": node, "verb": verb, "held": held, "placement_version": r.version, "changes": r.changes, "warnings": r.warnings}));
        return exit::OK;
    }
    let on = node.map_or_else(|| "every machine".to_owned(), |n| n.to_owned());
    match how {
        Hold::Stop => println!("stopped {app}/{role} on {on}: it stays stopped (restarts, re-installs, failover) until `mmux apps start {spec}{}`", node.map(|n| format!(" --node {n}")).unwrap_or_default()),
        Hold::Start => println!("started {app}/{role} on {on}{}", if held.is_empty() { String::new() } else { format!(" (still stopped on {})", held.join(", ")) }),
    }
    print_replaced(&r);
    exit::OK
}

/// What a re-placement changed, one line per role (GH #13).
pub fn print_replaced(r: &Replaced) {
    for c in &r.changes {
        if !c.removed.is_empty() {
            println!("  {}/{}: stops on {}", c.app, c.role, c.removed.join(", "));
        }
        if !c.added.is_empty() {
            let fenced = if c.fenced { " (moved: starts once every hub has the new placement)" } else { "" };
            println!("  {}/{}: starts on {}{fenced}", c.app, c.role, c.added.join(", "));
        }
    }
    for w in &r.warnings {
        println!("  warning: {w}");
    }
}

/// `apps revoke <app> <grant> --on <node>`: a new policy version without it.
async fn revoke(ctl: &Controller, app: &str, grant: &str, node: &str) -> i32 {
    let Ok(g) = grant.parse::<Grant>() else { return usage(NOUN, USAGE, &format!("bad grant {grant:?}")) };
    let Some((_, policy)) = ctl.policy() else {
        eprintln!("mmux apps: {app} is not installed");
        return exit::NO_INSTANCE;
    };
    let mut all = policy.consent.clone();
    let Some(c) = all.get_mut(app) else {
        eprintln!("mmux apps: {app} is not installed");
        return exit::NO_INSTANCE;
    };
    if !c.grants.get(node).is_some_and(|gs| gs.contains(&g)) {
        let have: BTreeSet<String> = c.grants.get(node).into_iter().flatten().map(|g| g.to_string()).collect();
        eprintln!("mmux apps: {app} was not granted {g} on {node} (granted there: {})", if have.is_empty() { "nothing".into() } else { have.into_iter().collect::<Vec<_>>().join(", ") });
        return ERROR;
    }
    if !c.revoked.insert((node.to_owned(), g.clone())) {
        println!("{g} on {node} is already revoked for {app}");
        return exit::OK;
    }
    match ctl.update_docs(DocUpdate { consent: Some(all), ..Default::default() }).await {
        Ok(push) => {
            let v = ctl.policy().map_or(0, |p| p.0);
            println!("revoked {g} for {app} on {node} (policy v{v}); calls needing it fail with grant_missing at once");
            report_push(&push.nodes);
            exit::OK
        }
        Err(e) => fail(NOUN, &e),
    }
}

/// Doc-push failures, one line each.
pub fn report_push(nodes: &BTreeMap<String, mmux_fleetctl::NodePush>) {
    for (n, np) in nodes {
        if let Some(e) = &np.error {
            println!("  {n}: not delivered yet ({e}); it gets the new docs when reachable");
        }
    }
}

/// `apps secret set <app> <name>` (value from stdin).
fn secret_set(ctl: &Controller, app: &str, name: &str) -> i32 {
    let value = match ctx::read_secret(&format!("value for {app} secret {name}: ")) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("mmux apps: read stdin: {e}");
            return ERROR;
        }
    };
    if value.is_empty() {
        eprintln!("mmux apps: empty secret value (pipe it on stdin: `printf %s \"$TOKEN\" | mmux apps secret set {app} {name}`)");
        return exit::USAGE;
    }
    match ctl.secrets().set(app, name, &value) {
        Ok(()) => {
            println!("set secret {name} for {app} ({} bytes; the value is never printed). Roles get it only where consent grants secrets:{name}.", value.len());
            exit::OK
        }
        Err(e) => fail(NOUN, &e),
    }
}

// ------------------------------------------------------------------ ctl (the running app)

/// The same verbs as `apps.<verb>` ctl calls to the running app (f34).
fn run_ctl(verb: &str, a: &Args, sock: &std::path::Path) -> i32 {
    let p = |i: usize| a.pos.get(i).cloned().unwrap_or_default();
    match verb {
        "install" => {
            // a local directory goes to the app as an absolute path: the app resolves a relative one
            // against its own working directory (`.` was the app's `/`)
            let src = match std::path::absolute(p(1)) {
                Ok(abs) if abs.is_dir() => abs.display().to_string(),
                _ => p(1),
            };
            // fu-agents: --set goes to the app's controller as `set` (it stages with the values, as the
            // headless path does): the plan shown and approved below is that bundle, and the install
            // must be the same tree (the app refuses another)
            let set: Vec<String> = a.sets.iter().map(|(k, v)| format!("{k}={v}")).collect(); // fu-agents
            let mut plan = match ctx::ctl(sock, "apps.plan", json!({"source": src, "set": set})) { // fu-agents: set
                Ok(v) => v,
                Err(e) => {
                    eprintln!("mmux apps: {e}");
                    return ctx::ctl_exit(&e);
                }
            };
            if !set.is_empty() && plan.get("config").is_none() { // fu-agents: an older app ignores `set`: never install without the values
                eprintln!("mmux apps: this app does not apply --set yet (its plan has no `config`): update the app, or close it and pass --headless. Nothing was changed."); // fu-agents
                return exit::USAGE; // fu-agents
            } // fu-agents
            if let (Some(l), Some(o)) = (&a.label, plan.as_object_mut()) {
                o.insert("source".into(), json!(l)); // `mmux install`: the repo and commit, not the checkout
            }
            if !a.json {
                print_ctl_plan(&plan, &src);
            }
            let needs = plan.pointer("/consent/needs_prompt").and_then(Value::as_bool).unwrap_or(true);
            let app = plan.get("app").and_then(Value::as_str).unwrap_or(&src).to_owned();
            if let Err(c) = decide(needs, &app, a, || plan.clone()) {
                return c;
            }
            let tree = plan.get("tree").cloned().unwrap_or(Value::Null); // fu-agents: what was approved
            let args = json!({"source": src, "approve": true, "set": set, "tree": tree}); // fu-agents: set + tree
            if a.json {
                return ctx::ctl_print(NOUN, sock, "apps.install", args, true);
            }
            // the same report as the headless install, not the ctl reply's JSON
            match ctx::ctl(sock, "apps.install", args) {
                Ok(v) => match serde_json::from_value::<InstallReport>(v["report"].clone()) {
                    Ok(r) => finish(&r, false, None, "installed"),
                    Err(_) => {
                        ctx::print_value(&v, false);
                        exit::OK
                    }
                },
                Err(e) => {
                    eprintln!("mmux apps: {e}");
                    ctx::ctl_exit(&e)
                }
            }
        }
        "dev" => {
            eprintln!("mmux apps dev: runs its own controller; close the app or pass --headless");
            exit::USAGE
        }
        "status" if a.on.is_empty() => ctx::ctl_print(NOUN, sock, "apps.status", json!({"app": a.pos.get(1)}), a.json), // f55
        "status" => match ctx::ctl(sock, "apps.status", json!({"app": a.pos.get(1)})).map(serde_json::from_value::<FleetStatus>) { // f55: --node filters here
            Ok(Ok(mut s)) => { // f55
                on_nodes(&mut s, &a.on); // f55
                ctx::print_value(&serde_json::to_value(&s).unwrap_or_default(), a.json); // f55
                exit::OK // f55
            } // f55
            Ok(Err(e)) => { // f55
                eprintln!("mmux {NOUN}: apps.status: {e}"); // f55
                ERROR // f55
            } // f55
            Err(e) => { // f55
                eprintln!("mmux {NOUN}: {e}"); // f55
                ctx::ctl_exit(&e) // f55
            } // f55
        }, // f55
        "logs" => ctx::ctl_print(NOUN, sock, "apps.logs", json!({"target": p(1), "on": a.on, "follow": false}), a.json),
        "jobs" if a.log.is_some() => match ctx::ctl(sock, "apps.jobs.log", json!({"target": p(1), "run": a.log, "on": a.on})) {
            Ok(v) if a.json => {
                println!("{v}");
                exit::OK
            }
            Ok(v) => {
                let r: mmux_proto::fleet::AppLogsResult = serde_json::from_value(v["log"].clone()).unwrap_or_default();
                print!("{}", mmux_fleetctl::status::format_run_log(&r, split_job(&p(1)).map_or("", |x| x.0), &mmux_fleet::schedule::TimeZone::system()));
                exit::OK
            }
            Err(e) => {
                eprintln!("mmux {NOUN}: {e}");
                ctx::ctl_exit(&e)
            }
        },
        "jobs" if a.history => match ctx::ctl(sock, "apps.jobs.history", json!({"target": p(1), "role": a.roles.first(), "on": a.on, "n": a.n.unwrap_or(20)})) {
            Ok(v) if a.json => {
                println!("{}", v["runs"]);
                exit::OK
            }
            Ok(v) => {
                let runs: Vec<mmux_proto::fleet::JobRun> = serde_json::from_value(v["runs"].clone()).unwrap_or_default();
                let spec = p(1);
                let app = app_role(&spec, &a.roles).0;
                match runs.is_empty() {
                    true => println!("{app}: no runs recorded yet"),
                    false => print!("{}", mmux_fleetctl::status::format_history_at(&runs, app, ctx::now_ms(), &mmux_fleet::schedule::TimeZone::system())),
                }
                exit::OK
            }
            Err(e) => {
                eprintln!("mmux {NOUN}: {e}");
                ctx::ctl_exit(&e)
            }
        },
        "jobs" => match ctx::ctl(sock, "apps.status", json!({"app": a.pos.get(1)})).map(serde_json::from_value::<FleetStatus>) {
            Ok(Ok(mut s)) => {
                on_nodes(&mut s, &a.on);
                jobs(s, a.pos.get(1).map(String::as_str), a.json)
            }
            Ok(Err(e)) => {
                eprintln!("mmux {NOUN}: apps.status: {e}");
                ERROR
            }
            Err(e) => {
                eprintln!("mmux {NOUN}: {e}");
                ctx::ctl_exit(&e)
            }
        },
        "run" => ctx::ctl_print(NOUN, sock, "apps.run", json!({"target": p(1), "on": a.on}), a.json),
        "rollout" => ctx::ctl_print(NOUN, sock, "apps.rollout", json!({"app": p(1), "on": a.on, "source": a.pos.get(2), "approve": a.yes}), a.json),
        "rollback" => ctx::ctl_print(NOUN, sock, "apps.rollback", json!({"app": p(1), "tree": a.pos.get(2)}), a.json),
        "rm" => ctx::ctl_print(NOUN, sock, "apps.rm", json!({"app": p(1)}), a.json),
        "stop" | "start" => ctx::ctl_print(NOUN, sock, &format!("apps.{verb}"), json!({"target": p(1), "node": a.on.first()}), a.json), // GH #13
        "config" => settings::ctl(sock, a),
        "revoke" => ctx::ctl_print(NOUN, sock, "apps.revoke", json!({"app": p(1), "grant": p(2), "on": a.on[0]}), a.json),
        "secret" => {
            let value = match ctx::read_secret(&format!("value for {} secret {}: ", p(2), p(3))) {
                Ok(v) if !v.is_empty() => v,
                Ok(_) => {
                    eprintln!("mmux apps: empty secret value");
                    return exit::USAGE;
                }
                Err(e) => {
                    eprintln!("mmux apps: read stdin: {e}");
                    return ERROR;
                }
            };
            match ctx::ctl(sock, "apps.secret.set", json!({"app": p(2), "name": p(3), "value": value})) {
                Ok(_) => {
                    println!("set secret {} for {} (the value is never printed)", p(3), p(2));
                    exit::OK
                }
                Err(e) => {
                    eprintln!("mmux apps: {e}");
                    ctx::ctl_exit(&e)
                }
            }
        }
        _ => usage(NOUN, USAGE, ""),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn split_job_takes_dot_or_slash() {
        assert_eq!(super::split_job("backup.nightly"), Some(("backup", "nightly")));
        assert_eq!(super::split_job("backup/nightly"), Some(("backup", "nightly")));
        assert_eq!(super::split_job("backup"), None);
        assert_eq!(super::split_job(".nightly"), None);
    }
}
