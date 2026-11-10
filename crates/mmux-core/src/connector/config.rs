//! `[hosts.X]` / `[connectors.X]` config (§7) from `~/.config/mmux/config.toml`
//! (§13; `$MMUX_CONFIG` overrides the path). Other tables are ignored here.
//!
//! ```toml
//! [hosts.atlas]                 # connect defaults to "ssh", target to the name
//! ssh_args = ["-F", "e2e/.state/ssh_config"]
//!
//! [hosts.prod-box]
//! connect = "corp"
//! target  = "prod-box-17.internal"
//!
//! [connectors.corp]
//! kind = "command"
//! before = [{ run = "corp-vpn status || corp-vpn up", interactive = true }]
//! stream = "corp-ssh --bastion bastion.corp {target} -- {remote_mmuxd} bridge"
//! exec   = "corp-ssh --bastion bastion.corp {target} -- {cmd}"
//! upload = "corp-scp {src} {target}:{dst}"
//! reauth_on = ["exit:255", "stderr~=(?i)token expired|kerberos"]
//! session_ttl = "10h"
//! ```
//!
//! Built-in connector names: `ssh`, `local`. A `[connectors.X]` with
//! `kind = "ssh"` adds default `args`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("read {path}: {err}")]
    Read { path: PathBuf, err: std::io::Error },
    #[error("parse {path}: {err}")]
    Parse { path: PathBuf, err: String },
    #[error("[hosts.{host}]: {reason}")]
    Host { host: String, reason: String },
    #[error("[connectors.{name}]: {reason}")]
    Connector { name: String, reason: String },
}

/// One `before` step.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeforeStep {
    pub run: String,
    #[serde(default)]
    pub interactive: bool,
    /// Label shown in progress output (default: the command).
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConnectorConfig {
    Local,
    Ssh {
        args: Vec<String>,
    },
    Command {
        before: Vec<BeforeStep>,
        stream: String,
        exec: String,
        upload: Option<String>,
        reauth_on: Vec<String>,
        session_ttl: Option<Duration>,
    },
    Script {
        path: PathBuf,
        reauth_on: Vec<String>,
        session_ttl: Option<Duration>,
    },
    /// H2: QUIC straight to `mmuxd serve --quic` (see [`super::quic`]).
    Quic {
        /// `host:port` template (`{target}`, `{host.<key>}`); default `{target}`.
        addr: String,
        fingerprint: mmux_quic::Fingerprint,
        /// Client identity dir; default `~/.config/mmux/quic`.
        identity: Option<PathBuf>,
    },
}

impl ConnectorConfig {
    pub fn kind(&self) -> &'static str {
        match self {
            ConnectorConfig::Local => "local",
            ConnectorConfig::Ssh { .. } => "ssh",
            ConnectorConfig::Command { .. } => "command",
            ConnectorConfig::Script { .. } => "script",
            ConnectorConfig::Quic { .. } => "quic",
        }
    }
}

/// `[hosts.X] transport`: how an ssh host's byte stream travels (see
/// [`super::auto`]). Other connector kinds ignore it (`quic` is an error there).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transport {
    /// QUIC when this host has been provisioned (automatically, over ssh) and
    /// UDP gets through; else the ssh bridge, silently. The default.
    #[default]
    Auto,
    /// QUIC only for the stream (ssh still installs mmuxd and provisions).
    Quic,
    /// The ssh bridge only; never provisions QUIC (opt out).
    Ssh,
}

impl Transport {
    pub fn as_str(self) -> &'static str {
        match self {
            Transport::Auto => "auto",
            Transport::Quic => "quic",
            Transport::Ssh => "ssh",
        }
    }
}

