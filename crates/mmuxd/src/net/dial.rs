//! Dialing a fabric's hub (CONTRACTS §5.2, §5.5; bead f22): which driver a
//! [`LinkPlan`] uses, the bearer token from the daemon's environment, the
//! `DialTarget` / `HelloSpec`, and the machine-key link signer.
//!
//! ```text
//!  LinkPlan{fabric, link, driver?, url, auth, proxy, pin, heartbeat}
//!     transport() = driver | link        ("ws" built in, else a [[driver]] name)
//!     token()     = auth.kind = token → $<auth.env> (daemon env) | auth.file     (never logged)
//!     target()    = DialTarget{url, peer = hub, token, proxy, pin}
//!     hello()     = HelloSpec{node = me, fabric, token}
//!  SessionClient::start_with(driver, target, hello, LinkKeySigner(me, machine key), opts)
//! ```
//!
//! Tokens never reach a log line, `describe()`, `net.status`, or a
//! `relay-mac` link (those are never dialed).

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    sync::Arc,
};

use mmux_fleet::{
    network::{LinkPlan, LINK_RELAY_MAC, LINK_WS},
    AuthKind, MachineKey,
};
use mmux_link::{
    session::{HelloSpec, Signer},
    ws::{Roots, WsClientConfig, WsDriver, DEFAULT_USER_AGENT},
    DialTarget, LinkDriver, DEFAULT_CONNECT_TIMEOUT_MS,
};

/// Reads one variable of the daemon's environment (tests install their own).
pub type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The daemon process environment.
pub fn process_env() -> EnvFn { Arc::new(|k: &str| std::env::var(k).ok()) }

/// Signs the link `proof` with this machine's key (CONTRACTS §5.2.1).
pub struct LinkKeySigner {
    pub node: String,
    pub key: Arc<MachineKey>,
}

impl Signer for LinkKeySigner {
    fn node(&self) -> String { self.node.clone() }
    fn sign(&self, transcript: &[u8]) -> String { self.key.sign(transcript) }
}

/// The transport behind a plan: `ws` or a `[[driver]]` name.
pub fn transport(plan: &LinkPlan) -> &str { plan.driver.as_deref().unwrap_or(&plan.link) }

/// Whether this daemon dials `plan` at all: never `relay-mac` (the Mac dials
/// us), never a Mac hub, never a fabric whose hub runs on this node.
pub fn dialed(plan: &LinkPlan, hub_node: Option<&str>, hub_is_mac: bool, me: &str) -> bool {
    plan.link != LINK_RELAY_MAC && transport(plan) != LINK_RELAY_MAC && !hub_is_mac && hub_node != Some(me) && plan.url.is_some()
}

/// The bearer token for `plan` (`auth.kind = "token"`): `$<auth.env>` from
/// the daemon's environment, else the first line of `auth.file`. Errors never
/// contain the token.
pub fn token(plan: &LinkPlan, env: &EnvFn) -> Result<Option<String>, String> {
    if plan.auth.kind != AuthKind::Token {
        return Ok(None);
    }
    if let Some(var) = &plan.auth.env {
        if let Some(v) = env(var).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) {
            return Ok(Some(v));
        }
    }
    if let Some(file) = &plan.auth.file {
        return match std::fs::read_to_string(file) {
            Ok(s) => s.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| Some(l.to_owned())).ok_or_else(|| format!("auth: token file {file} is empty")),
            Err(e) => Err(format!("auth: token file {file}: {}", e.kind())),
        };
    }
    Err(format!("auth: token not set (${} is empty in the daemon's environment)", plan.auth.env.as_deref().unwrap_or("?")))
}

/// `DialTarget` for `plan` (`peer` = the hub label).
pub fn target(plan: &LinkPlan, hub: &str, token: Option<String>) -> DialTarget {
    DialTarget {
        url: plan.url.clone().unwrap_or_default(),
        peer: hub.to_owned(),
        token,
        proxy: plan.proxy.clone(),
        pin: plan.pin.clone(),
        connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
    }
}

