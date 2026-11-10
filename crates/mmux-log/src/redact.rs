//! Redaction of log text before it reaches any sink (docs/logging.md §Redaction).
//!
//! ```text
//!  text ─► known secret values (registered by mmuxd's Secrets when handed to an app) → ***
//!       ─► patterns: Authorization: …  Bearer …  token=… password=… secret=… otp=… "password": "…"
//!  field named like a secret (password, token, secret, authorization, otp, cookie, *_key…) → ***
//! ```
//!
//! Exact values under [`MIN_SECRET`] bytes are not replaced (they would mangle
//! ordinary text and are not worth hiding), as `jobruns::redact` always did.

use std::{
    collections::BTreeSet,
    sync::{OnceLock, RwLock},
};

use regex::Regex;

/// What a redacted value becomes.
pub const MASK: &str = "***";
/// Shortest secret value replaced by exact match.
pub const MIN_SECRET: usize = 4;
/// Most secret values held (oldest are not evicted: past this, new ones are ignored and the
/// patterns still apply).
const MAX_SECRETS: usize = 4096;

fn secrets() -> &'static RwLock<BTreeSet<String>> {
    static S: OnceLock<RwLock<BTreeSet<String>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Register a secret value: every later log record has it replaced by `***`.
pub fn add_secret(value: &str) {
    if value.len() < MIN_SECRET {
        return;
    }
    let mut s = secrets().write().unwrap_or_else(|e| e.into_inner());
    if s.len() < MAX_SECRETS {
        s.insert(value.to_owned());
    }
}

/// Every exact occurrence of a value in `values` → `***` (values under [`MIN_SECRET`] bytes are left).
pub fn exact(text: &str, values: &[String]) -> String {
    let mut out = text.to_owned();
    for s in values.iter().filter(|s| s.len() >= MIN_SECRET) {
        if out.contains(s.as_str()) {
            out = out.replace(s.as_str(), MASK);
        }
    }
    out
}

/// Secret-ish key names (lowercase, `-` as `_`).
const SECRET_KEYS: &[&str] = &["password", "passwd", "pass", "pwd", "secret", "token", "authorization", "auth", "otp", "cookie", "set_cookie", "api_key", "apikey", "private_key", "access_key", "secret_key", "client_secret", "session_token", "passphrase"];

/// Is a field / key named `name` a secret (its value is never logged)?
pub fn is_secret_key(name: &str) -> bool {
    let n = name.to_ascii_lowercase().replace('-', "_");
    SECRET_KEYS.contains(&n.as_str()) || ["_token", "_secret", "_password", "_passwd", "_key", "_otp", "_apikey"].iter().any(|s| n.ends_with(s)) && n != "public_key" && !n.ends_with("public_key")
}

