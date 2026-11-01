//! Docker multi-host e2e (R2 R3 R4 R6 R7 R8 L1). Ignored by default; run
//! `scripts/e2e-run.sh` (brings the harness up, stages mmuxd with
//! scripts/dist.sh, then `cargo test -p mmux-cli --test e2e -- --ignored --test-threads=1`).
//!
//! Hosts (docs/proof/E2E-harness.txt): atlas, forge (plain ssh via
//! e2e/.state/ssh_config), prod-box (only via e2e/bin/corp-ssh: VPN + OTP + bastion).

mod support;

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_core::{
    conn::{Backoff, ConnState, ConnectOpts, HostConn, PaneOutput},
    connector::{config::Config, ui::ScriptedUi, Registry, Ui},
};
use mmux_proto::{
    methods::{m, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
};
use support::{run, Pty};

const T: Duration = Duration::from_secs(30);

fn root() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap() }
fn state() -> PathBuf { root().join("e2e/.state") }
fn ebin() -> PathBuf { root().join("e2e/bin") }
fn otp() -> String { std::fs::read_to_string(state().join("otp")).unwrap().trim().to_owned() }

fn harness_ready() {
    assert!(state().join("ssh_config").exists(), "docker harness not up: run scripts/e2e-up.sh (or scripts/e2e-run.sh)");
    // corp tools on PATH for connector commands and the script connector
    let path = std::env::var("PATH").unwrap_or_default();
    if !path.split(':').any(|p| Path::new(p) == ebin()) {
        std::env::set_var("PATH", format!("{}:{path}", ebin().display()));
    }
}

fn config_text() -> String {
    let cfg = state().join("ssh_config");
    let st = state();
    let mfa = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/corp-mfa");
    let b = ebin();
    format!(
        r#"
[hosts.atlas]
ssh_args = ["-F", "{cfg}", "-o", "ServerAliveInterval=1", "-o", "ServerAliveCountMax=2"]
[hosts.forge]
ssh_args = ["-F", "{cfg}"]

[hosts.prod-box]                      # script connector: OTP via fd 4/5 prompt
connect = "corp-mfa"
target  = "prod-box"
[connectors.corp-mfa]
kind = "script"
path = "{mfa}"
reauth_on = ["exit:255 && stderr~=(?i)token expired|VPN is not connected"]

[hosts.prod-box-cmd]                  # command connector: before steps + reauth_on
connect = "corp"
target  = "prod-box"
[connectors.corp]
kind = "command"
before = [
  {{ run = "{b}/corp-vpn status >/dev/null 2>&1 || {b}/corp-vpn up", name = "corp VPN" }},
  {{ run = "rm -f {st}/token-expired", name = "corp re-login (clears expired token)" }},
]
stream = "CORP_OTP=$(cat {st}/otp) {b}/corp-ssh --bastion bastion.corp {{target}} -- {{remote_mmuxd}} bridge"
exec   = "CORP_OTP=$(cat {st}/otp) {b}/corp-ssh --bastion bastion.corp {{target}} -- {{cmd}}"
upload = "CORP_OTP=$(cat {st}/otp) {b}/corp-scp {{src}} {{target}}:{{dst}}"
reauth_on = ["exit:255 && stderr~=(?i)token expired|VPN is not connected"]
session_ttl = "10h"
"#,
        cfg = cfg.display(),
        mfa = mfa.display(),
        st = st.display(),
        b = b.display(),
    )
}

/// Config file for CLI runs (MMUX_CONFIG).
fn cli_env(dir: &Path) -> Vec<(&'static str, String)> {
    let p = dir.join("config.toml");
    std::fs::write(&p, config_text()).unwrap();
    let path = format!("{}:{}", ebin().display(), std::env::var("PATH").unwrap_or_default());
    vec![("MMUX_CONFIG", p.display().to_string()), ("PATH", path)]
}

fn registry() -> Registry { Registry::new(Config::parse(&config_text()).unwrap()) }