/// The `hello` this node sends on `plan`'s fabric.
pub fn hello(plan: &LinkPlan, me: &str, token: Option<String>) -> HelloSpec { HelloSpec { node: me.to_owned(), fabric: plan.fabric.clone(), token } }

/// The built-in ws driver for `plan`: pin → `PinOnly`, else the native roots.
pub fn ws_driver(plan: &LinkPlan) -> Arc<dyn LinkDriver> {
    let roots = if plan.pin.is_some() { Roots::PinOnly } else { Roots::Native };
    Arc::new(WsDriver::new(WsClientConfig { roots, user_agent: DEFAULT_USER_AGENT.to_owned() }))
}

/// Whether `plan` uses the built-in ws transport.
pub fn is_ws(plan: &LinkPlan) -> bool { transport(plan) == LINK_WS }

/// `ws wss://hub:8443/bus via proxy:3128`: no credentials, no token.
pub fn describe(plan: &LinkPlan) -> String {
    let mut s = format!("{} {}", transport(plan), plan.url.as_deref().unwrap_or(""));
    if let Some(p) = &plan.proxy {
        s.push_str(" via ");
        s.push_str(&strip_userinfo(p));
    }
    s
}

/// `http://user:pass@host:3128` → `http://host:3128`.
fn strip_userinfo(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let rest = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
            format!("{scheme}://{rest}")
        }
        None => url.rsplit_once('@').map_or(url, |(_, h)| h).to_owned(),
    }
}

/// What makes two plans the same session: a change restarts it. The token
/// enters only as a hash, so the key is safe to compare and keep.
pub fn plan_key(plan: &LinkPlan, token: Option<&str>) -> String {
    let mut h = DefaultHasher::new();
    token.hash(&mut h);
    format!(
        "{}|{}|{}|{}|{}|{}|{}|{:?}|{}|{:x}",
        plan.fabric,
        plan.link,
        transport(plan),
        plan.url.as_deref().unwrap_or(""),
        plan.proxy.as_deref().unwrap_or(""),
        plan.pin.as_deref().unwrap_or(""),
        plan.heartbeat_ms,
        plan.auth.kind,
        plan.auth.env.as_deref().unwrap_or(""),
        h.finish()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmux_fleet::AuthDecl;

    fn plan() -> LinkPlan {
        LinkPlan {
            fabric: "devboxes".into(),
            link: "ws".into(),
            url: Some("wss://hub:8443/bus".into()),
            auth: AuthDecl { kind: AuthKind::Token, env: Some("TOK".into()), file: None },
            proxy: Some("http://u:p@proxy:3128".into()),
            ..Default::default()
        }
    }

    #[test]
    fn token_from_env_never_in_describe_or_key() {
        let env: EnvFn = Arc::new(|k: &str| (k == "TOK").then(|| " s3cret\n".to_owned()));
        let p = plan();
        assert_eq!(token(&p, &env).unwrap().as_deref(), Some("s3cret"));
        let none: EnvFn = Arc::new(|_: &str| None);
        let e = token(&p, &none).unwrap_err();
        assert!(e.contains("$TOK"), "{e}");
        assert_eq!(describe(&p), "ws wss://hub:8443/bus via http://proxy:3128");
        let k = plan_key(&p, Some("s3cret"));
        assert!(!k.contains("s3cret"));
        assert_ne!(k, plan_key(&p, Some("other")));
    }

    #[test]
    fn relay_mac_mac_hubs_and_own_hub_are_not_dialed() {
        let p = plan();
        assert!(dialed(&p, Some("beads-hub"), false, "devbox"));
        assert!(!dialed(&p, Some("beads-hub"), false, "beads-hub"));
        assert!(!dialed(&p, Some("mac"), true, "omarchy"));
        assert!(!dialed(&LinkPlan { link: LINK_RELAY_MAC.into(), ..p.clone() }, Some("mac"), false, "x"));
        assert!(!dialed(&LinkPlan { url: None, ..p }, None, false, "x"));
    }
}
