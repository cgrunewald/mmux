//! R3 service registration + H1 under a service manager.
//!
//! - `launchd_plist_generates_and_lints` (macOS, runs by default): the plist
//!   bootstrap writes, generated into a temp HOME and checked with `plutil
//!   -lint`. Never loaded: the `launchctl` lines are cut off (host safety).
//! - `sysd_*` (ignored; needs scripts/e2e-up.sh + scripts/e2e-systemd.sh + a
//!   staged target/dist): a Debian container with systemd as PID 1. Bootstrap
//!   registers the systemd --user unit, the daemon runs under it, `mmuxd
//!   upgrade` hands off by re-exec (same MainPID, pane process survives), and
//!   `mmuxd upgrade --restart` restarts through systemctl.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

use mmux_core::{
    conn::{Backoff, ConnectOpts, HostConn},
    connector::{config::Config, ui::ScriptedUi, Registry, Ui},
};
use mmux_proto::{
    methods::{m, Empty, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
};

fn root() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap() }

fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("CHECK {} {name}: {detail}", if ok { "PASS" } else { "FAIL" });
    assert!(ok, "{name}: {detail}");
}

#[cfg(target_os = "macos")]
#[test]
fn launchd_plist_generates_and_lints() {
    let script = mmux_core::bootstrap::launchd_script();
    // keep everything up to the heredoc end; drop launchctl bootout/bootstrap
    let gen: String = script.lines().filter(|l| !l.trim_start().starts_with("launchctl")).collect::<Vec<_>>().join("\n");
    assert!(!gen.contains("launchctl"), "{gen}");
    let home = tempfile::tempdir().unwrap();
    let out = Command::new("/bin/sh").arg("-c").arg(&gen).env("HOME", home.path()).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let plist = home.path().join(format!("Library/LaunchAgents/{}.plist", mmux_core::bootstrap::LAUNCHD_LABEL));
    let lint = Command::new("plutil").arg("-lint").arg(&plist).output().unwrap();
    let lint_s = String::from_utf8_lossy(&lint.stdout).trim().to_owned();
    check("launchd plist lints", lint.status.success() && lint_s.ends_with("OK"), &lint_s);
    let get = |key: &str| {
        let o = Command::new("plutil").args(["-extract", key, "raw", "-o", "-"]).arg(&plist).output().unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_owned()
    };
    check("plist Label", get("Label") == mmux_core::bootstrap::LAUNCHD_LABEL, get("Label"));
    let want0 = format!("{}/.local/bin/mmuxd", home.path().display());
    let (a0, a1, n) = (get("ProgramArguments.0"), get("ProgramArguments.1"), get("ProgramArguments"));
    check("plist ProgramArguments", a0 == want0 && a1 == "serve" && n == "2", format!("[{a0}, {a1}] (count {n})"));
    check("plist RunAtLoad + KeepAlive", get("RunAtLoad") == "true" && get("KeepAlive.SuccessfulExit") == "false", "RunAtLoad true, KeepAlive.SuccessfulExit false");
}

fn state() -> PathBuf { root().join("e2e/.state") }

fn sysd(script: &str) -> (bool, String) {
    let out = Command::new("ssh")
        .args(["-F", &state().join("ssh_config").display().to_string(), "-o", "BatchMode=yes", "sysd", script])
        .output()
        .unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)).trim().to_owned())
}
fn sysd_ok(script: &str) -> String {
    let (ok, out) = sysd(script);
    assert!(ok, "{script}: {out}");
    out
}

fn registry() -> Registry {
    let cfg = state().join("ssh_config");
    Registry::new(Config::parse(&format!("[hosts.sysd]\nssh_args = [\"-F\", \"{}\"]\n", cfg.display())).unwrap())
}

fn rt() -> tokio::runtime::Runtime { tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap() }

async fn connect(reg: &Registry) -> (HostConn, Vec<String>) {
    let sui = Arc::new(ScriptedUi::default());
    let ui: Ui = sui.clone();
    let opts = ConnectOpts { client_name: "mmux-service-test".into(), backoff: Backoff::new(Duration::from_millis(250), Duration::from_secs(2)), ..Default::default() };
    let hc = HostConn::connect("sysd", reg.connector_for(&reg.host("sysd")).unwrap(), ui, opts).await.unwrap_or_else(|f| panic!("{f}\n{:#?}", sui.events()));
    (hc, sui.events())
}

fn main_pid() -> String { sysd_ok("systemctl --user show -p MainPID --value mmuxd.service") }

