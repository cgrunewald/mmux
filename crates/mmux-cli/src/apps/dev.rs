//! `mmux apps dev <dir> [--on a,b]` (bead f30): the edit → run loop.
//!
//! ```text
//!  stage(dir) ─► plan ─► roles kept on --on nodes (else the first --on nodes) ─► consent recomputed
//!     ─► printed, auto-approved (dev) ─► apply ─► report ─► follow logs of every placed instance
//!  every 1 s: the dir's (path, size, mtime) list changed? ─► the same again (≤ 1 deploy/s)
//!  Ctrl-C ─► stop following; the app stays installed (`mmux apps rm <app>` removes it)
//! ```

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use mmux_fleet::consent;
use mmux_fleetctl::{Approval, InstallPlan};
use mmux_proto::fleet::{exit, LogLine};
use tokio::task::JoinHandle;

use super::ctx::{fail, short, Args, Headless, ERROR};

const NOUN: &str = "apps dev";
/// Watch period (also the re-push rate limit).
pub const WATCH: Duration = Duration::from_secs(1);

/// `(relative path, size, mtime)` of every file under `dir` (`.git` and dot-dirs skipped).
fn fingerprint(dir: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, u64, SystemTime)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            let name = e.file_name();
            if md.is_dir() {
                if !name.to_string_lossy().starts_with('.') {
                    walk(root, &e.path(), out);
                }
            } else {
                let rel = e.path().strip_prefix(root).map(Path::to_path_buf).unwrap_or_default();
                out.push((rel, md.len(), md.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// Keep each role on the `--on` nodes: the solved ones among them, else the
/// first `count` (or all) of them; recompute the consent for that placement.
fn restrict(h: &Headless, plan: &mut InstallPlan, on: &[String]) {
    if on.is_empty() {
        return;
    }
    let m = plan.staged.manifest.clone();
    let Some(ap) = plan.placement.apps.get_mut(&m.name) else { return };
    for (role, rp) in ap.roles.iter_mut() {
        let mut keep: Vec<String> = rp.nodes.iter().filter(|n| on.contains(n)).cloned().collect();
        if keep.is_empty() {
            let n = m.roles.get(role).and_then(|r| r.place.count).map_or(on.len(), |c| c as usize);
            keep = on.iter().take(n).cloned().collect();
        }
        rp.nodes = keep;
    }
    plan.nodes = ap.roles.values().flat_map(|rp| rp.nodes.iter().cloned()).collect::<BTreeSet<_>>().into_iter().collect();
    let roster = h.ctl.roster().map(|r| r.1).unwrap_or_default();
    let previous = h.ctl.policy().and_then(|p| p.1.consent.get(&m.name).cloned());
    let mut cp = consent::plan(&m, ap, &roster, previous.as_ref());
    cp.warnings = plan.consent.warnings.clone();
    plan.consent = cp;
}

/// One stage + plan + apply. `Err` = exit code (printed).
async fn deploy(h: &Headless, dir: &str, a: &Args) -> Result<String, i32> {
    let staged = h.ctl.stage(dir).await.map_err(|e| fail(NOUN, &e))?;
    let mut plan = h.ctl.plan(&staged).await.map_err(|e| fail(NOUN, &e))?;
    restrict(h, &mut plan, &a.on);
    super::print_plan(&plan);
    println!("approved (apps dev installs what it is pointed at, on {})", if plan.nodes.is_empty() { "no machine".into() } else { plan.nodes.join(", ") });
    let r = h.ctl.apply(&plan, Approval { approved: true, deselected: Vec::new() }).await.map_err(|e| fail(NOUN, &e))?;
    let code = super::finish(&r, false, None, "deployed");
    if code != exit::OK {
        eprintln!("mmux apps dev: not every machine runs {} {}; fix and save, or Ctrl-C", r.app, short(&r.tree));
    }
    Ok(r.app)
}

/// Follow the logs of every placed instance of `app` (one task each).
fn follow(h: &Headless, app: &str, tx: &tokio::sync::mpsc::Sender<(String, Vec<LogLine>)>) -> Vec<JoinHandle<()>> {
    let Some(ap) = h.ctl.placement().and_then(|p| p.1.apps.get(app).cloned()) else { return Vec::new() };
    let mut tasks = Vec::new();
    for (role, rp) in &ap.roles {
        for node in &rp.nodes {
            let mut f = h.ctl.follow_logs(app, role, node, 0);
            let (tx, tag) = (tx.clone(), format!("{role}@{node}"));
            tasks.push(tokio::spawn(async move {
                loop {
                    match f.next().await {
                        Ok(r) => {
                            if tx.send((tag.clone(), r.lines)).await.is_err() {
                                return;
                            }
                        }
                        Err(_) => tokio::time::sleep(WATCH).await,
                    }
                }
            }));
        }
    }
    tasks
}

pub async fn run(h: &Headless, dir: &str, a: &Args) -> i32 {
    let root = PathBuf::from(dir);
    if !root.is_dir() {
        eprintln!("mmux apps dev: {dir} is not a directory");
        return exit::USAGE;
    }
    h.connect_roster().await;
    h.connect(a.on.iter().cloned()).await;
    h.warn_failures("apps dev");
    if let Some(n) = a.on.iter().find(|n| !h.ctl.roster().is_some_and(|r| r.1.machines.contains_key(*n))) {
        eprintln!("mmux apps dev: {n} is not enrolled (`mmux fleet enroll {n}`)");
        return exit::USAGE;
    }
    let mut seen = fingerprint(&root);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(String, Vec<LogLine>)>(256);
    let mut tasks = Vec::new();
    let mut app = String::new();
    match deploy(h, dir, a).await {
        Ok(name) => {
            app = name;
            tasks = follow(h, &app, &tx);
        }
        Err(c) if c == exit::USAGE => return c,
        Err(_) => {}
    }
    eprintln!("mmux apps dev: watching {dir} (Ctrl-C stops watching; the app stays installed)");
    let mut tick = tokio::time::interval(WATCH);
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            m = rx.recv() => if let Some((tag, lines)) = m {
                for l in lines {
                    println!("[{tag}] {}", l.text);
                }
            },
            _ = tick.tick() => {
                let now = fingerprint(&root);
                if now == seen {
                    continue;
                }
                seen = now;
                eprintln!("mmux apps dev: {dir} changed, re-pushing");
                if let Ok(name) = deploy(h, dir, a).await {
                    for t in tasks.drain(..) {
                        t.abort();
                    }
                    app = name;
                    tasks = follow(h, &app, &tx);
                }
            }
        }
    }
    for t in tasks {
        t.abort();
    }
    if app.is_empty() {
        return ERROR;
    }
    eprintln!("mmux apps dev: stopped watching; {app} stays installed (`mmux apps rm {app}` removes it)");
    exit::OK
}
