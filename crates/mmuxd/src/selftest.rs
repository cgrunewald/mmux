//! `mmuxd --selftest`: start an in-process server on a temp socket, connect
//! a client, spawn a pane, check output + exit event. Used as a smoke test
//! on remote hosts.

use std::{sync::Arc, time::Duration};

use mmux_proto::{
    events::{t, Topic},
    methods::{m, Empty, HostSubscribeParams, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
};

use crate::{
    daemon::{Config, Daemon},
    server,
    testclient::TestClient,
};

pub async fn run() -> anyhow::Result<()> {
    let dir = std::env::temp_dir().join(format!("mmuxd-selftest-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let res = run_in(&dir).await;
    let _ = std::fs::remove_dir_all(&dir);
    res
}

async fn run_in(dir: &std::path::Path) -> anyhow::Result<()> {
    let sock = dir.join("s/mmuxd.sock");
    let mut cfg = Config::new(sock.clone());
    cfg.state_dir = dir.join("state");
    cfg.shell_integration_dir = Some(dir.join("si"));
    cfg.plugins_dir = Some(dir.join("plugins"));
    let daemon = Daemon::new(cfg);
    let l = server::bind(&sock)?;
    tokio::spawn(server::serve(Arc::clone(&daemon), l));

    let mut c = TestClient::connect(&sock).await?;
    let w = c.hello().await.map_err(|e| anyhow::anyhow!("hello: {e}"))?;
    println!("selftest: welcome proto={} version={} os={} arch={} ghostty={}", w.proto, w.daemon_version, w.os, w.arch, w.ghostty_rev);
    let _: Empty = c.ok::<m::HostSubscribe>(&HostSubscribeParams { topics: vec!["pane.*".into()] }).await;
    let s = c.ok::<m::SessionCreate>(&SessionCreateParams { name: "selftest".into(), worktree: None, cwd: Some("/".into()) }).await;
    let r = c
        .ok::<m::PaneSpawn>(&PaneSpawnParams {
            session: s.id,
            kind: PaneKind::Command,
            argv: Some(vec!["/bin/sh".into(), "-c".into(), "printf 'mmux-%s\\n' selftest-ok; exit 3".into()]),
            cwd: None,
            env: None,
            size: Size { cols: 80, rows: 24 },
            private: false,
        })
        .await;
    c.credit(r.channel, 512 * 1024).await?;
    let ch = r.channel;
    let ok = c
        .wait_until(Duration::from_secs(10), |c| {
            c.text(ch).contains("mmux-selftest-ok")
                && c.has_event(t::PaneExited::NAME, |e| {
                    e.decode::<t::PaneExited>().map(|d| d.status.code == Some(3)).unwrap_or(false)
                })
        })
        .await;
    if !ok {
        anyhow::bail!("selftest failed: output={:?} events={:?}", c.text(ch), c.events);
    }
    println!("selftest: pane output ok, pane.exited code=3 ok");
    println!("selftest: PASS");
    Ok(())
}
