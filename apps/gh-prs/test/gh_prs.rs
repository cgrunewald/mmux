//! gh-prs on the fake fleet (bead f61): three machines on the Mac relay, the app installed
//! through the real controller, a fake `gh` first on PATH (the real one never runs: it would use
//! the user's GitHub account).
//!
//! ```text
//!   mac (probe)      ghbox [label gh] (prs)       devbox (probe)
//!   Mac panel / status item ─ app.ui.request ─► prs ─ execFile gh pr list -R … ─► fake gh
//!   devbox's probe ─ bus request role:gh-prs/prs ─► prs        (another machine asks the role)
//! ```
//!
//! `probe` is a test-only role (staged into app.toml, `!label:gh`): an idle instance on the
//! other machines whose app socket the test uses to ask `prs` from there. The fake gh logs
//! every call (node, pid, token yes/no, argv) so the test counts runs and sees who ran it.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use mmux_fakefleet::{stage, FakeFleet, FleetSpec, MachineSpec, T};
use mmux_proto::{
    fleet::{m as fm, AppUiRequestParams, InstanceState},
    value::{from_value, to_value},
};
use serde_json::{json, Value};

const APP: &str = "gh-prs";
const APP_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
const FAKE_GH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fake-gh.sh");
const GH_NODE: &str = "ghbox";
const OTHERS: [&str; 2] = ["devbox", "mac"];
const TOKEN: &str = "ghs-f61-fleet-token-value";
/// gh's timeout in the test (production: 15 s). Long enough for a loaded machine's first exec.
const TIMEOUT_S: u64 = 10;

fn fleet() -> FleetSpec { FleetSpec { machines: vec![MachineSpec::labels(GH_NODE, &["gh"]), MachineSpec::new("devbox")], network: None, mac: true } }

/// A real `node` (mise shims need the real HOME; services get their node's temp HOME).
fn node_bin() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("GH_PRS_NODE") {
        return Ok(p.into());
    }
    ["/opt/homebrew/bin/node", "/usr/local/bin/node", "/usr/bin/node"].iter().map(PathBuf::from).find(|p| p.exists()).ok_or_else(|| anyhow!("no node binary (set GH_PRS_NODE)"))
}

/// The fake gh in its own temp dir: `bin/gh` → test/fake-gh.sh (a link: the same file runs every
/// time, so macOS does not assess a fresh executable under load), logging to `calls.log`.
struct FakeGh {
    dir: tempfile::TempDir,
}

impl FakeGh {
    fn new() -> Result<FakeGh> {
        let dir = tempfile::Builder::new().prefix("ghf").tempdir_in("/tmp")?;
        std::fs::create_dir(dir.path().join("bin"))?;
        std::fs::write(dir.path().join("calls.log"), "")?;
        std::os::unix::fs::symlink(FAKE_GH, dir.path().join("bin/gh"))?;
        Ok(FakeGh { dir })
    }

    fn bin(&self) -> PathBuf { self.dir.path().join("bin") }

    fn calls(&self) -> Vec<String> { std::fs::read_to_string(self.dir.path().join("calls.log")).unwrap_or_default().lines().map(str::to_owned).collect() }

    /// Runs of `gh pr list -R <repo>`.
    fn runs(&self, repo: &str) -> usize { self.calls().iter().filter(|l| l.contains(&format!(" -R {repo} "))).count() }

    fn pids(&self) -> Vec<u32> { self.calls().iter().filter_map(|l| l.split(' ').find_map(|w| w.strip_prefix("pid=")).and_then(|p| p.parse().ok())).collect() }
}

