//! Agents behind another program in a pane: an `ssh` / `mosh` / `et` session,
//! a tmux client, a GNU screen client (docs/agents.md §2 "Nested").
//!
//! ```text
//! pane root ─▶ procscan::foreground ─┬─ matches the table ─────────────────▶ local agent
//!                                    ├─ ssh/mosh/et HOST CMD… ─ CMD names an app ─▶ agent "on HOST"
//!                                    │                         (presence; state from OSC / screen)
//!                                    ├─ tmux client ─ its server: list-clients ─▶ the client's
//!                                    │     active pane ─▶ (recurse, depth ≤ 2)
//!                                    └─ screen client ─ its SCREEN child's windows ─▶ (recurse)
//! ```
//!
//! Presence only: what runs on another machine has no state here unless its
//! hooks print OSC 7501 through the session (they reach this pane's pty) or the
//! screen heuristic reads the pane. The ssh destination names the host
//! (`Found::via`); OSC from that pane is labelled with it too.

use std::{
    io::Read,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use mmux_proto::{agents::AgentTable, agents_match};

use super::procscan::{self, Fg};

/// What a pane runs, seen through ssh / tmux / screen.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Found {
    /// The table app, if one was found (`None`: the program in front, unmatched).
    pub app: Option<String>,
    /// The agent's process (local), else the program in front (ssh, tmux client).
    pub fg: Fg,
    /// The remote host when the agent (or the pane) is behind ssh / mosh / et.
    pub via: Option<String>,
    /// How it was reached, outermost first: `tmux`, `ssh box`.
    pub path: Vec<String>,
    /// An ssh / mosh / et session in the active pane of a tmux (on this machine)
    /// whose `allow-passthrough` is off: the remote hooks' OSC never gets
    /// through. The tmux server, to hint once per server ([`PASSTHROUGH_HINT`]).
    pub no_passthrough: Option<String>,
}

/// What the row says when [`Found::no_passthrough`] (once per tmux server).
pub const PASSTHROUGH_HINT: &str = "this tmux drops the agent's OSC: tmux set -g allow-passthrough on";

impl Found {
    /// `tmux › ssh box` (empty: a plain local program).
    pub fn note(&self) -> Option<String> { (!self.path.is_empty()).then(|| self.path.join(" › ")) }
}

/// Nesting followed at most (tmux in screen, ssh in tmux).
const MAX_DEPTH: usize = 2;
/// One tmux query at most this long (a hung server must not stall the scan).
const TMUX_TIMEOUT: Duration = Duration::from_millis(500);

/// The pane whose root process is `root`: its agent, wherever it runs, or the
/// program in front. `None`: the pane's shell is at its prompt.
pub fn detect(table: &AgentTable, root: u32) -> Option<Found> { scan(table, root, 0) }

