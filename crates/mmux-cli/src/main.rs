//! `mmux` CLI (L1, R8): a thin layer over mmux-core.
//!
//! ```text
//! mmux hosts                                list configured hosts (+ transport: quic, or ssh and why)
//! mmux host test <name> [--no-install]      prepare → probe/bootstrap → stream → handshake, verbose
//! mmux host unpair <name>                   revoke this Mac's QUIC certificate on the host, forget its pin
//! mmux quic authorize|revoke|clients …      QUIC client pins on hosts (e.g. a phone), over ssh
//! mmux ls [host]                            sessions and panes
//! mmux new [host] [-s name] [-d] [-- cmd…]  new session + pane, then attach (unless -d)
//! mmux attach <host>[:<pane|session>]       raw-mode attach; detach with C-\ d
//! mmux send <host>:<pane|session> <text>    type text into a pane (pane.write; -e: \n \r \t \e \xNN escapes)
//! mmux kill <host>:<pane|session> [--signal N]   kill a pane (pane id) or a whole session (name/id)
//! mmux forget <host>:<session>              delete a session and everything saved for it
//! mmux snapshot <host>:<pane|session> [--text]  daemon's screen snapshot (raw VT bytes, or rendered text)
//! mmux pair --qr [--host H] [--json] | --accept <fp> --label L   pair a phone (QR, confirmation code; docs/mobile.md)
//! mmux skill install [--dir D] [--print]    write SKILL.md for agents (generated from the registry)
//! mmux commands [--json] [--source S]     the command registry: builtins with typed args + app/plugin/user commands (f62)
//! mmux open <path|url>                      (inside a pane) open it in the app's inspector (R-OPEN)
//! mmux signal <topic> [json|-] [--to N] …     publish on the bus (docs/relay.html)
//! mmux listen <pattern>… [--once] [--json]   print bus messages
//! mmux tool [<name> [json|-]]             (inside an agent's pane) list / call the app tools it was given
//! mmux relay … | bridge … | push …           the Mac-side relay, its rules, bridges and pushes
//! mmux agents ls|watch|report|hooks …       coding agents on every machine (harness/agents/CONTRACTS.md)
//! mmux apps new|dev|install|status|logs|rollout|rollback|rm|revoke …   fleet apps (harness/apps/CONTRACTS.md)
//! mmux install <owner/repo[/path][@ref]|URL|dir>   an app, plugin or skin from GitHub (kept checkout, sources.json)
//! mmux sources | update [<name>|--all] | publish [<dir>] | search <words>   what came from where; updates; releases
//! mmux net status|path …                    the network layer: link state per fabric, the path between two machines
//! mmux fleet enroll|label|network …         machines, labels and network.toml of the fleet
//! mmux hub run --fabric F --listen URL …    a headless accept-mode hub on any box
//! mmux logs [component…] [-f] … | path | level | bundle   every process's logs (docs/logging.md)
//! mmux daemon <serve|bridge|upgrade|…>      the per-machine daemon (also run as `mmuxd`, a link to this binary)
//! mmux ctl <cmd> …                          drive the running app over its ctl socket (macOS)
//! mmux <command…> [--json]                  run a command in the running app (K3), e.g. `mmux split right`
//! mmux app <command…>                       same, for commands named like a CLI subcommand
//! ```
//! Hosts come from `~/.config/mmux/config.toml` (`$MMUX_CONFIG`); unknown
//! names are plain ssh targets, `local` is this machine.

mod agents;
mod app;
mod apps;
mod attach;
mod blobs; // `mmux blobs …` (docs/apps.md §16)
mod commands; // f62: `mmux commands [--json] [--source …]`
mod clipshim;
mod fleet;
mod herdr;
mod hooks; // `mmux hooks list|log|run` (docs/hooks.md)
mod hosttest;
mod hub;
mod js; // f64: `mmux js` (CONTRACTS §19.5)
mod logs; // `mmux logs …` (docs/logging.md)
mod net;
mod quic;
mod pair; // `mmux pair --qr`: phone pairing QR (docs/mobile.md)
mod relay;
mod sources; // `mmux install | sources | update | publish | search`

