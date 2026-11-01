//! Connector templates (§7): `{target}`, `{user}`, `{remote_mmuxd}`, `{cmd}`,
//! `{src}`, `{dst}`, `{host.<key>}`, `{env.VAR}`. `{{` / `}}` are literal braces.
//!
//! Templates run through `/bin/sh -c`, so a value must arrive as exactly the
//! text it holds, whatever quotes surround the placeholder. Quoting is
//! context-aware (F14):
//! - outside quotes: one shell word (`'…'` when it holds anything but
//!   `[A-Za-z0-9_@%+=:,./-]`) — `corp-ssh … -- {cmd}`;
//! - inside `'…'`: embedded `'` become `'\''` — the spec's AWS SSM form
//!   `--parameters command='{remote_mmuxd} bridge'` / `command='{cmd}'`;
//! - inside `"…"`: `\ " $ \`` are backslash-escaped.
//!
//! Either way `{cmd}` reaches the wrapper as the remote command line and the
//! remote shell parses it once; `~` in `{remote_mmuxd}` expands remotely.
//! `{raw.<name>}` inserts a value with no quoting at all.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    #[error("unknown template variable {{{0}}}")]
    Unknown(String),
    #[error("unterminated {{ in template at byte {0}")]
    Unterminated(usize),
    #[error("stray }} in template at byte {0} (write }}}} for a literal brace)")]
    Stray(usize),
    #[error("environment variable {0} is not set")]
    MissingEnv(String),
}

/// Variables for one expansion.
#[derive(Debug, Clone, Default)]
pub struct Vars {
    /// Plain names: target, user, remote_mmuxd, cmd, src, dst.
    pub vars: BTreeMap<String, String>,
    /// `{host.<key>}`: scalar fields of the `[hosts.X]` table.
    pub host: BTreeMap<String, String>,
    /// `{env.VAR}` source; `None` = the process environment.
    pub env: Option<BTreeMap<String, String>>,
}

impl Vars {
    pub fn set(mut self, k: &str, v: impl Into<String>) -> Self {
        self.vars.insert(k.to_owned(), v.into());
        self
    }

