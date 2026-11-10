//! Daemon CLI (was `src/main.rs`; R-SINGLE: also `mmux daemon …`).
//! `mmuxd serve [--daemonize] [--socket P] [--quic ADDR] | bridge [--socket P] | upgrade | open <path|url> | signal … | listen … | forget <session> | quic-pair | quic-provision | --version | --selftest`
//!
//! SIGHUP to `serve`: start the daemon.toml `[quic] listen` listener if it isn't running (quic-provision).
//!
//! `serve` stays in the foreground (launchd `dev.mmux.mmuxd` / systemd
//! `mmuxd.service` run `~/.local/bin/mmuxd serve`); SIGTERM/SIGINT save every
//! pane screen + nvim session and compact the journal before exiting.

use std::{os::fd::AsRawFd, path::PathBuf, sync::Arc};

use clap::{Parser, Subcommand};
use crate::{bridge, paths, server, Config, Daemon};

#[derive(Parser)]
#[command(name = "mmuxd", version, about = "mmux per-machine daemon")]
struct Cli {
    /// Run an in-process smoke test (server + client + pane) and exit.
    #[arg(long)]
    selftest: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon.
    Serve {
        /// Detach (new session, stdio to /dev/null, log to the state dir) and
        /// return once the socket accepts connections.
        #[arg(long)]
        daemonize: bool,
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Internal (re-exec upgrade, H1): adopt the state in this inherited fd.
        #[arg(long, hide = true)]
        handoff_fd: Option<i32>,
        /// Also listen for QUIC (mTLS, pinned certs) on this UDP address,
        /// e.g. 0.0.0.0:7787 (H2). Overrides daemon.toml [quic] listen.
        /// Also read from $MMUX_QUIC_LISTEN (kept across re-exec upgrades).
        #[arg(long, value_name = "ADDR")]
        quic: Option<String>,
    },
    /// QUIC pairing (H2). No flags: print this daemon's pairing blob (its
    /// certificate fingerprint) for the client's connector config.
    QuicPair {
        /// Print this machine's *client* certificate fingerprint instead
        /// (give it to `mmuxd quic-pair --authorize` on the daemon host).
        #[arg(long, conflicts_with_all = ["authorize", "revoke"])]
        client: bool,
        /// Pin a client certificate fingerprint (sha256:<hex>).
        #[arg(long, value_name = "FINGERPRINT", conflicts_with = "revoke")]
        authorize: Option<String>,
        /// Label stored with --authorize.
        #[arg(long, default_value = "")]
        label: String,
        /// Remove a pinned client.
        #[arg(long, value_name = "FINGERPRINT")]
        revoke: Option<String>,
        /// Identity/pin directory (default: daemon.toml [quic] dir, else ~/.config/mmux/quic).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// QUIC provisioning, machine-readable (one JSON line on stdout). Run over
    /// ssh by clients with `transport = "auto"` and by `mmux quic …`: pin
    /// `--authorize`, drop `--revoke`, report `--list`, and (unless
    /// `--no-listen`) enable daemon.toml `[quic] listen` (default `[::]:7787`)
    /// and make the running daemon serve it without touching its sessions.
    /// Idempotent.
    QuicProvision {
        #[arg(long, value_name = "FINGERPRINT")]
        authorize: Option<String>,
        /// Label stored with --authorize.
        #[arg(long, default_value = "")]
        label: String,
        #[arg(long, value_name = "FINGERPRINT")]
        revoke: Option<String>,
        /// Include the authorized clients.
        #[arg(long)]
        list: bool,
        /// Don't enable the listener (authorize/revoke/list only).
        #[arg(long)]
        no_listen: bool,
        /// UDP port for a newly enabled listener.
        #[arg(long, default_value_t = mmux_quic::DEFAULT_PORT)]
        port: u16,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Splice stdin/stdout to the daemon socket, starting the daemon if needed.
    Bridge {
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Move the running daemon onto the installed binary. Default: re-exec
    /// handoff (same pid, live panes and their processes survive); falls back
    /// to a restart (service manager or SIGTERM + start; panes restored from
    /// the journal, their processes restarted) if the handoff fails.
    Upgrade {
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Don't wait for the new daemon to accept connections.
        #[arg(long)]
        no_wait: bool,
        /// Skip the handoff: restart (processes in panes are restarted).
        #[arg(long)]
        restart: bool,
    },
    /// Open a path or URL from this pane in the attached mmux app's inspector
    /// (R-OPEN). Also runs as `mmux open …` via the `~/.local/bin/mmux` link.
    Open {
        #[arg(num_args = 0.., trailing_var_arg = true, allow_hyphen_values = true)]
        target: Vec<String>,
    },
    /// Publish a bus signal or request (docs/relay.html). Also `mmux signal …`.
    Signal {
        #[arg(num_args = 0.., trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Print bus messages matching patterns (docs/relay.html). Also `mmux listen …`.
    Listen {
        #[arg(num_args = 0.., trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// MCP over stdio for one agent session (CONTRACTS §17.7): splices stdin/stdout to the
    /// session's MCP socket; the daemon serves the tools. Harness MCP configs run this. // f54
    McpBridge { // f54
        /// The agent session id (`as-<ULID>`). // f54
        #[arg(long)] // f54
        session: String, // f54
        /// The daemon socket (the session socket is `<its dir>/agents/<id>/mcp.sock`). // f54
        #[arg(long)] // f54
        socket: Option<PathBuf>, // f54
    }, // f54
    /// Internal: a harness hook of one agent session (CONTRACTS §17.4). Claude's hooks pass the // f50
    /// event JSON on stdin; Codex's notify appends it as the last argument. Prints nothing, exits 0. // f50
    #[command(hide = true)] // f50
    AgentHook { // f50
        #[arg(long, default_value = "claude")] // f50
        harness: String, // f50
        #[arg(long)] // f50
        session: String, // f50
        #[arg(long)] // f50
        event: String, // f50
        /// The daemon socket (default: $MMUXD_SOCKET, then the default socket). // f50
        #[arg(long)] // f50
        socket: Option<PathBuf>, // f50
        #[arg(num_args = 0.., trailing_var_arg = true, allow_hyphen_values = true)] // f50
        payload: Vec<String>, // f50
    }, // f50
    /// Delete everything saved for a session (journal records, screen files,
    /// nvim session). Kills the session if the daemon is running.
    Forget {
        /// Session id or name.
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
}

/// Short-lived commands (`selftest`, `upgrade`): human stderr at `$MMUX_LOG` (default info), no file.
fn init_tracing() {
    let mut o = mmux_log::Options::new(mmux_log::Component::Mmuxd);
    o.file = false;
    o.panic_hook = false;
    mmux_log::init(o);
}

/// `serve`: stderr as always (the daemonized daemon's `mmuxd.log`; ANSI only on a tty) and
/// `<state>/logs/mmuxd.jsonl` (docs/logging.md), the panic hook, and a runtime-changeable filter.
fn init_daemon_logging() {
    let mut o = mmux_log::Options::new(mmux_log::Component::Mmuxd);
    o.version = crate::VERSION.to_owned();
    mmux_log::init(o);
}

/// Client commands of this binary (`bridge`, `open`, `signal`, …): warnings and errors to
/// `cli.jsonl` only; stderr stays theirs unless `$MMUX_LOG` asks for it.
fn init_client_logging() {
    let mut o = mmux_log::Options::new(mmux_log::Component::Cli);
    o.default_filter = "warn".into();
    o.version = crate::VERSION.to_owned();
    if std::env::var_os("MMUX_LOG").is_none() {
        o.stderr = mmux_log::Stderr::Off;
    }
    mmux_log::init(o);
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime")
}

/// The daemon's command line (`mmuxd …`, or `mmux daemon …` in the single `mmux`
/// binary, R-SINGLE). `args[0]` is the program name. Returns the exit code; the
/// caller exits (stdin reads on a blocking thread would keep a runtime alive).
pub fn run(args: Vec<String>) -> i32 {
    crate::handoff::record_exe();
    let cli = match Cli::try_parse_from(&args) {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() { 2 } else { 0 };
        }
    };
    unsafe { libc::umask(0o077) };
    let code = if cli.selftest {
        init_tracing();
        match runtime().block_on(crate::selftest::run()) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e:#}");
                1
            }
        }
    } else {
        if !matches!(cli.cmd, Some(Cmd::Serve { .. } | Cmd::Upgrade { .. }) | None) {
            init_client_logging();
        }
        match cli.cmd {
            Some(Cmd::Serve { daemonize, socket, handoff_fd, quic }) => serve(daemonize, socket.unwrap_or_else(paths::default_socket), handoff_fd, quic),
            Some(Cmd::QuicPair { client, authorize, label, revoke, dir }) => {
                use crate::quic::PairCmd;
                let dir = dir.unwrap_or_else(|| crate::quic::dir(&crate::config::DaemonConfig::load().quic));
                let cmd = match (client, authorize, revoke) {
                    (true, _, _) => PairCmd::Client,
                    (_, Some(fingerprint), _) => PairCmd::Authorize { fingerprint, label },
                    (_, _, Some(fingerprint)) => PairCmd::Revoke { fingerprint },
                    _ => PairCmd::Show,
                };
                match crate::quic::pair(&dir, cmd) {
                    Ok(out) => {
                        println!("{out}");
                        0
                    }
                    Err(e) => {
                        eprintln!("mmuxd quic-pair: {e}");
                        1
                    }
                }
            }
            Some(Cmd::QuicProvision { authorize, label, revoke, list, no_listen, port, socket }) => {
                quic_provision(authorize, label, revoke, list, !no_listen, port, socket.unwrap_or_else(paths::default_socket))
            }
            Some(Cmd::Bridge { socket }) => {
                let socket = socket.unwrap_or_else(paths::default_socket);
                match runtime().block_on(bridge::run(&socket)) {
                    Ok(()) => std::process::exit(0), // the daemon closed: exit now (dropping the runtime would wait on the blocked stdin read)
                    Err(e) => {
                        eprintln!("mmuxd bridge: {e}");
                        1
                    }
                }
            }
            Some(Cmd::Upgrade { socket, no_wait, restart }) => {
                init_tracing();
                crate::lifecycle::upgrade(&socket.unwrap_or_else(paths::default_socket), !no_wait, !restart)
            }
            Some(Cmd::Open { target }) => crate::open::cli(&target),
            Some(Cmd::Signal { args }) => crate::buscli::signal(&args),
            Some(Cmd::Listen { args }) => crate::buscli::listen(&args),
            Some(Cmd::McpBridge { session, socket }) => crate::agents::mcp::bridge(&session, &socket.unwrap_or_else(paths::default_socket)), // f54
            Some(Cmd::AgentHook { harness, session, event, socket, payload }) => crate::agents::hookcmd::cli(&harness, &session, &event, socket.unwrap_or_else(crate::open::cli_socket), &payload), // f50
            Some(Cmd::Forget { session, socket }) => crate::lifecycle::forget(&socket.unwrap_or_else(paths::default_socket), &session),
            None => {
                eprintln!("usage: mmuxd serve [--daemonize] [--socket P] [--quic ADDR] | quic-pair | bridge | upgrade | forget <session> | --version | --selftest");
                2
            }
        }
    };
    code
}

/// `mmuxd quic-provision`: exit 0 with the JSON report, 1 with `{"error": …}`.
fn quic_provision(authorize: Option<String>, label: String, revoke: Option<String>, list: bool, listen: bool, port: u16, socket: PathBuf) -> i32 {
    let fp = |s: String| s.parse::<mmux_quic::Fingerprint>().map_err(|e| e.to_string());
    let req = (|| {
        Ok::<_, String>(crate::quic::ProvisionReq {
            authorize: authorize.map(fp).transpose()?.map(|f| (f, label)),
            revoke: revoke.map(fp).transpose()?,
            list,
            listen,
            port,
        })
    })();
    let cfg = crate::config::DaemonConfig::path();
    let dir = crate::quic::dir(&crate::config::DaemonConfig::load().quic);
    let r = req.and_then(|req| {
        let mut rep = crate::quic::provision_files(&cfg, &dir, &req)?;
        if req.listen {
            runtime().block_on(crate::quic::provision_daemon(&socket, &mut rep, std::time::Duration::from_secs(5)));
        }
        Ok(rep)
    });
    match r {
        Ok(rep) => {
            println!("{}", serde_json::to_string(&rep).unwrap_or_default());
            0
        }
        Err(e) => {
            println!("{}", serde_json::json!({ "error": e }));
            eprintln!("mmuxd quic-provision: {e}");
            1
        }
    }
}

/// systemd sets `INVOCATION_ID`; launchd sets `XPC_SERVICE_NAME` to the label.
fn under_service_manager() -> bool {
    std::env::var_os("INVOCATION_ID").is_some_and(|v| !v.is_empty())
        || std::env::var("XPC_SERVICE_NAME").is_ok_and(|v| v == crate::lifecycle::LAUNCHD_LABEL)
        || std::env::var_os("MMUX_SERVICE").is_some_and(|v| v == "1")
}

fn serve(daemonize: bool, socket: PathBuf, handoff_fd: Option<i32>, quic: Option<String>) -> i32 {
    // H1: read the manifest first (it owns inherited fds either way).
    let handoff = match handoff_fd.map(crate::handoff::read_manifest) {
        Some(Ok(m)) => Some(m),
        Some(Err(e)) => {
            eprintln!("mmuxd: handoff manifest: {e}; starting fresh (journal restore)");
            None
        }
        None => None,
    };
    // A --quic flag must survive the H1 re-exec upgrade (its argv is fixed)
    // and reach the detached child of --daemonize: carry it in the environment.
    let quic = quic.or_else(|| std::env::var("MMUX_QUIC_LISTEN").ok().filter(|v| !v.is_empty()));
    if let Some(q) = &quic {
        std::env::set_var("MMUX_QUIC_LISTEN", q); // single-threaded here: no runtime yet
    }
    if daemonize {
        let log = paths::state_dir().join("mmuxd.log");
        rotate_stderr_log(&log);
        return match bridge::daemonize(&socket, &log) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("mmuxd serve --daemonize: {e}");
                1
            }
        };
    }
    init_daemon_logging();
    let dir = socket.parent().map(PathBuf::from).unwrap_or_else(paths::runtime_dir);
    if let Err(e) = paths::ensure_private_dir(&dir) {
        eprintln!("mmuxd: {}: {e}", dir.display());
        return 1;
    }
    // Single instance per socket: hold an exclusive lock for our lifetime.
    let lock_path = socket.with_extension("lock");
    let lock = match std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("mmuxd: {}: {e}", lock_path.display());
            return 1;
        }
    };
    if handoff.is_some() {
        // exec closed the old image's lock fd; nobody else may take it while
        // the inherited listener still answers, so this is immediate.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
            eprintln!("mmuxd: handoff: lock {}: {}", lock_path.display(), std::io::Error::last_os_error());
            return 1;
        }
    } else if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        // Single-instance policy (review F4):
        // - started by systemd/launchd: the service owns the daemon. Ask the
        //   holder (e.g. a bridge-started daemon) to exit — it saves state and
        //   the journal restores it here — then take the lock.
        // - otherwise (bridge race, manual): someone already serves; exit 0
        //   so neither a bridge nor `Restart=on-failure` loops.
        if !under_service_manager() {
            eprintln!("mmuxd: already running ({} is held)", lock_path.display());
            return 0;
        }
        let holder = std::fs::read_to_string(socket.with_extension("pid")).ok().and_then(|s| s.trim().parse::<i32>().ok());
        eprintln!("mmuxd: service start: taking over from pid {holder:?}");
        if let Some(pid) = holder {
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
        let t = std::time::Instant::now();
        while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            if t.elapsed() > std::time::Duration::from_secs(15) {
                eprintln!("mmuxd: holder did not exit; leaving it running");
                return 0;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    let pid_path = socket.with_extension("pid");
    let _ = std::fs::write(&pid_path, format!("{}\n", std::process::id()));

    let rt = runtime();
    let code = rt.block_on(async {
        let mut cfg = Config::new(socket.clone());
        cfg.daemon = crate::config::DaemonConfig::load();
        let exit_empty = cfg.daemon.daemon.exit_empty;
        let inherited = handoff.as_ref().map(|m| m.listener_fd).filter(|fd| *fd >= 0);
        if handoff.is_some() {
            tracing::info!("handoff: adopting state from the previous image");
        }
        cfg.handoff = handoff.map(Arc::new);
        let daemon = Daemon::new(cfg);
        mmux_log::set_node(&daemon.bus.node()); // records carry the fleet node name (else the host name)
        let listener = match inherited {
            Some(fd) => adopt_listener(fd),
            None => server::bind(&socket),
        };
        let listener = match listener {
            Ok(l) => l,
            Err(e) => {
                eprintln!("mmuxd: bind {}: {e}", socket.display());
                return 1;
            }
        };
        // kept for a re-exec handoff (H1): the socket stays bound across exec
        let listener_dup = crate::handoff::dup_cloexec(listener.as_raw_fd()).unwrap_or(-1);
        tracing::info!(socket = %socket.display(), host_id = %daemon.host_id, "mmuxd {} listening", crate::VERSION);
        // H2: optional QUIC listener (flag, else daemon.toml [quic] listen).
        // An explicit --quic that can't bind is an error; a config one is logged.
        let quic_listen = quic.clone().or_else(|| daemon.cfg.daemon.quic.listen.clone()).filter(|l| !l.trim().is_empty());
        let mut quic_listener = match quic_listen.as_deref().map(crate::quic::parse_listen) {
            None => None,
            Some(Err(e)) if quic.is_some() => {
                eprintln!("mmuxd: {e}");
                return 1;
            }
            Some(Err(e)) => {
                tracing::error!("{e}; QUIC disabled");
                None
            }
            Some(Ok(addr)) => match crate::quic::bind(addr, &crate::quic::dir(&daemon.cfg.daemon.quic)) {
                Ok(l) => Some(Arc::new(l)),
                Err(e) if quic.is_some() => {
                    eprintln!("mmuxd: QUIC {addr}: {e}");
                    return 1;
                }
                Err(e) => {
                    tracing::error!("QUIC {addr}: {e}; QUIC disabled");
                    None
                }
            },
        };
        if let Some(l) = &quic_listener {
            tokio::spawn(crate::quic::serve(Arc::clone(&daemon), Arc::clone(l)));
        }
        quic_status(&socket, quic_listener.as_deref(), &daemon.cfg.daemon.quic);
        let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).expect("sighup");
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("sigterm");
        let mut int = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).expect("sigint");
        let mut usr2 = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined2()).expect("sigusr2");
        let accept = server::serve(Arc::clone(&daemon), listener);
        tokio::pin!(accept);
        let exit_with = exit_with_pid(); // f43: test-only, `TEST_EXIT_WITH_PID`
        loop {
            tokio::select! {
                r = &mut accept => {
                    if let Err(e) = r { tracing::error!("accept: {e}"); }
                    break;
                }
                _ = term.recv() => { tracing::info!("SIGTERM"); break }
                _ = int.recv() => { tracing::info!("SIGINT"); break }
                _ = hup.recv() => {
                    // `quic-provision` enabled [quic] listen: start it now, sessions untouched
                    let cfg = crate::config::DaemonConfig::load().quic;
                    if quic_listener.is_none() {
                        quic_listener = quic_reload(&daemon, &cfg);
                    } else {
                        tracing::info!("SIGHUP: QUIC already listening; unchanged");
                    }
                    quic_status(&socket, quic_listener.as_deref(), &cfg);
                }
                _ = usr2.recv() => {
                    tracing::info!("SIGUSR2: re-exec upgrade handoff");
                    // returns only if the exec failed (panes re-adopted)
                    let e = crate::handoff::run(&daemon, listener_dup, &socket).await;
                    tracing::error!("handoff aborted: {e}");
                }
                _ = empty_watch(&daemon, exit_empty) => { tracing::info!("exit_empty: no sessions and no clients"); break }
                _ = pid_gone(exit_with) => { tracing::info!("TEST_EXIT_WITH_PID: the test process is gone"); break } // f43
            }
        }
        if let Some(l) = &quic_listener {
            l.close();
        }
        let _ = std::fs::remove_file(crate::quic::status_path(&socket));
        daemon.shutdown().await;
        tracing::info!("state saved; exiting");
        0
    });
    if code == 0 {
        let _ = std::fs::remove_file(&socket);
    }
    let _ = std::fs::remove_file(&pid_path);
    drop(lock);
    code
}

