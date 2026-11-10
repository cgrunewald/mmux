//! `mmux host test <name>` (R8): run every connect phase with verbose output.
//! Step 5 provisions QUIC over ssh when needed (`transport = "auto"`) and
//! prints the transport the stream took: `quic <addr>` or `ssh (why)`.
//! Exit codes (for CI): 0 ok, 2 config, 3 prepare, 4 exec/probe,
//! 5 bootstrap, 6 stream/handshake.

use std::{sync::Arc, time::Instant};

use anyhow::Result;
use mmux_core::{
    bootstrap::{self, BootstrapOpts, Decision},
    conn::{Client, ClientOpts},
    connector::{ui::TerminalUi, Connector, Failure, Need, Registry, Ui},
};
use mmux_proto::{
    handshake::{caps, Hello},
    ids::ClientId,
    methods::{m, Empty},
};

fn step(n: u32, name: &str) -> Instant {
    println!("[{n}/5] {name}");
    Instant::now()
}

fn ok(t: Instant, detail: &str) { println!("      ok ({} ms) {detail}", t.elapsed().as_millis()); }

fn fail(t: Instant, f: &Failure, c: Option<&dyn Connector>) {
    println!("      FAILED ({} ms): {}", t.elapsed().as_millis(), f.message);
    if let Some(e) = f.exit {
        println!("      exit status: {e}");
    }
    for l in f.stderr.trim().lines() {
        println!("      stderr| {l}");
    }
    if let Some(c) = c {
        println!("      classify → {:?}", c.classify(f));
    }
}

pub async fn run(reg: &Registry, name: &str, install: bool, verbose: bool) -> Result<i32> {
    let ui: Ui = Arc::new(TerminalUi::new(true));
    let h = reg.host(name);

    let t = step(1, "config");
    let c = match reg.connector_for(&h) {
        Ok(c) => c,
        Err(f) => {
            fail(t, &f, None);
            return Ok(2);
        }
    };
    let configured = reg.config.hosts.contains_key(name);
    println!("      host {name} ({}) → connector {} (kind {}), target {}", if configured { "configured" } else { "implicit" }, h.connect, c.kind(), h.target);
    if verbose {
        for (k, v) in h.template_fields() {
            println!("      host.{k} = {v}");
        }
    }
    ok(t, "");

    let t = step(2, "prepare");
    if let Err(f) = c.prepare(&ui, Need::Cached).await {
        fail(t, &f, Some(&*c));
        return Ok(3);
    }
    ok(t, if c.has_prepare() { "" } else { "(nothing to prepare)" });

    let t = step(3, "exec: probe (uname -sm; mmuxd --version)");
    let probe = if c.remote() {
        match bootstrap::probe(&*c).await {
            Ok(p) => {
                ok(
                    t,
                    &format!(
                        "{} · mmuxd {} · service manager {:?}",
                        p.uname,
                        p.version_number().as_deref().unwrap_or("missing"),
                        p.service_manager()
                    ),
                );
                Some(p)
            }
            Err(f) => {
                fail(t, &f, Some(&*c));
                return Ok(4);
            }
        }
    } else {
        ok(t, "(local: no probe)");
        None
    };

    let t = step(4, "bootstrap");
    if let Some(p) = &probe {
        let opts = BootstrapOpts::default();
        if install {
            match bootstrap::ensure(&*c, &*ui, &opts).await {
                Ok(r) => {
                    let what = match &r.decision {
                        Decision::UpToDate => "up to date".to_owned(),
                        Decision::Install { reason } => {
                            format!("installed {} ({reason}) sha256 {}", r.triple.as_deref().unwrap_or("?"), r.installed_sha256.as_deref().unwrap_or("?"))
                        }
                        Decision::Skip { reason } => format!("skipped: {reason}"),
                    };
                    ok(t, &what);
                    for hnt in &r.hints {
                        println!("      hint: {hnt}");
                    }
                }
                Err(f) => {
                    fail(t, &f, Some(&*c));
                    return Ok(5);
                }
            }
        } else {
            let sha = bootstrap::pick_binary(&opts.dist, &p.uname).ok().and_then(|(_, path)| std::fs::read(path).ok()).map(|b| bootstrap::sha256_hex(&b));
            ok(t, &format!("--no-install: would be {:?}", bootstrap::decide(opts.policy, p, &opts.version, sha.as_deref())));
        }
    } else {
        ok(t, "(local)");
    }

    let t = step(5, "stream + handshake");
    let stream = match c.open_stream(&ui).await {
        Ok(s) => s,
        Err(f) => {
            fail(t, &f, Some(&*c));
            return Ok(6);
        }
    };
    let (io, mut diag) = stream.split();
    println!("      stream: {}", diag.describe);
    match c.transport() {
        Some(t) => println!("      transport: {t}"),
        None if h.transport == mmux_core::connector::Transport::Ssh && c.kind() == "ssh" => println!("      transport: ssh (transport = \"ssh\")"),
        None => println!("      transport: {}", c.kind()),
    }
    let hello = Hello::new("mmux-host-test", ClientId::new(), &[caps::RESUME]);
    let res = tokio::time::timeout(std::time::Duration::from_secs(20), Client::connect(io, hello, ClientOpts::default())).await;
    let client = match res {
        Ok(Ok((client, w))) => {
            println!("      welcome: proto {} · mmuxd {} · {}/{} · host_id {} · caps {:?}", w.proto, w.daemon_version, w.os, w.arch, w.host_id, w.caps);
            client
        }
        Ok(Err(e)) => {
            let f = diag.failure("handshake", e.to_string()).await;
            fail(t, &f, Some(&*c));
            return Ok(6);
        }
        Err(_) => {
            let f = diag.failure("handshake", "timed out after 20 s").await;
            fail(t, &f, Some(&*c));
            return Ok(6);
        }
    };
    match client.call::<m::SessionList>(&Empty {}).await {
        Ok(l) => ok(t, &format!("{} session(s)", l.sessions.len())),
        Err(e) => {
            let f = Failure::new("session.list", e.to_string());
            fail(t, &f, None);
            return Ok(6);
        }
    }
    client.shutdown("host test done");
    println!("{name}: all checks passed");
    Ok(0)
}
