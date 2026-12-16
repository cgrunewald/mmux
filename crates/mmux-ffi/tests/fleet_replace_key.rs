//! GH #6 (bead g08): `mmux fleet enroll <host> --replace-key` while the app runs (ctl
//! `apps.fleet.enroll {replace_key: true}`), and the app's relay following the new key.
//!
//! ```text
//!  headless (key A): enroll atlas, label it twice ─► atlas pins A, roster v3 (signed by A)
//!  fleet.key deleted (the key is lost) ─► the app starts with a new key B
//!      relay holds the controller's A-era docs (roster v3)
//!  ctl apps.fleet.enroll {hosts: [atlas]}                    ─► fleet_mismatch, nothing changes
//!  ctl apps.fleet.enroll {hosts: [atlas], replace_key: true} ─► atlas pins B, roster v1 (B)
//!      relay: held docs dropped, it routes by the controller's new roster (Relay::reset_fleet)
//!  ctl apps.fleet.enroll {hosts: [atlas]}                    ─► ok (a plain refresh under B)
//! ```
//!
//! Daemons are real `mmuxd serve` processes (as apps_ffi.rs); env per test, under [`env_lock`].

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::*;
use mmux_ffi::ctl_client::Client;
use mmux_ffi::CoreMode;
use mmux_testkit::{wait_until, CAP};
use serde_json::{json, Value};

struct Daemon {
    home: PathBuf,
    sock: PathBuf,
    child: Child,
    watch: reap::Watchdog,
}

impl Daemon {
    fn start(root: &Path, name: &str) -> Daemon {
        let home = root.join(name);
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(bin("mmuxd"), home.join(".local/bin/mmuxd")).unwrap();
        let sock = home.join("d.sock");
        let log = home.join("mmuxd.log");
        let mut cmd = clean(Command::new(bin("mmuxd")), &home);
        cmd.args(["serve", "--socket"]).arg(&sock).stdin(Stdio::null()).stdout(Stdio::null()).stderr(std::fs::File::create(&log).unwrap());
        let (child, watch) = spawn_daemon(cmd, &home, &sock, &log);
        Daemon { home, sock, child, watch }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = Command::new("kill").arg("-TERM").arg(self.child.id().to_string()).status();
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(50));
        }
        kill_daemon(&mut self.child, &mut self.watch);
        reap::kill_under(&self.home);
    }
}

struct Reaper(PathBuf);

impl Drop for Reaper {
    fn drop(&mut self) { reap::assert_none_under(&self.0); }
}

fn clean(mut c: Command, home: &Path) -> Command {
    for (k, _) in std::env::vars() {
        if k.starts_with("HERDR") || k.starts_with("TMUX") || k.starts_with("ZELLIJ") || k.starts_with("MMUX") || k == "TERM_PROGRAM" {
            c.env_remove(k);
        }
    }
    c.env("HOME", home).env("SHELL", "/bin/sh").env_remove("XDG_RUNTIME_DIR").env_remove("XDG_STATE_HOME").env_remove("XDG_CONFIG_HOME").env_remove("XDG_DATA_HOME").env_remove("XDG_CACHE_HOME");
    c
}

/// `mmux fleet enroll atlas --headless` then two `mmux fleet label` (the CLI's file key and
/// state under `home`): atlas pins that key and the controller's roster is at v3.
fn headless_old_fleet(home: &Path, sock: &Path) {
    use mmux_core::conn::{Backoff, ConnectOpts, HostConn};
    use mmux_core::connector::{local::LocalConnector, ui::NullUi, DynConnector, Ui};
    use mmux_fleetctl::{Controller, DirectLink, FileKeyProvider, FileSecrets};
    use std::sync::Arc;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let connector: DynConnector = Arc::new(LocalConnector { socket: Some(sock.to_path_buf()), mmuxd: None });
        let ui: Ui = Arc::new(NullUi);
        let opts = ConnectOpts { client_name: "mmux-cli-test".into(), bootstrap: None, backoff: Backoff::new(Duration::from_millis(50), Duration::from_secs(1)), ..Default::default() };
        let conn = HostConn::connect("atlas", connector, ui, opts).await.expect("connect");
        let direct = Arc::new(DirectLink::new());
        direct.add("atlas", Arc::new(conn));
        let keys = home.join(".config/mmux/fleet");
        let ctl = Controller::new(direct, Arc::new(FileKeyProvider::new(keys.clone())), Arc::new(FileSecrets::new(keys)), &home.join(".local/share/mmux/fleet")).unwrap();
        ctl.enroll("atlas").await.expect("headless enroll");
        ctl.set_labels("atlas", ["gpu".to_owned()].into()).await.unwrap();
        ctl.set_labels("atlas", ["gpu".to_owned(), "big".to_owned()].into()).await.unwrap();
        assert_eq!(ctl.roster().map(|r| r.0), Some(3));
    });
}

fn verb(c: &mut Client, cmd: &str, args: Value) -> Result<Value, String> {
    let r = c.call(cmd, args).expect("ctl transport");
    if r["ok"] == true {
        Ok(r["result"].clone())
    } else {
        Err(r["error"].as_str().unwrap_or_default().to_owned())
    }
}

fn docs(c: &mut Client) -> Value { verb(c, "apps.fleet.docs", json!({})).expect("apps.fleet.docs") }

