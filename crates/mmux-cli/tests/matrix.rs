//! Wave 6 docker e2e matrix (spec §18 Testing, §7, §15). Ignored by default;
//! run through `e2e/matrix/run.sh` (or `scripts/e2e-run.sh --matrix`), which
//! takes /tmp/mmux-e2e.lock, stages mmuxd, builds the macOS mmuxd for the
//! local daemon and writes docs/proof/E2E-matrix.txt from the `METRIC`/`CHECK`
//! lines printed here.
//!
//! Cases: a multi-host · b corp connector · c netcut 5 s / 60 s · d restore
//! (kill -9, container restart) · e nested muxes, all inside docker (tmux /
//! zellij / herdr on forge over ssh from an atlas pane; R9 + K5) · f bootstrap (see also e2e_1/e2e_6) · g perf.

mod support;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_core::{
    conn::{Backoff, ConnState, ConnectOpts, HostConn, PaneOutput},
    connector::{config::Config, local::LocalConnector, ui::ScriptedUi, DynConnector, Registry, Ui},
};
use mmux_proto::{
    ids::PaneId,
    methods::{m, Empty, PaneSpawnParams, PaneWriteParams, SessionCreateParams},
    model::{PaneKind, Size},
};
use support::{run, Pty};

const T: Duration = Duration::from_secs(60);

fn root() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap() }
fn state() -> PathBuf { root().join("e2e/.state") }
fn ebin() -> PathBuf { root().join("e2e/bin") }

fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("CHECK {} {name}: {detail}", if ok { "PASS" } else { "FAIL" });
    assert!(ok, "{name}: {detail}");
}
fn metric(name: &str, v: impl std::fmt::Display) { println!("METRIC {name}: {v}"); }

fn harness_ready() {
    assert!(state().join("ssh_config").exists(), "docker harness not up: run scripts/e2e-up.sh");
    let path = std::env::var("PATH").unwrap_or_default();
    if !path.split(':').any(|p| Path::new(p) == ebin()) {
        std::env::set_var("PATH", format!("{}:{path}", ebin().display()));
    }
}

fn config_text(extra: &str) -> String {
    let cfg = state().join("ssh_config");
    let st = state();
    let b = ebin();
    format!(
        r#"
[hosts.atlas]
ssh_args = ["-F", "{cfg}", "-o", "ServerAliveInterval=1", "-o", "ServerAliveCountMax=2", "-o", "ConnectTimeout=3"]
[hosts.forge]
ssh_args = ["-F", "{cfg}", "-o", "ServerAliveInterval=2", "-o", "ServerAliveCountMax=2", "-o", "ConnectTimeout=3"]

[hosts.prod-box-ttl]
connect = "corp-ttl"
target  = "prod-box"
[connectors.corp-ttl]
kind = "command"
before = [
  {{ run = "{b}/corp-vpn status >/dev/null 2>&1 || {b}/corp-vpn up", name = "corp VPN" }},
  {{ run = "rm -f {st}/token-expired && CORP_OTP=$(cat {st}/otp) {b}/corp-ssh --bastion bastion.corp prod-box -- true && echo run >> {st}/matrix-prepare.log", name = "corp OTP login" }},
]
stream = "CORP_OTP=$(cat {st}/otp) {b}/corp-ssh --bastion bastion.corp {{target}} -- {{remote_mmuxd}} bridge"
exec   = "CORP_OTP=$(cat {st}/otp) {b}/corp-ssh --bastion bastion.corp {{target}} -- {{cmd}}"
upload = "CORP_OTP=$(cat {st}/otp) {b}/corp-scp {{src}} {{target}}:{{dst}}"
reauth_on = ["exit:255 && stderr~=(?i)token expired|VPN is not connected"]
session_ttl = "4s"
{extra}
"#,
        cfg = cfg.display(),
        st = st.display(),
        b = b.display(),
    )
}

fn registry() -> Registry { Registry::new(Config::parse(&config_text("")).unwrap()) }