fn scan(table: &AgentTable, root: u32, depth: usize) -> Option<Found> {
    let fg = procscan::foreground(root);
    if let Some(f) = &fg {
        if let Some(app) = agents_match::match_app(table, &f.argv) {
            return Some(Found { app: Some(app), fg: f.clone(), ..Found::default() });
        }
    }
    let from = fg.as_ref().map_or(root, |f| f.pid);
    let launched = procscan::launched(from);
    for l in &launched {
        if let Some(app) = agents_match::match_app(table, &l.argv) {
            return Some(Found { app: Some(app), fg: l.clone(), ..Found::default() });
        }
    }
    // the program in front, else one it (or a shell without job control: `sh -c 'ssh box; …'`)
    // launched in the same process group, when it is ssh / mosh / et / tmux / screen
    let mux = |argv: &[String]| matches!(agents_match::name_of(agents_match::unwrap_argv(argv)).as_str(), "tmux" | "screen");
    let nested = fg.iter().chain(&launched).find(|c| remote_of(&c.argv).is_some() || (depth < MAX_DEPTH && mux(&c.argv))).cloned();
    let Some(f) = nested else { return fg.map(|f| Found { app: None, fg: f, ..Found::default() }) };
    if let Some(r) = remote_of(&f.argv) {
        let app = remote_app(table, &r.command);
        let path = vec![format!("{} {}", r.kind, r.host)];
        return Some(Found { app, fg: Fg { cwd: None, ..f }, via: Some(r.host), path, no_passthrough: None });
    }
    let tmux = agents_match::name_of(agents_match::unwrap_argv(&f.argv)) == "tmux";
    let (kind, active) = if tmux { ("tmux", tmux_active_pane(&f)) } else { ("screen", None) };
    let inner: Vec<u32> = if tmux { active.iter().map(|a| a.0).collect() } else { screen_windows(&f) };
    let mut seen: Option<Found> = None;
    for p in inner {
        if let Some(mut x) = scan(table, p, depth + 1) {
            x.path.insert(0, kind.to_owned());
            // ssh in tmux's active pane: the remote hooks' OSC needs tmux's passthrough
            if let (Some((_, pane_id)), true, None) = (&active, x.via.is_some() && x.path.len() == 2, &x.no_passthrough) {
                if tmux_passthrough(&f, pane_id) == Some(false) {
                    x.no_passthrough = Some(tmux_server_key(&f));
                }
            }
            if x.app.is_some() {
                return Some(x);
            }
            seen.get_or_insert(x);
        }
    }
    // nothing matched inside: the client is in front (OSC anchors to it), labelled by what it shows
    let via = seen.as_ref().and_then(|s| s.via.clone());
    let no_passthrough = seen.as_ref().and_then(|s| s.no_passthrough.clone());
    let path = seen.map_or_else(|| vec![kind.to_owned()], |s| s.path);
    Some(Found { app: None, fg: f, via, path, no_passthrough })
}

// ---------------------------------------------------------------- ssh / mosh / et

/// A remote session program in front of a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    /// `ssh`, `mosh`, `et`.
    pub kind: &'static str,
    /// The destination without user, scheme or port: `ssh dev@box -p 22` → `box`.
    pub host: String,
    /// The remote command's words (empty: an interactive login).
    pub command: Vec<String>,
}

/// `ssh` options that take a value (OpenSSH ssh(1)).
const SSH_ARG: &str = "BbcDEeFIiJLlmOoPpQRSWw";

/// `argv` as an ssh / mosh / et session, if it is one.
pub fn remote_of(argv: &[String]) -> Option<Remote> {
    let argv = agents_match::unwrap_argv(argv);
    match agents_match::name_of(argv).as_str() {
        "ssh" => ssh(argv.get(1..)?),
        "mosh" => {
            // `mosh` is a perl script: name_of skipped the interpreter, so skip it too
            let i = argv.iter().position(|a| a.rsplit('/').next() == Some("mosh"))?;
            mosh(argv.get(i + 1..)?)
        }
        // what `mosh` execs: `mosh-client -# '<mosh args> |' IP PORT`
        "mosh-client" => {
            let a = argv.get(1)?.strip_prefix("-#")?;
            let words: Vec<String> = a.split_whitespace().map(str::to_owned).collect();
            let words = words.strip_suffix(&["|".to_owned()]).unwrap_or(&words);
            mosh(words)
        }
        "et" => et(argv.get(1..)?),
        _ => None,
    }
}

fn host_of(dest: &str) -> String {
    let d = dest.strip_prefix("ssh://").unwrap_or(dest);
    let d = d.rsplit_once('@').map_or(d, |(_, h)| h);
    let d = if dest.starts_with("ssh://") || d.matches(':').count() == 1 { d.split(':').next().unwrap_or(d) } else { d };
    d.trim_start_matches('[').trim_end_matches(']').to_owned()
}

fn ssh(args: &[String]) -> Option<Remote> {
    let (mut host, mut i) = (None, 0);
    let mut no_cmd = false;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if a == "--" {
            if host.is_none() {
                host = args.get(i).cloned();
                i += 1;
            }
            break;
        }
        if let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty()) {
            for (k, c) in flags.char_indices() {
                if matches!(c, 'N' | 'W' | 's') {
                    no_cmd = true; // no remote command, or a subsystem / forward
                }
                if SSH_ARG.contains(c) {
                    if k + c.len_utf8() == flags.len() {
                        i += 1; // the value is the next argument
                    }
                    break;
                }
            }
            continue;
        }
        if host.is_none() {
            host = Some(a.clone()); // OpenSSH keeps reading options after the destination
            continue;
        }
        i -= 1;
        break;
    }
    let host = host_of(&host?);
    let command = if no_cmd { Vec::new() } else { args[i.min(args.len())..].to_vec() };
    Some(Remote { kind: "ssh", host, command })
}