#[test]
#[ignore = "docker: scripts/e2e-systemd.sh up; cargo test -p mmux-cli --test service -- --ignored"]
fn sysd_systemd_user_registration_handoff_and_restart() {
    assert!(state().join("ssh_config").exists(), "run scripts/e2e-up.sh and scripts/e2e-systemd.sh");
    let (ok, why) = sysd("true");
    assert!(ok, "sysd not reachable (scripts/e2e-systemd.sh up): {why}");
    // fresh machine: no unit, no binary, no state
    sysd("systemctl --user disable --now mmuxd.service 2>/dev/null; pkill -u dev -x mmuxd; rm -rf ~/.local/bin/mmuxd* ~/.config/systemd/user/mmuxd.service ~/.local/state/mmux; systemctl --user daemon-reload; true");
    check("sysd: user manager + linger", sysd_ok("loginctl show-user dev -p Linger --value") == "yes", "Linger=yes (user manager runs without a login)");
    let reg = registry();
    let rt = rt();

    // 1. bootstrap registers + starts the unit
    let (hc, events) = rt.block_on(connect(&reg));
    println!("bootstrap events:\n  {}", events.join("\n  "));
    check("R3 unit installed", sysd_ok("cat ~/.config/systemd/user/mmuxd.service").contains("ExecStart=%h/.local/bin/mmuxd serve"), "~/.config/systemd/user/mmuxd.service");
    let verify = sysd("systemd-analyze --user verify ~/.config/systemd/user/mmuxd.service 2>&1");
    check("R3 unit verifies", verify.0 && verify.1.is_empty(), format!("systemd-analyze --user verify: {:?}", verify.1));
    check("R3 unit enabled", sysd_ok("systemctl --user is-enabled mmuxd.service") == "enabled", "is-enabled");
    check("R3 unit active", sysd_ok("systemctl --user is-active mmuxd.service") == "active", "is-active");
    let pid0 = main_pid();
    let running = sysd_ok("pgrep -u dev -f '^[^ ]*mmuxd serve' | tr '\\n' ' '");
    check("R3 daemon is the unit's MainPID", running.trim() == pid0, format!("MainPID {pid0}, `mmuxd serve` pids [{}]", running.trim()));
    check(
        "R3 daemon runs under systemd",
        sysd_ok(&format!("tr '\\0' '\\n' < /proc/{pid0}/environ | grep -c '^INVOCATION_ID='")) == "1",
        "INVOCATION_ID set",
    );

    // a live pane whose process must survive the handoff
    let (spid, sid, started0) = rt.block_on(async {
        let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: "svc".into(), worktree: None, cwd: None }).await.unwrap();
        let p = PaneSpawnParams {
            session: s.id,
            kind: PaneKind::Command,
            argv: Some(vec!["sh".into(), "-c".into(), "while :; do sleep 1; done".into()]),
            cwd: None,
            env: None,
            size: Size { cols: 80, rows: 24 },
            private: false,
        };
        let (pane, _ap) = hc.spawn(&p).await.unwrap();
        let info = hc.call::<m::HostInfo>(&Empty {}).await.unwrap();
        hc.close();
        (pane.pid.unwrap(), s.id, info.started_at)
    });

    // 2. H1 under systemd: new binary installed (new inode), `mmuxd upgrade`
    // R-SINGLE: `mmuxd` is a link to the single `mmux` binary; a new install replaces `mmux` (new inode), the link stays.
    sysd_ok("cd ~/.local/bin && test -L mmuxd && cp mmux mmux.new && mv -f mmux.new mmux");
    check("H1 old image replaced on disk", sysd_ok(&format!("readlink /proc/{pid0}/exe")).ends_with("(deleted)"), "exe (deleted) before upgrade");
    let up = sysd_ok("~/.local/bin/mmuxd upgrade");
    println!("{up}");
    check("H1 upgrade took the handoff path", up.contains("re-exec handoff") && up.contains("1 live pane(s) kept"), &up);
    let pid1 = main_pid();
    check("H1 same MainPID (systemd unaffected)", pid1 == pid0, format!("{pid0} -> {pid1}"));
    check("H1 unit still active", sysd_ok("systemctl --user is-active mmuxd.service") == "active", "is-active");
    check("H1 new image running", !sysd_ok(&format!("readlink /proc/{pid1}/exe")).ends_with("(deleted)"), "exe is the installed file");
    check("H1 pane process survived", sysd(&format!("kill -0 {spid}")).0, format!("pid {spid} alive"));
    rt.block_on(async {
        let (hc, _) = connect(&reg).await;
        let info = hc.call::<m::HostInfo>(&Empty {}).await.unwrap();
        check("H1 started_at changed", info.started_at != started0, format!("{started0} -> {}", info.started_at));
        let l = hc.call::<m::SessionList>(&Empty {}).await.unwrap().sessions;
        check("H1 session + pane kept", l.iter().any(|s| s.id == sid && s.panes.len() == 1), format!("{} session(s)", l.len()));
        hc.close();
    });

    // 3. --restart goes through `systemctl --user restart` (new MainPID, journal restore)
    let up = sysd_ok("~/.local/bin/mmuxd upgrade --restart");
    println!("{up}");
    let pid2 = main_pid();
    check("R3 upgrade --restart via systemd", up.contains("restarted (systemd)") && pid2 != pid1 && pid2 != "0", format!("{up}; MainPID {pid1} -> {pid2}"));
    rt.block_on(async {
        let (hc, _) = connect(&reg).await;
        let l = hc.call::<m::SessionList>(&Empty {}).await.unwrap().sessions;
        check("R3 session restored after systemd restart", l.iter().any(|s| s.id == sid), format!("{} session(s)", l.len()));
        hc.close();
    });

    // 4. crash → Restart=on-failure brings it back
    sysd_ok(&format!("kill -9 {pid2}"));
    let mut pid3 = String::new();
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(250));
        pid3 = main_pid();
        if pid3 != pid2 && pid3 != "0" && sysd_ok("systemctl --user is-active mmuxd.service || true") == "active" {
            break;
        }
    }
    check("R3 Restart=on-failure after kill -9", pid3 != pid2 && pid3 != "0", format!("MainPID {pid2} -> {pid3}"));
}