fn docker_sh(host: &str, script: &str) -> String {
    let out = Command::new("docker").args(["exec", "-u", "dev", &format!("mmux-e2e-{host}"), "sh", "-c", script]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn tag() -> String { format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() & 0xffffff) }

fn opts() -> ConnectOpts {
    ConnectOpts { client_name: "mmux-matrix".into(), backoff: Backoff::new(Duration::from_millis(250), Duration::from_secs(2)), ..Default::default() }
}

fn rt() -> tokio::runtime::Runtime { tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap() }

async fn connect(reg: &Registry, h: &str) -> HostConn {
    let host = reg.host(h);
    let sui = Arc::new(ScriptedUi::default());
    let ui: Ui = sui.clone();
    HostConn::connect(h, reg.connector_for(&host).unwrap(), ui, opts()).await.unwrap_or_else(|f| panic!("{h}: {f}\n{:#?}", sui.events()))
}

fn spawn_params(session: mmux_proto::ids::SessionId, kind: PaneKind, argv: Option<Vec<String>>, cols: u16, rows: u16) -> PaneSpawnParams {
    PaneSpawnParams { session, kind, argv, cwd: None, env: None, size: Size { cols, rows }, private: false }
}

fn sh(script: &str) -> Option<Vec<String>> { Some(vec!["sh".into(), "-c".into(), script.into()]) }

async fn session(hc: &HostConn, name: &str) -> mmux_proto::model::Session {
    hc.call::<m::SessionCreate>(&SessionCreateParams { name: name.into(), worktree: None, cwd: None }).await.unwrap()
}

/// Visible screen text of a VT byte stream.
struct Screen {
    vt: mmux_vt::Terminal,
}

impl Screen {
    fn new(cols: u16, rows: u16) -> Self { Self { vt: mmux_vt::Terminal::new(cols, rows, 0).unwrap() } }
    fn apply(&mut self, o: &PaneOutput) {
        match o {
            PaneOutput::Reset(s) => {
                self.vt = mmux_vt::Terminal::new(s.size.cols, s.size.rows, 0).unwrap();
                self.vt.feed(&s.bytes);
            }
            PaneOutput::Data { bytes, .. } => self.vt.feed(bytes),
            _ => {}
        }
    }
    fn text(&self) -> String { normalize(&self.vt.text(mmux_vt::TextRange::Viewport)) }
}

fn normalize(s: &str) -> String {
    let mut lines: Vec<&str> = s.lines().map(str::trim_end).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// The daemon's own view of the pane, rendered.
async fn daemon_screen(hc: &HostConn, pane: PaneId) -> String {
    let s = hc.wait_client(T).await.unwrap().pane_snapshot(pane).await.unwrap();
    let mut sc = Screen::new(s.size.cols, s.size.rows);
    sc.vt.feed(&s.bytes);
    sc.text()
}

/// A real mmuxd on this Mac (target/debug/mmuxd), isolated HOME + socket.
struct LocalDaemon {
    dir: tempfile::TempDir,
    child: Child,
}

impl LocalDaemon {
    fn start() -> LocalDaemon {
        let bin = root().join("target/debug/mmuxd");
        assert!(bin.exists(), "build the mac mmuxd first: cargo build -p mmuxd");
        let dir = tempfile::Builder::new().prefix("mx").tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("d.sock");
        let mut cmd = Command::new(&bin);
        // panes must not look nested in whatever mux runs this test
        for (k, _) in std::env::vars() {
            if k.starts_with("HERDR") || k == "TMUX" || k == "TMUX_PANE" || k.starts_with("ZELLIJ") || k == "TERM_PROGRAM" {
                cmd.env_remove(k);
            }
        }
        let child = cmd
            .args(["serve", "--socket"])
            .arg(&sock)
            .env("HOME", dir.path())
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("XDG_STATE_HOME")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.path().join("mmuxd.log")).unwrap())
            .spawn()
            .unwrap();
        let t = Instant::now();
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(t.elapsed() < Duration::from_secs(10), "local mmuxd did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        LocalDaemon { dir, child }
    }
    fn sock(&self) -> PathBuf { self.dir.path().join("d.sock") }
    fn connector(&self) -> DynConnector { Arc::new(LocalConnector { socket: Some(self.sock()), mmuxd: None }) }
    /// Env for `mmux` CLI runs against this daemon.
    fn cli_env(&self) -> Vec<(&'static str, String)> {
        let cfgp = self.dir.path().join("config.toml");
        std::fs::write(&cfgp, config_text("")).unwrap();
        vec![
            ("MMUX_SOCKET", self.sock().display().to_string()),
            ("MMUX_CONFIG", cfgp.display().to_string()),
            ("PATH", format!("{}:{}", ebin().display(), std::env::var("PATH").unwrap_or_default())),
        ]
    }
}

impl Drop for LocalDaemon {
    fn drop(&mut self) {
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let _ = self.child.wait();
    }
}

// ------------------------------------------------------------------ a

/// a: one client attached to panes on atlas + forge + local at once; each
/// pane's output arrives complete and only on its own stream; input typed
/// into each pane goes only to that pane.
#[test]
#[ignore = "matrix: e2e/matrix/run.sh"]
fn m_a_multihost_interleaving_and_input_routing() {
    harness_ready();
    let local = LocalDaemon::start();
    let reg = registry();
    rt().block_on(async {
        let (atlas, forge) = tokio::join!(connect(&reg, "atlas"), connect(&reg, "forge"));
        let local_hc = HostConn::connect("local", local.connector(), Arc::new(ScriptedUi::default()), opts()).await.unwrap();
        let hosts = [("atlas", atlas), ("forge", forge), ("local", local_hc)];
        let n = 400;
        let mut aps = Vec::new();
        for (name, hc) in &hosts {
            let s = session(hc, &format!("multi-{}", tag())).await;
            let script = format!("stty -echo; i=0; while [ $i -lt {n} ]; do i=$((i+1)); echo {name}-$i; [ $((i % 40)) = 0 ] && sleep 0.05; done; echo DONE-{name}; exec cat");
            let (_p, ap) = hc.spawn(&spawn_params(s.id, PaneKind::Command, sh(&script), 100, 30)).await.unwrap();
            aps.push((*name, ap));
        }
        // one merged stream, like an app window showing all three
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(&'static str, Vec<u8>)>();
        let mut inputs = Vec::new();
        for (name, mut ap) in aps {
            let tx = tx.clone();
            let (itx, mut irx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
            inputs.push((name, itx));
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        o = ap.recv() => match o {
                            Some(PaneOutput::Data { bytes, .. }) => { let _ = tx.send((name, bytes.to_vec())); }
                            Some(PaneOutput::Closed(_)) | None => return,
                            _ => {}
                        },
                        i = irx.recv() => match i { Some(b) => { let _ = ap.input(&b).await; } None => return },
                    }
                }
            });
        }
        drop(tx);
        let mut per: HashMap<&str, Vec<u8>> = HashMap::new();
        let mut switches = 0;
        let mut last = "";
        let t0 = Instant::now();
        let mut sent = false;
        while let Ok(Some((name, b))) = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await {
            if name != last {
                switches += 1;
                last = name;
            }
            per.entry(name).or_default().extend_from_slice(&b);
            let done = |h: &str| String::from_utf8_lossy(per.get(h).map(|v| &v[..]).unwrap_or(b"")).contains(&format!("DONE-{h}"));
            if !sent && ["atlas", "forge", "local"].iter().all(|h| done(h)) {
                sent = true;
                for (h, itx) in &inputs {
                    let _ = itx.send(format!("typed-into-{h}\n").into_bytes());
                }
            }
            let got = |h: &str| String::from_utf8_lossy(per.get(h).map(|v| &v[..]).unwrap_or(b"")).contains(&format!("typed-into-{h}"));
            if sent && ["atlas", "forge", "local"].iter().all(|h| got(h)) {
                break;
            }
        }
        metric("a.elapsed_ms", t0.elapsed().as_millis());
        metric("a.stream_switches", switches);
        check("a.streams interleaved", switches > 3, format!("{switches} host switches in the merged stream"));
        for h in ["atlas", "forge", "local"] {
            let text = String::from_utf8_lossy(&per[h]).replace('\r', "");
            let lines: Vec<&str> = text.lines().filter(|l| l.contains('-') && !l.starts_with("typed") && !l.starts_with("DONE")).collect();
            let want: Vec<String> = (1..=n).map(|i| format!("{h}-{i}")).collect();
            check(&format!("a.{h} output complete+ordered"), lines == want, format!("{} lines", lines.len()));
            let foreign = ["atlas", "forge", "local"].iter().filter(|o| **o != h).any(|o| text.contains(&format!("{o}-1\n")) || text.contains(&format!("typed-into-{o}")));
            check(&format!("a.{h} no foreign output/input"), !foreign, "own tags only");
            check(&format!("a.{h} input routed"), text.matches(&format!("typed-into-{h}")).count() == 1, "echoed once by its own cat");
        }
        for (_, hc) in &hosts {
            hc.close();
        }
    });
}

// ------------------------------------------------------------------ b