/// SIGHUP: bind daemon.toml `[quic] listen` if it is set now.
fn quic_reload(daemon: &Arc<Daemon>, cfg: &crate::config::QuicSection) -> Option<Arc<mmux_quic::Listener>> {
    let listen = cfg.listen.as_deref().filter(|l| !l.trim().is_empty())?;
    let r = crate::quic::parse_listen(listen).and_then(|a| crate::quic::bind(a, &crate::quic::dir(cfg)).map_err(|e| format!("QUIC {a}: {e}")));
    match r {
        Ok(l) => {
            tracing::info!(listen, "SIGHUP: QUIC listener started");
            let l = Arc::new(l);
            tokio::spawn(crate::quic::serve(Arc::clone(daemon), Arc::clone(&l)));
            Some(l)
        }
        Err(e) => {
            tracing::error!(err = %e, "SIGHUP: QUIC listener not started");
            None
        }
    }
}

/// Write `<socket>.quic` (the reload marker + the bound address).
fn quic_status(socket: &std::path::Path, l: Option<&mmux_quic::Listener>, cfg: &crate::config::QuicSection) {
    let fingerprint = l.and_then(|_| mmux_quic::Identity::load(&crate::quic::dir(cfg), "server").ok()).map(|id| id.fingerprint().to_string());
    crate::quic::DaemonQuicStatus {
        pid: std::process::id(),
        reload: true,
        addr: l.and_then(|l| l.local_addr().ok()).map(|a| a.to_string()),
        fingerprint,
    }
    .write(socket);
}

