//! Build a [`Connector`] for a host from [`Config`].

use std::sync::Arc;

use super::{
    auto::AutoConnector,
    classify,
    command::CommandConnector,
    config::{Config, ConnectorConfig, HostConfig, Transport},
    local::LocalConnector,
    script::ScriptConnector,
    ssh::SshConnector,
    DynConnector, Failure,
};

#[derive(Debug, Clone, Default)]
pub struct Registry {
    pub config: Config,
}

impl Registry {
    pub fn new(config: Config) -> Self { Self { config } }

    pub fn load_default() -> Result<Self, super::config::ConfigError> { Ok(Self::new(Config::load_default()?)) }

    /// Host names: configured ones (sorted).
    pub fn hosts(&self) -> Vec<HostConfig> { self.config.hosts.values().cloned().collect() }

    pub fn host(&self, name: &str) -> HostConfig { self.config.host(name) }

    /// Connector for `host` (configured or implicit ssh).
    pub fn connector_for(&self, host: &HostConfig) -> Result<DynConnector, Failure> {
        let cc = self
            .config
            .connector(&host.connect)
            .ok_or_else(|| Failure::new("config", format!("[hosts.{}] connect = {:?}: unknown connector", host.name, host.connect)))?;
        let bad = |e: classify::RuleError| Failure::new("config", e.to_string());
        Ok(match cc {
            ConnectorConfig::Local => Arc::new(LocalConnector::default()),
            ConnectorConfig::Ssh { args } => {
                let mut all = args;
                all.extend(host.ssh_args.iter().cloned());
                let mut s = SshConnector::new(&host.target, all);
                if let Some(u) = &host.user {
                    s.args.splice(0..0, ["-l".to_owned(), u.clone()]);
                }
                if let Some(r) = &host.remote_mmuxd {
                    s.remote_mmuxd = r.clone();
                }
                if host.transport == Transport::Ssh {
                    return Ok(Arc::new(s));
                }
                // auto (default) / quic: QUIC once provisioned over this ssh
                let mut a = AutoConnector::new(&host.name, s, host.transport);
                a.port = host.quic_port;
                a.addr = host.quic_addr.as_deref().map(|t| super::quic::expand_addr(t, host)).transpose()?;
                a.bind = host.quic_bind.clone();
                a.timeout = host.quic_timeout.unwrap_or(a.timeout);
                a.retry = host.quic_retry.unwrap_or(a.retry);
                Arc::new(a)
            }
            ConnectorConfig::Command { before, stream, exec, upload, reauth_on, session_ttl } => Arc::new(CommandConnector {
                name: host.connect.clone(),
                host: host.clone(),
                before,
                stream,
                exec,
                upload,
                rules: classify::parse_rules(&reauth_on).map_err(bad)?,
                session_ttl,
            }),
            ConnectorConfig::Quic { addr, fingerprint, identity } => Arc::new(super::quic::QuicConnector {
                identity_dir: identity,
                ..super::quic::QuicConnector::new(&host.connect, &super::quic::expand_addr(&addr, host)?, fingerprint)
            }),
            ConnectorConfig::Script { path, reauth_on, session_ttl } => Arc::new(ScriptConnector {
                name: host.connect.clone(),
                path,
                host: host.clone(),
                rules: classify::parse_rules(&reauth_on).map_err(bad)?,
                session_ttl,
                last_ui: Default::default(),
            }),
        })
    }
}