use std::{sync::Arc, time::Duration};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use mmux_core::{
    bootstrap::BootstrapOpts,
    conn::{ConnError, ConnectOpts, HostConn},
    connector::{ui::TerminalUi, Registry, Ui},
};
use mmux_proto::{
    ids::{ClientId, PaneId},
    error::ErrorCode,
    methods::{m, Empty, PaneKillParams, PaneSpawnParams, PaneWriteParams, SessionCreateParams, SessionRef},
    model::{PaneKind, Session, Size},
};

#[derive(Parser)]
#[command(name = "mmux", version, about = "multi-machine terminal multiplexer CLI")]
struct Cli {
    /// Verbose connect output.
    #[arg(short, long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List configured hosts.
    Hosts,
    /// Host diagnostics.
    Host {
        #[command(subcommand)]
        cmd: HostCmd,
    },
    /// QUIC client certificates on hosts (pair a phone: `mmux quic authorize <fp> --label phone --all-hosts`).
    Quic {
        #[command(subcommand)]
        cmd: quic::QuicCmd,
    },
    /// List sessions and panes.
    Ls { host: Option<String> },
    /// Create a session with one pane and attach to it.
    New {
        host: Option<String>,
        /// Session name.
        #[arg(short = 's', long)]
        name: Option<String>,
        /// Don't attach; print <host>:<pane>.
        #[arg(short = 'd', long)]
        detached: bool,
        /// Command to run instead of a shell.
        #[arg(last = true)]
        cmd: Vec<String>,
    },
    /// Attach to <host>:<pane|session> (C-\ d detaches).
    Attach { target: String },
    /// Send text to <host>:<pane|session>.
    Send {
        target: String,
        text: String,
        /// Interpret escapes: \n \r \t \e \\ \xNN.
        #[arg(short = 'e')]
        escapes: bool,
        /// Append Enter (\r).
        #[arg(long)]
        enter: bool,
    },
    /// Kill <host>:<pane> (signal, default SIGHUP) or <host>:<session> (whole session).
    Kill {
        target: String,
        #[arg(long)]
        signal: Option<i32>,
    },
    /// Delete <host>:<session> and everything saved for it (journal, screens).
    Forget { target: String },
    /// Print the daemon's snapshot of <host>:<pane|session>.
    Snapshot {
        target: String,
        /// Render to plain text (visible screen) instead of raw VT bytes.
        #[arg(long)]
        text: bool,
    },
    /// Pair a phone (mmux mobile app): `--qr` shows the QR it scans, `--accept <fp>` authorizes it.
    Pair {
        /// Print the pairing QR code (per host: tailnet address, daemon fingerprint, one-time token).
        #[arg(long)]
        qr: bool,
        /// Host to include (repeatable; default: this machine).
        #[arg(long = "host")]
        hosts: Vec<String>,
        /// Include every configured host.
        #[arg(long, conflicts_with = "hosts")]
        all_hosts: bool,
        /// Device label stored with the phone's authorization.
        #[arg(long)]
        label: Option<String>,
        /// Token lifetime (default 10m, max 24h).
        #[arg(long)]
        ttl: Option<String>,
        /// Address the phone dials instead of the hosts' own, host:port (repeatable; tests).
        #[arg(long = "addr", value_name = "HOST:PORT", hide = true)]
        addrs: Vec<String>,
        /// Print the payload JSON instead of the QR.
        #[arg(long)]
        json: bool,
    },
    /// Every command and herdr action name with its key bindings (defaults + your config).
    Keys {
        /// List them (the only mode; kept for `mmux keys --list` in error messages).
        #[arg(long)]
        list: bool,
    },
    /// Agent skill (Z8).
    Skill {
        #[command(subcommand)]
        cmd: SkillCmd,
    },
    /// Run a command in the running app (`mmux app split right`).
    App {
        /// ctl socket (default $MMUX_CTL).
        #[arg(long)]
        socket: Option<std::path::PathBuf>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        words: Vec<String>,
    },
    /// Any other word: a command for the running app (`mmux split right --host forge`).
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[derive(Subcommand)]
enum SkillCmd {
    /// Write SKILL.md (default ~/.claude/skills/mmux/).
    Install {
        #[arg(long)]
        dir: Option<std::path::PathBuf>,
        /// Print to stdout instead of writing.
        #[arg(long)]
        print: bool,
    },
}

#[derive(Subcommand)]
enum HostCmd {
    /// Run prepare, probe/bootstrap, stream and handshake with step output.
    Test {
        name: String,
        /// Don't install/upgrade mmuxd, only report.
        #[arg(long)]
        no_install: bool,
    },
    /// Revoke this Mac's QUIC certificate on the host and forget the host's pinned
    /// QUIC endpoint here (the next connect provisions again unless transport = "ssh").
    Unpair { name: String },
}

/// R-SINGLE multi-call dispatch, before the CLI parser: argv[0] `mmuxd` (the link
/// bootstrap / install.sh create; service units, probes and handoff run it) is the
/// daemon; `mmux daemon …`, `mmux ctl …` and `mmux open …` are subcommands of
/// this one binary. `None` = the regular CLI.
fn multi_call(args: &[String]) -> Option<i32> {
    let name = std::path::Path::new(args.first()?).file_name()?.to_str()?.to_owned();
    if name == "mmuxd" {
        return Some(mmuxd::cli::run(args.to_vec()));
    }
    if name == "mmux-ctl" {
        return Some(ctl(args[1..].to_vec()));
    }
    // CONTRACTS §12: the clipboard shim, linked as `xclip` / `wl-paste` in $MMUX_SHIM_DIR
    if name == "xclip" || name == "wl-paste" {
        return Some(clipshim::run(&name, &args[1..]));
    }
    match args.get(1).map(String::as_str)? {
        "daemon" => {
            // keep the real argv[0] (handoff records the executable from it)
            let mut a = vec![args[0].clone()];
            a.extend_from_slice(&args[2..]);
            Some(mmuxd::cli::run(a))
        }
        "ctl" => Some(ctl(args[2..].to_vec())),
        "open" => Some(mmuxd::open::cli(&args[2..])),
        "signal" => Some(mmuxd::buscli::signal(&args[2..])),
        "listen" => Some(mmuxd::buscli::listen(&args[2..])),
        "tool" => Some(mmuxd::toolcli::run(&args[2..])), // an agent's app tools from its pane (agents started by hand)
        // docs/relay.html: args start at the verb (`relay` | `bridge` | `push`)
        "relay" | "bridge" | "push" => Some(relay::run(&args[1..])),
        "herdr" => Some(herdr::cli(&args[2..])),
        "agents" => Some(agents::run(&args[2..])),
        // fleet apps (harness/apps/CONTRACTS.md §0 planner 1): args start after the noun
        "apps" => Some(apps::run(&args[2..])),
        "net" => Some(net::run(&args[2..])),
        "fleet" => Some(fleet::run(&args[2..])),
        "hub" => Some(hub::run(&args[2..])),
        "commands" => Some(commands::run(&args[2..])), // f62: the command registry (CONTRACTS §19.1)
        "js" => Some(js::run(&args[2..])), // f64: the JS runtime of key bindings, headless
        "hooks" => Some(hooks::run(&args[2..])), // lifecycle hooks: list / log / run (docs/hooks.md)
        "logs" => Some(logs::run(&args[2..])), // docs/logging.md
        // apps, plugins and skins from GitHub / git / a folder (docs/apps.md §9); args start at the verb
        "install" | "sources" | "update" | "publish" | "search" => Some(sources::run(&args[1..])),
        "blobs" => Some(blobs::run(&args[2..])), // fleet blobs (docs/apps.md §16)
        // R-SSHPASS: ssh's SSH_ASKPASS helper (prints the password from the app / CLI)
        "askpass" => Some(mmux_core::connector::askpass::client_main(&args[2..])),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn ctl(args: Vec<String>) -> i32 {
    mmux_ffi::ctl_cli::run(args);
    0
}

#[cfg(not(target_os = "macos"))]
fn ctl(_: Vec<String>) -> i32 {
    eprintln!("mmux ctl drives the mmux app, which runs on macOS");
    2
}

/// docs/logging.md: this process's logger. The daemon (`mmuxd …`, `mmux daemon …`) installs its own;
/// `mmux relay [run]` / `mmux hub run` log as `relay` (info); every other command as `cli`: warnings and
/// errors only (`-v`: debug) to `cli.jsonl`. stderr output is unchanged unless `$MMUX_LOG` asks for it.
fn init_logging(args: &[String]) {
    let argv0 = args.first().and_then(|a| std::path::Path::new(a).file_name()).and_then(|n| n.to_str()).unwrap_or("");
    let (first, second) = (args.get(1).map(String::as_str), args.get(2).map(String::as_str));
    if argv0 == "mmuxd" || first == Some("daemon") {
        return;
    }
    let relay = first == Some("hub") || (first == Some("relay") && second.is_none_or(|v| v == "run" || v.starts_with('-')));
    let mut o = mmux_log::Options::new(if relay { mmux_log::Component::Relay } else { mmux_log::Component::Cli });
    o.version = mmuxd::VERSION.to_owned();
    if !relay {
        o.default_filter = if args.iter().any(|a| a == "-v" || a == "--verbose") { "debug".into() } else { "warn".into() };
    }
    if std::env::var_os("MMUX_LOG").is_none() {
        o.stderr = mmux_log::Stderr::Off;
    }
    mmux_log::init(o);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    init_logging(&args);
    if let Some(code) = multi_call(&args) {
        // stdin reader threads may still be blocked in read(2); don't wait for them.
        std::process::exit(code);
    }
    let cli = Cli::parse();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
    let code = rt.block_on(async move {
        match run(cli).await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("mmux: {e:#}");
                1
            }
        }
    });
    // stdin reader threads may still be blocked in read(2); don't wait for them.
    std::process::exit(code);
}

/// `mmux keys --list`: one line per command — usage, bindings, herdr action names.
fn keys_list() -> Result<i32> {
    use mmux_model::config::{default_config, parse_config};
    let path = mmux_core::connector::config::default_path();
    let user = std::fs::read_to_string(&path).ok().and_then(|t| parse_config(&path.display().to_string(), &t).0);
    let (km, _) = mmux_model::keymap::compile(&default_config(), user.as_ref());
    for e in km.list() {
        let usage = if e.args.is_empty() { e.name.clone() } else if e.args.starts_with(&e.name) { e.args.clone() } else { format!("{} {}", e.name, e.args) };
        println!("{usage}\n    {}", e.description);
        for b in &e.default_bindings {
            println!("    {b}");
        }
        if !e.herdr_aliases.is_empty() {
            println!("    actions: {}", e.herdr_aliases.join(", "));
        }
    }
    Ok(0)
}

async fn run(cli: Cli) -> Result<i32> {
    let cmd = match cli.cmd {
        Cmd::Skill { cmd: SkillCmd::Install { dir, print } } => return app::skill_install(dir, print),
        Cmd::Keys { .. } => return keys_list(),
        Cmd::App { socket, words } => return app::run_app_command(&words, socket.as_deref()),
        Cmd::External(words) => return app::run_app_command(&words, None),
        c => c,
    };
    let cli = Cli { verbose: cli.verbose, cmd };
    let reg = Registry::load_default().context("config")?;
    let ui: Ui = Arc::new(TerminalUi::new(cli.verbose || std::env::var_os("MMUX_VERBOSE").is_some()));
    match cli.cmd {
        Cmd::Hosts => {
            let hosts = reg.hosts();
            if hosts.is_empty() {
                println!("no hosts in {} (any ssh target works: mmux ls <host>)", mmux_core::connector::config::default_path().display());
            }
            let store = mmux_core::connector::transport::Store::default();
            // GH #4: a connector step with interactive = true works here but fails every connect in the app
            let path = mmux_core::connector::config::default_path();
            let interactive = mmux_model::config::interactive_steps(&path.display().to_string(), &std::fs::read_to_string(&path).unwrap_or_default());
            for h in hosts {
                let kind = reg.config.connector(&h.connect).map(|c| c.kind()).unwrap_or("?");
                let via = if h.connect == kind { String::new() } else { format!(" via {}", h.connect) };
                println!("{:<16} {:<8} {:<28} {}", h.name, kind, format!("{}{via}", h.target), quic::describe_host(&reg, &h.name, &store));
                if let Some(s) = interactive.iter().find(|s| s.connector == h.connect) {
                    println!("  ! in the app: {}", s.host_note());
                }
            }
            Ok(0)
        }
        Cmd::Pair { qr, hosts, all_hosts, label, ttl, addrs, json } => pair::run(&reg, &ui, pair::PairArgs { qr, hosts, all_hosts, addrs, json, label, ttl }).await,
        Cmd::Host { cmd: HostCmd::Test { name, no_install } } => hosttest::run(&reg, &name, !no_install, cli.verbose).await,
        Cmd::Host { cmd: HostCmd::Unpair { name } } => quic::unpair(&reg, &ui, &name).await,
        Cmd::Quic { cmd } => quic::run(&reg, &ui, cmd).await,
        Cmd::Ls { host } => {
            let host = host.unwrap_or_else(|| "local".into());
            let hc = connect(&reg, &host, &ui, false).await?;
            let sessions = hc.call::<m::SessionList>(&Empty {}).await?.sessions;
            if sessions.is_empty() {
                println!("{host}: no sessions");
            }
            for s in sessions {
                println!("{host}  {}  {}  {:?}  {} pane(s)", s.name, s.id, s.state, s.panes.len());
                for p in &s.panes {
                    println!("  pane {host}:{p}");
                }
            }
            hc.close();
            Ok(0)
        }
        Cmd::New { host, name, detached, cmd } => {
            let host = host.unwrap_or_else(|| "local".into());
            let hc = connect(&reg, &host, &ui, !detached).await?;
            let name = name.unwrap_or_else(|| format!("s{}", &ClientId::new().to_string()[20..]).to_lowercase());
            let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name, worktree: None, cwd: None }).await?;
            let size = attach::term_size().unwrap_or(Size { cols: 80, rows: 24 });
            let (kind, argv) = if cmd.is_empty() { (PaneKind::Shell, None) } else { (PaneKind::Command, Some(cmd)) };
            let (pane, ap) = hc.spawn(&PaneSpawnParams { session: s.id, kind, argv, cwd: None, env: None, size, private: false }).await?;
            if detached {
                println!("{host}:{}", pane.id);
                ap.detach().await.ok();
                hc.close();
                return Ok(0);
            }
            eprint!("[mmux: {host}:{} session {}]\r\n", pane.id, s.name);
            attach::attach(ap).await
        }
        Cmd::Attach { target } => {
            let (host, what) = split_target(&target);
            let hc = connect(&reg, host, &ui, true).await?;
            let pane = resolve_pane(&hc, what).await?;
            let ap = hc.attach(pane, attach::term_size()).await?;
            attach::attach(ap).await
        }
        Cmd::Send { target, text, escapes, enter } => {
            let (host, what) = split_target(&target);
            let hc = connect(&reg, host, &ui, false).await?;
            let pane = resolve_pane(&hc, what).await?;
            let mut bytes = if escapes { unescape(&text)? } else { text.into_bytes() };
            if enter {
                bytes.push(b'\r');
            }
            match hc.call::<m::PaneWrite>(&PaneWriteParams { pane, bytes: bytes.clone() }).await {
                Err(ConnError::Rpc(e)) if e.code == ErrorCode::UnknownMethod => {
                    // older daemon: attach + INPUT
                    let ap = hc.attach(pane, None).await?;
                    ap.input(&bytes).await?;
                    // let the INPUT frame go out before detaching
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    ap.detach().await.ok();
                }
                r => {
                    r?;
                }
            }
            hc.close();
            Ok(0)
        }
        Cmd::Kill { target, signal } => {
            let (host, what) = split_target(&target);
            if what.is_empty() {
                bail!("kill: need <host>:<pane|session>");
            }
            let hc = connect(&reg, host, &ui, false).await?;
            let sessions = hc.call::<m::SessionList>(&Empty {}).await?.sessions;
            if let Some(s) = sessions.iter().find(|s| s.name == what || s.id.to_string() == what) {
                hc.call::<m::SessionKill>(&SessionRef { session: s.id }).await?;
                println!("killed session {host}:{}", s.name);
            } else {
                let pane: PaneId = what.parse().map_err(|_| anyhow!("{host}: no pane or session {what:?}"))?;
                hc.call::<m::PaneKill>(&PaneKillParams { pane, signal }).await?;
                println!("killed pane {host}:{pane}");
            }
            hc.close();
            Ok(0)
        }
        Cmd::Forget { target } => {
            let (host, what) = split_target(&target);
            let hc = connect(&reg, host, &ui, false).await?;
            let sessions = hc.call::<m::SessionList>(&Empty {}).await?.sessions;
            let Some(s) = sessions.iter().find(|s| s.name == what || s.id.to_string() == what) else {
                bail!("{host}: no session {what:?}");
            };
            hc.call::<m::SessionForget>(&SessionRef { session: s.id }).await?;
            println!("forgot session {host}:{}", s.name);
            hc.close();
            Ok(0)
        }
        Cmd::Snapshot { target, text } => {
            let (host, what) = split_target(&target);
            let hc = connect(&reg, host, &ui, false).await?;
            let pane = resolve_pane(&hc, what).await?;
            let snap = hc.wait_client(Duration::from_secs(30)).await?.pane_snapshot(pane).await?;
            hc.close();
            use std::io::Write;
            if text {
                print!("{}", render_text(&snap)?);
            } else {
                std::io::stdout().write_all(&snap.bytes)?;
            }
            Ok(0)
        }
        Cmd::Skill { .. } | Cmd::App { .. } | Cmd::External(_) | Cmd::Keys { .. } => unreachable!("handled before config load"),
    }
}