fn docker_sh(host: &str, script: &str) -> String {
    let out = Command::new("docker").args(["exec", "-u", "dev", &format!("mmux-e2e-{host}"), "sh", "-c", script]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Remove mmuxd (binary, socket, running daemon) from a test machine.
fn wipe_daemon(host: &str) {
    docker_sh(host, "pkill -u dev -x mmuxd; pkill -u dev -f '^[^ ]*mmux daemon'; rm -rf ~/.local/bin/mmux ~/.local/bin/mmux.new ~/.local/bin/mmuxd ~/.local/bin/mmuxd.new ~/.local/bin/.mmuxd.link ~/.local/state/mmux \"${XDG_RUNTIME_DIR:-/nonexistent}/mmux\"; true");
}

fn tag() -> String { format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() & 0xffffff) }

fn opts() -> ConnectOpts {
    ConnectOpts { client_name: "mmux-e2e".into(), backoff: Backoff::new(Duration::from_millis(250), Duration::from_secs(2)), ..Default::default() }
}

fn rt() -> tokio::runtime::Runtime { tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap() }

// ------------------------------------------------------------------ tests

/// R3 + R8: bootstrap atlas and forge from scratch with `mmux host test`.
#[test]
#[ignore = "needs docker harness: scripts/e2e-run.sh"]
fn e2e_1_bootstrap_atlas_forge_from_scratch() {
    harness_ready();
    let dir = tempfile::tempdir().unwrap();
    let env = cli_env(dir.path());
    for h in ["atlas", "forge"] {
        wipe_daemon(h);
        assert_eq!(docker_sh(h, "ls ~/.local/bin/mmuxd 2>&1 >/dev/null | wc -l").trim(), "1", "{h}: mmuxd still present");
        let (code, out, err) = run(&["host", "test", h], &env);
        println!("--- mmux host test {h}\n{out}{err}");
        assert_eq!(code, 0, "host test {h} failed:\n{out}\n{err}");
        assert!(out.contains("mmuxd missing"), "{out}");
        assert!(out.contains("installed aarch64-unknown-linux-musl") || out.contains("installed x86_64-unknown-linux-musl"), "{out}");
        assert!(out.contains("hint: no user service manager"), "alpine has no systemd: expect on-demand fallback\n{out}");
        assert!(out.contains("welcome: proto 1"), "{out}");
        // installed binary matches the dist sha256, and a second run is a no-op
        let sha = docker_sh(h, "sha256sum ~/.local/bin/mmux | cut -d' ' -f1");
        assert!(out.contains(sha.trim()), "sha256 {sha} not reported:\n{out}");
        let (code, out2, _) = run(&["host", "test", h], &env);
        assert_eq!(code, 0);
        assert!(out2.contains("up to date"), "{out2}");
        let (code, ls, err) = run(&["ls", h], &env);
        assert_eq!(code, 0, "{err}");
        println!("{ls}");
    }
}

/// L1: `mmux new atlas` on a pty, `echo hello`, detach, reattach shows it.
#[test]
#[ignore = "needs docker harness: scripts/e2e-run.sh"]
fn e2e_2_new_attach_echo_detach_reattach() {
    harness_ready();
    let dir = tempfile::tempdir().unwrap();
    let env = cli_env(dir.path());
    let t = tag();
    let name = format!("e2e-{t}");
    let mut p = Pty::spawn(&["new", "atlas", "-s", &name], &env);
    p.wait_for("[mmux: atlas:", 0, T).unwrap();
    std::thread::sleep(Duration::from_millis(800)); // shell prompt
    let mark = p.len();
    p.write(format!("echo hello-{t}\r").as_bytes());
    // typed command echo + its output
    p.wait_count(&format!("hello-{t}\r\n"), 2, mark, T).unwrap();
    p.write(b"\x1cd");
    assert_eq!(p.wait_exit(T).unwrap(), 0);
    assert!(p.text().contains("[mmux: detached from atlas:"), "{}", p.text());

    let (code, ls, _) = run(&["ls", "atlas"], &env);
    assert_eq!(code, 0);
    assert!(ls.contains(&name), "{ls}");

    let mut p = Pty::spawn(&["attach", &format!("atlas:{name}")], &env);
    p.wait_for(&format!("hello-{t}"), 0, T).unwrap();
    let mark = p.len();
    p.write(format!("echo again-{t}\r").as_bytes());
    p.wait_count(&format!("again-{t}\r\n"), 2, mark, T).unwrap();
    p.write(b"\x1cd");
    assert_eq!(p.wait_exit(T).unwrap(), 0);
    // send works too
    let (code, _, err) = run(&["send", &format!("atlas:{name}"), "exit", "--enter"], &env);
    assert_eq!(code, 0, "{err}");
}

/// R7 script connector: prod-box via corp-mfa (VPN in prepare, OTP prompt
/// over fd 4/5 answered by a test responder), bootstrapped through it.
#[test]
#[ignore = "needs docker harness: scripts/e2e-run.sh"]
fn e2e_3_prod_box_script_connector_otp() {
    harness_ready();
    let _ = Command::new(ebin().join("corp-vpn")).arg("down").status();
    wipe_daemon("prod-box");
    let reg = registry();
    let h = reg.host("prod-box");
    let c = reg.connector_for(&h).unwrap();
    let sui = Arc::new(ScriptedUi::new([("otp".to_owned(), otp())]));
    let ui: Ui = sui.clone();
    rt().block_on(async {
        let hc = HostConn::connect("prod-box", c, ui, opts()).await.unwrap_or_else(|f| panic!("{f}\n{:#?}", sui.events()));
        let ev = sui.events();
        println!("{ev:#?}");
        assert!(ev.iter().any(|e| e == "step Checking VPN Ok"), "{ev:?}");
        assert!(ev.iter().any(|e| e == "prompt otp secret=true Okta verification code"), "{ev:?}");
        assert!(ev.iter().any(|e| e.contains("Installing mmuxd") && e.ends_with("Ok")), "bootstrap via script connector: {ev:?}");
        let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: format!("corp-{}", tag()), worktree: None, cwd: None }).await.unwrap();
        let (_p, mut ap) = hc
            .spawn(&PaneSpawnParams {
                session: s.id,
                kind: PaneKind::Command,
                argv: Some(vec!["sh".into(), "-c".into(), "echo on-$(hostname)".into()]),
                cwd: None,
                env: None,
                size: Size { cols: 80, rows: 24 },
                private: false,
            })
            .await
            .unwrap();
        let mut out = String::new();
        while let Ok(Some(o)) = tokio::time::timeout(T, ap.recv()).await {
            match o {
                PaneOutput::Data { bytes, .. } => out.push_str(&String::from_utf8_lossy(&bytes)),
                PaneOutput::Closed(_) => break,
                _ => {}
            }
        }
        assert!(out.contains("on-prod-box"), "{out:?}");
        hc.close();
    });

    // Same host from the CLI: the OTP prompt appears on the terminal.
    let dir = tempfile::tempdir().unwrap();
    let mut p = Pty::spawn(&["ls", "prod-box"], &cli_env(dir.path()));
    // one prompt per connector process (probe exec + stream)
    let mut answered = 0;
    let t0 = Instant::now();
    while p.child.try_wait().unwrap().is_none() && t0.elapsed() < T {
        if p.text().matches("Okta verification code: ").count() > answered {
            p.write(format!("{}\n", otp()).as_bytes());
            answered += 1;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(answered >= 1, "no OTP prompt on the terminal:\n{}", p.text());
    assert_eq!(p.wait_exit(T).unwrap(), 0, "{}", p.text());
    assert!(p.text().contains("prod-box  corp-"), "{}", p.text());
    assert!(!p.text().contains(&otp()), "secret OTP must not be echoed");
}

/// R7 command connector + R4 Reauth: token expires mid-session → corp-ssh
/// exits 255 "token expired" → Reauth → before steps re-run → resumed.
#[test]
#[ignore = "needs docker harness: scripts/e2e-run.sh"]
fn e2e_4_command_connector_token_expired_reauth() {
    harness_ready();
    let _ = Command::new(ebin().join("corp-vpn")).arg("down").status();
    let reg = registry();
    let h = reg.host("prod-box-cmd");
    let c = reg.connector_for(&h).unwrap();
    let sui = Arc::new(ScriptedUi::default());
    let ui: Ui = sui.clone();
    rt().block_on(async {
        let hc = HostConn::connect("prod-box-cmd", c, ui, opts()).await.unwrap_or_else(|f| panic!("{f}\n{:#?}", sui.events()));
        assert!(sui.events().iter().any(|e| e == "step corp VPN Ok"), "{:?}", sui.events());
        let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: format!("reauth-{}", tag()), worktree: None, cwd: None }).await.unwrap();
        let (_p, mut ap) = hc
            .spawn(&PaneSpawnParams {
                session: s.id,
                kind: PaneKind::Command,
                argv: Some(vec!["sh".into(), "-c".into(), "i=0; while [ $i -lt 60 ]; do i=$((i+1)); echo tick-$i; sleep 0.1; done".into()]),
                cwd: None,
                env: None,
                size: Size { cols: 80, rows: 24 },
                private: false,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        std::fs::write(state().join("token-expired"), "").unwrap();
        docker_sh("prod-box", "pkill -u dev -f '[m]muxd bridge'; true"); // drop the live stream
        let mut out = String::new();
        let (mut reconnecting, mut resumed) = (false, false);
        while let Ok(Some(o)) = tokio::time::timeout(T, ap.recv()).await {
            match o {
                PaneOutput::Data { bytes, .. } => out.push_str(&String::from_utf8_lossy(&bytes)),
                PaneOutput::Reconnecting(_) => reconnecting = true,
                PaneOutput::Reconnected { resumed: r } => resumed = r,
                PaneOutput::Closed(_) => break,
                other => panic!("{other:?}"),
            }
        }
        let stats = hc.stats();
        println!("{stats:?}\n{:#?}", sui.events());
        assert!(reconnecting && resumed, "reconnecting={reconnecting} resumed={resumed}");
        assert!(stats.reauths >= 1, "expected a Reauth: {stats:?}");
        assert!(!state().join("token-expired").exists(), "prepare re-ran and cleared the token");
        let ticks: Vec<&str> = out.lines().map(|l| l.trim_end_matches('\r')).filter(|l| l.starts_with("tick-")).collect();
        assert_eq!(ticks, (1..=60).map(|i| format!("tick-{i}")).collect::<Vec<_>>(), "lost/duplicated output");
        hc.close();
    });
    let _ = Command::new(ebin().join("corp-vpn")).arg("down").status();
}

/// R4: scripts/e2e-netcut.sh atlas down/up during output → resume with no
/// lost bytes (seq contiguous, every line exactly once).
#[test]
#[ignore = "needs docker harness: scripts/e2e-run.sh"]
fn e2e_5_netcut_resume_no_lost_bytes() {
    harness_ready();
    let reg = registry();
    let h = reg.host("atlas");
    let c = reg.connector_for(&h).unwrap();
    let sui = Arc::new(ScriptedUi::default());
    let ui: Ui = sui.clone();
    let netcut = |dir: &str| {
        let st = Command::new(root().join("scripts/e2e-netcut.sh")).args(["atlas", dir]).status().unwrap();
        assert!(st.success());
    };
    rt().block_on(async {
        let hc = HostConn::connect("atlas", c, ui, opts()).await.unwrap();
        let mut st = hc.state();
        let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: format!("netcut-{}", tag()), worktree: None, cwd: None }).await.unwrap();
        let n = 400;
        let (_p, mut ap) = hc
            .spawn(&PaneSpawnParams {
                session: s.id,
                kind: PaneKind::Command,
                argv: Some(vec!["sh".into(), "-c".into(), format!("i=0; while [ $i -lt {n} ]; do i=$((i+1)); echo line-$i; sleep 0.02; done; sleep 1")]),
                cwd: None,
                env: None,
                size: Size { cols: 80, rows: 24 },
                private: false,
            })
            .await
            .unwrap();
        let collector = tokio::spawn(async move {
            let (mut out, mut next, mut events) = (Vec::new(), None::<u64>, Vec::new());
            while let Ok(Some(o)) = tokio::time::timeout(Duration::from_secs(60), ap.recv()).await {
                match o {
                    PaneOutput::Data { seq, bytes } => {
                        if let Some(n) = next {
                            assert_eq!(seq, n, "seq gap/overlap");
                        }
                        next = Some(seq + bytes.len() as u64);
                        out.extend_from_slice(&bytes);
                    }
                    PaneOutput::Closed(_) => break,
                    other => events.push(format!("{other:?}")),
                }
            }
            (out, events)
        });
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let t0 = Instant::now();
        netcut("down");
        // wait until the client notices (ServerAliveInterval=1, CountMax=2)
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if matches!(*st.borrow_and_update(), ConnState::Reconnecting { .. }) {
                    break;
                }
                st.changed().await.unwrap();
            }
        })
        .await
        .expect("drop not detected");
        println!("drop detected after {:?}", t0.elapsed());
        tokio::time::sleep(Duration::from_secs(2)).await;
        netcut("up");
        let (out, events) = collector.await.unwrap();
        println!("events: {events:?}\nstats: {:?}", hc.stats());
        assert!(events.iter().any(|e| e.starts_with("Reconnecting")), "{events:?}");
        assert!(events.iter().any(|e| e == "Reconnected { resumed: true }"), "{events:?}");
        let text = String::from_utf8_lossy(&out);
        let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();
        assert_eq!(lines, (1..=n).map(|i| format!("line-{i}")).collect::<Vec<_>>(), "output differs");
        hc.close();
    });
}

