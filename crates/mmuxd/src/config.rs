//! Daemon config: `~/.config/mmux/daemon.toml` (or `$XDG_CONFIG_HOME/mmux/daemon.toml`).
//!
//! ```toml
//! [restore]
//! scrollback = true        # false: never write pane screens/scrollback to disk
//! max_lines = 10000        # scrollback lines kept in panes/<id>.vt
//!
//! [restore.programs]       # merged over the defaults below
//! nvim   = "nvim -S {session_file}"
//! claude = "claude --continue"
//! herdr  = "herdr"
//! ssh    = "{argv}"
//! "*"    = "shell"
//!
//! [daemon]
//! exit_empty = false       # true: exit when no sessions and no clients remain (§15)
//!
//! [quic]                 # H2: QUIC listener, off unless listen is set
//! listen = "[::]:7787"     # same as `serve --quic`; dir = identity + authorized_clients
//! provision = true         # false: `quic-provision` (the Mac's automatic QUIC setup over ssh) refuses to enable it
//!
//! [agents]                 # agent detection table (harness/agents/CONTRACTS.md §4); overrides the app's
//! heuristics = false
//!
//! [paste]                  # pasted/dropped files in the paste dir (harness/agents/CONTRACTS.md §10)
//! keep_days = 7            # older files are deleted (and oldest-first above 512 MiB)
//!
//! [git]
//! watch_budget = 200000    # above this many files a worktree is polled instead (§8)
//! poll_interval_ms = 5000  # polling period for over-budget worktrees
//!
//! [git.worktree_roots]     # per repo (main worktree path): where worktree.create puts new worktrees
//! "~/src/app" = "~/src/app-worktrees"
//!
//! [apps]                   # fleet apps (harness/apps/CONTRACTS.md)
//! enabled = true           # false: refuse app/fleet/bundle/net methods (reason old_daemon), as an old daemon would
//! ```
//!
//! Restore safety (§15, §16): a `{argv}` rule re-runs the saved command line
//! only when it is resumable ([`argv_resumable`]); saved command lines are
//! redacted ([`redact_command`]).

use std::{collections::BTreeMap, path::PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    pub restore: RestoreConfig,
    pub daemon: DaemonSection,
    pub git: GitSection,
    pub quic: QuicSection,
    /// `[agents]`: the agent detection table on this host; overrides the app's key by key.
    pub agents: Option<mmux_proto::agents::AgentTable>,
    /// `[paste]`: retention of uploaded paste files.
    pub paste: PasteDaemonSection,
    /// `[apps]`: fleet apps on this daemon.
    pub apps: AppsSection,
    #[serde(skip)] pub agent_sessions: crate::agents::sessions::SessionsConfig, // f49: [agents] keep_exited_ms, human_idle_ms (read beside the detection table)
    /// `[net]`: link sessions to fabric hubs. // f57
    pub net: NetSection, // f57
}

/// `[net]` in daemon.toml (f57): redial and liveness timers of this daemon's hub links. The
/// heartbeat itself is the fabric's (`heartbeat` in the signed network doc).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct NetSection {
    /// Longest wait between redials of a lost link (ms, ±20 % jitter; doubling from 250 ms), so a
    /// hub that is reachable again is redialed within about this long (`net::REDIAL_MAX`).
    pub redial_max_ms: u64,
    /// A link is `stale` (not `up`) when the hub has not answered a ping for this long (ms);
    /// 0 = 2 × the fabric heartbeat (`net::stale_after`).
    pub stale_after_ms: u64,
}

impl Default for NetSection {
    fn default() -> Self { Self { redial_max_ms: crate::net::REDIAL_MAX.as_millis() as u64, stale_after_ms: 0 } }
}