fn patterns() -> &'static [(Regex, &'static str)] {
    static P: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    P.get_or_init(|| {
        let r = |p: &str| Regex::new(p).expect("redaction pattern");
        vec![
            // HTTP header (whole value, any scheme)
            (r(r"(?i)\b(authorization|proxy-authorization|cookie|set-cookie)(\s*[:=]\s*)[^\r\n]+"), "$1$2***"),
            // bare bearer / basic credentials
            (r(r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=-]{6,}"), "$1 ***"),
            // JSON members: "password": "…"
            (r(r#"(?i)("(?:[a-z_-]*(?:password|passwd|secret|token|otp|api_?key|private_?key|passphrase))"\s*:\s*)"(?:[^"\\]|\\.)*""#), r#"$1"***""#),
            // key=value / key: value (query strings, env dumps, CLI flags)
            (r(r#"(?i)\b([a-z_-]*(?:password|passwd|secret|token|otp|api_?key|private_?key|passphrase))(\s*[=:]\s*)("(?:[^"\\]|\\.)*"|[^\s&;,'"]+)"#), "$1$2***"),
            // one-time codes: "otp 123456", "verification code: 123456"
            (r(r"(?i)\b(otp|one-time code|verification code)(\s*[:=]?\s*)\d{4,8}\b"), "$1$2***"),
            // well-known token shapes
            (r(r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9_-]{20,}|xox[abprs]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16})\b"), "***"),
        ]
    })
}

/// Redact `text`: registered secret values, then the patterns.
pub fn text(text: &str) -> String {
    let mut out = {
        let s = secrets().read().unwrap_or_else(|e| e.into_inner());
        let mut out = text.to_owned();
        for v in s.iter() {
            if out.contains(v.as_str()) {
                out = out.replace(v.as_str(), MASK);
            }
        }
        out
    };
    for (re, with) in patterns() {
        if re.is_match(&out) {
            out = re.replace_all(&out, *with).into_owned();
        }
    }
    out
}

/// `config.toml` (or any TOML) with every secret-named key's value replaced and the text redacted.
pub fn toml(src: &str) -> String {
    let key_re = {
        static K: OnceLock<Regex> = OnceLock::new();
        K.get_or_init(|| Regex::new(r#"^(\s*"?([A-Za-z0-9_.-]+)"?\s*=\s*)(.*)$"#).expect("toml key"))
    };
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let l = match key_re.captures(line) {
            Some(c) if is_secret_key(c[2].rsplit('.').next().unwrap_or(&c[2])) => format!("{}\"{MASK}\"", &c[1]),
            _ => text(line),
        };
        out.push_str(&l);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_mask_credentials_and_keep_the_rest() {
        let cases = [
            ("GET /x?token=abc123def&page=2", "GET /x?token=***&page=2"),
            ("Authorization: Bearer eyJhbGciOi.payload.sig", "Authorization: ***"),
            ("curl -H 'authorization: Basic dXNlcjpwYXNz'", "curl -H 'authorization: ***"),
            ("using bearer abcdefghijkl for hub", "using bearer *** for hub"),
            ("login password=hunter22 ok", "login password=*** ok"),
            ("MMUX_HUB_TOKEN=s3cr3tvalue", "MMUX_HUB_TOKEN=***"),
            (r#"{"user":"a","password":"p\"w","n":1}"#, r#"{"user":"a","password":"***","n":1}"#),
            ("otp 123456 accepted", "otp *** accepted"),
            (r#"connect failed app="echo" hub_token="s3cr3t value""#, r#"connect failed app="echo" hub_token=***"#),
            ("pushed ghp_abcdefghijklmnopqrstuvwxyz0123 to origin", "pushed *** to origin"),
            ("pane 3 exited with status 0", "pane 3 exited with status 0"),
            ("key bindings loaded (42 keys)", "key bindings loaded (42 keys)"),
        ];
        for (input, want) in cases {
            assert_eq!(text(input), want, "{input}");
        }
    }

    #[test]
    fn registered_values_are_masked_everywhere() {
        add_secret("Zq9-unique-secret-value");
        add_secret("ab"); // too short: ignored
        assert_eq!(text("got Zq9-unique-secret-value twice: Zq9-unique-secret-value; ab"), "got *** twice: ***; ab");
        assert_eq!(exact("token=hunter22; again hunter22 ab", &["hunter22".into(), "ab".into()]), "token=***; again *** ab");
    }

    #[test]
    fn secret_keys() {
        for k in ["password", "TOKEN", "hub_token", "api-key", "client_secret", "authorization", "otp", "ssh_key"] {
            assert!(is_secret_key(k), "{k}");
        }
        for k in ["session", "pane", "host", "public_key", "node_public_key", "keys", "msg"] {
            assert!(!is_secret_key(k), "{k}");
        }
    }

    #[test]
    fn toml_values_of_secret_keys_are_masked() {
        let src = "[hosts.forge]\nconnect = \"forge\"\npassword = \"hunter22\"\n[hub]\ntoken = 'abc'\nurl = \"wss://h/bus?token=zzz999\"\n";
        let out = toml(src);
        assert!(!out.contains("hunter22") && !out.contains("'abc'") && !out.contains("zzz999"), "{out}");
        assert!(out.contains("connect = \"forge\"") && out.contains("[hosts.forge]"), "{out}");
    }
}