/// F4 (client half) against the real mmuxd: an older install with a daemon
/// running → bootstrap installs the dist binary, runs `mmuxd upgrade` (which
/// restarts the running daemon), and the new daemon's version is verified.
#[test]
#[ignore = "needs docker harness: scripts/e2e-run.sh"]
fn e2e_6_upgrade_restarts_running_daemon() {
    harness_ready();
    let h = "forge";
    let reg = registry();
    let host = reg.host(h);
    rt().block_on(async {
        // a running, current daemon
        let hc = HostConn::connect(h, reg.connector_for(&host).unwrap(), Arc::new(ScriptedUi::default()), opts()).await.unwrap();
        hc.call::<m::SessionCreate>(&SessionCreateParams { name: format!("up-{}", tag()), worktree: None, cwd: None }).await.unwrap();
        hc.close();
    });
    let old_pid = docker_sh(h, "pgrep -o -x mmuxd").trim().to_owned();
    assert!(!old_pid.is_empty(), "no daemon running");
    // make the install look older, in the pre-R-SINGLE layout: `mmuxd` a stand-alone file
    // (a wrapper reporting 0.0.1 that still runs the real daemon code)
    docker_sh(
        h,
        "cd ~/.local/bin && cp mmux mmux.real && rm -f mmuxd && printf '#!/bin/sh\\n[ \"$1\" = --version ] && { echo mmuxd 0.0.1; exit 0; }\\nexec ~/.local/bin/mmux.real daemon \"$@\"\\n' > mmuxd && chmod 755 mmuxd",
    );
    assert_eq!(docker_sh(h, "~/.local/bin/mmuxd --version").trim(), "mmuxd 0.0.1");
    let sui = Arc::new(ScriptedUi::default());
    let ui: Ui = sui.clone();
    rt().block_on(async {
        let hc = HostConn::connect(h, reg.connector_for(&host).unwrap(), ui, opts()).await.unwrap_or_else(|f| panic!("{f}\n{:#?}", sui.events()));
        let ev = sui.events();
        assert!(ev.iter().any(|e| e.contains("Installing mmuxd") && e.ends_with("Ok")), "{ev:#?}");
        let info = hc.call::<m::HostInfo>(&mmux_proto::methods::Empty {}).await.unwrap();
        assert_eq!(info.daemon_version, mmux_core::VERSION);
        hc.close();
    });
    // H1: `mmuxd upgrade` re-execs the daemon in place: same pid, new image
    let new_pid = docker_sh(h, "pgrep -o -x mmuxd").trim().to_owned();
    assert_eq!(new_pid, old_pid, "handoff keeps the daemon pid");
    let exe = docker_sh(h, &format!("readlink /proc/{new_pid}/exe")).trim().to_owned();
    assert!(exe.ends_with("/.local/bin/mmux"), "running the newly installed single binary: {exe}");
    assert_eq!(docker_sh(h, "~/.local/bin/mmuxd --version").trim(), format!("mmuxd {}", mmux_core::VERSION));
    // R-SINGLE: the old stand-alone `mmuxd` became the link
    assert_eq!(docker_sh(h, "readlink ~/.local/bin/mmuxd").trim(), "mmux");
    docker_sh(h, "rm -f ~/.local/bin/mmux.real");
}