/// `[apps]` in daemon.toml.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct AppsSection {
    /// `false`: app, fleet, bundle and net methods fail like on an old daemon (reason `old_daemon`).
    pub enabled: bool,
    /// How often expired queue leases go back to ready (ms; `mmux_appstate::queue::EXPIRE_EVERY_MS`). // f47
    pub queue_expire_ms: u64, // f47
    /// How long a stream's one-shot socket waits for its service (ms; `apps::streams::ACCEPT_WAIT`). // f47
    pub stream_accept_ms: u64, // f47
    /// After one side's EOF, how long a stream waits for the other side's last bytes (ms; `streams::EOF_GRACE`). // f47
    pub stream_eof_grace_ms: u64, // f47
    /// First restart delay of a crashed service, doubling per crash (ms; `SupervisorOpts::backoff_base_ms`). // f41
    pub restart_backoff_ms: u64, // f41
    /// How long after a service starts its first health check runs (ms; `SupervisorOpts::health_grace_ms`). // f41
    pub health_grace_ms: u64, // f41
    /// The largest blob this machine stores or fetches (bytes; docs/apps.md §16). Default 2 GiB.
    pub blob_max_bytes: u64,
    /// Ceiling on any app's `[blobs] quota_mb` on this machine. Default 10240 (10 GiB).
    pub blob_quota_ceiling_mb: u64,
    /// Ceiling on any app's `[blobs] ttl` on this machine (ms). Default 30 days.
    pub blob_ttl_ceiling_ms: u64,
    /// How often unpinned blobs past their ttl are collected (ms; 0 = only `mmux blobs gc`). Default 10 min.
    pub blob_gc_ms: u64,
}

impl Default for AppsSection {
    fn default() -> Self { Self { enabled: true, queue_expire_ms: mmux_appstate::queue::EXPIRE_EVERY_MS, stream_accept_ms: crate::apps::streams::ACCEPT_WAIT.as_millis() as u64, stream_eof_grace_ms: crate::streams::EOF_GRACE.as_millis() as u64, restart_backoff_ms: crate::apps::supervisor::SupervisorOpts::default().backoff_base_ms, health_grace_ms: crate::apps::supervisor::SupervisorOpts::default().health_grace_ms, blob_max_bytes: 2 << 30, blob_quota_ceiling_mb: 10_240, blob_ttl_ceiling_ms: 30 * 86_400_000, blob_gc_ms: 600_000 } } // f47, f41: restart_backoff_ms, health_grace_ms; blobs (§16)
}

/// `[paste]` in daemon.toml.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct PasteDaemonSection {
    /// Paste files older than this are deleted (at start + hourly).
    pub keep_days: u32,
}

impl Default for PasteDaemonSection {
    fn default() -> Self { Self { keep_days: 7 } }
}

/// `[quic]` (H2): QUIC listener address and identity/pin directory.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct QuicSection {
    /// `tailnet:<port>` (this host's Tailscale addresses, followed as they come and
    /// go; what provisioning writes), `addr:port` / `port`; unset = no QUIC listener.
    pub listen: Option<String>,
    /// Identity + `authorized_clients` dir (default `~/.config/mmux/quic`).
    pub dir: Option<String>,
    /// `false`: `mmuxd quic-provision` (run over ssh by clients with `transport = "auto"`)
    /// leaves the listener off; clients stay on ssh. Unset = allowed.
    pub provision: Option<bool>,
}

/// `[git]`: watcher budget and per-repo worktree roots (§8).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct GitSection {
    pub watch_budget: usize,
    pub poll_interval_ms: u64,
    /// Main worktree path → worktree root. `~` expands to the home dir.
    pub worktree_roots: BTreeMap<String, String>,
}

impl Default for GitSection {
    fn default() -> Self { Self { watch_budget: 200_000, poll_interval_ms: 5_000, worktree_roots: BTreeMap::new() } }
}

pub fn expand_home(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => crate::paths::home().join(rest),
        None if p == "~" => crate::paths::home(),
        None => PathBuf::from(p),
    }
}