impl std::str::FromStr for Transport {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.trim() {
            "auto" | "" => Ok(Transport::Auto),
            "quic" => Ok(Transport::Quic),
            "ssh" => Ok(Transport::Ssh),
            o => Err(format!("transport = {o:?}: use \"auto\", \"quic\" or \"ssh\"")),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostConfig {
    pub name: String,
    /// Connector name: `ssh` (default), `local`, or a `[connectors.X]` key.
    pub connect: String,
    /// Defaults to the host name.
    pub target: String,
    pub user: Option<String>,
    /// Extra ssh options for the ssh connector (e.g. `["-F", "path"]`).
    pub ssh_args: Vec<String>,
    /// Remote daemon path (default `~/.local/bin/mmuxd`).
    pub remote_mmuxd: Option<String>,
    /// `transport` (ssh hosts): auto (default) | quic | ssh.
    pub transport: Transport,
    /// `quic_port`: UDP port the host's listener is enabled on (default 7787).
    pub quic_port: Option<u16>,
    /// `quic_addr`: dial this instead of the host's Tailscale address (`{target}`, `{host.<key>}` expand).
    pub quic_addr: Option<String>,
    /// `quic_bind`: the host's listener binds here instead of its Tailscale
    /// addresses (`0.0.0.0:7787` = every interface: for hosts without
    /// Tailscale; the Mac then dials `<ssh HostName>:<port>`).
    pub quic_bind: Option<String>,
    /// `quic_timeout`: QUIC handshake budget before falling back to ssh (default 1.5 s).
    pub quic_timeout: Option<Duration>,
    /// `quic_retry`: after UDP failed on a network, try QUIC there again after this long (default 10 min).
    pub quic_retry: Option<Duration>,
    /// The raw `[hosts.X]` table: `{host.<key>}` and script fd 3 JSON.
    pub table: toml::Table,
}

impl HostConfig {
    /// A host that isn't in the config: plain ssh to `name` (or `local`).
    pub fn implicit(name: &str) -> Self {
        let connect = if name == "local" { "local" } else { "ssh" };
        let mut table = toml::Table::new();
        table.insert("target".into(), toml::Value::String(name.into()));
        Self {
            name: name.into(),
            connect: connect.into(),
            target: name.into(),
            user: None,
            ssh_args: Vec::new(),
            remote_mmuxd: None,
            transport: Transport::Auto,
            quic_port: None,
            quic_addr: None,
            quic_bind: None,
            quic_timeout: None,
            quic_retry: None,
            table,
        }
    }

    /// Scalar fields for `{host.<key>}`.
    pub fn template_fields(&self) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        for (k, v) in &self.table {
            let s = match v {
                toml::Value::String(s) => s.clone(),
                toml::Value::Integer(i) => i.to_string(),
                toml::Value::Float(f) => f.to_string(),
                toml::Value::Boolean(b) => b.to_string(),
                _ => continue,
            };
            m.insert(k.clone(), s);
        }
        m.entry("name".into()).or_insert_with(|| self.name.clone());
        m.entry("target".into()).or_insert_with(|| self.target.clone());
        m
    }

