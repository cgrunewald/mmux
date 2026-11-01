//! Failure classification (§7): Retry → backoff and reopen the stream;
//! Reauth → run `prepare` again (prompts shown), then reopen; Fatal → host
//! marked failed.
//!
//! `reauth_on` rules (command connectors): a list; ANY matching rule means
//! Reauth. A rule is one or more conditions joined by `&&` (all must hold):
//! - `exit:N`        the process exited with status N
//! - `stderr~=RE`    captured stderr matches regex RE (`(?i)` for case-insensitive)
//!
//! e.g. `reauth_on = ["exit:255 && stderr~=(?i)token expired", "stderr~=kerberos"]`.

use regex::Regex;

use super::Failure;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Retry,
    Reauth,
    Fatal,
}

#[derive(Debug, Clone)]
enum Cond {
    Exit(i32),
    Stderr(Regex),
}

#[derive(Debug, Clone)]
pub struct ReauthRule {
    src: String,
    conds: Vec<Cond>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("bad reauth_on rule {rule:?}: {reason}")]
pub struct RuleError {
    pub rule: String,
    pub reason: String,
}

impl ReauthRule {
    pub fn parse(src: &str) -> Result<Self, RuleError> {
        let err = |reason: String| RuleError { rule: src.to_owned(), reason };
        let mut conds = Vec::new();
        for part in src.split("&&").map(str::trim) {
            if let Some(n) = part.strip_prefix("exit:") {
                conds.push(Cond::Exit(n.trim().parse().map_err(|_| err(format!("exit code {n:?} is not a number")))?));
            } else if let Some(re) = part.strip_prefix("stderr~=") {
                conds.push(Cond::Stderr(Regex::new(re).map_err(|e| err(e.to_string()))?));
            } else {
                return Err(err(format!("unknown condition {part:?} (want exit:N or stderr~=REGEX)")));
            }
        }
        if conds.is_empty() {
            return Err(err("empty rule".into()));
        }
        Ok(Self { src: src.to_owned(), conds })
    }

    pub fn matches(&self, f: &Failure) -> bool {
        self.conds.iter().all(|c| match c {
            Cond::Exit(n) => f.exit == Some(*n),
            Cond::Stderr(re) => re.is_match(&f.stderr),
        })
    }

    pub fn source(&self) -> &str { &self.src }
}

/// Parse a rule list.
pub fn parse_rules<S: AsRef<str>>(rules: &[S]) -> Result<Vec<ReauthRule>, RuleError> {
    rules.iter().map(|r| ReauthRule::parse(r.as_ref())).collect()
}

/// Errors that reconnecting won't fix (config, auth, missing binary).
/// `mmuxd` missing on the remote (exit 127) is Fatal: bootstrap must run.
pub fn default_fatal(f: &Failure) -> bool {
    static PATTERNS: &str = r"(?i)host key verification failed|permission denied|too many authentication failures|bad configuration option|command not found|not found\s*$|unknown option|usage:";
    thread_local! { static RE: Regex = Regex::new(PATTERNS).unwrap(); }
    if matches!(f.exit, Some(126) | Some(127)) {
        return true;
    }
    RE.with(|re| re.is_match(f.stderr.trim()))
}

/// Failure stage of a handshake rejected as incompatible (welcome proto
/// mismatch / `err.incompatible`). `HostConn` re-bootstraps once on it; any
/// classifier that still sees it says Fatal, never Retry (no retry storm).
pub const STAGE_INCOMPATIBLE: &str = "incompatible";
/// An install/upgrade that did not take effect (daemon version unchanged).
pub const STAGE_UPGRADE: &str = "upgrade";

fn never_retry(f: &Failure) -> bool { f.stage == STAGE_INCOMPATIBLE || f.stage == STAGE_UPGRADE }

/// ssh connector: auth/config errors are Fatal, the rest (exit 255 timeouts,
/// resets, EOF) Retry.
pub fn classify_ssh(f: &Failure) -> Class {
    if never_retry(f) {
        return Class::Fatal;
    }
    if default_fatal(f) { Class::Fatal } else { Class::Retry }
}

/// command connector: `reauth_on` first, then the ssh defaults.
pub fn classify_command(rules: &[ReauthRule], f: &Failure) -> Class {
    if never_retry(f) {
        return Class::Fatal;
    }
    if rules.iter().any(|r| r.matches(f)) {
        return Class::Reauth;
    }
    classify_ssh(f)
}