// ------------------------------------------------------------------ R-SINGLE / remote view

/// Python stdlib dev server for atlas:5173 (static files + websocket echo at /ws), bound
/// to 127.0.0.1 only: the client can reach it only through the PORTFWD forwarder.
const DEV_SERVER: &str = include_str!("../../../e2e/remote-view/dev.py");

fn ws_echo(port: u16, msg: &str) -> String {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(T)).unwrap();
    write!(s, "GET /ws HTTP/1.1\r\nHost: localhost:5173\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n").unwrap();
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut b).unwrap();
        head.push(b[0]);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    assert!(head.starts_with("HTTP/1.1 101") && head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{head}");
    let mask = [1u8, 2, 3, 4];
    let mut f = vec![0x81, 0x80 | msg.len() as u8];
    f.extend(mask);
    f.extend(msg.bytes().enumerate().map(|(i, c)| c ^ mask[i % 4]));
    s.write_all(&f).unwrap();
    let mut h = [0u8; 2];
    s.read_exact(&mut h).unwrap();
    let mut d = vec![0u8; (h[1] & 127) as usize];
    s.read_exact(&mut d).unwrap();
    String::from_utf8(d).unwrap()
}

fn http_get(port: u16, path: &str) -> (String, Vec<u8>) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(T)).unwrap();
    write!(s, "GET {path} HTTP/1.0\r\nHost: localhost:5173\r\n\r\n").unwrap();
    let mut all = Vec::new();
    s.read_to_end(&mut all).unwrap();
    let i = all.windows(4).position(|w| w == b"\r\n\r\n").expect("http head");
    (String::from_utf8_lossy(&all[..i]).into_owned(), all[i + 4..].to_vec())
}