    /// The host table as JSON (script connector fd 3). Always has `name` and `target`.
    pub fn to_json(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(&self.table).unwrap_or(serde_json::Value::Null);
        if let serde_json::Value::Object(m) = &mut v {
            m.entry("name").or_insert(self.name.clone().into());
            m.entry("target").or_insert(self.target.clone().into());
        }
        v
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Config {
    pub hosts: BTreeMap<String, HostConfig>,
    pub connectors: BTreeMap<String, ConnectorConfig>,
    /// Where it was loaded from (relative script paths resolve against its dir).
    pub path: Option<PathBuf>,
}

/// `$MMUX_CONFIG`, else `~/.config/mmux/config.toml`.
pub fn default_path() -> PathBuf {
    if let Some(p) = std::env::var_os("MMUX_CONFIG") {
        return PathBuf::from(p);
    }
    home().join(".config/mmux/config.toml")
}

pub fn home() -> PathBuf { std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/")) }

/// Expand a leading `~/`.
pub fn expand_tilde(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if p == "~" => home(),
        None => PathBuf::from(p),
    }
}

/// `"10h"`, `"30m"`, `"45s"`, `"1d"`, `"1h30m"`, `"90"` (seconds).
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    if let Ok(n) = s.parse::<u64>() {
        return Some(Duration::from_secs(n));
    }
    let mut total = 0u64;
    let mut num = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let n: u64 = num.parse().ok()?;
        num.clear();
        total += n * match c {
            'd' => 86400,
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
    }
    num.is_empty().then_some(Duration::from_secs(total))
}

impl Config {
    /// Load [`default_path`]; a missing file is an empty config.
    pub fn load_default() -> Result<Self, ConfigError> {
        let p = default_path();
        if !p.exists() {
            return Ok(Self { path: Some(p), ..Default::default() });
        }
        Self::load(&p)
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|err| ConfigError::Read { path: path.into(), err })?;
        let mut c = Self::parse(&text).map_err(|e| match e {
            ConfigError::Parse { err, .. } => ConfigError::Parse { path: path.into(), err },
            other => other,
        })?;
        c.path = Some(path.to_owned());
        // Relative script paths resolve against the config's directory.
        if let Some(dir) = path.parent() {
            for cc in c.connectors.values_mut() {
                if let ConnectorConfig::Script { path, .. } = cc {
                    if path.is_relative() {
                        *path = dir.join(&*path);
                    }
                }
            }
        }
        Ok(c)
    }

    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let root: toml::Table =
            toml::from_str(text).map_err(|e| ConfigError::Parse { path: PathBuf::new(), err: e.to_string() })?;
        let mut cfg = Config::default();
        if let Some(t) = root.get("connectors") {
            let t = t.as_table().ok_or_else(|| ConfigError::Parse { path: PathBuf::new(), err: "[connectors] must be a table".into() })?;
            for (name, v) in t {
                let cc = parse_connector(name, v)?;
                cfg.connectors.insert(name.clone(), cc);
            }
        }
        if let Some(t) = root.get("hosts") {
            let t = t.as_table().ok_or_else(|| ConfigError::Parse { path: PathBuf::new(), err: "[hosts] must be a table".into() })?;
            for (name, v) in t {
                let h = parse_host(name, v)?;
                if h.connect != "ssh" && h.connect != "local" && !cfg.connectors.contains_key(&h.connect) {
                    return Err(ConfigError::Host {
                        host: name.clone(),
                        reason: format!("connect = {:?}: no [connectors.{}] and not a built-in (ssh, local)", h.connect, h.connect),
                    });
                }
                let ssh_kind = matches!(cfg.connector(&h.connect), Some(ConnectorConfig::Ssh { .. }));
                if h.transport == Transport::Quic && !ssh_kind {
                    return Err(ConfigError::Host {
                        host: name.clone(),
                        reason: format!("transport = \"quic\" applies to ssh hosts; connect = {:?} is not one (use a kind = \"quic\" connector)", h.connect),
                    });
                }
                cfg.hosts.insert(name.clone(), h);
            }
        }
        Ok(cfg)
    }

    /// Configured host, or an implicit ssh host named `name`.
    pub fn host(&self, name: &str) -> HostConfig {
        self.hosts.get(name).cloned().unwrap_or_else(|| HostConfig::implicit(name))
    }

    /// Connector config for `name` (built-ins included).
    pub fn connector(&self, name: &str) -> Option<ConnectorConfig> {
        match self.connectors.get(name) {
            Some(c) => Some(c.clone()),
            None if name == "ssh" => Some(ConnectorConfig::Ssh { args: Vec::new() }),
            None if name == "local" => Some(ConnectorConfig::Local),
            None => None,
        }
    }
}

fn str_list(v: Option<&toml::Value>, what: &str) -> Result<Vec<String>, String> {
    match v {
        None => Ok(Vec::new()),
        Some(toml::Value::String(s)) => Ok(vec![s.clone()]),
        Some(toml::Value::Array(a)) => a
            .iter()
            .map(|x| x.as_str().map(str::to_owned).ok_or_else(|| format!("{what} must be a list of strings")))
            .collect(),
        Some(_) => Err(format!("{what} must be a list of strings")),
    }
}

fn opt_str(t: &toml::Table, k: &str) -> Result<Option<String>, String> {
    match t.get(k) {
        None => Ok(None),
        Some(toml::Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("{k} must be a string")),
    }
}