/// script connector: exit 75 Retry, 77 Reauth, other exits Fatal (§7). A
/// drop of an established stream (stage `drop`) is Retry; `reauth_on` rules,
/// if configured, still take precedence.
pub fn classify_script(rules: &[ReauthRule], f: &Failure) -> Class {
    if never_retry(f) {
        return Class::Fatal;
    }
    if rules.iter().any(|r| r.matches(f)) {
        return Class::Reauth;
    }
    match f.exit {
        Some(75) => Class::Retry,
        Some(77) => Class::Reauth,
        _ if f.stage == "drop" => Class::Retry,
        Some(_) => Class::Fatal,
        None => Class::Retry,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(exit: Option<i32>, stderr: &str) -> Failure {
        Failure { stage: "stream".into(), exit, stderr: stderr.into(), message: String::new() }
    }

    /// F3: an incompatible daemon (or a stale one after upgrade) is never
    /// Retry for any connector kind — HostConn re-bootstraps once, then this.
    #[test]
    fn incompatible_is_never_retry() {
        for stage in [STAGE_INCOMPATIBLE, STAGE_UPGRADE] {
            let f = Failure { stage: stage.into(), exit: None, stderr: String::new(), message: "x".into() };
            assert_eq!(classify_ssh(&f), Class::Fatal);
            assert_eq!(classify_command(&parse_rules(&["exit:255"]).unwrap(), &f), Class::Fatal);
            assert_eq!(classify_script(&[], &f), Class::Fatal); // was Retry: storm
        }
    }

    #[test]
    fn spec_rules_are_or() {
        let rules = parse_rules(&["exit:255", "stderr~=(?i)token expired|kerberos"]).unwrap();
        assert_eq!(classify_command(&rules, &f(Some(255), "Connection timed out")), Class::Reauth);
        assert_eq!(classify_command(&rules, &f(Some(1), "Kerberos ticket expired")), Class::Reauth);
        assert_eq!(classify_command(&rules, &f(Some(1), "boom")), Class::Retry);
    }

    #[test]
    fn and_rules() {
        let rules = parse_rules(&["exit:255 && stderr~=(?i)token expired"]).unwrap();
        let corp = "corp-ssh: token expired; re-authenticate (run corp-vpn up and enter a new OTP)";
        assert_eq!(classify_command(&rules, &f(Some(255), corp)), Class::Reauth);
        assert_eq!(classify_command(&rules, &f(Some(1), corp)), Class::Retry);
        assert_eq!(classify_command(&rules, &f(Some(255), "Connection timed out during banner exchange")), Class::Retry);
        assert_eq!(classify_command(&rules, &f(Some(255), "Permission denied (publickey).")), Class::Fatal);
    }

    #[test]
    fn rule_errors() {
        assert!(ReauthRule::parse("exit:x").is_err());
        assert!(ReauthRule::parse("stderr~=(").is_err());
        assert!(ReauthRule::parse("status:1").is_err());
        assert!(ReauthRule::parse("").is_err());
    }

    #[test]
    fn ssh_defaults() {
        assert_eq!(classify_ssh(&f(Some(255), "ssh: connect to host atlas port 22: Connection refused")), Class::Retry);
        assert_eq!(classify_ssh(&f(Some(255), "Connection timed out during banner exchange")), Class::Retry);
        assert_eq!(classify_ssh(&f(None, "")), Class::Retry);
        assert_eq!(classify_ssh(&f(Some(255), "dev@atlas: Permission denied (publickey).")), Class::Fatal);
        assert_eq!(classify_ssh(&f(Some(255), "Host key verification failed.")), Class::Fatal);
        assert_eq!(classify_ssh(&f(Some(127), "sh: ~/.local/bin/mmuxd: not found")), Class::Fatal);
    }

    #[test]
    fn script_exit_codes() {
        assert_eq!(classify_script(&[], &f(Some(75), "")), Class::Retry);
        assert_eq!(classify_script(&[], &f(Some(77), "")), Class::Reauth);
        assert_eq!(classify_script(&[], &f(Some(1), "")), Class::Fatal);
        assert_eq!(classify_script(&[], &f(None, "")), Class::Retry);
        let drop = Failure { stage: "drop".into(), exit: Some(255), ..Default::default() };
        assert_eq!(classify_script(&[], &drop), Class::Retry);
        let rules = parse_rules(&["stderr~=expired"]).unwrap();
        assert_eq!(classify_script(&rules, &f(Some(1), "token expired")), Class::Reauth);
    }
}
