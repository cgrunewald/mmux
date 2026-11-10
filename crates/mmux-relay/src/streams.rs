//! App streams through the relay (CONTRACTS §7.5, §9.3.3.2; bead f24): a
//! `mmux.stream.open` request is answered by the relay that routes the pair,
//! which asks both daemons for a channel and splices them like a bridge.
//!
//! ```text
//!  opener daemon ── request mmux.stream.open{name, stream, role} to role:<app>/<role> ──► intercept
//!    single hub (v1): origin attached here (arrival == from) and the target too,
//!                     else NotFound no_route (no streams through gateways)
//!    same app (else PermissionDenied app_scope) ─► resolve role ─► policy (as a request)
//!    ≤ MAX_PER_INSTANCE live streams per instance, both ends (else Busy)
//!    opener daemon ◄─ relay.stream{side: open}    ─► channel a ─┐
//!    target daemon ◄─ relay.stream{side: accept}  ─► channel b ─┴─ splice(a, b), WINDOW per direction
//!  ◄── reply {stream, node}            BridgeUp{stream:<id>} … BridgeDown{stream:<id>} in the feed
//! ```
//!
//! Flow control is the bridges' (`mmux_core::conn::splice`): the relay never
//! grants a daemon credit for bytes it has not handed to the other one, so at
//! most [`WINDOW`] per direction sits here ([`StreamInfo::max_pending`]).
//! Close: either side's EOF / CLOSE ends both. Accept-mode hubs run this same
//! code. Stream bytes are never logged.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{atomic::Ordering, Arc, Mutex},
};

use mmux_core::conn::{splice, ChanStream, Client, ConnError, SpliceCounters, DEFAULT_WINDOW};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, parse_role_target, reason, topics},
    methods::PortFwdOpenResult,
    relay::BusMsg,
    ChannelId, Value,
};
use serde::{Deserialize, Serialize};

use crate::{
    feed::RelayEvent,
    fleet::Deny,
    router::{Inner, Relay},
};

/// Bytes in flight per direction (the daemon's PORTFWD window and our channel window).
pub const WINDOW: u32 = 512 * 1024;
const _: () = assert!(WINDOW == DEFAULT_WINDOW);
/// Live streams per instance (either end), CONTRACTS §7.5.
pub const MAX_PER_INSTANCE: usize = 64;
/// Feed / bridge-state id prefix.
pub const ID_PREFIX: &str = "stream:";
/// The daemon method that opens a stream's channel (`mmuxd::apps::streams::RELAY_STREAM`).
pub const RELAY_STREAM: &str = "relay.stream";
/// Ended streams kept for [`Relay::app_streams`].
const KEEP_ENDED: usize = 64;

/// One stream as the relay sees it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamInfo {
    pub id: String,
    pub app: String,
    pub name: String,
    /// The opener's node and role.
    pub from: String,
    pub from_role: String,
    /// The target's node and role.
    pub to: String,
    pub to_role: String,
    /// opener → target
    pub bytes_ab: u64,
    /// target → opener
    pub bytes_ba: u64,
    /// Most bytes the relay held for one direction at once (≤ [`WINDOW`] by design).
    pub max_pending: u64,
    pub live: bool,
    /// How it ended (`None` while live or after a clean close).
    pub error: Option<String>,
}

/// `(app, node, role)`.
type Instance = (String, String, String);

/// The relay's streams: live splices, per-instance counts, recently ended.
#[derive(Default)]
pub(crate) struct Streams {
    st: Mutex<St>,
}

#[derive(Default)]
struct St {
    live: BTreeMap<String, (StreamInfo, Arc<SpliceCounters>)>,
    ended: VecDeque<StreamInfo>,
    per_instance: HashMap<Instance, usize>,
}

impl St {
    fn release(&mut self, ends: &[Instance; 2]) {
        for k in ends {
            if let Some(n) = self.per_instance.get_mut(k) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    self.per_instance.remove(k);
                }
            }
        }
    }
}