fn ttl(t: &toml::Table) -> Result<Option<Duration>, String> {
    match t.get("session_ttl") {
        None => Ok(None),
        Some(toml::Value::Integer(n)) if *n >= 0 => Ok(Some(Duration::from_secs(*n as u64))),
        Some(toml::Value::String(s)) => parse_duration(s).map(Some).ok_or_else(|| format!("session_ttl {s:?}: want e.g. \"10h\", \"30m\"")),
        Some(_) => Err("session_ttl must be a duration string".into()),
    }
}

fn parse_connector(name: &str, v: &toml::Value) -> Result<ConnectorConfig, ConfigError> {
    let err = |reason: String| ConfigError::Connector { name: name.into(), reason };
    let t = v.as_table().ok_or_else(|| err("must be a table".into()))?;
    let kind = opt_str(t, "kind").map_err(err)?.unwrap_or_else(|| "command".into());
    let reauth_on = str_list(t.get("reauth_on"), "reauth_on").map_err(err)?;
    super::classify::parse_rules(&reauth_on).map_err(|e| err(e.to_string()))?;
    Ok(match kind.as_str() {
        "local" => ConnectorConfig::Local,
        "ssh" => ConnectorConfig::Ssh { args: str_list(t.get("args"), "args").map_err(err)? },
        "command" => {
            let before = match t.get("before") {
                None => Vec::new(),
                Some(b) => {
                    let arr = b.as_array().ok_or_else(|| err("before must be a list".into()))?;
                    arr.iter()
                        .map(|s| match s {
                            toml::Value::String(run) => Ok(BeforeStep { run: run.clone(), interactive: false, name: None }),
                            other => other.clone().try_into::<BeforeStep>().map_err(|e| err(format!("before: {e}"))),
                        })
                        .collect::<Result<Vec<_>, _>>()?
                }
            };
            let stream = opt_str(t, "stream").map_err(err)?.ok_or_else(|| err("command connector needs stream".into()))?;
            let exec = opt_str(t, "exec").map_err(err)?.ok_or_else(|| err("command connector needs exec".into()))?;
            ConnectorConfig::Command {
                before,
                stream,
                exec,
                upload: opt_str(t, "upload").map_err(err)?,
                reauth_on,
                session_ttl: ttl(t).map_err(err)?,
            }
        }
        "script" => {
            let path = opt_str(t, "path").map_err(err)?.ok_or_else(|| err("script connector needs path".into()))?;
            ConnectorConfig::Script { path: expand_tilde(&path), reauth_on, session_ttl: ttl(t).map_err(err)? }
        }
        "quic" => {
            let fp = opt_str(t, "fingerprint").map_err(err)?.ok_or_else(|| err("quic connector needs fingerprint (from `mmuxd quic-pair` on the host)".into()))?;
            ConnectorConfig::Quic {
                addr: opt_str(t, "addr").map_err(err)?.unwrap_or_else(|| "{target}".into()),
                fingerprint: fp.parse().map_err(|e: mmux_quic::ParseFingerprintError| err(e.to_string()))?,
                identity: opt_str(t, "identity").map_err(err)?.map(|p| expand_tilde(&p)),
            }
        }
        other => return Err(err(format!("unknown kind {other:?} (local, ssh, command, script, quic)"))),
    })
}

/// `"1500ms"`, `"2s"`, `"10m"` (any [`parse_duration`] form) or an integer (ms when `int_ms`, else seconds).
fn duration_key(t: &toml::Table, k: &str, int_ms: bool) -> Result<Option<Duration>, String> {
    match t.get(k) {
        None => Ok(None),
        Some(toml::Value::Integer(n)) if *n >= 0 => Ok(Some(if int_ms { Duration::from_millis(*n as u64) } else { Duration::from_secs(*n as u64) })),
        Some(toml::Value::String(s)) => {
            let s = s.trim();
            let ms = s.strip_suffix("ms").and_then(|n| n.trim().parse::<u64>().ok()).map(Duration::from_millis);
            ms.or_else(|| parse_duration(s)).map(Some).ok_or_else(|| format!("{k} {s:?}: want e.g. \"1500ms\", \"2s\", \"10m\""))
        }
        Some(_) => Err(format!("{k} must be a duration string")),
    }
}

