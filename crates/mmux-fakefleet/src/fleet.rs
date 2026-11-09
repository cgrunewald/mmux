//! The fleet pieces around the daemons (CONTRACTS §9.8, §10.1): network.toml
//! with the live hub URLs, hub tokens, the Mac's relay docs and its
//! `mmux.secret.get` handler.
//!
//! ```text
//!  network.toml ─parse─► NetworkConfig ─► [[hub]] started on 127.0.0.1:0 ─► substitute(url, pin)
//!     ─render─► text ─► Controller::set_network (signed, pushed)
//!  Controller docs ──(every 50 ms, on change)──► Mac relay set_fleet
//!  mac daemon bus ── mmux.secret.get ──► SecretSink ──► Controller::serve_secret_get(msg.from)
//! ```

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use mmux_fleet::{AuthKind, DocKind, HubTls, Machine, NetworkConfig, Roster, Topology};
use mmux_fleetctl::{
    link::{json_to_value, value_to_json},
    Controller,
};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::topics,
    relay::BusMsg,
    Value,
};
use mmux_relay::FleetDocs;
use mmuxd::bus::BusSink;

/// The nodes a fleet's fabrics reach, before enrollment: a roster with the
/// spec's labels and no keys (fabric membership by selector).
pub fn topology(net: &NetworkConfig, machines: &[(String, Vec<String>)]) -> Topology {
    let mut roster = Roster::default();
    for (name, labels) in machines {
        roster.machines.insert(name.clone(), Machine { labels: labels.iter().cloned().collect(), ..Default::default() });
    }
    Topology::build(net, &roster)
}

/// `[[hub]]` with TLS? (`tls = "plain"` → `ws://`; self-signed or files → `wss://` self-signed here).
pub fn hub_tls(h: &mmux_fleet::HubDecl) -> bool { !matches!(&h.tls, HubTls::Mode(m) if m == "plain") }

/// Point `fabric` at the hub listening on `url` (pinned by `pin` when TLS):
/// the fabric's `hub` URL, its `[[hub]].listen`, and every `[[link]]` into it.
pub fn substitute(net: &mut NetworkConfig, fabric: &str, url: &str, pin: Option<&str>) {
    for f in net.fabric.iter_mut().filter(|f| f.name == fabric) {
        if f.hub.contains("://") {
            f.hub = url.to_owned();
        }
        f.hub_pin = pin.map(str::to_owned);
    }
    for h in net.hub.iter_mut().filter(|h| h.fabric == fabric) {
        h.listen = url.to_owned();
    }
    for l in net.link.iter_mut().filter(|l| l.fabric == fabric) {
        l.url = url.to_owned();
    }
}

/// `auth.env` names of token fabrics (`fabric → env var`).
pub fn token_envs(net: &NetworkConfig) -> BTreeMap<String, String> {
    net.fabric.iter().filter(|f| f.auth.kind == AuthKind::Token).filter_map(|f| Some((f.name.clone(), f.auth.env.clone()?))).collect()
}