/// R-SINGLE + R-BOOT on a fresh atlas: bootstrap shows `Installing mmuxd <v> on atlas… <MB>`
/// then `Starting…`, and leaves exactly `~/.local/bin/mmux` + the `mmuxd` link; the
/// daemon runs from the single binary under the `mmuxd` name; `mmux ls` works there.
#[test]
#[ignore = "needs docker harness: scripts/e2e-run.sh"]
fn e2e_9_single_binary_fresh_bootstrap() {
    harness_ready();
    let h = "atlas";
    wipe_daemon(h);
    assert_eq!(docker_sh(h, "ls -A ~/.local/bin | wc -l").trim(), "0", "fresh");
    let reg = registry();
    let host = reg.host(h);
    let sui = Arc::new(ScriptedUi::default());
    let ui: Ui = sui.clone();
    rt().block_on(async {
        let hc = HostConn::connect(h, reg.connector_for(&host).unwrap(), ui, opts()).await.unwrap_or_else(|f| panic!("{f}\n{:#?}", sui.events()));
        hc.call::<m::SessionCreate>(&SessionCreateParams { name: format!("single-{}", tag()), worktree: None, cwd: None }).await.unwrap();
        hc.close();
    });
    let ev = sui.events();
    println!("bootstrap steps:\n  {}", ev.join("\n  "));
    let v = mmux_core::VERSION;
    assert!(ev.iter().any(|e| e.contains(&format!("Installing mmuxd {v} on atlas…")) && e.contains(" MB") && e.ends_with("Ok")), "{ev:#?}");
    assert!(ev.iter().any(|e| e.contains(&format!("Starting mmuxd {v} on atlas…")) && e.ends_with("Ok")), "{ev:#?}");
    let files = docker_sh(h, "cd ~/.local/bin && ls -A | tr '\\n' ' '; echo; readlink mmuxd; ls -l mmux | awk '{print $5}'");
    println!("~/.local/bin: {files}");
    let mut l = files.lines();
    assert_eq!(l.next().unwrap().trim(), "mmux mmuxd", "only the binary and its link");
    assert_eq!(l.next().unwrap().trim(), "mmux", "mmuxd -> mmux");
    let pid = docker_sh(h, "pgrep -o -x mmuxd").trim().to_owned();
    assert!(!pid.is_empty(), "daemon runs as `mmuxd`");
    let exe = docker_sh(h, &format!("readlink /proc/{pid}/exe")).trim().to_owned();
    let cmd = docker_sh(h, &format!("tr '\\0' ' ' < /proc/{pid}/cmdline"));
    println!("daemon pid {pid}: exe {exe}, cmdline {cmd}");
    assert!(exe.ends_with("/.local/bin/mmux"), "{exe}");
    // the single binary's other faces, on atlas
    assert_eq!(docker_sh(h, "~/.local/bin/mmux --version").trim(), format!("mmux {v}"));
    assert_eq!(docker_sh(h, "~/.local/bin/mmux daemon --version").trim(), format!("mmuxd {v}"));
    let ls = docker_sh(h, "~/.local/bin/mmux ls 2>&1; echo rc=$?");
    println!("atlas$ mmux ls\n{ls}");
    assert!(ls.contains("rc=0") && ls.contains("single-"), "{ls}");
    let ctl = docker_sh(h, "~/.local/bin/mmux ctl list 2>&1; echo rc=$?");
    assert!(ctl.contains("macOS") && ctl.contains("rc=2"), "{ctl}");
}