fn parse_host(name: &str, v: &toml::Value) -> Result<HostConfig, ConfigError> {
    let err = |reason: String| ConfigError::Host { host: name.into(), reason };
    let t = v.as_table().ok_or_else(|| err("must be a table".into()))?;
    let quic_port = match t.get("quic_port") {
        None => None,
        Some(toml::Value::Integer(p)) if (1..=65535).contains(p) => Some(*p as u16),
        Some(_) => return Err(err("quic_port must be a port number (1-65535)".into())),
    };
    Ok(HostConfig {
        transport: opt_str(t, "transport").map_err(err)?.map(|s| s.parse()).transpose().map_err(err)?.unwrap_or_default(),
        quic_port,
        quic_addr: opt_str(t, "quic_addr").map_err(err)?,
        quic_bind: opt_str(t, "quic_bind").map_err(err)?,
        quic_timeout: duration_key(t, "quic_timeout", true).map_err(err)?,
        quic_retry: duration_key(t, "quic_retry", false).map_err(err)?,
        name: name.into(),
        connect: opt_str(t, "connect").map_err(err)?.unwrap_or_else(|| "ssh".into()),
        target: opt_str(t, "target").map_err(err)?.unwrap_or_else(|| name.into()),
        user: opt_str(t, "user").map_err(err)?,
        ssh_args: str_list(t.get("ssh_args"), "ssh_args").map_err(err)?,
        remote_mmuxd: opt_str(t, "remote_mmuxd").map_err(err)?,
        table: t.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = r##"
[hosts.atlas]                       # plain ssh
connect = "ssh"
target  = "atlas"

[hosts.prod-box]
connect = "corp"
target  = "prod-box-17.internal"
color   = "#ff8fb1"

[hosts.forge]
ssh_args = ["-F", "/tmp/ssh_config"]

[connectors.corp]
kind = "command"
before = [
  { run = "corp-vpn status || corp-vpn up", interactive = true },
  { run = "klist -s || kinit",              interactive = true },
]
stream = "corp-ssh --bastion bastion.corp {target} -- {remote_mmuxd} bridge"
exec   = "corp-ssh --bastion bastion.corp {target} -- {cmd}"
upload = "corp-scp {src} {target}:{dst}"
reauth_on = ["exit:255", "stderr~=(?i)token expired|kerberos"]
session_ttl = "10h"

[connectors.vault-mfa]
kind = "script"
path = "~/.config/mmux/connectors/vault-mfa"

[keys]
prefix = "ctrl-s"
"##;

    #[test]
    fn parses_spec_example() {
        let c = Config::parse(SPEC).unwrap();
        assert_eq!(c.hosts.len(), 3);
        let p = c.host("prod-box");
        assert_eq!((p.connect.as_str(), p.target.as_str()), ("corp", "prod-box-17.internal"));
        assert_eq!(p.template_fields()["color"], "#ff8fb1");
        assert_eq!(p.to_json()["color"], "#ff8fb1");
        assert_eq!(c.host("forge").ssh_args, vec!["-F", "/tmp/ssh_config"]);
        assert_eq!(c.host("forge").target, "forge");
        match c.connector("corp").unwrap() {
            ConnectorConfig::Command { before, upload, reauth_on, session_ttl, .. } => {
                assert_eq!(before.len(), 2);
                assert!(before[0].interactive);
                assert_eq!(upload.as_deref(), Some("corp-scp {src} {target}:{dst}"));
                assert_eq!(reauth_on.len(), 2);
                assert_eq!(session_ttl, Some(Duration::from_secs(36000)));
            }
            other => panic!("{other:?}"),
        }
        match c.connector("vault-mfa").unwrap() {
            ConnectorConfig::Script { path, .. } => assert!(path.ends_with(".config/mmux/connectors/vault-mfa") && path.is_absolute()),
            other => panic!("{other:?}"),
        }
        assert_eq!(c.connector("ssh"), Some(ConnectorConfig::Ssh { args: vec![] }));
        assert_eq!(c.connector("local"), Some(ConnectorConfig::Local));
        // implicit host
        let h = c.host("somewhere");
        assert_eq!((h.connect.as_str(), h.target.as_str()), ("ssh", "somewhere"));
        assert_eq!(c.host("local").connect, "local");
    }

    #[test]
    fn errors() {
        assert!(matches!(Config::parse("[hosts.a]\nconnect='nope'"), Err(ConfigError::Host { .. })));
        assert!(matches!(Config::parse("[connectors.c]\nkind='command'\nexec='x'"), Err(ConfigError::Connector { .. })));
        assert!(matches!(
            Config::parse("[connectors.c]\nkind='command'\nexec='x'\nstream='y'\nreauth_on=['bogus']"),
            Err(ConfigError::Connector { .. })
        ));
        assert!(matches!(Config::parse("[connectors.c]\nkind='weird'"), Err(ConfigError::Connector { .. })));
        assert!(matches!(Config::parse("[connectors.c]\nkind='script'\npath='x'\nsession_ttl='soon'"), Err(ConfigError::Connector { .. })));
        assert!(matches!(Config::parse("not toml ["), Err(ConfigError::Parse { .. })));
    }

    #[test]
    fn transport_keys() {
        let c = Config::parse(
            "[hosts.a]\n[hosts.b]\ntransport = \"ssh\"\n[hosts.c]\ntransport = \"quic\"\nquic_port = 9000\nquic_timeout = \"800ms\"\nquic_retry = \"5m\"\nquic_addr = \"{target}.ts.net:9000\"\nquic_bind = \"0.0.0.0:9000\"\n",
        )
        .unwrap();
        assert_eq!(c.host("a").transport, Transport::Auto, "auto is the default");
        assert_eq!(c.host("implicit").transport, Transport::Auto);
        assert_eq!(c.host("b").transport, Transport::Ssh);
        let h = c.host("c");
        assert_eq!((h.transport, h.quic_port), (Transport::Quic, Some(9000)));
        assert_eq!(h.quic_timeout, Some(Duration::from_millis(800)));
        assert_eq!(h.quic_retry, Some(Duration::from_secs(300)));
        assert_eq!(h.quic_addr.as_deref(), Some("{target}.ts.net:9000"));
        assert_eq!(h.quic_bind.as_deref(), Some("0.0.0.0:9000"));
        assert_eq!(c.host("a").quic_bind, None, "Tailscale only unless asked");
        assert_eq!(Config::parse("[hosts.a]\nquic_timeout = 2000").unwrap().host("a").quic_timeout, Some(Duration::from_secs(2)));
        assert!(Config::parse("[hosts.a]\ntransport = \"udp\"").is_err());
        assert!(Config::parse("[hosts.a]\nquic_port = 70000").is_err());
        assert!(Config::parse("[hosts.a]\nquic_timeout = \"soon\"").is_err());
        // quic transport is for ssh hosts; a command connector can't carry it
        let cmd = "[connectors.corp]\nkind = \"command\"\nstream = \"x\"\nexec = \"y\"\n";
        assert!(Config::parse(&format!("{cmd}[hosts.p]\nconnect = \"corp\"\ntransport = \"quic\"")).is_err());
        assert_eq!(Config::parse(&format!("{cmd}[hosts.p]\nconnect = \"corp\"\ntransport = \"ssh\"")).unwrap().host("p").transport, Transport::Ssh);
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("10h"), Some(Duration::from_secs(36000)));
        assert_eq!(parse_duration("1h30m"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_duration("1d"), Some(Duration::from_secs(86400)));
        assert_eq!(parse_duration("90"), Some(Duration::from_secs(90)));
        assert_eq!(parse_duration("10x"), None);
        assert_eq!(parse_duration("10"), Some(Duration::from_secs(10)));
        assert_eq!(parse_duration("h"), None);
        assert_eq!(parse_duration("5m3"), None);
    }
}
