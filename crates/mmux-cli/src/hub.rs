//! `mmux hub run` (harness/apps/CONTRACTS.md §0 decision 2; bead f21): a
//! headless accept-mode hub on any box.
//!
//! ```text
//! mmux hub run --fabric F --listen wss://0.0.0.0:8443/bus [--tls-cert F --tls-key F | --self-signed DIR] [--json]
//!              [--node N] [--socket PATH] [--config relay.toml] [--tokens FILE]
//!
//!  local daemon (--socket / default) ── fleet docs ─┐
//!  WsListener + SessionServer(RosterAuth) ──────────┴─► mmux_relay::Hub ─► events ─► one line each (--json: JSON lines)
//!  stdout first: the listen URL and the cert fingerprint (daemons pin it)
//!  SIGINT / SIGTERM ─► Hub::stop (bye on every session) ─► exit 0
//! ```
//!
//! Exit codes: 0 ok, 1 error (cannot bind, no local daemon), 2 usage.

use std::{io::Write, path::PathBuf, time::Duration};

use mmux_relay::{
    accept::{HubOpts, HubTls},
    policy, Hub, HubConfig,
};

pub const VERBS: &[&str] = &["run"];

pub const USAGE: &str = "usage: mmux hub run --fabric F --listen wss://HOST:PORT/bus [--tls-cert F --tls-key F | --self-signed DIR] [--json]
       [--node NAME] [--socket PATH (local daemon)] [--config relay.toml] [--tokens FILE (default $MMUX_HUB_TOKENS_FILE)]
       ws:// (no TLS) listens on loopback only";

/// `mmux hub run` flags.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunArgs {
    pub cfg: HubConfig,
    pub json: bool,
    /// relay.toml rules applied once at start (the signed fleet policy comes from the docs).
    pub config: Option<PathBuf>,
}

/// Parse `run`'s flags (`args` start after `run`). `Err("")` = help.
pub fn parse_run(args: &[String]) -> Result<RunArgs, String> {
    let mut a = RunArgs::default();
    let (mut cert, mut key, mut self_signed) = (None, None, None);
    let mut it = args.iter();
    while let Some(s) = it.next() {
        let mut val = |flag: &str| it.next().cloned().filter(|v| !v.is_empty()).ok_or_else(|| format!("{flag} needs a value"));
        match s.as_str() {
            "--fabric" => a.cfg.fabric = val("--fabric")?,
            "--listen" => a.cfg.listen = val("--listen")?,
            "--tls-cert" => cert = Some(PathBuf::from(val("--tls-cert")?)),
            "--tls-key" => key = Some(PathBuf::from(val("--tls-key")?)),
            "--self-signed" => self_signed = Some(PathBuf::from(val("--self-signed")?)),
            "--node" => a.cfg.node = val("--node")?,
            "--socket" => a.cfg.local_socket = Some(PathBuf::from(val("--socket")?)),
            "--config" => a.config = Some(PathBuf::from(val("--config")?)),
            "--tokens" => a.cfg.tokens_file = Some(PathBuf::from(val("--tokens")?)),
            "--json" => a.json = true,
            "-h" | "--help" => return Err(String::new()),
            f => return Err(format!("unknown argument {f:?}")),
        }
    }
    if a.cfg.fabric.is_empty() {
        return Err("--fabric is required".into());
    }
    if a.cfg.listen.is_empty() {
        return Err("--listen is required".into());
    }
    a.cfg.tls = match (cert, key, self_signed) {
        (Some(cert), Some(key), None) => HubTls::Files { cert, key },
        (None, None, Some(dir)) => HubTls::SelfSigned(dir),
        (None, None, None) => HubTls::Plain,
        (Some(_), None, _) | (None, Some(_), _) => return Err("--tls-cert and --tls-key go together".into()),
        _ => return Err("use either --tls-cert/--tls-key or --self-signed, not both".into()),
    };
    let secure = a.cfg.listen.starts_with("wss://");
    match (&a.cfg.tls, secure) {
        (HubTls::Plain, true) => return Err("wss:// needs --tls-cert F --tls-key F or --self-signed DIR".into()),
        (HubTls::Files { .. } | HubTls::SelfSigned(_), false) => return Err("TLS flags need a wss:// listen URL".into()),
        _ if !secure && !a.cfg.listen.starts_with("ws://") => return Err(format!("--listen must be a ws:// or wss:// URL, not {:?}", a.cfg.listen)),
        _ => {}
    }
    Ok(a)
}

fn usage(msg: &str) -> i32 {
    if !msg.is_empty() {
        eprintln!("mmux hub: {msg}");
    }
    eprintln!("{USAGE}");
    2
}

/// `mmux hub <verb> …` (`args` start after `hub`).
pub fn run(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            0
        }
        Some("run") => match parse_run(&args[1..]) {
            Ok(a) => run_hub(a),
            Err(m) if m.is_empty() => {
                println!("{USAGE}");
                0
            }
            Err(m) => usage(&m),
        },
        Some(v) => usage(&format!("unknown verb {v:?}")),
    }
}