impl Streams {
    /// Every live stream, then the last ended ones (oldest first).
    fn snapshot(&self) -> Vec<StreamInfo> {
        let st = self.st.lock().unwrap();
        let mut out: Vec<StreamInfo> = st.live.values().map(|(i, k)| with_counters(i, k)).collect();
        out.extend(st.ended.iter().cloned());
        out
    }

    /// Live streams as bridge rows (`Relay::state().bridges`).
    pub(crate) fn state(&self) -> Vec<crate::feed::BridgeState> {
        let st = self.st.lock().unwrap();
        st.live
            .values()
            .map(|(i, k)| {
                let i = with_counters(i, k);
                crate::feed::BridgeState {
                    id: format!("{ID_PREFIX}{}", i.id),
                    from: format!("{}:{}/{}", i.from, i.app, i.from_role),
                    to: format!("{}:{}/{} ({})", i.to, i.app, i.to_role, i.name),
                    up: true,
                    active: 1,
                    total: 1,
                    bytes_up: i.bytes_ab,
                    bytes_down: i.bytes_ba,
                    error: None,
                }
            })
            .collect()
    }

    /// Take a slot on both ends, or `Busy`.
    fn reserve(&self, ends: &[Instance; 2]) -> Result<(), RpcError> {
        let mut st = self.st.lock().unwrap();
        for (app, node, role) in ends {
            let n = st.per_instance.get(&(app.clone(), node.clone(), role.clone())).copied().unwrap_or(0);
            if n >= MAX_PER_INSTANCE {
                return Err(RpcError::new(ErrorCode::Busy, format!("{app}/{role} on {node} already has {MAX_PER_INSTANCE} streams")));
            }
        }
        for k in ends {
            *st.per_instance.entry(k.clone()).or_default() += 1;
        }
        Ok(())
    }

    fn release(&self, ends: &[Instance; 2]) { self.st.lock().unwrap().release(ends); }
}

fn with_counters(i: &StreamInfo, k: &SpliceCounters) -> StreamInfo {
    StreamInfo { bytes_ab: k.bytes_ab.load(Ordering::Relaxed), bytes_ba: k.bytes_ba.load(Ordering::Relaxed), max_pending: k.max_pending.load(Ordering::Relaxed), ..i.clone() }
}

impl Relay {
    /// Live app streams, then the last ended ones, with their splice counters.
    pub fn app_streams(&self) -> Vec<StreamInfo> { self.inner().streams.snapshot() }
}

/// `data.<key>` as a string.
fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    match v {
        Value::Map(kv) => kv.iter().find(|(k, _)| k.as_str() == Some(key)).and_then(|(_, v)| v.as_str()),
        _ => None,
    }
}

fn rpc(code: ErrorCode, m: impl Into<String>) -> RpcError { RpcError::new(code, m) }

fn no_route(why: String) -> RpcError { fleet_error(ErrorCode::NotFound, reason::NO_ROUTE, why) }

/// `PermissionDenied` with `data = {reason, hint?}`, and a `Denied` feed event.
fn deny(inner: &Inner, msg: &BusMsg, to: &str, d: &Deny) -> RpcError {
    let hint = d.hint.clone().unwrap_or_default();
    inner.emit(RelayEvent::Denied { id: msg.id.clone(), from: msg.from.clone(), to: to.to_owned(), what: format!("topic:{}", msg.topic), allow_hint: hint.clone(), reason: Some(d.reason.clone()) });
    let mut data = vec![(Value::from("reason"), Value::from(d.reason.as_str()))];
    if !hint.is_empty() {
        data.push((Value::from("hint"), Value::from(hint.as_str())));
    }
    RpcError { code: ErrorCode::PermissionDenied, message: format!("relay policy denies {} -> {to} topic:{} ({})", msg.from, msg.topic, d.reason), data: Some(Value::Map(data)) }
}

