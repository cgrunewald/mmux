//! `fleet-forge --fleet-dir DIR --as NODE [--timeout-s N]`: a script inside devbox-8 that tries to
//! speak for another machine (bead f42; the real-socket twin of the fake fleet's
//! `forged_from_is_denied`).
//!
//! ```text
//!  devbox-8's fleet dir (machine.key + signed docs) ──copy──► an in-process mmuxd (temp state)
//!     └─ dials the devboxes hub as devbox-8 (its own key: the link proof is honest)
//!  1. claim  from = NODE, signed with devbox-8's key ──► hub: PermissionDenied bad_signature
//!  2. beads.list signed honestly as devbox-8 ────────► answered (the link and route work)
//! ```
//!
//! Prints one JSON line `{"forged": {code, reason, message}, "honest": {ok, error?}}`; exit 0
//! only when the forgery was refused with `bad_signature` and the honest request was answered.
//! The caller stops devbox-8's own daemon meanwhile (the hub keeps one session per node).

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use mmux_fleet::{msgsig::sign_msg, MachineKey};
use mmux_proto::{
    error::ErrorCode,
    fleet::reason_of,
    relay::{BusKind, BusMsg, BusPublishParams},
    value::to_value,
};
use mmuxd::{
    bus::{AppOrigin, MsgSigner},
    server, Config, Daemon,
};
use serde_json::json;

const APP: &str = "beads-fleet";

struct Forger {
    key: MachineKey,
    as_node: Option<String>,
}

impl MsgSigner for Forger {
    fn sign(&self, msg: &mut BusMsg) {
        if let Some(n) = &self.as_node {
            msg.from = n.clone();
        }
        sign_msg(msg, &self.key);
    }
}

fn die(msg: &str) -> ! {
    eprintln!("fleet-forge: {msg}");
    std::process::exit(1);
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        if e.file_type()?.is_file() {
            std::fs::copy(e.path(), to.join(e.file_name()))?;
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut fleet_dir, mut as_node, mut timeout) = (None::<PathBuf>, None::<String>, 20u64);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.next()) {
            ("--fleet-dir", Some(v)) => fleet_dir = Some(PathBuf::from(v)),
            ("--as", Some(v)) => as_node = Some(v.clone()),
            ("--timeout-s", Some(v)) => timeout = v.parse().unwrap_or(20),
            _ => die("usage: fleet-forge --fleet-dir DIR --as NODE [--timeout-s N]"),
        }
    }
    let (Some(fleet_dir), Some(as_node)) = (fleet_dir, as_node) else { die("usage: fleet-forge --fleet-dir DIR --as NODE [--timeout-s N]") };

    // a throwaway daemon holding devbox-8's identity (HOME is the caller's temp dir)
    let root = std::env::temp_dir().join(format!("fleet-forge-{}", std::process::id()));
    let state = root.join("state");
    copy_dir(&fleet_dir, &state.join("fleet")).unwrap_or_else(|e| die(&format!("copy {}: {e}", fleet_dir.display())));
    let mut cfg = Config::new(root.join("run/mmuxd.sock"));
    cfg.state_dir = state.clone();
    cfg.shell_integration_dir = Some(root.join("si"));
    cfg.plugins_dir = Some(root.join("plugins"));
    cfg.persist = false;
    cfg.git_watch = false;
    std::fs::create_dir_all(root.join("run")).unwrap_or_else(|e| die(&format!("mkdir: {e}")));
    let sock = cfg.socket.clone();
    let d = Daemon::new(cfg);
    let l = server::bind(&sock).unwrap_or_else(|e| die(&format!("bind {}: {e}", sock.display())));
    let srv = tokio::spawn(server::serve(d.clone(), l));

    // wait for the devboxes link (as devbox-8)
    let me = d.bus.node();
    let end = Instant::now() + Duration::from_secs(timeout);
    loop {
        let st = d.net.status(&me);
        if st.fabrics.iter().any(|f| f.state == "up") {
            eprintln!("fleet-forge: link up as {} ({})", d.bus.node(), st.fabrics.iter().map(|f| format!("{} {}", f.fabric, f.state)).collect::<Vec<_>>().join(", "));
            break;
        }
        if Instant::now() > end {
            die(&format!("no link up within {timeout} s: {:?}", st.fabrics.iter().map(|f| (&f.fabric, &f.state, &f.last_error)).collect::<Vec<_>>()));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let me = d.bus.node();
    let key_path = state.join("fleet").join(mmuxd::apps::fleetdocs::MACHINE_KEY_FILE);
    let key = || MachineKey::load_or_create(&key_path).unwrap_or_else(|e| die(&format!("machine key: {e}")));
    let origin = || AppOrigin { app: APP.into(), role: "worker".into(), node: me.clone(), conn: 0 };
    let req = |topic: &str, data: serde_json::Value, k: &str| BusPublishParams {
        topic: topic.into(),
        kind: BusKind::Request,
        to: Some(format!("role:{APP}/server")),
        data: to_value(&data).unwrap(),
        timeout_ms: 5_000,
        key: k.into(),
        ..Default::default()
    };
    let nonce = std::process::id();
    // the session is up before the hub has attached this node's bus (relay.attach): until then a
    // publish is RelayDown no_route; retry that only, ≤ 15 s
    let publish = |p: BusPublishParams| {
        let d = d.clone();
        async move {
            let end = Instant::now() + Duration::from_secs(15);
            loop {
                let r = d.bus.publish_app(origin(), p.clone()).await;
                match &r {
                    Err(e) if e.code == ErrorCode::RelayDown && Instant::now() < end => tokio::time::sleep(Duration::from_millis(200)).await,
                    _ => return r,
                }
            }
        }
    };

    // 1. the forgery: devbox-8's key, `from` = the victim
    d.bus.set_signer(Arc::new(Forger { key: key(), as_node: Some(as_node.clone()) }));
    let forged = publish(req("beads.claim", json!({"worker": as_node, "max": 1}), &format!("forged-{nonce}"))).await;
    let forged_ok = matches!(&forged, Err(e) if e.code == ErrorCode::PermissionDenied && reason_of(e) == Some("bad_signature"));
    let forged_json = match &forged {
        Ok(_) => json!({"code": "ok", "reason": null, "message": "the forged claim was answered"}),
        Err(e) => json!({"code": format!("{:?}", e.code), "reason": reason_of(e), "message": e.message}),
    };

    // 2. the same daemon, honest: signed as itself
    d.bus.set_signer(Arc::new(Forger { key: key(), as_node: None }));
    let honest = publish(req("beads.list", json!({}), &format!("honest-{nonce}"))).await;
    let honest_json = match &honest {
        Ok(_) => json!({"ok": true}),
        Err(e) => json!({"ok": false, "error": format!("{:?} {:?} {}", e.code, reason_of(e), e.message)}),
    };
    println!("{}", json!({"node": me, "as": as_node, "forged": forged_json, "honest": honest_json}));

    srv.abort();
    let _ = std::fs::remove_dir_all(&root);
    std::process::exit(if forged_ok && honest.is_ok() { 0 } else { 1 });
}