/// The daemonized daemon's stderr file (`mmuxd.log`) is appended to across starts: past
/// [`mmux_log::rotate::DEFAULT_MAX_BYTES`] it moves to `mmuxd.log.1` (one kept) before the next start.
fn rotate_stderr_log(log: &std::path::Path) {
    if std::fs::metadata(log).is_ok_and(|m| m.len() > mmux_log::rotate::DEFAULT_MAX_BYTES) {
        let _ = std::fs::rename(log, mmux_log::rotate::numbered(log, 1));
    }
}

/// Listener inherited across a re-exec (H1).
fn adopt_listener(fd: i32) -> std::io::Result<tokio::net::UnixListener> {
    use std::os::fd::FromRawFd;
    crate::handoff::set_cloexec(fd, true)?;
    let l = unsafe { std::os::unix::net::UnixListener::from_raw_fd(fd) };
    l.set_nonblocking(true)?;
    tokio::net::UnixListener::from_std(l)
}

/// f43, test-only: `TEST_EXIT_WITH_PID=<pid>` (set by the test helpers that spawn daemons, inherited
/// through `--daemonize` and autostarts) makes `serve` shut down as on SIGTERM once that process is
/// gone, so a test SIGKILLed by its runner (no `Drop`, no watchdog run) leaves no daemon behind.
/// Not prefixed `MMUX`: the test helpers scrub `MMUX*` from daemon environments. Unset in production.
fn exit_with_pid() -> Option<i32> { std::env::var("TEST_EXIT_WITH_PID").ok().and_then(|v| v.trim().parse().ok()).filter(|p: &i32| *p > 1) } // f43

/// f43: resolves once `pid` no longer exists (polled every 250 ms); never without a pid.
async fn pid_gone(pid: Option<i32>) {
    let Some(pid) = pid else { return std::future::pending().await };
    loop {
        // SAFETY: signal 0 delivers nothing; it only asks whether `pid` exists (ESRCH: it doesn't).
        if unsafe { libc::kill(pid, 0) } == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

/// Resolves once the daemon has been empty for 10 s (only with `exit_empty`).
async fn empty_watch(d: &Daemon, enabled: bool) {
    if !enabled {
        return std::future::pending().await;
    }
    let mut since: Option<std::time::Instant> = None;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if d.is_empty() {
            let t = *since.get_or_insert_with(std::time::Instant::now);
            if t.elapsed() >= std::time::Duration::from_secs(10) {
                return;
            }
        } else {
            since = None;
        }
    }
}