/// `(roster version, atlas's machine key)` from the controller and from the relay.
fn rosters(d: &Value) -> ((u64, Value), (u64, Value)) {
    let ctl = (d["versions"]["roster"].as_u64().unwrap_or(0), d["roster"]["machines"]["atlas"]["sign_pub"].clone());
    let relay = (d["relay"]["versions"]["roster"].as_u64().unwrap_or(0), d["relay"]["roster"]["machines"]["atlas"]["sign_pub"].clone());
    (ctl, relay)
}

#[test]
fn app_enroll_replace_key_recovers_and_the_relay_follows() {
    let _env = env_lock();
    let dir = tempfile::Builder::new().prefix("mrk").tempdir_in("/tmp").unwrap();
    let root = dir.path().to_path_buf();
    let _reaper = Reaper(root.clone());
    let mac = Daemon::start(&root, "m");
    let atlas = Daemon::start(&root, "atlas");

    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::set_var("MMUX_SOCKET", &mac.sock);
    std::env::set_var("MMUX_MMUXD", "/usr/bin/false");
    std::env::set_var("MMUX_LOGIN_ENV", "0");
    std::env::set_var("MMUX_BOOTSTRAP", "never");
    std::env::set_var("XDG_DATA_HOME", home.join(".local/share"));
    std::env::remove_var("MMUX_KEYS");
    std::env::set_var("MMUX_RELAY_CONFIG", root.join("relay.toml"));
    let cfg = root.join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[hosts.atlas]\nconnect = \"wrap\"\n\n[connectors.wrap]\nkind = \"command\"\nstream = \"exec '{bin}' bridge --socket '{sock}'\"\nexec = \"HOME='{home}' sh -c {{cmd}}\"\n",
            bin = bin("mmuxd").display(),
            sock = atlas.sock.display(),
            home = atlas.home.display()
        ),
    )
    .unwrap();
    std::env::set_var("MMUX_CONFIG", &cfg);

    // the old fleet, then its key is lost (the state stays)
    let key_file = home.join(".config/mmux/fleet/fleet.key");
    headless_old_fleet(&home, &atlas.sock);
    let key_a = std::fs::read(&key_file).unwrap();
    std::fs::remove_file(&key_file).unwrap();

    let cdir = tempfile::Builder::new().prefix("mrkc").tempdir_in("/tmp").unwrap();
    let sock = cdir.path().join("c.sock");
    let h = start(CoreMode::Live { ctl_socket: Some(sock.display().to_string()), ctl: true, connect: true }, cdir);
    let mut c = Client::connect(&h.sock()).unwrap();
    c.set_timeout(Some(Duration::from_secs(180)));

    // the relay routes by the controller's old docs (roster v3), atlas's link is up
    let mut last = Value::Null;
    let ready = wait_until(CAP, || {
        last = verb(&mut c, "apps.fleet.docs", json!({})).unwrap_or_default();
        last["relay"]["versions"]["roster"] == 3 && verb(&mut c, "apps.net.status", json!({"on": ["atlas"]})).is_ok_and(|v| v[0]["error"].is_null())
    });
    assert!(ready, "the app's relay never held the old roster / atlas never connected: {last}");
    let old_atlas_key = last["relay"]["roster"]["machines"]["atlas"]["sign_pub"].clone();
    assert!(old_atlas_key.is_string(), "{last}");
    assert_ne!(std::fs::read(&key_file).ok(), Some(key_a), "the app made a new fleet key");

    // without --replace-key: still fleet_mismatch, nothing changes
    let e = verb(&mut c, "apps.fleet.enroll", json!({"hosts": ["atlas"]})).unwrap_err();
    assert!(e.contains("fleet_mismatch"), "{e}");
    let e = verb(&mut c, "apps.fleet.enroll", json!({"hosts": ["atlas"], "replace_key": false})).unwrap_err();
    assert!(e.contains("fleet_mismatch"), "{e}");
    let d = docs(&mut c);
    assert_eq!(rosters(&d).1, (3, old_atlas_key.clone()), "the relay kept the old docs: {d}");

    // with it: atlas joins the new fleet, the controller signs roster v1 under the new key
    let r = verb(&mut c, "apps.fleet.enroll", json!({"hosts": ["atlas"], "replace_key": true})).unwrap_or_else(|e| panic!("replace_key enroll: {e}"));
    assert!(r["machines"].as_array().is_some_and(|m| m.contains(&json!("atlas"))), "{r}");
    let d = docs(&mut c);
    let (ctl, relay) = rosters(&d);
    assert!(ctl.1.is_string() && ctl.1 != old_atlas_key, "atlas has a new machine key: {d}");
    assert!(ctl.0 < 3, "the controller's roster restarted under the new key: {d}");
    // the relay dropped the old fleet's docs: it routes by the controller's new roster
    assert_eq!(relay, ctl, "the relay still holds the old fleet's docs: {d}");
    assert!(d["relay"]["fleet_pub"].as_str().is_some_and(|k| !k.is_empty()), "{d}");

    // atlas now pins the new key: a plain enroll is a refresh
    verb(&mut c, "apps.fleet.enroll", json!({"hosts": ["atlas"]})).unwrap_or_else(|e| panic!("plain enroll after the replace: {e}"));
    let d = docs(&mut c);
    assert_eq!(rosters(&d).1, rosters(&d).0, "the relay follows the new fleet's later docs: {d}");

    drop(c);
    drop(h);
    drop((mac, atlas));
    reap::assert_none_under(&root);
}