/// Handle `msg` here instead of delivering it. `None` = not a stream request:
/// route it as usual. `arrival` = the node it came from.
pub(crate) async fn intercept(inner: &Arc<Inner>, arrival: &str, msg: &BusMsg) -> Option<Result<Value, RpcError>> {
    if msg.topic != topics::STREAM_OPEN {
        return None;
    }
    Some(open(inner, arrival, msg).await)
}

async fn open(inner: &Arc<Inner>, arrival: &str, msg: &BusMsg) -> Result<Value, RpcError> {
    let (Some(name), Some(id), Some(from_role)) = (str_field(&msg.data, "name"), str_field(&msg.data, "stream"), str_field(&msg.data, "role")) else {
        return Err(rpc(ErrorCode::InvalidParams, "mmux.stream.open needs {name, stream, role}"));
    };
    if msg.app.is_empty() {
        return Err(fleet_error(ErrorCode::PermissionDenied, reason::APP_SCOPE, "streams are for app instances (no app identity)"));
    }
    let target = msg.to.clone().unwrap_or_default();
    let Some((to_app, to_role)) = parse_role_target(&target) else {
        return Err(rpc(ErrorCode::InvalidParams, format!("a stream goes to a role (role:<app>/<role>), not {target:?}")));
    };
    let (to_app, to_role) = (to_app.to_owned(), to_role.to_owned());
    if to_app != msg.app {
        let d = Deny { reason: reason::APP_SCOPE.into(), hint: None };
        let mut e = deny(inner, msg, &target, &d);
        e.message = format!("app {} may not open a stream to app {to_app}'s {to_role}", msg.app);
        return Err(e);
    }
    // v1 streams are single-hub: the opener must be attached here, not behind a gateway.
    let from = msg.from.clone();
    if from != arrival || inner.client_of(arrival).is_none() {
        return Err(no_route(format!("streams do not cross gateways (v1): {from} is not attached to this hub")));
    }
    let candidates = inner.resolve_role(msg).await.map_err(|r| fleet_error(if r == reason::NO_INSTANCE { ErrorCode::NotFound } else { ErrorCode::Busy }, r, format!("{r}: no instance of {target}")))?;
    let Some(to) = candidates.iter().find(|n| inner.is_attached(n)).cloned() else {
        return Err(match candidates.iter().find(|n| inner.nodes.get(n).is_some()) {
            Some(n) => rpc(ErrorCode::RelayDown, format!("{n} is not connected")),
            None => no_route(format!("no instance of {target} on this hub (streams do not cross gateways in v1)")),
        });
    };
    if let Err(d) = inner.check(msg, &from, &to) {
        return Err(deny(inner, msg, &to, &d));
    }
    let ends: [Instance; 2] = [(msg.app.clone(), from.clone(), from_role.to_owned()), (msg.app.clone(), to.clone(), to_role.clone())];
    inner.streams.reserve(&ends)?;
    let info = StreamInfo { id: id.to_owned(), app: msg.app.clone(), name: name.to_owned(), from: from.clone(), from_role: from_role.to_owned(), to: to.clone(), to_role: to_role.clone(), live: true, ..Default::default() };
    match channels(inner, &info).await {
        Ok((a, b)) => {
            let counters = Arc::new(SpliceCounters::default());
            inner.streams.st.lock().unwrap().live.insert(info.id.clone(), (info.clone(), counters.clone()));
            tracing::info!(stream = %id, app = %msg.app, from = %from, role = %to_role, node = %to, "app stream opened");
            inner.emit(RelayEvent::BridgeUp { id: format!("{ID_PREFIX}{id}") });
            tokio::spawn(run(inner.clone(), info, ends, a, b, counters));
            Ok(Value::Map(vec![(Value::from("stream"), Value::from(id)), (Value::from("node"), Value::from(to.as_str()))]))
        }
        Err(e) => {
            tracing::warn!(stream = %id, app = %msg.app, node = %to, err = %e.message, "app stream open failed");
            inner.streams.release(&ends);
            Err(e)
        }
    }
}