/// R-OPEN + R-PORTFWD on atlas: `mmux open report.html` in an atlas pane reaches the
/// client as pane.open, FETCH returns the bytes, an edit emits resource.changed; a dev
/// server (http.server + websocket echo) on atlas 127.0.0.1:5173 is reachable through
/// the client's forwarder, which survives a reconnect (bridge killed).
#[test]
#[ignore = "needs docker harness: scripts/e2e-run.sh"]
fn e2e_10_remote_open_fetch_and_portfwd() {
    use mmux_core::conn::{client::ChanMsg, PortForward};
    use mmux_proto::{
        events::t,
        frame::{Frame, FrameKind},
        methods::{ResourceContent, ResourceOpenParams, StreamKind},
        model::ResourceKind,
        stream::FetchMsg,
    };
    harness_ready();
    let h = "atlas";
    let tg = tag();
    let dir = format!("/tmp/rv-{tg}");
    let html = format!("<!doctype html><title>report</title><h1>report from atlas {tg}</h1>");
    docker_sh(h, &format!("mkdir -p {dir} && printf '%s' '{html}' > {dir}/report.html && printf '%s' '{DEV_SERVER}' > {dir}/dev.py"));
    docker_sh(h, "pkill -u dev -f '[d]ev.py' ; true");
    Command::new("docker").args(["exec", "-d", "-u", "dev", "mmux-e2e-atlas", "python3", &format!("{dir}/dev.py"), &dir]).status().unwrap();
    let reg = registry();
    let host = reg.host(h);
    rt().block_on(async {
        let hc = HostConn::connect(h, reg.connector_for(&host).unwrap(), Arc::new(ScriptedUi::default()), opts()).await.unwrap();
        let mut events = hc.events();
        hc.subscribe(&["pane.*".into(), "resource.*".into()]).await.unwrap();
        let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: format!("rv-{tg}"), worktree: None, cwd: Some(dir.clone()) }).await.unwrap();
        // 1. R-OPEN: `mmux open` inside the pane (PATH gets the daemon's dir)
        let script = "mmux open report.html; echo rc=$?; sleep 60";
        let (pane, mut ap) = hc
            .spawn(&PaneSpawnParams { session: s.id, kind: PaneKind::Command, argv: Some(vec!["sh".into(), "-c".into(), script.into()]), cwd: Some(dir.clone()), env: None, size: Size { cols: 100, rows: 20 }, private: false })
            .await
            .unwrap();
        let mut out = String::new();
        let t0 = Instant::now();
        let ev = loop {
            tokio::select! {
                o = ap.recv() => if let Some(PaneOutput::Data { bytes, .. }) = o { out.push_str(&String::from_utf8_lossy(&bytes)); },
                e = events.recv() => if let Ok(e) = e { if e.topic == "pane.open" { break e.decode::<t::PaneOpen>().unwrap(); } },
                _ = tokio::time::sleep(T) => panic!("no pane.open event; pane output: {out}"),
            }
        };
        println!("pane.open after {:?}: {ev:?}", t0.elapsed());
        assert_eq!((ev.pane, ev.kind, ev.uri.as_str(), ev.source.as_str()), (pane.id, ResourceKind::Page, format!("{dir}/report.html").as_str(), "cli"));
        // what the app does with it: resource.open{page} + FETCH
        let r = hc.call::<m::ResourceOpen>(&ResourceOpenParams { kind: ResourceKind::Page, uri: ev.uri.clone() }).await.unwrap();
        let ResourceContent::Stream { channel, kind: StreamKind::Fetch } = r.content else { panic!("{:?}", r.content) };
        let client = hc.client().unwrap();
        let mut ch = client.open_channel(channel).await.unwrap();
        client.send_frame(Frame::fetch(channel, &FetchMsg::Request { req: 1, path: "report.html".into() }).unwrap()).await.unwrap();
        let body = loop {
            match tokio::time::timeout(T, ch.recv()).await.expect("FETCH timeout") {
                Some(ChanMsg::Frame(f)) if f.kind == FrameKind::Fetch => {
                    let FetchMsg::Response { status, body, .. } = f.fetch_msg().unwrap() else { continue };
                    assert_eq!(status, 200);
                    break body;
                }
                Some(_) => continue,
                None => panic!("FETCH channel closed"),
            }
        };
        assert_eq!(body, html.as_bytes(), "page bytes from atlas");
        println!("FETCH report.html: 200, {} bytes", body.len());
        // live reload: an edit on atlas → resource.changed (content None = reload)
        docker_sh(h, &format!("echo '<h1>v2</h1>' > {dir}/report.html"));
        let rc = tokio::time::timeout(T, async {
            loop {
                if let Ok(e) = events.recv().await {
                    if e.topic == "resource.changed" {
                        if let Ok(c) = e.decode::<t::ResourceChanged>() {
                            if c.id == r.id {
                                return c;
                            }
                        }
                    }
                }
            }
        })
        .await
        .expect("resource.changed");
        assert!(rc.content.is_none());
        println!("resource.changed for {} after edit", r.id);

        // 2. R-PORTFWD: atlas 127.0.0.1:5173 through the forwarder
        let fwd = PortForward::start(hc.clone(), 5173).await.unwrap();
        let port = fwd.local_port();
        println!("forwarder: {} → atlas:5173 (url {})", fwd.local_addr(), fwd.url("/report.html"));
        let (head, body) = tokio::task::spawn_blocking(move || http_get(port, "/report.html")).await.unwrap();
        assert!(head.starts_with("HTTP/1.") && head.contains(" 200 "), "{head}");
        assert_eq!(body, b"<h1>v2</h1>\n");
        let echo = tokio::task::spawn_blocking(move || ws_echo(port, "hello over portfwd")).await.unwrap();
        assert_eq!(echo, "hello over portfwd");
        // many concurrent connections
        let hs: Vec<_> = (0..16).map(|i| tokio::task::spawn_blocking(move || ws_echo(port, &format!("conn {i}")))).collect();
        for (i, j) in hs.into_iter().enumerate() {
            assert_eq!(j.await.unwrap(), format!("conn {i}"));
        }
        println!("http 200 + websocket echo + 16 concurrent ws ok; stats {:?}", fwd.stats());
        // 3. the listener survives a reconnect: kill the bridge (ssh stream) on atlas
        let before = hc.stats().connects;
        docker_sh(h, "pkill -u dev -f 'mmuxd bridge'; true");
        let t0 = Instant::now();
        while hc.stats().connects == before && t0.elapsed() < T {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(hc.stats().connects > before, "reconnected");
        assert_eq!(fwd.local_port(), port);
        let echo = tokio::task::spawn_blocking(move || ws_echo(port, "after reconnect")).await.unwrap();
        assert_eq!(echo, "after reconnect");
        println!("after reconnect ({:?}): same port {port}, ws echo ok", t0.elapsed());
        fwd.close();
        hc.close();
    });
    docker_sh(h, &format!("pkill -u dev -f '[d]ev.py'; rm -rf {dir}; true"));
}