fn mosh(args: &[String]) -> Option<Remote> {
    const ARG: &[&str] = &["--client", "--server", "--ssh", "--port", "--predict", "--family", "--bind-server", "--experimental-remote-ip", "-p"];
    let mut it = args.iter();
    let mut host = None;
    while let Some(a) = it.next() {
        if a == "--" {
            break;
        }
        if a.starts_with('-') {
            if ARG.contains(&a.as_str()) {
                it.next();
            }
            continue;
        }
        if host.is_none() {
            host = Some(a.clone());
            continue;
        }
        let mut command = vec![a.clone()];
        command.extend(it.cloned());
        return Some(Remote { kind: "mosh", host: host_of(&host?), command });
    }
    let host = host.or_else(|| it.next().cloned())?;
    Some(Remote { kind: "mosh", host: host_of(&host), command: it.cloned().collect() })
}

fn et(args: &[String]) -> Option<Remote> {
    const ARG: &[&str] = &["-p", "--port", "-t", "--tunnel", "-r", "--reversetunnel", "-j", "--jumphost", "--jport", "-u", "--serverfifo", "--terminal-path", "-l", "--logdir", "-v", "--verbose"];
    let (mut host, mut command) = (None, Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(c) = a.strip_prefix("--command=") {
            command = vec![c.to_owned()];
        } else if a == "-c" || a == "--command" {
            command = it.next().cloned().into_iter().collect();
        } else if a.starts_with('-') {
            if ARG.contains(&a.as_str()) && !a.contains('=') {
                it.next();
            }
        } else if host.is_none() {
            host = Some(a.clone());
        }
    }
    Some(Remote { kind: "et", host: host_of(&host?), command })
}

/// Shell words of a remote command line (the remote shell joins ssh's
/// arguments with spaces); `;` `&&` `||` `|` `&` `(` `)` are separators,
/// returned as their own words. Quotes are removed, not interpreted further.
fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut q: Option<char> = None;
    let mut chars = line.chars().peekable();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            out.push(std::mem::take(cur));
        }
    };
    while let Some(c) = chars.next() {
        match (q, c) {
            (Some(o), c) if c == o => q = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => q = Some(c),
            (None, '\\') => cur.extend(chars.next()),
            (None, c) if c.is_whitespace() => flush(&mut cur, &mut out),
            (None, ';' | '(' | ')') => {
                flush(&mut cur, &mut out);
                out.push(";".into());
            }
            (None, '&' | '|') => {
                flush(&mut cur, &mut out);
                if chars.peek() == Some(&c) {
                    chars.next();
                }
                out.push(";".into());
            }
            (None, c) => cur.push(c),
        }
    }
    flush(&mut cur, &mut out);
    out
}

/// The app a remote command starts: the first command (`cmd`, `cd x && cmd`,
/// `exec env A=1 cmd`, `bash -lc 'cmd'`) that matches the table.
pub fn remote_app(table: &AgentTable, command: &[String]) -> Option<String> { app_in(table, &command.join(" "), 0) }