/// `relay.stream` on the opener (validates its pending id first), then on the
/// target (checks the role takes `name`, tells the instance); both adopted.
async fn channels(inner: &Inner, i: &StreamInfo) -> Result<(ChanStream, ChanStream), RpcError> {
    let ca = inner.client_of(&i.from).ok_or_else(|| rpc(ErrorCode::RelayDown, format!("{} is not connected", i.from)))?;
    let cb = inner.client_of(&i.to).ok_or_else(|| rpc(ErrorCode::RelayDown, format!("{} is not connected", i.to)))?;
    let side = |s: &str, role: &str| {
        let mut m = vec![(Value::from("stream"), Value::from(i.id.as_str())), (Value::from("side"), Value::from(s)), (Value::from("app"), Value::from(i.app.as_str())), (Value::from("role"), Value::from(role))];
        if s == "accept" {
            m.extend([(Value::from("name"), Value::from(i.name.as_str())), (Value::from("from"), Value::from(i.from.as_str())), (Value::from("from_role"), Value::from(i.from_role.as_str()))]);
        }
        Value::Map(m)
    };
    let ch_a = relay_stream(&ca, &i.from, side("open", &i.from_role)).await?;
    // adopted at once: dropping it on a failure below CLOSEs the opener's channel
    let a = ChanStream::adopt(&ca, ch_a).await.map_err(|e| conn_error(&i.from, e))?;
    let ch_b = relay_stream(&cb, &i.to, side("accept", &i.to_role)).await?;
    let b = ChanStream::adopt(&cb, ch_b).await.map_err(|e| conn_error(&i.to, e))?;
    Ok((a, b))
}

async fn relay_stream(c: &Client, node: &str, params: Value) -> Result<ChannelId, RpcError> {
    let v = c.call_raw(RELAY_STREAM, params).await.map_err(|e| conn_error(node, e))?;
    let r: PortFwdOpenResult = mmux_proto::value::from_value(&v).map_err(|e| rpc(ErrorCode::Internal, format!("{node}: relay.stream result: {e}")))?;
    Ok(r.channel)
}

fn conn_error(node: &str, e: ConnError) -> RpcError {
    match e {
        ConnError::Rpc(e) => e,
        ConnError::Timeout(_) => rpc(ErrorCode::Timeout, format!("{node} did not answer relay.stream")),
        e => rpc(ErrorCode::RelayDown, format!("{node}: {e}")),
    }
}

/// Splice until either side ends, then free the slots and report.
async fn run(inner: Arc<Inner>, info: StreamInfo, ends: [Instance; 2], a: ChanStream, b: ChanStream, counters: Arc<SpliceCounters>) {
    let r = splice(a, b, counters.clone()).await;
    if let Err(e) = &r {
        tracing::debug!(stream = %info.id, "stream splice ended: {e}");
    }
    let done = StreamInfo { live: false, error: r.as_ref().err().cloned(), ..with_counters(&info, &counters) };
    {
        let mut st = inner.streams.st.lock().unwrap();
        st.live.remove(&info.id);
        st.release(&ends);
        if st.ended.len() >= KEEP_ENDED {
            st.ended.pop_front();
        }
        st.ended.push_back(done.clone());
    }
    let reason = match &done.error {
        None => format!("closed ({} B up, {} B down)", done.bytes_ab, done.bytes_ba),
        Some(e) => format!("ended: {e}"),
    };
    tracing::info!(stream = %info.id, app = %info.app, bytes = done.bytes_ab + done.bytes_ba, err = done.error.as_deref().unwrap_or(""), "app stream closed");
    inner.emit(RelayEvent::BridgeDown { id: format!("{ID_PREFIX}{}", info.id), reason });
}