/// b: command connector through corp-gate: VPN + OTP login before-steps,
/// reauth_on (token expired mid-session) and session_ttl expiry mid-session
/// (proactive refresh, no reconnect), output intact throughout.
#[test]
#[ignore = "matrix: e2e/matrix/run.sh"]
fn m_b_corp_connector_otp_reauth_ttl() {
    harness_ready();
    let _ = Command::new(ebin().join("corp-vpn")).arg("down").status();
    let _ = std::fs::remove_file(state().join("matrix-prepare.log"));
    let _ = std::fs::remove_file(state().join("token-expired"));
    let reg = registry();
    rt().block_on(async {
        let sui = Arc::new(ScriptedUi::default());
        let ui: Ui = sui.clone();
        let h = reg.host("prod-box-ttl");
        let hc = HostConn::connect("prod-box-ttl", reg.connector_for(&h).unwrap(), ui, opts()).await.unwrap_or_else(|f| panic!("{f}\n{:#?}", sui.events()));
        let ev = sui.events();
        check("b.vpn before-step", ev.iter().any(|e| e == "step corp VPN Ok"), "corp-vpn up ran");
        check("b.otp before-step", ev.iter().any(|e| e == "step corp OTP login Ok"), "OTP-gated login ran");
        let s = session(&hc, &format!("corp-{}", tag())).await;
        let n = 120;
        let (_p, mut ap) = hc
            .spawn(&spawn_params(s.id, PaneKind::Command, sh(&format!("i=0; while [ $i -lt {n} ]; do i=$((i+1)); echo tick-$i; sleep 0.1; done")), 80, 24))
            .await
            .unwrap();
        let collector = tokio::spawn(async move {
            let (mut out, mut evs) = (String::new(), Vec::new());
            while let Ok(Some(o)) = tokio::time::timeout(T, ap.recv()).await {
                match o {
                    PaneOutput::Data { bytes, .. } => out.push_str(&String::from_utf8_lossy(&bytes)),
                    PaneOutput::Closed(_) => break,
                    other => evs.push(format!("{other:?}")),
                }
            }
            (out, evs)
        });
        tokio::time::sleep(Duration::from_millis(1500)).await;
        // W10: expire the token right after a session_ttl refresh finished, so
        // the next refresher tick is a full ttl·0.9 (3.6 s) away; drop
        // detection takes ~0.2 s and the refresher pauses while reconnecting,
        // so only the reconnect's reauth can clear the marker.
        let r0 = hc.stats().refreshes;
        tokio::time::timeout(Duration::from_secs(8), async {
            while hc.stats().refreshes == r0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("no session_ttl refresh within 8 s");
        // token expires mid-session; the live stream dies
        std::fs::write(state().join("token-expired"), "").unwrap();
        docker_sh("prod-box", "pkill -u dev -f '[m]muxd bridge'; true");
        let (out, evs) = collector.await.unwrap();
        let st = hc.stats();
        metric("b.stats", format!("{st:?}"));
        let runs = std::fs::read_to_string(state().join("matrix-prepare.log")).unwrap_or_default().lines().count();
        metric("b.prepare_runs", runs);
        check("b.reauth on token expired", st.reauths >= 1 && !state().join("token-expired").exists(), format!("reauths={}", st.reauths));
        check("b.session_ttl refresh mid-session", st.refreshes >= 1, format!("refreshes={} (ttl 4s, 12s session)", st.refreshes));
        check("b.ttl refresh did not reconnect", st.connects == 2, format!("connects={} (1 initial + 1 after the reauth)", st.connects));
        check("b.prepare runs", runs >= 3, format!("{runs} (initial + reauth + ttl)"));
        let ticks: Vec<&str> = out.lines().map(|l| l.trim_end_matches('\r')).filter(|l| l.starts_with("tick-")).collect();
        check("b.output intact", ticks == (1..=n).map(|i| format!("tick-{i}")).collect::<Vec<_>>(), format!("{} ticks; events {evs:?}", ticks.len()));
        hc.close();
    });
    let _ = Command::new(ebin().join("corp-vpn")).arg("down").status();
}

// ------------------------------------------------------------------ c

fn netcut(dir: &str) {
    let st = Command::new(root().join("scripts/e2e-netcut.sh")).args(["atlas", dir]).status().unwrap();
    assert!(st.success());
}

/// Heavy (colored, line-rate-limited) output on atlas while its network is
/// dropped for `secs`; afterwards the client's screen equals the daemon's.
fn netcut_case(secs: u64, expect_resume: bool) {
    harness_ready();
    let reg = registry();
    rt().block_on(async {
        let hc = connect(&reg, "atlas").await;
        let mut st = hc.state();
        let s = session(&hc, &format!("cut{secs}-{}", tag())).await;
        let total = (secs + 14) * 100; // ≤100 lines/s × ~200 B of SGR-heavy text (~15 KB/s)
        let script = format!(
            "i=0; while [ $i -lt {total} ]; do i=$((i+1)); printf '\\033[3%dm%06d \\033[1mbold\\033[0m %s\\n' $((i % 7 + 1)) $i 'xxxxxxxxxxyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'; sleep 0.01; done; echo FINISHED"
        );
        let (pane, mut ap) = hc.spawn(&spawn_params(s.id, PaneKind::Command, sh(&script), 120, 40)).await.unwrap();
        let collector = tokio::spawn(async move {
            let mut sc = Screen::new(120, 40);
            let mut evs = Vec::new();
            let mut bytes = 0u64;
            let mut finished = false;
            while let Ok(Some(o)) = tokio::time::timeout(Duration::from_secs(secs + 60), ap.recv()).await {
                sc.apply(&o);
                match &o {
                    PaneOutput::Data { bytes: b, .. } => {
                        bytes += b.len() as u64;
                        if String::from_utf8_lossy(b).contains("FINISHED") {
                            finished = true;
                        }
                    }
                    PaneOutput::Reset(_) => evs.push("Reset".to_owned()),
                    other => evs.push(format!("{other:?}")),
                }
                if finished && sc.text().contains("FINISHED") {
                    break;
                }
            }
            (sc.text(), evs, bytes)
        });
        tokio::time::sleep(Duration::from_secs(2)).await;
        let t0 = Instant::now();
        netcut("down");
        tokio::time::timeout(Duration::from_secs(20), async {
            while !matches!(*st.borrow_and_update(), ConnState::Reconnecting { .. }) {
                st.changed().await.unwrap();
            }
        })
        .await
        .expect("drop not detected");
        metric(&format!("c{secs}.drop_detected_ms"), t0.elapsed().as_millis());
        tokio::time::sleep(Duration::from_secs(secs).saturating_sub(t0.elapsed())).await;
        netcut("up");
        let t1 = Instant::now();
        tokio::time::timeout(Duration::from_secs(40), async {
            while !matches!(*st.borrow_and_update(), ConnState::Connected(_)) {
                st.changed().await.unwrap();
            }
        })
        .await
        .expect("no reconnect");
        metric(&format!("c{secs}.reconnect_after_up_ms"), t1.elapsed().as_millis());
        let (client_screen, evs, bytes) = collector.await.unwrap();
        let daemon = daemon_screen(&hc, pane.id).await;
        metric(&format!("c{secs}.events"), format!("{evs:?}"));
        metric(&format!("c{secs}.bytes_received"), bytes);
        let resumed = evs.iter().any(|e| e == "Reconnected { resumed: true }");
        let resynced = evs.iter().any(|e| e == "Reset") && evs.iter().any(|e| e == "Reconnected { resumed: false }");
        if expect_resume {
            check(&format!("c{secs}.resumed via resume_seq"), resumed && !resynced, format!("{evs:?}"));
        } else {
            check(&format!("c{secs}.resynced via snapshot"), resynced, format!("{evs:?}"));
        }
        check(&format!("c{secs}.final screen == daemon snapshot"), client_screen == daemon, format!("{} rows compared", daemon.lines().count()));
        check(&format!("c{secs}.output finished"), client_screen.contains("FINISHED"), "last line present");
        hc.close();
    });
    netcut("up");
}

#[test]
#[ignore = "matrix: e2e/matrix/run.sh"]
fn m_c1_netcut_5s_resume() { netcut_case(5, true) }

#[test]
#[ignore = "matrix: e2e/matrix/run.sh"]
fn m_c2_netcut_60s_resync() { netcut_case(60, false) }

// ------------------------------------------------------------------ d

/// Shell pane on forge: cd to a marked dir, print a marker, start
/// `sleep 1000`; then `how` kills the daemon; the client reattaches by itself
/// and sees the restored screen, "was running", and the cwd.
fn restore_case(label: &str, how: impl FnOnce()) {
    harness_ready();
    let reg = registry();
    let t = tag();
    rt().block_on(async {
        let hc = connect(&reg, "forge").await;
        let mut st = hc.state();
        let s = session(&hc, &format!("restore-{label}-{t}")).await;
        let (pane, mut ap) = hc.spawn(&spawn_params(s.id, PaneKind::Shell, None, 100, 30)).await.unwrap();
        let (tx, mut orx) = tokio::sync::mpsc::unbounded_channel::<PaneOutput>();
        let (itx, mut irx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    o = ap.recv() => match o { Some(o) => { let _ = tx.send(o); } None => return },
                    i = irx.recv() => match i { Some(b) => { let _ = ap.input(&b).await; } None => return },
                }
            }
        });
        let mut sc = Screen::new(100, 30);
        let mut evs = Vec::new();
        let wait_screen = |needle: String| needle;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        itx.send(format!("mkdir -p /tmp/rst-{t} && cd /tmp/rst-{t} && echo MARK-{t}\r").into_bytes()).unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        itx.send(b"sleep 1000\r".to_vec()).unwrap();
        // let the screen + journal settle (screens save 2 s after idle)
        let settle = Instant::now();
        while settle.elapsed() < Duration::from_secs(4) {
            if let Ok(Some(o)) = tokio::time::timeout(Duration::from_millis(200), orx.recv()).await {
                sc.apply(&o);
            }
        }
        check(&format!("d.{label} marker before"), sc.text().contains(&wait_screen(format!("MARK-{t}"))), "on screen");
        let old_pid = docker_sh("forge", "pgrep -o -x mmuxd").trim().to_owned();
        let t0 = Instant::now();
        how();
        // client notices and reattaches by itself
        tokio::time::timeout(Duration::from_secs(20), async {
            while !matches!(*st.borrow_and_update(), ConnState::Reconnecting { .. }) {
                st.changed().await.unwrap();
            }
        })
        .await
        .expect("drop not detected");
        let back = tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let o = orx.recv().await.unwrap();
                sc.apply(&o);
                match &o {
                    PaneOutput::Reconnected { .. } => return true,
                    PaneOutput::Closed(r) => {
                        evs.push(format!("Closed {r:?}"));
                        return false;
                    }
                    PaneOutput::Reset(_) => evs.push("Reset".into()),
                    other => evs.push(format!("{other:?}")),
                }
            }
        })
        .await
        .unwrap_or(false);
        metric(&format!("d.{label}.reattach_ms"), t0.elapsed().as_millis());
        metric(&format!("d.{label}.events"), format!("{evs:?}"));
        check(&format!("d.{label} client reattached automatically"), back, format!("{evs:?}"));
        let new_pid = docker_sh("forge", "pgrep -o -x mmuxd").trim().to_owned();
        check(&format!("d.{label} new daemon"), !new_pid.is_empty() && new_pid != old_pid, format!("pid {old_pid} -> {new_pid}"));
        let sessions = hc.call::<m::SessionList>(&Empty {}).await.unwrap().sessions;
        check(&format!("d.{label} session restored"), sessions.iter().any(|x| x.id == s.id && x.panes.contains(&pane.id)), "same session + pane ids");
        // screen restored (marker), "was running" banner
        let settle = Instant::now();
        while settle.elapsed() < Duration::from_secs(2) {
            if let Ok(Some(o)) = tokio::time::timeout(Duration::from_millis(200), orx.recv()).await {
                sc.apply(&o);
            }
        }
        let screen = daemon_screen(&hc, pane.id).await;
        println!("--- restored screen ({label})\n{screen}\n---");
        check(&format!("d.{label} screen restored"), screen.contains(&format!("MARK-{t}")), "marker in restored screen");
        check(&format!("d.{label} \"was running\" shown"), screen.contains("was running: sleep 1000"), "banner");
        // cwd: the new shell starts where the old one was
        itx.send(b"pwd\r".to_vec()).unwrap();
        let ok = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let o = orx.recv().await.unwrap();
                sc.apply(&o);
                if sc.text().contains(&format!("\n/tmp/rst-{t}")) {
                    return true;
                }
            }
        })
        .await
        .unwrap_or(false);
        check(&format!("d.{label} cwd restored"), ok, format!("pwd → /tmp/rst-{t}"));
        let _ = hc.call::<m::SessionKill>(&mmux_proto::methods::SessionRef { session: s.id }).await;
        hc.close();
    });
}