/// The app staged with `node` absolute, test config defaults, the GH_TOKEN secret (+ the prs
/// role's grant), and the
/// test-only `probe` role (+ its talk line) on every machine without the gh label.
fn staged(node: &Path) -> Result<tempfile::TempDir> {
    let dir = stage(Path::new(APP_DIR), &[])?;
    let _ = std::fs::remove_dir_all(dir.path().join("test"));
    let path = dir.path().join("app.toml");
    let mut toml = std::fs::read_to_string(&path)?;
    let edits: [(&str, String); 6] = [
        ("grants = [\"ui.commands:open-url\"]\n", "grants = [\"ui.commands:open-url\", \"secrets:GH_TOKEN\"]\n".to_owned()), // f63: + the panel's open-url
        ("exec = [\"node\"", format!("exec = [{:?}", node.to_string_lossy())),
        (r#"repos = { type = "string", default = """#, r#"repos = { type = "string", default = "acme/web,acme/api""#.to_owned()),
        (r#"timeout_s = { type = "int", default = 15,"#, format!(r#"timeout_s = {{ type = "int", default = {TIMEOUT_S},"#)),
        (r#"token_secret = { type = "string", default = """#, r#"token_secret = { type = "string", default = "GH_TOKEN""#.to_owned()),
        ("\"mac -> prs\" = [\"topic:prs.list\", \"topic:prs.summary\", \"topic:prs.refresh\"]\n", "\"mac -> prs\" = [\"topic:prs.list\", \"topic:prs.summary\", \"topic:prs.refresh\"]\n\"probe -> prs\" = [\"topic:prs.list\"]\n".to_owned()), // f63: + prs.refresh
    ];
    for (from, to) in edits {
        ensure!(toml.contains(from), "app.toml changed shape: no {from:?}");
        toml = toml.replacen(from, &to, 1);
    }
    toml.push_str(&format!(
        "\n[[secrets]]\nname = \"GH_TOKEN\"\nroles = [\"prs\"]\n\n[roles.probe]\nplace = {{ every = true, where = [\"!label:gh\"] }}\nservice = {{ exec = [{:?}, \"probe.mjs\"], restart = \"always\" }}\n",
        node.to_string_lossy()
    ));
    std::fs::write(&path, toml)?;
    std::fs::write(dir.path().join("probe.mjs"), "import { App } from \"./vendor/mmux-app-sdk.mjs\";\nconst app = new App();\nawait app.ready();\nconsole.log(`probe on ${app.node}`);\nawait app.run();\n")?;
    Ok(dir)
}

/// `app.ui.request` on the Mac's daemon: what the status item and the web panel send.
async fn ui_request(f: &FakeFleet, topic: &str, data: Value, timeout: Duration) -> Result<Value> {
    let mut c = f.client("mac").await?;
    let p = AppUiRequestParams { app: APP.into(), role: "prs".into(), topic: topic.into(), data: to_value(&data)?, timeout_ms: timeout.as_millis() as u64, key: String::new() };
    let r = c.call::<fm::AppUiRequest>(&p).await?.map_err(|e| anyhow!("app.ui.request {topic}: {:?} {}", e.code, e.message))?;
    Ok(from_value::<Value>(&r.reply)?)
}

/// Until `f()` returns Ok(Some(x)), or `timeout`.
async fn until<X, F, Fut>(what: &str, timeout: Duration, mut f: F) -> Result<X>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Option<X>>>,
{
    let end = Instant::now() + timeout;
    let mut last = String::from("never held");
    loop {
        match f().await {
            Ok(Some(x)) => return Ok(x),
            Ok(None) => {}
            Err(e) => last = format!("{e:#}"),
        }
        if Instant::now() >= end {
            bail!("{what}: not within {timeout:?} ({last})");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn errors(r: &Value) -> Vec<(String, String)> {
    r["errors"].as_array().map(|a| a.iter().map(|e| (e["repo"].as_str().unwrap_or_default().to_owned(), e["code"].as_str().unwrap_or_default().to_owned())).collect()).unwrap_or_default()
}

fn rows_of<'a>(r: &'a Value, repo: &str) -> Vec<&'a Value> { r["rows"].as_array().map(|a| a.iter().filter(|x| x["repo"] == repo).collect()).unwrap_or_default() }

async fn body(f: &FakeFleet, gh: &FakeGh, pids: &mut Vec<u32>) -> Result<()> {
    let node = node_bin()?;
    f.ctl().secrets().set(APP, "GH_TOKEN", TOKEN).map_err(|e| anyhow!("secret set: {e}"))?;
    let dir = staged(&node)?;
    let t0 = Instant::now();
    let report = f.install(dir.path()).await.context("install")?;
    println!("installed {} on {:?} in {} ms", report.app, report.nodes.keys().collect::<Vec<_>>(), t0.elapsed().as_millis());
    f.wait_running(APP, T * 2).await?;

    // placement: prs on the gh machine only, probe everywhere else
    let (_, p) = f.placement();
    let ap = &p.apps[APP];
    ensure!(ap.roles["prs"].nodes == [GH_NODE], "prs placed on {:?}", ap.roles["prs"].nodes);
    let mut probes = ap.roles["probe"].nodes.clone();
    probes.sort();
    ensure!(probes == OTHERS, "probe placed on {probes:?}");
    for n in [GH_NODE, OTHERS[0], OTHERS[1]] {
        let st = f.status(n, Some(APP)).await?;
        pids.extend(st.iter().filter_map(|i| i.pid));
        ensure!(st.iter().all(|i| i.state == InstanceState::Running), "{n}: {st:?}");
    }
    until("prs ready line", T * 2, || async { Ok(f.out_lines(GH_NODE, APP, "prs").await.iter().any(|l| l.starts_with("prs serving on ghbox")).then_some(())) }).await?;
    println!("1. prs on {GH_NODE}, probe on {probes:?}");

    // the panel's first request: rows from both configured repos, the token came from the secret
    let r = ui_request(f, "prs.list", json!({}), Duration::from_secs(30)).await?;
    ensure!(r["node"] == GH_NODE && errors(&r).is_empty(), "prs.list {r}");
    ensure!(rows_of(&r, "acme/web").len() == 3 && rows_of(&r, "acme/api").len() == 1, "rows {r}");
    let pr409 = rows_of(&r, "acme/web").into_iter().find(|x| x["number"] == 409).cloned().ok_or_else(|| anyhow!("no #409"))?;
    ensure!(
        pr409 == json!({"repo": "acme/web", "number": 409, "title": "Fix the flaky login test", "author": "hubot", "isDraft": false, "reviewDecision": "CHANGES_REQUESTED", "checks": "fail", "updatedAt": "2026-12-07T09:30:00Z", "url": "https://github.com/acme/web/pull/409"}),
        "row {pr409}"
    );
    println!("2. panel: {} rows from {GH_NODE}", r["rows"].as_array().map_or(0, Vec::len));

    // the status item: same params → the cache answers; gh ran once per repo
    let s = ui_request(f, "prs.summary", Value::Null, Duration::from_secs(30)).await?;
    ensure!(s == "4 open · 1 failing", "prs.summary = {s}");
    ensure!(gh.runs("acme/web") == 1 && gh.runs("acme/api") == 1, "cache: {:?}", gh.calls());
    let again = ui_request(f, "prs.list", json!({}), Duration::from_secs(30)).await?;
    ensure!(again["cached"] == 2 && gh.runs("acme/web") == 1, "second list not cached: {again} {:?}", gh.calls());
    ui_request(f, "prs.list", json!({"refresh": true}), Duration::from_secs(30)).await?;
    ensure!(gh.runs("acme/web") == 2 && gh.runs("acme/api") == 2, "refresh: {:?}", gh.calls());
    println!("3. summary {s:?}; gh runs per repo: list+summary+list 1, refresh 2");

    // one repo without auth, one gone: their own error rows; the others still answer
    let r = ui_request(f, "prs.list", json!({"repos": ["acme/web", "acme/locked", "acme/gone"]}), Duration::from_secs(30)).await?;
    ensure!(errors(&r) == [("acme/locked".to_owned(), "gh_auth".to_owned()), ("acme/gone".to_owned(), "repo_not_found".to_owned())], "errors {r}");
    let auth = r["errors"][0]["message"].as_str().unwrap_or_default();
    ensure!(auth == "gh is not logged in on ghbox: run `gh auth login` on ghbox.", "gh_auth message {auth:?}");
    ensure!(rows_of(&r, "acme/web").len() == 3, "acme/web rows with the failing repos {r}");
    println!("4. per-repo errors: {:?}", errors(&r));

    // a hanging gh → `timeout` after timeout_s, not a hang; the sleeping fake is killed
    let t = Instant::now();
    let r = ui_request(f, "prs.list", json!({"repos": ["acme/slow", "acme/api"]}), Duration::from_secs(60)).await?;
    let took = t.elapsed();
    ensure!(errors(&r) == [("acme/slow".to_owned(), "timeout".to_owned())] && rows_of(&r, "acme/api").len() == 1, "timeout reply {r}");
    ensure!(took >= Duration::from_secs(TIMEOUT_S - 1) && took < Duration::from_secs(TIMEOUT_S + 15), "the timeout took {took:?} (fake sleeps 30 s)");
    println!("5. acme/slow → timeout in {} ms", took.as_millis());

    // injection: never reaches gh
    let r = ui_request(f, "prs.list", json!({"repos": ["a/b;rm -rf x", "--help", "acme/api"]}), Duration::from_secs(30)).await?;
    ensure!(errors(&r) == [("a/b;rm -rf x".to_owned(), "invalid_repo".to_owned()), ("--help".to_owned(), "invalid_repo".to_owned())], "injection {r}");
    ensure!(!gh.calls().iter().any(|l| l.contains("rm -rf") || l.contains("--help")), "a bad repo reached gh: {:?}", gh.calls());
    println!("6. bad repo names → invalid_repo, gh never saw them");

    // another machine asks the role (its probe instance's app socket → bus → prs on ghbox)
    let r = f.request_as("devbox", APP, "probe", "role:gh-prs/prs", "prs.list", json!({"repos": ["acme/api"], "state": "all"})).await.map_err(|e| anyhow!("devbox → prs: {e:?}"))?;
    ensure!(r["node"] == GH_NODE && rows_of(&r, "acme/api").len() == 1 && r["state"] == "all", "devbox's request {r}");
    ensure!(gh.calls().iter().any(|l| l.contains("-R acme/api --state all")), "state all not passed: {:?}", gh.calls());
    println!("7. devbox → role:gh-prs/prs answered from {GH_NODE}");

    // f63: `gh-prs.refresh` = [[commands]] refresh (role prs, topic prs.refresh): what the UI's
    // Handler::Bus sends ({args, argv, context}, app.ui.request from the Mac) runs gh again
    let before = (gh.runs("acme/web"), gh.runs("acme/api"));
    let r = ui_request(f, "prs.refresh", json!({"args": {}, "argv": [], "context": {}}), Duration::from_secs(30)).await?;
    ensure!(r == json!({"text": "4 open · 1 failing"}), "prs.refresh = {r}");
    ensure!((gh.runs("acme/web"), gh.runs("acme/api")) == (before.0 + 1, before.1 + 1), "refresh did not run gh again: {:?}", gh.calls());
    // the controller registers it, and consent put the panel's open-url allowlist on the Mac only
    let cmds = f.ctl().apps()[APP].commands.clone();
    ensure!(cmds.len() == 1 && cmds[0].name == "refresh" && cmds[0].role == "prs" && cmds[0].topic == "prs.refresh", "declared {cmds:?}");
    let grants = f.ctl().policy().map(|p| p.1.consent[APP].grants.clone()).unwrap_or_default();
    let ui: Vec<String> = grants.get("mac").into_iter().flatten().map(|g| g.to_string()).filter(|g| g.starts_with("ui.commands")).collect();
    ensure!(ui == ["ui.commands", "ui.commands:open-url"], "mac grants {grants:?}");
    ensure!(!grants.get(GH_NODE).into_iter().flatten().any(|g| g.to_string().starts_with("ui.commands")), "ui.commands asked on {GH_NODE}: {grants:?}");
    println!("7b. gh-prs.refresh → prs.refresh: gh ran again for both repos; ui.commands:open-url on mac only");

    // only the gh machine ever ran gh, always with the secret's token; the token is nowhere else
    let calls = gh.calls();
    ensure!(!calls.is_empty() && calls.iter().all(|l| l.starts_with("node=ghbox ")), "gh ran on another node: {calls:?}");
    if !calls.iter().all(|l| l.contains(" token=yes ")) {
        let why: Vec<String> = f.out_lines(GH_NODE, APP, "prs").await.into_iter().filter(|l| l.starts_with("token secret")).collect();
        bail!("a run without GH_TOKEN ({why:?}): {calls:?}");
    }
    for n in [GH_NODE, OTHERS[0], OTHERS[1]] {
        for role in ["prs", "probe"] {
            if let Ok(l) = f.logs(n, APP, role).await {
                ensure!(!l.lines.iter().any(|x| x.text.contains(TOKEN)), "token in {role}@{n} logs");
            }
        }
    }
    ensure!(!calls.iter().any(|l| l.contains(TOKEN)), "token in the gh call log");
    println!("8. {} gh runs, all on {GH_NODE} with GH_TOKEN; token in no log or reply", calls.len());
    Ok(())
}

/// `pid` is running one of ours: a service (`prs.mjs`/`probe.mjs`) or the fake gh (its script, or
/// the `sleep 30` it execs). A recycled pid running something else is not ours.
fn alive(pid: u32) -> bool {
    let out = std::process::Command::new("/bin/ps").args(["-o", "command=", "-p", &pid.to_string()]).stderr(std::process::Stdio::null()).output();
    let cmd = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    ["prs.mjs", "probe.mjs", "/tmp/ghf", "sleep 30"].iter().any(|k| cmd.contains(k))
}

/// The real gh must not be reachable first: the fake's dir leads PATH (services inherit it).
fn fake_first_on_path(gh: &FakeGh) -> Result<()> {
    let path = std::env::var("PATH").unwrap_or_default();
    let new = format!("{}:{path}", gh.bin().display());
    // edition 2021: safe; nextest runs one test per process, and this runs before any fleet thread
    std::env::set_var("PATH", &new);
    let first = new.split(':').map(|d| Path::new(d).join("gh")).find(|p| p.exists());
    ensure!(first.as_deref() == Some(gh.bin().join("gh").as_path()), "first gh on PATH is {first:?}");
    // warm up: the first exec of a file can stall on macOS under load (its assessment)
    let out = std::process::Command::new(gh.bin().join("gh")).args(["api", "rate_limit"]).env("FAKE_GH_LOG", "/dev/null").output()?;
    ensure!(out.status.success(), "fake gh warm-up failed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gh_prs_on_a_fake_fleet() {
    let gh = FakeGh::new().expect("fake gh");
    fake_first_on_path(&gh).expect("fake gh first on PATH");
    let f = FakeFleet::start(fleet()).await.expect("fake fleet");
    let root = f.root_dir();
    let mut pids = Vec::new();
    let r = tokio::time::timeout(Duration::from_secs(240), body(&f, &gh, &mut pids)).await.unwrap_or_else(|_| Err(anyhow!("test body over 240 s")));
    for n in [GH_NODE, OTHERS[0], OTHERS[1]] {
        if let Ok(st) = f.status(n, Some(APP)).await {
            pids.extend(st.iter().filter_map(|i| i.pid));
        }
    }
    f.shutdown().await;
    drop(f);
    pids.extend(gh.pids());
    pids.sort();
    pids.dedup();
    let end = Instant::now() + Duration::from_secs(15);
    while pids.iter().any(|p| alive(*p)) && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let left: Vec<u32> = pids.iter().copied().filter(|p| alive(*p)).collect();
    println!("shutdown: {} service + fake gh pids, {} alive, root removed: {}", pids.len(), left.len(), !root.exists());
    if let Err(e) = r {
        panic!("{e:#}");
    }
    assert!(left.is_empty(), "processes left: {left:?}");
    assert!(!root.exists(), "{root:?} not removed");
}