    fn lookup(&self, name: &str) -> Result<String, TemplateError> {
        if let Some(k) = name.strip_prefix("host.") {
            return self.host.get(k).cloned().ok_or_else(|| TemplateError::Unknown(name.to_owned()));
        }
        if let Some(k) = name.strip_prefix("env.") {
            let v = match &self.env {
                Some(m) => m.get(k).cloned(),
                None => std::env::var(k).ok(),
            };
            return v.ok_or_else(|| TemplateError::MissingEnv(k.to_owned()));
        }
        self.vars.get(name).cloned().ok_or_else(|| TemplateError::Unknown(name.to_owned()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Bare,
    Single,
    Double,
}

/// Insert `v` so that, in quoting context `ctx`, sh reads exactly `v`.
fn quote_in(ctx: Ctx, v: &str) -> String {
    match ctx {
        Ctx::Bare => sh_quote(v),
        Ctx::Single => v.replace('\'', r"'\''"),
        Ctx::Double => {
            let mut o = String::with_capacity(v.len());
            for c in v.chars() {
                if matches!(c, '\\' | '"' | '$' | '`') {
                    o.push('\\');
                }
                o.push(c);
            }
            o
        }
    }
}

/// Expand `tpl`; values are quoted for the sh context they appear in
/// (see module docs) unless prefixed `raw.`.
pub fn expand(tpl: &str, vars: &Vars) -> Result<String, TemplateError> {
    let mut out = String::with_capacity(tpl.len() + 32);
    let b = tpl.as_bytes();
    let mut ctx = Ctx::Bare;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'{' if b.get(i + 1) == Some(&b'{') => {
                out.push('{');
                i += 2;
            }
            b'}' if b.get(i + 1) == Some(&b'}') => {
                out.push('}');
                i += 2;
            }
            b'}' => return Err(TemplateError::Stray(i)),
            b'{' => {
                let end = tpl[i + 1..].find('}').ok_or(TemplateError::Unterminated(i))? + i + 1;
                let name = tpl[i + 1..end].trim();
                match name.strip_prefix("raw.") {
                    Some(n) => out.push_str(&vars.lookup(n)?),
                    None => out.push_str(&quote_in(ctx, &vars.lookup(name)?)),
                }
                i = end + 1;
            }
            c => {
                // track the literal text's quoting state
                match (ctx, c) {
                    (Ctx::Bare, b'\'') => ctx = Ctx::Single,
                    (Ctx::Bare, b'"') => ctx = Ctx::Double,
                    (Ctx::Single, b'\'') | (Ctx::Double, b'"') => ctx = Ctx::Bare,
                    (Ctx::Bare | Ctx::Double, b'\\') if i + 1 < b.len() && b[i + 1] != b'{' => {
                        out.push('\\');
                        i += 1; // escaped char copied verbatim below
                    }
                    _ => {}
                }
                let ch = tpl[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    Ok(out)
}

/// Quote `s` as a single POSIX sh word (no-op for safe strings).
pub fn sh_quote(s: &str) -> String {
    let safe = !s.is_empty()
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&c));
    if safe {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Join an argv into one sh command line.
pub fn sh_join<S: AsRef<str>>(argv: &[S]) -> String {
    argv.iter().map(|a| sh_quote(a.as_ref())).collect::<Vec<_>>().join(" ")
}

/// Remote command line for an argv: like [`sh_join`] but a leading `~/` in
/// any argument stays expandable (`~/'rest'`).
pub fn remote_join<S: AsRef<str>>(argv: &[S]) -> String {
    argv.iter().map(|a| super::remote_path_arg(a.as_ref())).collect::<Vec<_>>().join(" ")
}

/// R-FISH: quote `s` as one word that sh, bash, zsh and fish all read back
/// as exactly `s`. Single quotes, with `'` and `\` moved outside them into
/// double quotes (fish treats `\\` and `\'` as escapes even inside `'…'`).
pub fn any_shell_quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('\'');
    for c in s.chars() {
        match c {
            '\'' => o.push_str("'\"'\"'"),
            '\\' => o.push_str("'\"\\\\\"'"),
            c => o.push(c),
        }
    }
    o.push('\'');
    o
}

/// R-FISH: a remote command line for ssh. sshd hands it to the user's login
/// shell, which may be fish (or csh, nushell…); this makes a POSIX sh parse it:
/// `exec sh -c '<line>'`, quoted for any shell.
pub fn posix_wrap(line: &str) -> String { format!("exec sh -c {}", any_shell_quote(line)) }

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Vars {
        let mut v = Vars::default()
            .set("target", "prod-box-17.internal")
            .set("remote_mmuxd", "~/.local/bin/mmuxd")
            .set("cmd", "sh -c 'uname -sm'")
            .set("user", "dev");
        v.host.insert("color".into(), "#ff8fb1".into());
        v.host.insert("region".into(), "us-east-1".into());
        v.env = Some([("CORP".to_owned(), "x y".to_owned())].into());
        v
    }

    #[test]
    fn expands_spec_examples() {
        let v = vars();
        assert_eq!(
            expand("corp-ssh --bastion bastion.corp {target} -- {remote_mmuxd} bridge", &v).unwrap(),
            "corp-ssh --bastion bastion.corp prod-box-17.internal -- '~/.local/bin/mmuxd' bridge"
        );
        assert_eq!(
            expand("corp-ssh --bastion bastion.corp {target} -- {cmd}", &v).unwrap(),
            r#"corp-ssh --bastion bastion.corp prod-box-17.internal -- 'sh -c '\''uname -sm'\'''"#
        );
        assert_eq!(
            expand("aws ssm start-session --target {target} --parameters command='{raw.remote_mmuxd} bridge'", &v)
                .unwrap(),
            "aws ssm start-session --target prod-box-17.internal --parameters command='~/.local/bin/mmuxd bridge'"
        );
    }

    /// F14: the spec's AWS SSM templates verbatim, with the real probe
    /// script as {cmd}: valid sh, and the remote side gets the exact command.
    #[test]
    fn ssm_spec_templates_quote_correctly() {
        let probe = crate::bootstrap::PROBE_SCRIPT;
        let cmd = remote_join(&["sh", "-c", probe]);
        let v = vars().set("cmd", cmd.clone());
        let stream = expand("aws ssm start-session --target {target} --document-name AWS-StartInteractiveCommand --parameters command='{remote_mmuxd} bridge'", &v).unwrap();
        let exec = expand("aws ssm start-session --target {target} --document-name AWS-StartInteractiveCommand --parameters command='{cmd}'", &v).unwrap();
        for line in [&stream, &exec] {
            let st = std::process::Command::new("/bin/sh").args(["-n", "-c", line]).status().unwrap();
            assert!(st.success(), "sh -n rejects {line}");
        }
        // what `aws` receives as the parameter value
        let arg = |line: &str| {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("aws() {{ for a; do last=$a; done; printf %s \"$last\"; }}; {line}"))
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        assert_eq!(arg(&stream), "command=~/.local/bin/mmuxd bridge");
        assert_eq!(arg(&exec), format!("command={cmd}"));
        // double quotes too
        let v = vars().set("cmd", "echo \"$HOME\" `x` \\ 'q'");
        let line = expand("printf %s \"{cmd}\"", &v).unwrap();
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(&line).output().unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "echo \"$HOME\" `x` \\ 'q'");
        // escaped quotes in the literal text don't flip the context
        let line = expand(r#"printf %s \'{target}"#, &vars().set("target", "a b")).unwrap();
        assert_eq!(line, r#"printf %s \''a b'"#);
    }

    #[test]
    fn host_env_and_braces() {
        let v = vars();
        assert_eq!(expand("{host.region} {env.CORP} {{x}} {user}", &v).unwrap(), "us-east-1 'x y' {x} dev");
        assert_eq!(expand("{ target }", &v).unwrap(), "prod-box-17.internal");
        assert_eq!(expand("é{target}ü", &v).unwrap(), "éprod-box-17.internalü");
    }

    #[test]
    fn errors() {
        let v = vars();
        assert_eq!(expand("{nope}", &v), Err(TemplateError::Unknown("nope".into())));
        assert_eq!(expand("{host.nope}", &v), Err(TemplateError::Unknown("host.nope".into())));
        assert_eq!(expand("{env.NOPE}", &v), Err(TemplateError::MissingEnv("NOPE".into())));
        assert_eq!(expand("a {target", &v), Err(TemplateError::Unterminated(2)));
        assert_eq!(expand("a } b", &v), Err(TemplateError::Stray(2)));
    }

    #[test]
    fn quoting_roundtrips_through_sh() {
        for s in ["plain", "with space", "it's", "$HOME", "`x`", "a\"b", "", "~/x", "*", "line\nbreak"] {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("printf %s {}", sh_quote(s)))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8(out.stdout).unwrap(), s, "quote {s:?}");
        }
        assert_eq!(remote_join(&["~/.local/bin/mmuxd", "--version"]), "~/.local/bin/mmuxd --version");
        assert_eq!(remote_join(&["sh", "-c", "a; b"]), "sh -c 'a; b'");
    }
}