#[test]
#[ignore = "matrix: e2e/matrix/run.sh"]
fn m_d1_restore_after_kill9() { restore_case("kill9", || { docker_sh("forge", "pkill -9 -x mmuxd; true"); }) }

#[test]
#[ignore = "matrix: e2e/matrix/run.sh"]
fn m_d2_restore_after_container_restart() {
    restore_case("reboot", || {
        let st = Command::new("docker").args(["restart", "-t", "2", "mmux-e2e-forge"]).status().unwrap();
        assert!(st.success());
    })
}

// ------------------------------------------------------------------ e

/// Snapshot text of `local:<pane>` via the CLI (`mmux snapshot --text`).
fn cli_screen(env: &[(&'static str, String)], pane: &str) -> String {
    let (code, out, err) = run(&["snapshot", &format!("local:{pane}"), "--text"], env);
    assert_eq!(code, 0, "{err}");
    out
}

/// `SIZE=<rows>x<cols>.` printed by `echo SIZE=$(stty size | tr ' ' x).`;
/// `None` until the whole line is on screen.
fn parse_stty_size(screen: &str) -> Option<(u16, u16)> {
    screen.lines().find_map(|l| {
        let v = l.split("SIZE=").nth(1)?;
        let (r, rest) = v.split_once('x')?;
        let (c, _) = rest.split_once('.')?;
        Some((r.parse().ok()?, c.parse().ok()?))
    })
}

/// Index of the current window in the inner tmux's status line
/// (`[inner] 0:zsh- 1:zsh*  ... "forge" 21:05 30-Nov-26`): the window-list
/// token ending in `*`. Not a `contains("1:")` test: the default status-right
/// clock reads `21:xx` for a whole UTC hour (docs/proof/E2-flake-rca.txt).
fn tmux_current_window(screen: &str) -> Option<u32> {
    let status = screen.lines().rev().find(|l| l.contains("[inner] "))?;
    let list = status.split("[inner] ").nth(1)?;
    list.split_whitespace().find_map(|t| {
        let (idx, rest) = t.split_once(':')?;
        if rest.ends_with('*') { idx.parse().ok() } else { None }
    })
}

fn wait_cli_screen(env: &[(&'static str, String)], pane: &str, pred: impl Fn(&str) -> bool, what: &str) -> String {
    let t = Instant::now();
    loop {
        let s = cli_screen(env, pane);
        if pred(&s) {
            return s;
        }
        if t.elapsed() > Duration::from_secs(30) {
            // inner tmux state on forge (empty when no tmux runs there)
            eprintln!("forge tmux:\n{}", docker_sh("forge", "tmux list-windows -a -F '#{window_index} active=#{window_active} cmd=#{pane_current_command}' 2>/dev/null && for w in $(tmux list-windows -F '#{window_index}'); do echo \"== capture $w\"; tmux capture-pane -p -t inner:$w | grep -v '^$'; done"));
            panic!("timeout waiting for {what}; screen:\n{s}");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// e: a local mmux pane sshes into forge and runs an inner mux; ⌃S typed into
/// `mmux attach` reaches the inner mux (tmux with prefix C-s; zellij, where
/// C-s enters scroll mode).
#[test]
#[ignore = "matrix: e2e/matrix/run.sh"]
fn m_e1_nested_tmux_zellij_ctrl_s_passthrough() {
    harness_ready();
    let local = LocalDaemon::start();
    let env = local.cli_env();
    let cfg = state().join("ssh_config").display().to_string();
    docker_sh("forge", "printf 'set -g prefix C-s\\nunbind C-b\\nbind C-s send-prefix\\nset -g status on\\nset -g status-left \"[inner] \"\\n' > /tmp/inner-tmux.conf; tmux kill-server 2>/dev/null; true");
    for (mux, cmd, before, after) in [
        ("tmux", "tmux -f /tmp/inner-tmux.conf new -A -s inner", "[inner] 0:", "1:"),
        ("zellij", "zellij -l compact", "", "SCROLL"),
    ] {
        let (code, out, err) = run(&["new", "local", "-s", &format!("nest-{mux}-{}", tag()), "-d", "--", "ssh", "-F", &cfg, "-tt", "forge", cmd], &env);
        assert_eq!(code, 0, "{err}");
        let pane = out.trim().split_once(':').unwrap().1.to_owned();
        let mut p = Pty::spawn(&["attach", &format!("local:{pane}")], &env);
        let ready = wait_cli_screen(&env, &pane, |s| if before.is_empty() { s.contains("Ctrl +") || s.contains("NORMAL") || s.contains("Tab #1") } else { s.contains(before) }, &format!("{mux} up"));
        println!("--- {mux} before ⌃S\n{ready}\n---");
        if mux == "tmux" {
            p.write(b"\x13c"); // prefix (⌃S) + c: new window 1
        } else {
            p.write(b"\x13"); // ⌃S: scroll mode
        }
        let after_s = wait_cli_screen(
            &env,
            &pane,
            |s| if mux == "tmux" { tmux_current_window(s) == Some(1) } else { s.contains(after) && s != ready },
            &format!("{mux} reacts to ⌃S"),
        );
        println!("--- {mux} after ⌃S\n{after_s}\n---");
        let last = |s: &str| s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned();
        check(&format!("e.{mux} ⌃S passthrough"), true, format!("status line {:?} -> {:?}", last(&ready), last(&after_s)));
        // detach, then stop the inner mux
        p.write(b"\x1cd");
        let _ = p.wait_exit(Duration::from_secs(10));
        docker_sh("forge", if mux == "tmux" { "tmux kill-server 2>/dev/null; true" } else { "pkill -u dev zellij; true" });
    }
}

// R9 / K5: nested muxes over ssh, entirely inside docker (host safety: no
// herdr/tmux/zellij on the Mac). An atlas pane runs `ssh -tt forge <mux>`; the
// client here only talks mmux protocol to atlas.

/// Mouse / Kitty probe run inside the inner mux (python3 on forge).
const FX_PY: &str = r#"import os,re,sys,time,select,termios,tty
mode=sys.argv[1]; fd=0; old=termios.tcgetattr(fd); tty.setraw(fd)
def out(b): os.write(1,b if isinstance(b,bytes) else b.encode())
def wrap(seq):
    if os.environ.get('TMUX'): return b'\x1bPtmux;'+seq.replace(b'\x1b',b'\x1b\x1b')+b'\x1b\\'
    return seq
def read_until(rx,secs):
    buf=b''; end=time.time()+secs
    while time.time()<end:
        r,_,_=select.select([fd],[],[],0.2)
        if r:
            buf+=os.read(fd,4096); m=re.search(rx,buf)
            if m: return m
    return None
try:
    if mode=='mouse':
        out('\x1b[?1000h\x1b[?1006h\r\nMOUSE-READY\r\n')
        m=read_until(rb'\x1b\[<(\d+);(\d+);(\d+)([Mm])',20)
        out('MOUSE-GOT b=%s x=%s y=%s %s\r\n'%tuple(x.decode() for x in m.groups()) if m else 'MOUSE-NONE\r\n')
        out('\x1b[?1000l\x1b[?1006l')
    else:
        out(wrap(b'\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\'))
        m=read_until(rb'\x1b_Gi=31;([^\x1b]*)\x1b\\',3)
        out(('\r\nKITTY-REPLY %s\r\n'%m.group(1).decode()) if m else '\r\nKITTY-NOREPLY\r\n')
        out(wrap(b'\x1b_Ga=T,f=24,s=1,v=1,i=42,c=2,r=1,q=2;AAAA\x1b\\'))
        out('KITTY-SENT\r\n')
finally:
    termios.tcsetattr(fd,termios.TCSADRAIN,old)
"#;

fn docker_root(host: &str, script: &str) -> String {
    let out = Command::new("docker").args(["exec", &format!("mmux-e2e-{host}"), "sh", "-c", script]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// atlas can `ssh forge` (e2e key copied in), forge has the fixture + inner-mux configs.
fn nested_fixture() {
    let key = state().join("id_ed25519");
    let st = Command::new("docker").args(["cp", &key.display().to_string(), "mmux-e2e-atlas:/home/dev/.ssh/id_e2e"]).status().unwrap();
    assert!(st.success());
    docker_root("atlas", "chown dev:dev /home/dev/.ssh/id_e2e && chmod 600 /home/dev/.ssh/id_e2e");
    docker_sh("atlas", "printf 'Host forge\\n  User dev\\n  IdentityFile ~/.ssh/id_e2e\\n  StrictHostKeyChecking no\\n  UserKnownHostsFile /dev/null\\n  LogLevel ERROR\\n' > ~/.ssh/config; chmod 600 ~/.ssh/config");
    let fx = format!("cat > /tmp/fx.py <<'PYEOF'\n{FX_PY}PYEOF\n");
    docker_sh("forge", &fx);
    docker_sh("forge", "printf 'set -g prefix C-s\\nunbind C-b\\nbind C-s send-prefix\\nset -g mouse on\\nset -g allow-passthrough on\\nset -g status-left \"[inner] \"\\n' > /tmp/inner-tmux.conf; tmux kill-server 2>/dev/null; mkdir -p ~/.config/herdr; printf 'onboarding = false\\n\\n[keys]\\nprefix = \"ctrl+s\"\\nnew_tab = \"prefix+c\"\\n' > ~/.config/herdr/config.toml; herdr server stop >/dev/null 2>&1; true");
}

async fn wait_daemon(hc: &HostConn, pane: PaneId, pred: impl Fn(&str) -> bool, what: &str) -> String {
    let t = Instant::now();
    loop {
        let s = daemon_screen(hc, pane).await;
        if pred(&s) {
            return s;
        }
        if t.elapsed() > Duration::from_secs(30) {
            // inner tmux state on forge (empty when no tmux runs there)
            eprintln!("forge tmux:\n{}", docker_sh("forge", "tmux list-windows -a -F '#{window_index} active=#{window_active} cmd=#{pane_current_command}' 2>/dev/null && for w in $(tmux list-windows -F '#{window_index}'); do echo \"== capture $w\"; tmux capture-pane -p -t inner:$w | grep -v '^$'; done"));
            panic!("timeout waiting for {what}; screen:\n{s}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Images the atlas daemon's emulator holds for `pane` (outermost terminal).
async fn daemon_images(hc: &HostConn, pane: PaneId) -> Vec<mmux_vt::ImagePlacement> {
    let s = hc.wait_client(T).await.unwrap().pane_snapshot(pane).await.unwrap();
    let mut t = mmux_vt::Terminal::new(s.size.cols, s.size.rows, 0).unwrap();
    t.feed(&s.bytes);
    t.images()
}

/// R9: herdr + tmux (and plain ssh as the baseline) over ssh in a docker
/// fixture pane: keys (prefix + typed command), mouse (SGR click reaches a
/// mouse-reporting program inside the mux), resize (inner `stty size`
/// follows pane.resize), Kitty graphics (query reply back to the program +
/// image placed in the outermost emulator), reattach (client reconnect; the
/// inner mux's own detach/attach for tmux).
#[test]
#[ignore = "matrix: e2e/matrix/run.sh"]
fn m_e2_nested_herdr_tmux_over_ssh_fidelity() {
    harness_ready();
    nested_fixture();
    let reg = registry();
    let has_herdr = !docker_sh("forge", "command -v herdr").trim().is_empty();
    check("e.herdr binary in the forge image", has_herdr, docker_sh("forge", "herdr --version 2>&1 | head -1").trim());
    for mux in ["plain", "tmux", "herdr"] {
        let inner = match mux {
            "plain" => "exec bash -l",
            // a login shell after tmux, so an inner detach leaves something to reattach from
            "tmux" => "tmux -f /tmp/inner-tmux.conf new -A -s inner; exec zsh -l",
            _ => "herdr",
        };
        let pane = rt().block_on(async {
            let hc = connect(&reg, "atlas").await;
            let s = session(&hc, &format!("r9-{mux}-{}", tag())).await;
            let argv = vec!["ssh".into(), "-tt".into(), "forge".into(), inner.into()];
            let (p, _ap) = hc.spawn(&spawn_params(s.id, PaneKind::Command, Some(argv), 120, 36)).await.unwrap();
            let id = p.id;
            let ready = match mux {
                "tmux" => wait_daemon(&hc, id, |s| s.contains("[inner] 0:"), "tmux up").await,
                "herdr" => wait_daemon(&hc, id, |s| s.contains("spaces"), "herdr UI").await,
                _ => wait_daemon(&hc, id, |s| s.contains("forge") || s.contains('$'), "shell").await,
            };
            println!("--- {mux} up\n{ready}\n---");
            if mux == "herdr" {
                // herdr opens its first pane with a shell after a moment
                tokio::time::sleep(Duration::from_secs(2)).await;
            }

            // keys: a typed command inside the inner shell, then the prefix
            write(&hc, id, b"echo KEYS-$((40+2))\r").await;
            wait_daemon(&hc, id, |s| s.contains("KEYS-42"), &format!("{mux}: typed command")).await;
            check(&format!("e.{mux} keys: typed command runs inside"), true, "KEYS-42 on screen");
            match mux {
                "tmux" => {
                    // Each prefix chord waits for tmux to have acted on the previous
                    // one: ⌃S p landing in the same read as ⌃S c is within tmux's
                    // assume-paste-time, so tmux forwards it to window 1 as typed
                    // text (^S = XOFF freezes that pane). See E2-flake-rca.txt.
                    write(&hc, id, b"\x13c").await;
                    let s = wait_daemon(&hc, id, |s| tmux_current_window(s) == Some(1) && s.contains("forge:~%") && !s.contains("KEYS-42"), "tmux new window via ⌃S c").await;
                    check("e.tmux keys: ⌃S prefix + c → window 1", true, s.lines().last().unwrap_or("").trim());
                    write(&hc, id, b"\x13p").await; // back to window 0
                    let s = wait_daemon(&hc, id, |s| tmux_current_window(s) == Some(0) && s.contains("KEYS-42"), "tmux previous window").await;
                    check("e.tmux keys: ⌃S prefix + p → back to window 0", true, s.lines().last().unwrap_or("").trim());
                }
                "herdr" => {
                    write(&hc, id, b"\x13").await;
                    let s = wait_daemon(&hc, id, |s| s.contains("PREFIX"), "herdr PREFIX after ⌃S").await;
                    check("e.herdr keys: ⌃S enters PREFIX mode", true, s.lines().rev().find(|l| l.contains("PREFIX")).unwrap_or("").trim());
                    write(&hc, id, b"\x1b").await;
                    wait_daemon(&hc, id, |s| !s.contains("PREFIX"), "herdr prefix cancelled").await;
                }
                _ => {}
            }

            // mouse: SGR click at (col 10, row 5) into a mouse-reporting program
            write(&hc, id, b"clear; python3 /tmp/fx.py mouse\r").await;
            let s = wait_daemon(&hc, id, |s| s.contains("MOUSE-READY"), &format!("{mux}: mouse probe ready")).await;
            // click on the probe's own text: inside the inner pane whatever the mux chrome
            let (row, line) = s.lines().enumerate().find(|(_, l)| l.contains("MOUSE-READY")).unwrap();
            let col = line[..line.find("MOUSE-READY").unwrap()].chars().count() + 3;
            let (x, y) = (col, row + 1);
            tokio::time::sleep(Duration::from_millis(300)).await;
            write(&hc, id, format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").as_bytes()).await;
            let s = wait_daemon(&hc, id, |s| s.contains("MOUSE-GOT") || s.contains("MOUSE-NONE"), &format!("{mux}: mouse result")).await;
            let got = s.lines().find(|l| l.contains("MOUSE-GOT") || l.contains("MOUSE-NONE")).unwrap_or("").trim().to_owned();
            check(&format!("e.{mux} mouse: click at outer ({x},{y}) reaches the program inside"), got.contains("MOUSE-GOT b=0"), &got);

            // resize: pane.resize → ssh → inner mux → inner shell
            hc.wait_client(T).await.unwrap().pane_resize(id, 100, 30).await.unwrap();
            tokio::time::sleep(Duration::from_millis(800)).await;
            // `.` terminates the value: the echoed command line ("SIZE=$(stty…") or a
            // partly drawn one ("SIZE=$", "SIZE=29x7") never parses (E2-flake-rca.txt)
            write(&hc, id, b"clear; echo SIZE=$(stty size | tr ' ' x).\r").await;
            let s = wait_daemon(&hc, id, |s| parse_stty_size(s).is_some(), &format!("{mux}: size")).await;
            let (rows, cols) = parse_stty_size(&s).unwrap();
            let ok = match mux {
                "plain" => (rows, cols) == (30, 100),
                "tmux" => (rows, cols) == (29, 100), // one status line
                _ => cols > 0 && cols < 100 && rows > 0 && rows <= 30, // herdr chrome (sidebar/tabs)
            };
            check(&format!("e.{mux} resize: inner tty follows 100x30"), ok, format!("inner stty size {rows}x{cols}"));

            // kitty graphics: query → reply back to the program; image → outermost emulator
            write(&hc, id, b"clear; python3 /tmp/fx.py kitty\r").await;
            let s = wait_daemon(&hc, id, |s| s.contains("KITTY-SENT"), &format!("{mux}: kitty probe")).await;
            let reply = s.lines().find(|l| l.contains("KITTY-REPLY") || l.contains("KITTY-NOREPLY")).unwrap_or("").trim().to_owned();
            tokio::time::sleep(Duration::from_millis(500)).await;
            let imgs = daemon_images(&hc, id).await;
            let placed = imgs.iter().any(|i| i.image_id == 42);
            match mux {
                "plain" | "tmux" => {
                    check(&format!("e.{mux} kitty: image reaches the outer emulator"), placed, format!("{} placement(s) {:?}", imgs.len(), imgs.iter().map(|i| i.image_id).collect::<Vec<_>>()));
                }
                // herdr re-emits images under its own ids
                _ => check(
                    "e.herdr kitty: image re-emitted into the outer emulator",
                    imgs.iter().any(|i| i.image_width == 1 && i.image_height == 1),
                    format!("{} placement(s), ids {:?} (probe id 42 {})", imgs.len(), imgs.iter().map(|i| i.image_id).collect::<Vec<_>>(), if placed { "kept" } else { "remapped" }),
                ),
            }
            check(&format!("e.{mux} kitty: query reply round-trips"), reply.contains("KITTY-REPLY OK"), &reply);

            // reattach: inner mux detach/attach (tmux), then the mmux client reconnects
            if mux == "tmux" {
                write(&hc, id, b"\x13d").await;
                wait_daemon(&hc, id, |s| s.contains("detached"), "tmux detached").await;
                write(&hc, id, b"exec tmux attach -t inner\r").await;
                wait_daemon(&hc, id, |s| s.contains("[inner] 0:"), "tmux reattached").await;
                check("e.tmux reattach (inner detach/attach)", true, "status line back");
            }
            hc.close();
            id
        });
        rt().block_on(async {
            let hc = connect(&reg, "atlas").await;
            let s = daemon_screen(&hc, pane).await;
            let alive = match mux {
                "tmux" => s.contains("[inner]"),
                "herdr" => s.contains("spaces") || s.contains("herdr"),
                _ => true,
            };
            check(&format!("e.{mux} reattach: new client sees the inner mux"), alive, s.lines().last().unwrap_or("").trim());
            write(&hc, pane, b"clear; echo AGAIN-$((3+4))\r").await;
            wait_daemon(&hc, pane, |s| s.contains("AGAIN-7"), &format!("{mux}: input after reattach")).await;
            check(&format!("e.{mux} reattach: input still reaches the inner shell"), true, "AGAIN-7");
            let _ = hc.call::<m::PaneKill>(&mmux_proto::methods::PaneKillParams { pane, signal: Some(9) }).await;
            hc.close();
        });
        docker_sh("forge", "tmux kill-server 2>/dev/null; herdr server stop >/dev/null 2>&1; true");
    }
}

/// K5 (daemon side): pane.program follows the foreground process group —
/// tmux / zellij / herdr started inside an atlas pane are reported by name;
/// over ssh the program is `ssh` (the app's title heuristic / `pane mark` covers that).
#[test]
#[ignore = "matrix: e2e/matrix/run.sh"]
fn m_e3_pane_program_detection() {
    harness_ready();
    nested_fixture();
    docker_sh("atlas", "mkdir -p ~/.config/herdr; printf 'onboarding = false\\n' > ~/.config/herdr/config.toml; tmux kill-server 2>/dev/null; true");
    let reg = registry();
    rt().block_on(async {
        let hc = connect(&reg, "atlas").await;
        let client = hc.wait_client(T).await.unwrap();
        client.subscribe(&["pane.*".into()]).await.unwrap();
        let mut evs = client.events();
        let s = session(&hc, &format!("k5-{}", tag())).await;
        let (p, _ap) = hc.spawn(&spawn_params(s.id, PaneKind::Shell, None, 120, 36)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        for (cmd, want, quit) in [
            ("tmux new -s k5\r", "tmux", "\x02d"),
            ("zellij -l compact\r", "zellij", ""),
            ("herdr\r", "herdr", ""),
            ("ssh -tt forge sleep 30\r", "ssh", "\x03"),
        ] {
            write(&hc, p.id, cmd.as_bytes()).await;
            let t = Instant::now();
            let mut seen = None;
            while t.elapsed() < Duration::from_secs(20) {
                match tokio::time::timeout(Duration::from_secs(1), evs.recv()).await {
                    Ok(Ok(ev)) if ev.topic == "pane.program" => {
                        if let Ok(pp) = mmux_proto::value::from_params::<mmux_proto::events::PaneProgram>(&ev.data) {
                            if pp.pane == p.id && pp.program.is_some() {
                                seen = pp.program;
                                if seen.as_deref() == Some(want) {
                                    break;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            check(&format!("K5 pane.program = {want}"), seen.as_deref() == Some(want), format!("{seen:?}"));
            if want == "herdr" {
                docker_sh("atlas", "herdr server stop >/dev/null 2>&1; pkill -u dev -x herdr; true");
            } else if want == "zellij" {
                docker_sh("atlas", "pkill -u dev zellij; true");
            } else {
                if want == "tmux" {
                    // pane.program flips when the tmux *client* takes the foreground,
                    // before the server has created session k5. Keys that land within
                    // tmux's assume-paste-time (1 ms) of the session's creation are
                    // treated as pasted and go to the inner shell, so ⌃B d would never
                    // detach. Wait for tmux's own status line first (E2-flake-rca.txt).
                    wait_daemon(&hc, p.id, |s| s.contains("[k5] 0:"), "tmux k5 status line").await;
                }
                write(&hc, p.id, quit.as_bytes()).await;
            }
            // back at the shell → program None
            let t = Instant::now();
            let mut back = false;
            while t.elapsed() < Duration::from_secs(15) && !back {
                if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_secs(1), evs.recv()).await {
                    if ev.topic == "pane.program" {
                        if let Ok(pp) = mmux_proto::value::from_params::<mmux_proto::events::PaneProgram>(&ev.data) {
                            back = pp.pane == p.id && pp.program.is_none();
                        }
                    }
                }
            }
            check(&format!("K5 {want} exit → program None"), back, "pane.program cleared");
            write(&hc, p.id, b"clear\r").await;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        docker_sh("atlas", "tmux kill-server 2>/dev/null; pkill -u dev zellij; true");
        hc.close();
    });
}

// ------------------------------------------------------------------ f

/// f: fresh machine (no mmuxd) → `mmux host test` installs and the daemon
/// starts; then a version bump (installed binary reports an older version)
/// takes the upgrade path. (e2e_1 / e2e_6 cover the same with more detail.)
/// R-SINGLE: the install is one file `~/.local/bin/mmux` + the `mmuxd` link; the
/// "older" install is the pre-R-SINGLE layout (stand-alone `mmuxd` file), and the
/// upgrade replaces it with the link while the daemon hands off in place.
#[test]
#[ignore = "matrix: e2e/matrix/run.sh"]
fn m_f_bootstrap_fresh_and_upgrade() {
    harness_ready();
    let h = "atlas";
    docker_sh(h, "pkill -u dev -x mmuxd; rm -rf ~/.local/bin/mmux ~/.local/bin/mmux.new ~/.local/bin/mmuxd ~/.local/bin/mmuxd.new ~/.local/state/mmux; true");
    check("f.fresh: no mmuxd", docker_sh(h, "ls ~/.local/bin/mmuxd ~/.local/bin/mmux 2>/dev/null").trim().is_empty(), "wiped");
    let dir = tempfile::tempdir().unwrap();
    let cfgp = dir.path().join("config.toml");
    std::fs::write(&cfgp, config_text("")).unwrap();
    let env = vec![("MMUX_CONFIG", cfgp.display().to_string())];
    let t0 = Instant::now();
    let (code, out, err) = run(&["host", "test", h], &env);
    metric("f.fresh_install_ms", t0.elapsed().as_millis());
    println!("{out}{err}");
    check("f.fresh install", code == 0 && out.contains("installed"), "host test exit 0, installed");
    let files = docker_sh(h, "cd ~/.local/bin && ls -A | tr '\\n' ' '; echo; readlink mmuxd");
    check("f.single binary: ~/.local/bin = mmux + mmuxd -> mmux", files.trim() == "mmux mmuxd \nmmux", files.trim().replace('\n', " | "));
    let (code, _, err) = run(&["new", h, "-s", &format!("boot-{}", tag()), "-d"], &env);
    check("f.daemon started", code == 0 && !docker_sh(h, "pgrep -x mmuxd").trim().is_empty(), format!("pane created; {err}"));
    let old_pid = docker_sh(h, "pgrep -o -x mmuxd").trim().to_owned();
    docker_sh(h, "cd ~/.local/bin && cp mmux mmux.real && rm -f mmuxd && printf '#!/bin/sh\\n[ \"$1\" = --version ] && { echo mmuxd 0.0.1; exit 0; }\\nexec ~/.local/bin/mmux.real daemon \"$@\"\\n' > mmuxd && chmod 755 mmuxd");
    let t0 = Instant::now();
    let (code, out, err) = run(&["host", "test", h], &env);
    metric("f.upgrade_ms", t0.elapsed().as_millis());
    println!("{out}{err}");
    let new_pid = docker_sh(h, "pgrep -o -x mmuxd").trim().to_owned();
    check("f.version bump → upgrade", code == 0 && out.contains("installed") && out.contains("older"), "reinstalled");
    // H1: the upgrade re-execs in place (same pid) onto the new binary
    let exe = docker_sh(h, &format!("readlink /proc/{new_pid}/exe")).trim().to_owned();
    check("f.daemon re-exec'd onto the new binary", !new_pid.is_empty() && new_pid == old_pid && !exe.ends_with("(deleted)"), format!("pid {old_pid} -> {new_pid}, exe {exe}"));
    check("f.installed version", docker_sh(h, "~/.local/bin/mmuxd --version").trim() == format!("mmuxd {}", mmux_core::VERSION), "current");
    check("f.daemon runs from the single binary", exe.ends_with("/.local/bin/mmux"), &exe);
    check("f.stand-alone mmuxd replaced by the link", docker_sh(h, "readlink ~/.local/bin/mmuxd").trim() == "mmux", "readlink mmuxd = mmux");
    docker_sh(h, "rm -f ~/.local/bin/mmux.real");
}

// ------------------------------------------------------------------ g

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

/// One flood's result. `covered` = pane output offsets passed (DATA +
/// offsets skipped by a resync snapshot), `got` = DATA bytes received.
struct Flood {
    got: u64,
    covered: u64,
    resets: u32,
    /// DATA whose seq didn't continue the previous DATA/resync point (silent loss)
    gaps: u32,
    secs: f64,
}

/// Spawn `script` on a 200x50 pane and read until `expect` output bytes were
/// covered (or close / 30 s of silence); time from first to last byte.
async fn flood(hc: &HostConn, s: &mmux_proto::model::Session, script: &str, expect: u64) -> Flood {
    let (_f, mut ap) = hc.spawn(&spawn_params(s.id, PaneKind::Command, sh(script), 200, 50)).await.unwrap();
    // Offsets count from where the attach starts (0 for a fresh spawn), not from the
    // first DATA: if the client lags before its first DATA, the first thing it gets
    // is a resync whose snapshot covers [start, snap.seq) (E2-flake-rca.txt, case g).
    let start = ap.next_seq().unwrap_or(0);
    let (mut got, mut end, mut resets, mut gaps, mut t0, mut last) = (0u64, start, 0u32, 0u32, None, Instant::now());
    while let Ok(Some(o)) = tokio::time::timeout(Duration::from_secs(30), ap.recv()).await {
        match o {
            PaneOutput::Data { seq, bytes } => {
                t0.get_or_insert_with(Instant::now);
                if seq != end {
                    gaps += 1;
                }
                got += bytes.len() as u64;
                end = seq + bytes.len() as u64;
                last = Instant::now();
            }
            PaneOutput::Reset(snap) => {
                t0.get_or_insert_with(Instant::now);
                resets += 1;
                end = end.max(snap.seq);
            }
            PaneOutput::Closed(_) => break,
            _ => {}
        }
        if end - start >= expect {
            break;
        }
    }
    Flood { got, covered: end - start, resets, gaps, secs: t0.map(|t| (last - t).as_secs_f64()).unwrap_or(f64::NAN) }
}

/// Raw ssh baseline from this Mac to atlas: MiB/s of `cmd`'s stdout, with
/// (`-tt`: through a remote pty, like a pane) or without a pty.
fn ssh_baseline(cmd: &str, tty: bool) -> f64 {
    use std::io::Read;
    let cfg = state().join("ssh_config");
    let mut c = Command::new("ssh");
    c.arg("-F").arg(&cfg);
    if tty {
        c.arg("-tt");
    }
    let mut ch = c.arg("atlas").arg(cmd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut out = ch.stdout.take().unwrap();
    let (mut n, mut buf, t) = (0u64, vec![0u8; 1 << 20], Instant::now());
    loop {
        match out.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k as u64,
        }
    }
    let el = t.elapsed().as_secs_f64();
    let _ = ch.kill();
    let _ = ch.wait();
    n as f64 / 1_048_576.0 / el
}

/// g (H3 + W10) on atlas through ssh to this client, release build:
/// 1. `yes | head -c 139810134` (200 MiB once the tty adds \r; busybox head has no M suffix), with keystroke echo latency
///    (p50/p99) on a second pane of the same connection while it runs (and idle, for reference). Bound by the
///    remote pty (busybox head writes small chunks; the line discipline caps it at ~4 MiB/s even for `ssh -tt`).
/// 2. bulk: 200 MiB of 100-column lines written in 64 KiB blocks (`dd bs=65536`), the shape where the pty is
///    not the limit: measures mmux itself.
///
/// Each is compared with the same command over plain `ssh -tt atlas` (W10 target: bulk ≥ 50 % of it).
#[test]
#[ignore = "matrix: e2e/matrix/run.sh"]
fn m_g_perf_throughput_and_echo_latency() {
    harness_ready();
    // 2/3 of 200 MiB of "y\n" (whole lines) = 200 MiB of "y\r\n" on the tty: the pane ends with the
    // measurement instead of flooding on into the bulk phase (W10: a leftover `yes` cost bulk 5x)
    const YES: &str = "yes | head -c 139810134";
    const BULK: &str = "yes $(printf %0100d 0) | head -c 209715200 | dd bs=65536 2>/dev/null";
    let reg = registry();
    rt().block_on(async {
        let hc = connect(&reg, "atlas").await;
        let s = session(&hc, &format!("perf-{}", tag())).await;
        // echo pane: raw cat (no line buffering) echoes each byte
        let (_e, mut echo) = hc.spawn(&spawn_params(s.id, PaneKind::Command, sh("stty raw -echo; exec cat"), 80, 24)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        async fn probe(echo: &mut mmux_core::conn::AttachedPane, n: usize) -> Vec<f64> {
            let mut lat = Vec::new();
            for i in 0..n {
                let c = b'a' + (i % 26) as u8;
                let t = Instant::now();
                echo.input(&[c]).await.unwrap();
                loop {
                    match tokio::time::timeout(Duration::from_secs(10), echo.recv()).await {
                        Ok(Some(PaneOutput::Data { bytes, .. })) if bytes.contains(&c) => break,
                        Ok(Some(_)) => {}
                        _ => panic!("echo timeout"),
                    }
                }
                lat.push(t.elapsed().as_secs_f64() * 1000.0);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            lat
        }
        let mut idle = probe(&mut echo, 50).await;
        // 1. yes: "y\n" becomes "y\r\n" on the tty (1.5x bytes)
        let total: u64 = 200 * 1024 * 1024;
        let hc2 = hc.clone();
        let s2 = s.clone();
        let reader = tokio::spawn(async move { flood(&hc2, &s2, &format!("sleep 0.3; {YES}; sleep 2"), total).await });
        tokio::time::sleep(Duration::from_millis(800)).await;
        let mut loaded = probe(&mut echo, 100).await;
        let y = reader.await.unwrap();
        let (got, el) = (y.got, y.secs);
        let mbps = y.covered as f64 / 1_048_576.0 / el;
        metric("g.resets", y.resets);
        metric("g.bytes_received", got);
        metric("g.elapsed_s", format!("{el:.2}"));
        metric("g.throughput_MiB_s", format!("{mbps:.1}"));
        metric("g.echo_idle_p50_ms", format!("{:.2}", pct(&mut idle, 0.5)));
        metric("g.echo_idle_p99_ms", format!("{:.2}", pct(&mut idle, 0.99)));
        metric("g.echo_loaded_p50_ms", format!("{:.2}", pct(&mut loaded, 0.5)));
        metric("g.echo_loaded_p99_ms", format!("{:.2}", pct(&mut loaded, 0.99)));
        metric("g.profile", if cfg!(debug_assertions) { "debug" } else { "release" });
        check("g.200M delivered", got >= total, format!("{got} bytes in {el:.1}s"));
        check("g.200M contiguous (no DATA gap)", y.gaps == 0, format!("{} gaps, {} resets", y.gaps, y.resets));
        // 2. bulk: 100-col lines (+1 byte/line for onlcr)
        let bulk_expect = total + total / 101;
        let f = flood(&hc, &s, &format!("sleep 0.3; {BULK}; sleep 2"), bulk_expect).await;
        // a client slower than the pty is resynced (§5), so count offsets, not only DATA bytes
        let bulk = f.covered as f64 / 1_048_576.0 / f.secs;
        metric("g.bulk_bytes_received", f.got);
        metric("g.bulk_bytes_skipped_by_resync", f.covered - f.got);
        metric("g.bulk_resets", f.resets);
        metric("g.bulk_elapsed_s", format!("{:.2}", f.secs));
        metric("g.bulk_throughput_MiB_s", format!("{bulk:.1}"));
        metric("g.bulk_data_MiB_s", format!("{:.1}", f.got as f64 / 1_048_576.0 / f.secs));
        check("g.bulk 200M covered", f.covered >= bulk_expect, format!("{} of {bulk_expect} bytes in {:.1}s, {} resets", f.covered, f.secs, f.resets));
        check("g.bulk contiguous (every DATA continues the last DATA/resync)", f.gaps == 0, format!("{} gaps, {} resets", f.gaps, f.resets));
        let _ = hc.call::<m::SessionKill>(&mmux_proto::methods::SessionRef { session: s.id }).await;
        hc.close();
        // baselines: same commands over plain ssh (yes: 32 MiB slice, rate only)
        let yes_tt = ssh_baseline("stty cols 200 rows 50; yes | head -c 33554432", true);
        let bulk_tt = ssh_baseline(BULK, true);
        let bulk_raw = ssh_baseline(BULK, false);
        metric("g.baseline.yes_ssh_tt_MiB_s", format!("{yes_tt:.1}"));
        metric("g.baseline.bulk_ssh_tt_MiB_s", format!("{bulk_tt:.1}"));
        metric("g.baseline.bulk_ssh_nopty_MiB_s", format!("{bulk_raw:.1}"));
        metric("g.yes_pct_of_ssh_tt", format!("{:.0}", 100.0 * mbps / yes_tt));
        metric("g.bulk_pct_of_ssh_tt", format!("{:.0}", 100.0 * bulk / bulk_tt));
        metric("g.bulk_pct_of_ssh_nopty", format!("{:.0}", 100.0 * bulk / bulk_raw));
    });
}

async fn write(hc: &HostConn, pane: PaneId, b: &[u8]) { hc.call::<m::PaneWrite>(&PaneWriteParams { pane, bytes: b.to_vec() }).await.unwrap(); }

#[test]
fn tmux_current_window_ignores_the_status_clock() {
    let st = |l: &str| format!("forge:~%\n\n{l}");
    assert_eq!(tmux_current_window(&st("[inner] 0:zsh*                      \"forge\" 21:59 30-Nov-26")), Some(0));
    assert_eq!(tmux_current_window(&st("[inner] 0:zsh- 1:zsh*               \"forge\" 21:59 30-Nov-26")), Some(1));
    assert_eq!(tmux_current_window(&st("[inner] 0:tmux* 1:zsh-              \"forge\" 11:01 30-Nov-26")), Some(0));
    assert_eq!(tmux_current_window(&st("[inner] 0:python3* 1:zsh-           21:00")), Some(0));
    assert_eq!(tmux_current_window("forge:~% echo 21:00*"), None);
}

#[test]
fn parse_stty_size_needs_the_whole_value() {
    // partial redraws the old `contains("SIZE=") && len > 6 && !contains("$(")` accepted (→ 0x0)
    assert_eq!(parse_stty_size("│forge% clear; echo SIZE=$"), None);
    assert_eq!(parse_stty_size("forge:~% clear; echo SIZE="), None);
    assert_eq!(parse_stty_size("forge:~% clear; echo SIZE=$(stty size | tr ' ' x)."), None);
    assert_eq!(parse_stty_size("│SIZE=29x7"), None);
    assert_eq!(parse_stty_size("│SIZE=29x73."), Some((29, 73)));
    assert_eq!(parse_stty_size("x\nSIZE=30x100.\nforge:~$"), Some((30, 100)));
}