/// The first stdout line(s): where daemons dial and what they pin.
pub fn banner(hub: &Hub, fabric: &str, json: bool) -> String {
    if json {
        serde_json::json!({"hub": hub.node, "fabric": fabric, "listen": hub.url, "fingerprint": hub.fingerprint}).to_string()
    } else {
        let fp = hub.fingerprint.as_deref().unwrap_or("none (plain ws)");
        format!("hub     {} · fabric {fabric} · listening on {}\ncert    {fp}", hub.node, hub.url)
    }
}

fn run_hub(a: RunArgs) -> i32 {
    let rules = match &a.config {
        Some(p) => match policy::load(p) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("mmux hub: {}: {e}", p.display());
                return 1;
            }
        },
        None => None,
    };
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mmux hub: runtime: {e}");
            return 1;
        }
    };
    rt.block_on(async move {
        use tokio::signal::unix::{signal, SignalKind};
        let (Ok(mut sigint), Ok(mut sigterm)) = (signal(SignalKind::interrupt()), signal(SignalKind::terminate())) else {
            eprintln!("mmux hub: cannot install signal handlers");
            return 1;
        };
        let fabric = a.cfg.fabric.clone();
        let opts = HubOpts { relay: rules.unwrap_or_default(), ..HubOpts::default() };
        let hub = match Hub::start_with(a.cfg, opts).await {
            Ok(h) => h,
            Err(e) => {
                eprintln!("mmux hub: {e}");
                return 1;
            }
        };
        let mut events = hub.relay.events();
        let mut out = std::io::stdout();
        if writeln!(out, "{}", banner(&hub, &fabric, a.json)).and_then(|_| out.flush()).is_err() {
            return 1;
        }
        loop {
            tokio::select! {
                _ = sigint.recv() => break,
                _ = sigterm.recv() => break,
                ev = events.recv() => match ev {
                    Ok(ev) => {
                        let line = if a.json { serde_json::to_string(&ev).unwrap_or_default() } else { crate::relay::event_line(&ev) };
                        if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
                            break; // stdout gone
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => eprintln!("mmux hub: {n} events not shown (output too slow)"),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), hub.stop()).await;
        eprintln!("mmux hub: stopped");
        0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> { s.split_whitespace().map(str::to_owned).collect() }

    #[test]
    fn hub_run_parses_self_signed_and_files() {
        let a = parse_run(&args("--fabric devboxes --listen wss://0.0.0.0:8443/bus --self-signed /tmp/hubtls --json")).unwrap();
        assert_eq!(a.cfg.fabric, "devboxes");
        assert_eq!(a.cfg.listen, "wss://0.0.0.0:8443/bus");
        assert_eq!(a.cfg.tls, HubTls::SelfSigned("/tmp/hubtls".into()));
        assert!(a.json);
        let a = parse_run(&args("--listen wss://h:1/bus --fabric f --tls-cert c.pem --tls-key k.pem --node hubbox --socket /tmp/s --tokens /tmp/t --config r.toml")).unwrap();
        assert_eq!(a.cfg.tls, HubTls::Files { cert: "c.pem".into(), key: "k.pem".into() });
        assert_eq!((a.cfg.node.as_str(), a.cfg.local_socket.as_deref(), a.cfg.tokens_file.as_deref()), ("hubbox", Some(std::path::Path::new("/tmp/s")), Some(std::path::Path::new("/tmp/t"))));
        assert_eq!(a.config.as_deref(), Some(std::path::Path::new("r.toml")));
        assert!(!a.json);
        // plain ws:// (loopback; the listener refuses other hosts)
        let a = parse_run(&args("--fabric f --listen ws://127.0.0.1:0/bus")).unwrap();
        assert_eq!(a.cfg.tls, HubTls::Plain);
    }

    #[test]
    fn hub_run_rejects_bad_flag_combinations() {
        for (bad, why) in [
            ("--listen wss://h:1/bus --self-signed d", "--fabric is required"),
            ("--fabric f --self-signed d", "--listen is required"),
            ("--fabric f --listen wss://h:1/bus", "wss:// needs"),
            ("--fabric f --listen wss://h:1/bus --tls-cert c", "go together"),
            ("--fabric f --listen wss://h:1/bus --tls-key k", "go together"),
            ("--fabric f --listen wss://h:1/bus --tls-cert c --tls-key k --self-signed d", "not both"),
            ("--fabric f --listen ws://127.0.0.1:1/bus --self-signed d", "need a wss://"),
            ("--fabric f --listen http://h:1/bus", "ws:// or wss://"),
            ("--fabric f --listen wss://h:1/bus --self-signed d --bogus", "unknown argument"),
            ("--fabric", "needs a value"),
        ] {
            let e = parse_run(&args(bad)).expect_err(bad);
            assert!(e.contains(why), "{bad}: {e}");
        }
        assert_eq!(parse_run(&args("--help")), Err(String::new()));
    }

    #[test]
    fn hub_verbs_and_usage_exit_codes() {
        assert_eq!(run(&args("")), 0);
        assert_eq!(run(&args("--help")), 0);
        assert_eq!(run(&args("run --help")), 0);
        assert_eq!(run(&args("fly")), 2);
        assert_eq!(run(&args("run --fabric f")), 2);
    }
}
