//! R-AUTOCONNECT part 1: the app's captured login environment (`$SHELL -l -c
//! 'env -0'`) reaches every connector process: ssh, command, script, the local
//! `mmuxd bridge` fallback, and interactive `before` steps.
//!
//! Own test binary: the login env is process-global (set once), and this test
//! points `HOME` at a temp dir so the local connector can't find a real daemon.

use std::{collections::BTreeMap, path::Path, time::Duration};

use mmux_core::connector::{
    local::LocalConnector,
    process::{self, read_login_env},
    ui::NullUi,
    Config, PromptUi, Registry,
};

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::process::Command::new("chmod").arg("755").arg(path).status().unwrap();
}

#[test]
fn login_env_reaches_every_connector() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let bin = d.join("login-bin"); // only on the login PATH
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(d.join("home")).unwrap();

    // ---- capture: a "login shell" whose rc prints noise and exports the env
    let shell = d.join("fake-login-shell");
    script(
        &shell,
        &format!(
            "echo 'welcome banner from .zprofile'\n\
             export MMUX_LOGIN_MARK=from-login-rc SSH_AUTH_SOCK={d}/agent.sock PATH={bin}:$PATH\n\
             export MULTI='line1\nline2'\n\
             shift\n\
             exec /bin/sh \"$@\"",
            d = d.display(),
            bin = bin.display()
        ),
    );
    // the 60 s cap is only reached by a hung shell (two /bin/sh starts can take seconds on a loaded machine)
    let env = read_login_env(shell.to_str().unwrap(), Duration::from_secs(60)).expect("capture");
    assert_eq!(env.get("MMUX_LOGIN_MARK").map(String::as_str), Some("from-login-rc"));
    assert_eq!(env.get("SSH_AUTH_SOCK"), Some(&format!("{}/agent.sock", d.display())));
    assert!(env["PATH"].starts_with(bin.to_str().unwrap()), "{}", env["PATH"]);
    assert_eq!(env.get("MULTI").map(String::as_str), Some("line1\nline2"), "multi-line values survive");
    assert!(!env.keys().any(|k| k.contains("banner") || k.contains(' ')), "rc noise is not parsed as env");
    assert!(!env.contains_key("SHLVL") && !env.contains_key("_"));

    // ---- a slow / broken rc times out instead of blocking
    let slow = d.join("slow-shell");
    script(&slow, "sleep 30");
    let t = std::time::Instant::now();
    let e = read_login_env(slow.to_str().unwrap(), Duration::from_millis(300)).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::TimedOut, "{e}");
    assert!(t.elapsed() < Duration::from_secs(20), "the 300 ms timeout, not the 30 s sleep: {:?}", t.elapsed());
    let broken = d.join("broken-shell");
    script(&broken, "exit 3");
    let e = read_login_env(broken.to_str().unwrap(), Duration::from_secs(60)).unwrap_err();
    assert_ne!(e.kind(), std::io::ErrorKind::TimedOut, "a failing rc is an error, not a timeout: {e}");

    // Before the capture is installed, commands keep the process env.
    assert!(process::login_env().is_none());
    let mut env: BTreeMap<String, String> = env;
    let out_file = d.join("bridge-env.txt");
    env.insert("MARK_OUT".into(), out_file.display().to_string());
    process::set_login_env(env);

    // fake tools that exist only on the login PATH
    script(&bin.join("ssh"), "printf 'ssh-from-login-path mark=%s agent=%s' \"$MMUX_LOGIN_MARK\" \"$SSH_AUTH_SOCK\"");
    script(&d.join("conn.sh"), "printf 'script mark=%s host=%s' \"$MMUX_LOGIN_MARK\" \"$MMUX_HOST\"");
    script(&bin.join("fake-mmuxd"), "printf '%s|%s' \"$MMUX_LOGIN_MARK\" \"$SSH_AUTH_SOCK\" > \"$MARK_OUT\"\nexec cat");

    let cfg = Config::parse(&format!(
        r#"
[hosts.atlas]
[hosts.corp-box]
connect = "corp"
[hosts.scripted]
connect = "scr"
[connectors.corp]
kind = "command"
stream = "true"
exec = "printf 'command mark=%s which=%s' \"$MMUX_LOGIN_MARK\" \"$(command -v ssh)\" # {{cmd}}"
[connectors.scr]
kind = "script"
path = "{}"
"#,
        d.join("conn.sh").display()
    ))
    .unwrap();
    // the ssh connector runs /usr/bin/ssh; a bare `$MMUX_SSH` is looked up on the login PATH
    std::env::set_var("MMUX_SSH", "ssh");
    let reg = Registry::new(cfg);
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let ex = |name: &str| {
            let c = reg.connector_for(&reg.host(name)).unwrap();
            async move { c.exec(&["true"], None).await.unwrap() }
        };
        let o = ex("atlas").await;
        assert_eq!(String::from_utf8_lossy(&o.stdout), format!("ssh-from-login-path mark=from-login-rc agent={}/agent.sock", d.display()));
        let o = ex("corp-box").await;
        assert_eq!(String::from_utf8_lossy(&o.stdout), format!("command mark=from-login-rc which={}/ssh", bin.display()));
        let o = ex("scripted").await;
        // vars the connector sets itself (MMUX_HOST) are kept on top of the login env
        assert_eq!(String::from_utf8_lossy(&o.stdout), "script mark=from-login-rc host=scripted");

        // local connector: no daemon socket → `mmuxd bridge` fallback runs with the login env
        std::env::set_var("HOME", d.join("home"));
        std::env::remove_var("XDG_RUNTIME_DIR");
        std::env::set_var("MMUX_SOCKET", d.join("none.sock"));
        let local = LocalConnector { socket: None, mmuxd: Some(bin.join("fake-mmuxd")) };
        let s = mmux_core::connector::Connector::open_stream(&local, &(std::sync::Arc::new(NullUi) as _)).await.expect("bridge spawned");
        mmux_testkit::wait_until_async(mmux_testkit::CAP, || std::fs::metadata(&out_file).is_ok_and(|m| m.len() > 0)).await;
        drop(s);
        assert_eq!(std::fs::read_to_string(&out_file).unwrap(), format!("from-login-rc|{}/agent.sock", d.display()));

        // interactive `before` steps (no terminal) too
        let f = d.join("interactive.txt");
        let mut e = BTreeMap::new();
        e.insert("OUT".to_string(), f.display().to_string());
        let rc = NullUi.run_interactive("printf %s \"$MMUX_LOGIN_MARK\" > \"$OUT\"", &e).await.unwrap();
        assert_eq!(rc, 0);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "from-login-rc");
    });

    // vars set on a command before the login env is applied win over it
    let mut c = tokio::process::Command::new("/bin/sh");
    c.env("MMUX_LOGIN_MARK", "explicit").env_remove("SSH_AUTH_SOCK");
    process::apply_login_env(&mut c);
    let envs: BTreeMap<_, _> = c.as_std().get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
    assert_eq!(envs["MMUX_LOGIN_MARK"], Some("explicit".into()));
    assert_eq!(envs["SSH_AUTH_SOCK"], None);
}