fn app_in(table: &AgentTable, line: &str, depth: usize) -> Option<String> {
    let w = words(line);
    for cmd in w.split(|x| x == ";") {
        let mut s = cmd;
        while let Some(first) = s.first() {
            let skip = matches!(first.as_str(), "exec" | "command" | "nohup" | "time" | "builtin") || (first.contains('=') && !first.starts_with('-'));
            if !skip {
                break;
            }
            s = &s[1..];
        }
        if s.is_empty() {
            continue;
        }
        if let Some(app) = agents_match::match_app(table, s) {
            return Some(app);
        }
        // `sh -c 'claude …'`, `bash -lc "…"`
        let shell = matches!(agents_match::name_of(s).as_str(), "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish");
        if shell && depth < 2 {
            if let Some(i) = s.iter().position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c')) {
                if let Some(app) = s.get(i + 1).and_then(|inner| app_in(table, inner, depth + 1)) {
                    return Some(app);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------- tmux

/// `tmux …` for the server a tmux client talks to: its `-S` / `-L` socket,
/// else the default one under the client's `TMUX_TMPDIR`, with the client's
/// own tmux binary.
fn tmux_cmd(client: &Fg) -> Command {
    let exe = procscan::exe(client.pid).filter(|e| e.rsplit('/').next().is_some_and(|b| b.starts_with("tmux"))).unwrap_or_else(|| "tmux".into());
    let mut cmd = Command::new(exe);
    cmd.args(tmux_socket_args(&client.argv));
    // never the server mmuxd itself may run under
    cmd.env_remove("TMUX");
    match procscan::env_var(client.pid, "TMUX_TMPDIR") {
        Some(d) => cmd.env("TMUX_TMPDIR", d),
        None => cmd.env_remove("TMUX_TMPDIR"),
    };
    cmd
}

/// The pane a tmux client shows: its pid and id (`%3`), from that client's
/// server. `None`: not attached, no server, too slow.
pub fn tmux_active_pane(client: &Fg) -> Option<(u32, String)> {
    let mut cmd = tmux_cmd(client);
    cmd.args(["list-clients", "-F", "#{client_pid} #{pane_pid} #{pane_id}"]);
    let out = run(cmd, TMUX_TIMEOUT)?;
    out.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        (w.next()?.parse::<u32>().ok()? == client.pid).then_some(())?;
        Some((w.next()?.parse().ok()?, w.next()?.to_owned()))
    })
}

/// Whether tmux passes DCS passthrough (OSC from the programs in it) on in
/// pane `pane_id` (`allow-passthrough`, tmux ≥ 3.3, inherited values
/// included). `None`: unknown (older tmux, no answer). Never changes it.
pub fn tmux_passthrough(client: &Fg, pane_id: &str) -> Option<bool> {
    let mut cmd = tmux_cmd(client);
    cmd.args(["show-options", "-pAqv", "-t", pane_id, "allow-passthrough"]);
    match run(cmd, TMUX_TIMEOUT)?.trim() {
        "off" => Some(false),
        "on" | "all" => Some(true),
        _ => None,
    }
}

/// One tmux server, as the client reaches it (binary, socket, `TMUX_TMPDIR`).
fn tmux_server_key(client: &Fg) -> String {
    let exe = procscan::exe(client.pid).unwrap_or_default();
    let tmp = procscan::env_var(client.pid, "TMUX_TMPDIR").unwrap_or_default();
    format!("{exe} {} {tmp}", tmux_socket_args(&client.argv).join(" "))
}

/// The client's `-S path` / `-L name` (global options come before the command).
pub fn tmux_socket_args(argv: &[String]) -> Vec<String> {
    let argv = agents_match::unwrap_argv(argv);
    let mut out = Vec::new();
    let mut i = 1;
    while i < argv.len() {
        let a = &argv[i];
        let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty() && *a != "--") else { break };
        for (k, c) in flags.char_indices() {
            if "cfLSTx".contains(c) {
                let rest = &flags[k + 1..];
                let val = if rest.is_empty() {
                    i += 1;
                    argv.get(i).cloned()
                } else {
                    Some(rest.to_owned())
                };
                if let (Some(v), true) = (val, c == 'S' || c == 'L') {
                    out = vec![format!("-{c}"), v];
                }
                break;
            }
        }
        i += 1;
    }
    out
}

/// stdout of `cmd` if it exits 0 within `limit` (killed otherwise).
fn run(mut cmd: Command, limit: Duration) -> Option<String> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let mut s = String::new();
                child.stdout.take()?.read_to_string(&mut s).ok()?;
                return st.success().then_some(s);
            }
            Ok(None) if t0.elapsed() < limit => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

// ---------------------------------------------------------------- GNU screen

/// The window processes of a screen client's session: under its `SCREEN`
/// child when the client started the session (setuid root on some systems, like
/// the `login` it runs each window through, so their argv can't be read: every
/// child two and three levels down is a candidate; the scan keeps only this
/// user's), else (`screen -r` / `-x` to an older session) under the server that
/// [`screen_server`] finds from the session sockets.
fn screen_windows(client: &Fg) -> Vec<u32> {
    let mut servers = procscan::child_pids(client.pid);
    if servers.is_empty() {
        servers.extend(screen_server(client));
    }
    let mut out = Vec::new();
    for server in servers {
        for w in procscan::child_pids(server) {
            out.push(w);
            out.extend(procscan::child_pids(w));
        }
    }
    out
}