/// A TOML basic string.
fn q(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(o, "\\u{:04X}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn arr(v: &[String]) -> String { format!("[{}]", v.iter().map(|s| q(s)).collect::<Vec<_>>().join(", ")) }

/// network.toml text for `n` (what `Controller::set_network` parses back).
pub fn render_network(n: &NetworkConfig) -> String {
    let mut o = String::new();
    for f in &n.fabric {
        let _ = writeln!(o, "[[fabric]]\nname = {}\nmachines = {}\nlink = {}\nhub = {}", q(&f.name), arr(&f.machines), q(&f.link), q(&f.hub));
        let kind = match f.auth.kind {
            AuthKind::None => "none",
            AuthKind::Token => "token",
            AuthKind::Mtls => "mtls",
        };
        let mut auth = format!("kind = {}", q(kind));
        if let Some(e) = &f.auth.env {
            let _ = write!(auth, ", env = {}", q(e));
        }
        if let Some(p) = &f.auth.file {
            let _ = write!(auth, ", file = {}", q(p));
        }
        let _ = writeln!(o, "auth = {{ {auth} }}");
        for (k, v) in [("heartbeat", &f.heartbeat), ("hub_pin", &f.hub_pin), ("proxy", &f.proxy)] {
            if let Some(v) = v {
                let _ = writeln!(o, "{k} = {}", q(v));
            }
        }
        if let Some(r) = f.resume {
            let _ = writeln!(o, "resume = {r}");
        }
        o.push('\n');
    }
    for h in &n.hub {
        let tls = match &h.tls {
            HubTls::Mode(m) => q(m),
            HubTls::Files { cert, key } => format!("{{ cert = {}, key = {} }}", q(cert), q(key)),
        };
        let _ = writeln!(o, "[[hub]]\nfabric = {}\non = {}\nlisten = {}\ntls = {tls}\n", q(&h.fabric), q(&h.on), q(&h.listen));
    }
    for g in &n.gateway {
        let _ = writeln!(o, "[[gateway]]\non = {}\nfabrics = {}\n", q(&g.on), arr(&g.fabrics));
    }
    for l in &n.link {
        let _ = writeln!(o, "[[link]]\nname = {}\ndriver = {}\nurl = {}\nfabric = {}\n", q(&l.name), q(&l.driver), q(&l.url), q(&l.fabric));
    }
    for d in &n.driver {
        let _ = writeln!(o, "[[driver]]\nname = {}\nexec = {}\nsha256 = {}\n", q(&d.name), arr(&d.exec), q(&d.sha256));
    }
    for (m, mn) in &n.machines {
        let _ = writeln!(o, "[machines.{}]\nlinks = {}\n", q(m), arr(&mn.links));
    }
    o
}

/// The docs the controller signed, as the Mac relay takes them.
pub fn relay_docs(ctl: &Controller) -> Option<FleetDocs> {
    let fleet_pub = ctl.keys().fleet_key().ok()?.public().as_b64().to_owned();
    Some(FleetDocs { fleet_pub, roster: ctl.roster(), policy: ctl.policy(), placement: ctl.placement(), network: ctl.network() })
}

/// Versions of every doc the controller holds (to spot a change).
pub fn doc_versions(ctl: &Controller) -> BTreeMap<DocKind, u64> { ctl.doc_versions() }

/// The controller while the Mac is up (`None` while it is down).
pub type CtlSlot = Arc<Mutex<Option<Arc<Controller>>>>;

/// `mmux.secret.get` on the Mac's daemon → the controller (f26/f28 handler).
/// `msg.from` is the requester as the hub / relay verified it.
pub struct SecretSink(pub CtlSlot);

impl SecretSink {
    fn get(&self, msg: &BusMsg) -> Result<Value, RpcError> {
        let ctl = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| RpcError::new(ErrorCode::RelayDown, "the controller is down"))?;
        let reply = ctl.serve_secret_get(&msg.from, &value_to_json(&msg.data))?;
        json_to_value(&reply).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
    }
}

// `#[async_trait]` by hand: the crate has no async-trait dependency.
impl BusSink for SecretSink {
    fn name(&self) -> String { "fakefleet-secrets".into() }

    fn on(&self) -> Vec<String> { Vec::new() }

    fn serve(&self) -> Vec<String> { vec![topics::SECRET_GET.to_owned()] }

    fn accepts(&self, msg: &BusMsg) -> bool { msg.topic == topics::SECRET_GET }

    fn signal<'a, 'b, 'r>(&'a self, _msg: &'b BusMsg) -> Pin<Box<dyn Future<Output = ()> + Send + 'r>>
    where
        'a: 'r,
        'b: 'r,
        Self: 'r,
    {
        Box::pin(async {})
    }

    fn request<'a, 'b, 'r>(&'a self, msg: &'b BusMsg) -> Pin<Box<dyn Future<Output = Result<Value, RpcError>> + Send + 'r>>
    where
        'a: 'r,
        'b: 'r,
        Self: 'r,
    {
        let r = self.get(msg);
        Box::pin(async move { r })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESIGN: &str = include_str!("../../mmux-fleet/tests/fixtures/network/design.toml");

    #[test]
    fn render_round_trips_the_design_network() {
        let n = mmux_fleet::network::parse(DESIGN).unwrap();
        let back = mmux_fleet::network::parse(&render_network(&n)).unwrap_or_else(|d| panic!("{d:?}\n{}", render_network(&n)));
        assert_eq!(back, n);
    }

    #[test]
    fn substitute_points_the_fabric_its_hub_and_links_at_the_live_url() {
        let mut n = mmux_fleet::network::parse(DESIGN).unwrap();
        let pin = format!("sha256:{}", "ab".repeat(16));
        substitute(&mut n, "devboxes", "wss://127.0.0.1:5555/bus", Some(&pin));
        let dev = n.fabric.iter().find(|f| f.name == "devboxes").unwrap();
        assert_eq!((dev.hub.as_str(), dev.hub_pin.as_deref()), ("wss://127.0.0.1:5555/bus", Some(pin.as_str())));
        assert_eq!(n.hub[0].listen, "wss://127.0.0.1:5555/bus");
        assert_eq!(n.link[0].url, "wss://127.0.0.1:5555/bus");
        let home = n.fabric.iter().find(|f| f.name == "home").unwrap();
        assert_eq!((home.hub.as_str(), home.hub_pin.as_deref()), ("mac", None));
        assert_eq!(mmux_fleet::network::parse(&render_network(&n)), Ok(n.clone()));
        assert_eq!(token_envs(&n), BTreeMap::from([("devboxes".to_owned(), "DEVBOX_IDENTITY_TOKEN".to_owned())]));
    }
}