/// Visible screen of a snapshot as text (trailing blanks trimmed).
pub fn render_text(s: &mmux_proto::methods::Snapshot) -> Result<String> {
    let mut t = mmux_vt::Terminal::new(s.size.cols.max(1), s.size.rows.max(1), 0).map_err(|e| anyhow!("vt: {e}"))?;
    t.feed(&s.bytes);
    let txt = t.text(mmux_vt::TextRange::Viewport);
    let mut lines: Vec<&str> = txt.lines().map(str::trim_end).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    Ok(lines.join("\n") + "\n")
}

/// `host:what` → (host, what). `what` may be empty.
fn split_target(t: &str) -> (&str, &str) { t.split_once(':').unwrap_or((t, "")) }

async fn connect(reg: &Registry, host: &str, ui: &Ui, reconnect: bool) -> Result<HostConn> {
    let h = reg.host(host);
    let connector = reg.connector_for(&h).map_err(|f| anyhow!("{f}"))?;
    let opts = ConnectOpts {
        client_name: "mmux-cli".into(),
        bootstrap: Some(BootstrapOpts::default()),
        reconnect,
        ..Default::default()
    };
    HostConn::connect(host, connector, ui.clone(), opts).await.map_err(|f| anyhow!("{host}: {f}"))
}

/// Pane id, session id or session name (first pane). Empty: first session.
async fn resolve_pane(hc: &HostConn, what: &str) -> Result<PaneId> {
    let sessions: Vec<Session> = hc.call::<m::SessionList>(&Empty {}).await?.sessions;
    if let Ok(p) = what.parse::<PaneId>() {
        if sessions.iter().any(|s| s.panes.contains(&p)) || !sessions.iter().any(|s| s.id.to_string() == what) {
            return Ok(p);
        }
    }
    let s = if what.is_empty() {
        sessions.first()
    } else {
        sessions.iter().find(|s| s.name == what || s.id.to_string() == what)
    };
    let Some(s) = s else { bail!("{}: no pane or session {what:?}", hc.name()) };
    s.panes.first().copied().ok_or_else(|| anyhow!("session {} has no panes", s.name))
}

fn unescape(s: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 == b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        match b[i] {
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'e' => out.push(0x1b),
            b'\\' => out.push(b'\\'),
            b'x' => {
                let hex = s.get(i + 1..i + 3).ok_or_else(|| anyhow!("bad \\x escape"))?;
                out.push(u8::from_str_radix(hex, 16).map_err(|_| anyhow!("bad \\x{hex}"))?);
                i += 2;
            }
            c => {
                out.push(b'\\');
                out.push(c);
            }
        }
        i += 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_and_escapes() {
        assert_eq!(split_target("atlas:work"), ("atlas", "work"));
        assert_eq!(split_target("atlas"), ("atlas", ""));
        assert_eq!(unescape(r"echo hi\r").unwrap(), b"echo hi\r");
        assert_eq!(unescape(r"\e[A\x41\\\q").unwrap(), b"\x1b[AA\\\\q");
        assert!(unescape(r"\x4").is_err());
    }
}