/// The session name a `screen -r` / `-x` / `-R` / `-D` client asks for
/// (`None`: any; `screen -r` with one session attaches to it).
pub fn screen_target(argv: &[String]) -> Option<String> {
    let argv = agents_match::unwrap_argv(argv);
    let mut it = argv.iter().skip(1).peekable();
    while let Some(a) = it.next() {
        let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty()) else { continue };
        if flags.starts_with(['r', 'x', 'R', 'D', 'd']) || flags.ends_with(['r', 'x', 'R', 'D', 'd']) {
            if let Some(n) = it.peek().filter(|n| !n.starts_with('-')) {
                return Some((*n).clone());
            }
        }
        // options that take a value
        if matches!(flags, "S" | "c" | "e" | "h" | "L" | "Logfile" | "p" | "s" | "T" | "t") {
            it.next();
        }
    }
    None
}

/// One variable of the client's environment, else of its nearest ancestor that
/// has it (macOS's screen client wipes its own environment block; the shell it
/// was started from still has it).
fn env_up(pid: u32, key: &str) -> Option<String> {
    let mut p = Some(pid);
    for _ in 0..4 {
        let cur = p?;
        if let Some(v) = procscan::env_var(cur, key).filter(|v| !v.is_empty()) {
            return Some(v);
        }
        p = procscan::parent(cur);
    }
    None
}

/// Directories GNU screen keeps its session sockets in, for the client's user:
/// `$SCREENDIR`, else the build defaults: `/run/screen/S-$USER`
/// (Debian/Ubuntu), `$TMPDIR/.screen` (macOS), `/tmp/screens/S-$USER`,
/// `/tmp/uscreens/S-$USER`.
fn screen_dirs(client: u32) -> Vec<std::path::PathBuf> {
    if let Some(d) = env_up(client, "SCREENDIR") {
        return vec![d.into()];
    }
    let user = env_up(client, "USER").or_else(|| env_up(client, "LOGNAME")).or_else(|| std::env::var("USER").ok()).unwrap_or_default();
    let tmp = env_up(client, "TMPDIR").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let mut v: Vec<std::path::PathBuf> = ["/run/screen", "/var/run/screen", "/tmp/screens", "/tmp/uscreens"].iter().map(|d| std::path::Path::new(d).join(format!("S-{user}"))).collect();
    v.push(tmp.join(".screen"));
    v
}