impl GitSection {
    /// Apply to the git service config (keys canonicalized like repo paths).
    pub fn apply(&self, c: &mut mmux_git::Config) {
        c.watch_budget = self.watch_budget;
        c.poll_interval = std::time::Duration::from_millis(self.poll_interval_ms.max(100));
        for (repo, root) in &self.worktree_roots {
            let repo = expand_home(repo);
            let repo = repo.canonicalize().unwrap_or(repo);
            c.worktree_roots.insert(repo, expand_home(root));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct DaemonSection {
    pub exit_empty: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct RestoreConfig {
    pub scrollback: bool,
    pub max_lines: usize,
    pub programs: BTreeMap<String, String>,
}

pub fn default_programs() -> BTreeMap<String, String> {
    [
        ("nvim", "nvim -S {session_file}"),
        ("claude", "claude --continue"),
        ("herdr", "herdr"),
        ("ssh", "{argv}"),
        ("*", "shell"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect()
}

impl Default for RestoreConfig {
    fn default() -> Self { Self { scrollback: true, max_lines: 10_000, programs: default_programs() } }
}


impl DaemonConfig {
    pub fn path() -> PathBuf {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::paths::home().join(".config"))
            .join("mmux/daemon.toml")
    }

    pub fn parse(s: &str) -> Result<Self, toml::de::Error> {
        let mut c: DaemonConfig = toml::from_str(s)?;
        c.agent_sessions = crate::agents::sessions::SessionsConfig::from_toml(s); // f49
        // user rules override defaults, defaults fill the rest
        let mut p = default_programs();
        p.extend(std::mem::take(&mut c.restore.programs));
        c.restore.programs = p;
        Ok(c)
    }

    /// Load the file; missing → defaults; invalid → defaults + warning.
    pub fn load() -> Self {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(s) => Self::parse(&s).unwrap_or_else(|e| {
                tracing::warn!(path = %path.display(), err = %e, "daemon.toml invalid; using defaults");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }
}

/// The resume action for a pane whose foreground program was `program`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreAction {
    /// Start the shell; if a command was running, show "was running" only.
    Shell,
    /// Start the shell and run this command line in it.
    Run(String),
}

/// Pick the rule for `program` (basename) and expand `{session_file}`,
/// `{argv}` (the command line that was running) and `{cwd}`.
/// A rule needing a missing `{session_file}` falls back to the bare program.
/// A `{argv}` rule applies only to a resumable command line
/// ([`argv_resumable`]); anything else is shown as "was running" and never
/// re-run (§15, review-2 F8).
pub fn restore_action(
    programs: &BTreeMap<String, String>,
    program: Option<&str>,
    argv: Option<&str>,
    session_file: Option<&str>,
    cwd: &str,
) -> RestoreAction {
    let Some(prog) = program.map(|p| p.rsplit('/').next().unwrap_or(p).trim_start_matches('-')) else {
        return RestoreAction::Shell;
    };
    let rule = programs.get(prog).or_else(|| programs.get("*")).map(String::as_str).unwrap_or("shell");
    if rule.trim() == "shell" {
        return RestoreAction::Shell;
    }
    if rule.contains("{session_file}") && session_file.is_none() {
        return RestoreAction::Run(prog.to_owned());
    }
    if rule.contains("{argv}") && !argv.is_some_and(|a| argv_resumable(prog, a)) {
        return RestoreAction::Shell;
    }
    let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let cmd = rule
        .replace("{session_file}", &session_file.map(q).unwrap_or_default())
        .replace("{argv}", argv.unwrap_or_default())
        .replace("{cwd}", &q(cwd));
    RestoreAction::Run(cmd)
}

/// Text that replaces secrets in saved command lines.
pub const REDACTED: &str = "‹redacted›";

/// Can this command line be started again as-is after a restore? It must be
/// one plain invocation of `prog` (no shell operators, substitutions,
/// redirections, leading env assignments or redacted parts), and for `ssh`,
/// an interactive login: `ssh host 'cmd'` is a one-shot remote command and is
/// never re-run.
pub fn argv_resumable(prog: &str, line: &str) -> bool {
    if line.contains(REDACTED) || line.chars().any(|c| matches!(c, ';' | '&' | '|' | '<' | '>' | '`' | '$' | '\n' | '(' | ')')) {
        return false;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    let Some(first) = words.first() else { return false };
    if first.rsplit('/').next() != Some(prog) {
        return false;
    }
    if prog == "ssh" {
        return ssh_is_interactive(&words[1..]);
    }
    true
}

/// `ssh` args (after the program): an interactive session has a destination
/// and nothing after it, and no mode flags that make it non-interactive.
fn ssh_is_interactive(args: &[&str]) -> bool {
    // options that take a value (OpenSSH)
    const WITH_ARG: &str = "BbcDEeFIiJLlmOoPpQRSWw";
    let mut i = 0;
    let mut dest = None;
    while i < args.len() {
        let a = args[i];
        if a == "--" {
            dest = args.get(i + 1).copied();
            i += 2;
            break;
        }
        if let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty()) {
            for (k, c) in flags.char_indices() {
                if matches!(c, 'O' | 'W' | 'f' | 's') {
                    return false; // control/stdio-forward/background/subsystem
                }
                if WITH_ARG.contains(c) {
                    if k + c.len_utf8() == flags.len() {
                        i += 1; // value is the next word
                    }
                    break;
                }
            }
            i += 1;
            continue;
        }
        dest = Some(a);
        i += 1;
        break;
    }
    dest.is_some() && i >= args.len()
}

/// Redact secrets from a command line before it is saved (§16, review-2
/// F9): values of env assignments (`FOO=bar cmd`, `export FOO=bar`),
/// password/token options (`--password=x`, `--token x`, `-pPASS`), URL
/// credentials (`https://user:pw@host`), bearer tokens and well-known token
/// formats (`ghp_…`, `github_pat_…`, `glpat-…`, `sk-…`, `xox?-…`, `AKIA…`).
pub fn redact_command(line: &str) -> String {
    let mut out = Vec::new();
    let mut redact_next = false;
    let mut prog: Option<String> = None;
    for word in line.split(' ') {
        if word.is_empty() {
            out.push(String::new());
            continue;
        }
        // `a=1;` / `cmd;` : keep the separator, and a new command starts after it
        let core = word.trim_end_matches(';');
        let sep = &word[core.len()..];
        let n = out.len();
        redact_word(core, &mut out, &mut redact_next, &mut prog);
        if !sep.is_empty() {
            if let Some(last) = out.get_mut(n) {
                last.push_str(sep);
            } else {
                out.push(sep.to_owned());
            }
            prog = None;
            redact_next = false;
        }
    }
    out.join(" ")
}

fn redact_word(w: &str, out: &mut Vec<String>, redact_next: &mut bool, prog: &mut Option<String>) {
    const SECRET_OPTS: [&str; 10] =
        ["--password", "--passwd", "--token", "--secret", "--api-key", "--apikey", "--auth", "--access-token", "--client-secret", "--key"];
    const PREFIXES: [&str; 11] = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "glpat-", "sk-", "xoxb-", "xoxp-", "AKIA"];
    if w.is_empty() {
        return;
    }
    if *redact_next {
        *redact_next = false;
        out.push(REDACTED.to_owned());
        return;
    }
    let bare = w.trim_matches(|c| c == '\'' || c == '"');
    // NAME=value (env assignment before a command, or `export NAME=value`)
    let assigning = prog.as_deref().is_none_or(|p| matches!(p, "export" | "env" | "declare" | "typeset" | "local" | "readonly" | "set" | "setenv"));
    if let Some((name, _)) = bare.split_once('=').filter(|_| assigning) {
        if !name.is_empty() && !name.starts_with('-') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit()) {
            out.push(format!("{name}={REDACTED}"));
            return;
        }
    }
    let lower = bare.to_ascii_lowercase();
    if let Some(opt) = SECRET_OPTS.iter().find(|o| lower == **o || lower.starts_with(&format!("{o}="))) {
        if lower == *opt {
            out.push(w.to_owned());
            *redact_next = true;
        } else {
            out.push(format!("{}={REDACTED}", &bare[..opt.len()]));
        }
        return;
    }
    let p = prog.as_deref().unwrap_or("");
    if matches!(p, "mysql" | "mysqldump" | "mariadb" | "mysqladmin") && bare.starts_with("-p") && bare.len() > 2 {
        out.push(format!("-p{REDACTED}"));
        return;
    }
    if lower == "bearer" || lower == "authorization:" || lower == "token" {
        out.push(w.to_owned());
        *redact_next = lower != "authorization:";
        return;
    }
    if let Some(i) = bare.find("://") {
        let rest = &bare[i + 3..];
        if let Some(at) = rest.find('@') {
            let cred = &rest[..at];
            if let Some((user, _)) = cred.split_once(':') {
                out.push(format!("{}{user}:{REDACTED}{}", &bare[..i + 3], &rest[at..]));
                return;
            }
        }
    }
    let tok = bare.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
    if PREFIXES.iter().any(|pre| tok.starts_with(pre) && tok.len() >= pre.len() + 8) || (tok.starts_with("eyJ") && tok.matches('.').count() == 2) {
        out.push(REDACTED.to_owned());
        return;
    }
    if matches!(bare, "&&" | "||" | "|") {
        *prog = None; // next command
    } else if prog.is_none() {
        *prog = Some(bare.rsplit('/').next().unwrap_or(bare).to_owned());
    }
    out.push(w.to_owned());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_merge() {
        let c = DaemonConfig::parse("[restore]\nscrollback = false\nmax_lines = 500\n[restore.programs]\nclaude = \"claude -c\"\nhtop = \"htop\"\n").unwrap();
        assert!(!c.restore.scrollback);
        assert_eq!(c.restore.max_lines, 500);
        assert_eq!(c.restore.programs["claude"], "claude -c");
        assert_eq!(c.restore.programs["htop"], "htop");
        assert_eq!(c.restore.programs["nvim"], "nvim -S {session_file}");
        assert_eq!(DaemonConfig::parse("").unwrap(), DaemonConfig::default());
    }

    #[test]
    fn actions() {
        let p = default_programs();
        assert_eq!(restore_action(&p, None, None, None, "/"), RestoreAction::Shell);
        assert_eq!(restore_action(&p, Some("cargo"), Some("cargo test"), None, "/"), RestoreAction::Shell);
        assert_eq!(restore_action(&p, Some("claude"), Some("claude"), None, "/"), RestoreAction::Run("claude --continue".into()));
        assert_eq!(restore_action(&p, Some("ssh"), Some("ssh -p 22 box"), None, "/"), RestoreAction::Run("ssh -p 22 box".into()));
        // review-2 F8: a remote command is a one-shot; never re-run
        assert_eq!(restore_action(&p, Some("ssh"), Some("ssh prod 'sudo systemctl restart api'"), None, "/"), RestoreAction::Shell);
        assert_eq!(restore_action(&p, Some("ssh"), Some("ssh -p 22 box uptime"), None, "/"), RestoreAction::Shell);
        assert_eq!(restore_action(&p, Some("ssh"), Some("ssh box; rm -rf x"), None, "/"), RestoreAction::Shell);
        assert_eq!(restore_action(&p, Some("ssh"), Some("ssh -f -N -L 80:x:80 box"), None, "/"), RestoreAction::Shell);
        assert_eq!(restore_action(&p, Some("ssh"), Some("ssh -i ~/.ssh/k -o StrictHostKeyChecking=no u@box"), None, "/"), RestoreAction::Run("ssh -i ~/.ssh/k -o StrictHostKeyChecking=no u@box".into()));
        assert_eq!(restore_action(&p, Some("ssh"), Some("ssh -- box"), None, "/"), RestoreAction::Run("ssh -- box".into()));
        assert_eq!(restore_action(&p, Some("ssh"), Some("FOO=1 ssh box"), None, "/"), RestoreAction::Shell);
        assert_eq!(restore_action(&p, Some("ssh"), Some(&format!("ssh -p {REDACTED} box")), None, "/"), RestoreAction::Shell);
        assert_eq!(restore_action(&p, Some("nvim"), None, Some("/s/x.vim"), "/"), RestoreAction::Run("nvim -S '/s/x.vim'".into()));
        assert_eq!(restore_action(&p, Some("nvim"), None, None, "/"), RestoreAction::Run("nvim".into()));
        assert_eq!(restore_action(&p, Some("/usr/bin/herdr"), None, None, "/"), RestoreAction::Run("herdr".into()));
    }

    #[test]
    fn redaction() {
        let r = |s: &str| redact_command(s);
        assert_eq!(r("export GITHUB_TOKEN=ghp_abcdefghijklmnop"), format!("export GITHUB_TOKEN={REDACTED}"));
        assert_eq!(r("AWS_SECRET=x PGPASSWORD='hunter2' psql db"), format!("AWS_SECRET={REDACTED} PGPASSWORD={REDACTED} psql db"));
        assert_eq!(r("mysql -u root -p'hunter2' db"), format!("mysql -u root -p{REDACTED} db"));
        assert_eq!(r("tool --password=hunter2 --token abc123 run"), format!("tool --password={REDACTED} --token {REDACTED} run"));
        assert_eq!(r("git clone https://bob:s3cr3t@github.com/x/y"), format!("git clone https://bob:{REDACTED}@github.com/x/y"));
        assert_eq!(r("curl -H 'Authorization: Bearer abc.def' x"), format!("curl -H 'Authorization: Bearer {REDACTED} x"));
        assert_eq!(r("gh auth login --with-token ghp_0123456789abcdef"), format!("gh auth login --with-token {REDACTED}"));
        assert_eq!(r("echo sk-proj-0123456789abcdef"), format!("echo {REDACTED}"));
        // ordinary lines are untouched
        assert_eq!(r("cd x && FOO=1 make"), format!("cd x && FOO={REDACTED} make"));
        assert_eq!(
            r("export GITHUB_TOKEN=ghp_abcdef1234567; mysql -p'hunter2' 2>/dev/null; sleep 30"),
            format!("export GITHUB_TOKEN={REDACTED}; mysql -p{REDACTED} 2>/dev/null; sleep 30")
        );
        for l in ["cargo test -p mmuxd", "echo HELLO-B; sleep 100", "ssh -p 22 box", "ls -la  /tmp", "git commit -m 'a=b'"] {
            assert_eq!(r(l), l);
        }
    }

    #[test]
    fn git_section() {
        let c = DaemonConfig::parse("[git]\nwatch_budget = 10\npoll_interval_ms = 250\n[git.worktree_roots]\n\"/no/such/repo\" = \"/wt\"\n").unwrap();
        let mut g = mmux_git::Config::default();
        c.git.apply(&mut g);
        assert_eq!(g.watch_budget, 10);
        assert_eq!(g.poll_interval, std::time::Duration::from_millis(250));
        assert_eq!(g.worktree_roots.get(std::path::Path::new("/no/such/repo")), Some(&PathBuf::from("/wt")));
        assert_eq!(DaemonConfig::default().git.watch_budget, 200_000);
    }

    /// f41: the supervisor timers in `[apps]` default to CONTRACTS §7.3 (1 s backoff, 2 s health grace) and parse.
    #[test]
    fn apps_supervisor_timers() {
        let d = DaemonConfig::default().apps;
        assert_eq!((d.restart_backoff_ms, d.health_grace_ms), (1_000, 2_000));
        let c = DaemonConfig::parse("[apps]\nrestart_backoff_ms = 50\nhealth_grace_ms = 100\n").unwrap();
        assert_eq!((c.apps.restart_backoff_ms, c.apps.health_grace_ms, c.apps.enabled), (50, 100, true));
    }

    #[test]
    fn net_link_timers() {
        // f57: production defaults (redial cap 3 s; stale = 2 × the fabric heartbeat) and overrides
        let d = DaemonConfig::default().net;
        assert_eq!((d.redial_max_ms, d.stale_after_ms), (3_000, 0));
        assert_eq!(crate::net::stale_after(&d, std::time::Duration::from_secs(15)), std::time::Duration::from_secs(30));
        assert_eq!(crate::net::stale_after(&d, std::time::Duration::from_secs(1)), std::time::Duration::from_secs(2));
        let c = DaemonConfig::parse("[net]\nredial_max_ms = 200\nstale_after_ms = 700\n").unwrap();
        assert_eq!((c.net.redial_max_ms, c.net.stale_after_ms), (200, 700));
        assert_eq!(crate::net::stale_after(&c.net, std::time::Duration::from_secs(15)), std::time::Duration::from_millis(700));
    }

    #[test]
    fn paste_section() {
        assert_eq!(DaemonConfig::parse("").unwrap().paste.keep_days, 7);
        assert_eq!(DaemonConfig::parse("[paste]\nkeep_days = 2\n").unwrap().paste.keep_days, 2);
    }
}