/// The `SCREEN` server a `screen -r` client is attached to. Each session is a
/// socket `<server pid>.<name>` in [`screen_dirs`]; the client's target
/// ([`screen_target`]: a name, a pid, or `pid.name`, or a prefix of one) picks
/// it, attached ones first (screen sets the socket's owner-execute bit while a
/// client is attached). No socket found (macOS: screen wipes its processes'
/// environment, so a `$SCREENDIR` can't be read back): this user's `SCREEN`
/// processes, named by the `$STY` (`pid.name`) their windows run with. Several
/// left: the one whose server holds the client's terminal open (Linux,
/// `/proc/<pid>/fd`), else none.
fn screen_server(client: &Fg) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    let target = screen_target(&client.argv);
    let hit = |name: &str| {
        let (pid, sess) = name.split_once('.')?;
        let pid = pid.parse::<u32>().ok()?;
        target.as_deref().is_none_or(|t| name.starts_with(t) || sess.starts_with(t) || pid.to_string() == t).then_some(pid)
    };
    let mut found: Vec<(u32, bool)> = Vec::new();
    for dir in screen_dirs(client.pid) {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Some(pid) = hit(&e.file_name().to_string_lossy()) else { continue };
            let attached = e.metadata().is_ok_and(|m| m.permissions().mode() & 0o100 != 0);
            if procscan::alive(pid) {
                found.push((pid, attached));
            }
        }
        if !found.is_empty() {
            break;
        }
    }
    if found.is_empty() {
        for server in procscan::named("SCREEN") {
            let sty = procscan::child_pids(server).into_iter().flat_map(|w| std::iter::once(w).chain(procscan::child_pids(w))).find_map(|w| procscan::env_var(w, "STY"));
            if sty.as_deref().and_then(hit) == Some(server) {
                found.push((server, false));
            }
        }
    }
    if found.iter().any(|f| f.1) {
        found.retain(|f| f.1);
    }
    match found[..] {
        [] => None,
        [(pid, _)] => Some(pid),
        _ => {
            let tty = procscan::tty_of(client.pid)?;
            found.into_iter().map(|f| f.0).find(|p| procscan::has_open(*p, &tty))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<String> { s.split_whitespace().map(str::to_owned).collect() }

    fn r(kind: &'static str, host: &str, cmd: &str) -> Option<Remote> { Some(Remote { kind, host: host.into(), command: v(cmd) }) }

    #[test]
    fn ssh_destination_and_command() {
        assert_eq!(remote_of(&v("ssh box")), r("ssh", "box", ""));
        assert_eq!(remote_of(&v("/usr/bin/ssh -t dev@box claude")), r("ssh", "box", "claude"));
        assert_eq!(remote_of(&v("ssh -p 2222 -i k -o A=b -tt box -- codex resume")), r("ssh", "box", "codex resume"));
        assert_eq!(remote_of(&v("ssh -p2222 -F cfg box -t claude --x")), r("ssh", "box", "claude --x"));
        assert_eq!(remote_of(&v("ssh ssh://dev@box:2200 ls")), r("ssh", "box", "ls"));
        assert_eq!(remote_of(&v("ssh -N -L 1:a:2 box")), r("ssh", "box", ""));
        assert_eq!(remote_of(&v("env TERM=x ssh box claude")), r("ssh", "box", "claude"));
        assert_eq!(remote_of(&v("ssh")), None);
        assert_eq!(remote_of(&v("sshd -D")), None);
    }

    #[test]
    fn mosh_and_et() {
        assert_eq!(remote_of(&v("/usr/bin/perl /opt/homebrew/bin/mosh --ssh=ssh -p 60001 dev@box -- claude")), r("mosh", "box", "claude"));
        assert_eq!(remote_of(&v("mosh box codex")), r("mosh", "box", "codex"));
        let client = vec!["mosh-client".to_owned(), "-# box -- claude |".to_owned(), "10.0.0.2".into(), "60001".into()];
        assert_eq!(remote_of(&client), r("mosh", "box", "claude"));
        let et = vec!["et".to_owned(), "-c".into(), "cd src && claude".into(), "dev@box:2022".into()];
        assert_eq!(remote_of(&et).map(|r| (r.host, r.command)), Some(("box".into(), vec!["cd src && claude".to_owned()])));
    }

    #[test]
    fn remote_command_names_the_app() {
        let t = agents_match::default_table();
        let app = |c: &str| remote_app(&t, &[c.to_owned()]);
        assert_eq!(app("claude"), Some("claude".into()));
        assert_eq!(app("codex resume --last"), Some("codex".into()));
        assert_eq!(app("cd ~/src/x && exec env A=1 claude"), Some("claude".into()));
        assert_eq!(app("bash -lc 'cd x; codex'"), Some("codex".into()));
        assert_eq!(app("/home/dev/.local/bin/claude --script work:1"), Some("claude".into()));
        assert_eq!(app("cat claude.md"), None, "an argument is not a command");
        assert_eq!(app("tmux attach"), None);
        assert_eq!(app(""), None);
    }

    #[test]
    fn tmux_sockets() {
        assert_eq!(tmux_socket_args(&v("tmux")), Vec::<String>::new());
        assert_eq!(tmux_socket_args(&v("tmux -L work attach -t x")), v("-L work"));
        assert_eq!(tmux_socket_args(&v("/opt/homebrew/bin/tmux -f /dev/null -S /tmp/s new -s x")), v("-S /tmp/s"));
        assert_eq!(tmux_socket_args(&v("tmux -2u -S/tmp/s a")), v("-S /tmp/s"));
        assert_eq!(tmux_socket_args(&v("tmux new -S notasocket")), Vec::<String>::new());
    }
}
