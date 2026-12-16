//! Fleet apps wire types (harness/apps/CONTRACTS.md §6–§9, §13, §14).
//!
//! ```text
//!  controller (Mac / headless)            mmuxd (every machine)
//!  fleet.enroll / fleet.push ───────────► fleet docs (signed roster, policy, placement, network)
//!  bundle.have|put|commit|activate ─────► bundle store v2 ──► supervisor ──► app socket ──► service
//!  app.status / app.logs ◄────────────── topic app.instance
//!  hub ── bus.forward ──► gateway daemon        net.status / net.path, topic net.link
//! ```
//!
//! Like [`crate::agents`], every method and topic here is typed but decodes as
//! `Call::Unknown` / `EventData::Unknown`, so older peers keep working: use [`m`]
//! with `Request::typed`, [`decode`] on the server, and [`t`] with
//! `Event::decode`. Every struct is `#[serde(default)]`.
//!
//! Also here: [`reason`] (the `data.reason` strings of fleet failures, §13),
//! [`topics`] (the reserved `mmux.*` bus topics, §0 planner 10) and
//! [`panel_err`] (the web panel bridge error codes, §12.2).
//!
//! Capabilities: [`crate::handshake::caps::FLEET`], `APPS`, `BUNDLES2`, `NET`.

use serde::{Deserialize, Serialize};

use crate::{
    error::{ErrorCode, RpcError},
    methods::Empty,
    relay::{BusDeliverResult, BusMsg},
    value::Value,
};

// ------------------------------------------------------------------ limits

/// Bundle chunk size (CONTRACTS §9.7.1): fits [`crate::relay::MAX_BUS_DATA`] with overhead.
pub const CHUNK: usize = 192 * 1024;
/// Max idempotency key length (CONTRACTS §6.1).
pub const MAX_KEY_LEN: usize = 64;
/// Bundle versions kept per app (rollback window, §9.7.2).
pub const KEEP_BUNDLES: usize = 3;

/// A valid idempotency key: 1..=64 bytes of `[A-Za-z0-9._:-]` (CONTRACTS §6.1).
pub fn key_valid(k: &str) -> bool {
    !k.is_empty() && k.len() <= MAX_KEY_LEN && k.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// `to` prefix of a role target: `role:<app>/<role>` (CONTRACTS §6.2).
pub const ROLE_PREFIX: &str = "role:";

/// `role:<app>/<role>`.
pub fn role_target(app: &str, role: &str) -> String { format!("{ROLE_PREFIX}{app}/{role}") }

/// Split `role:<app>/<role>` into `(app, role)`; `None` for any other `to`.
pub fn parse_role_target(to: &str) -> Option<(&str, &str)> {
    let rest = to.strip_prefix(ROLE_PREFIX)?;
    let (app, role) = rest.split_once('/')?;
    (!app.is_empty() && !role.is_empty() && !role.contains('/')).then_some((app, role))
}

// ------------------------------------------------------------------ reasons

/// `data.reason` of fleet failures (CONTRACTS §13). Codes stay the existing
/// [`ErrorCode`]s; old peers ignore `data`.
pub mod reason {
    pub const NO_INSTANCE: &str = "no_instance";
    pub const STALE_PLACEMENT: &str = "stale_placement";
    pub const PLACEMENT_FROZEN: &str = "placement_frozen";
    pub const NO_ROUTE: &str = "no_route";
    pub const LOOP: &str = "loop";
    pub const UNSIGNED: &str = "unsigned";
    pub const BAD_SIGNATURE: &str = "bad_signature";
    pub const NOT_IN_ROSTER: &str = "not_in_roster";
    pub const FLEET_MISMATCH: &str = "fleet_mismatch";
    /// Policy denied.
    pub const DENIED: &str = "denied";
    pub const APP_SCOPE: &str = "app_scope";
    pub const GRANT_MISSING: &str = "grant_missing";
    /// KV revision mismatch.
    pub const CONFLICT: &str = "conflict";
    pub const LEASE_LOST: &str = "lease_lost";
    pub const CRASH_LOOP: &str = "crash_loop";
    pub const BUNDLE_SHA: &str = "bundle_sha";
    pub const BUNDLE_MISSING: &str = "bundle_missing";
    pub const DRIVER_SHA: &str = "driver_sha";
    pub const RESUME_LOST: &str = "resume_lost";
    pub const AUTH: &str = "auth";
    pub const OLD_DAEMON: &str = "old_daemon";
    pub const CONSENT_REQUIRED: &str = "consent_required";
    pub const TOO_LARGE: &str = "too_large";
    pub const RATE: &str = "rate";
    /// Blobs: the app's blob quota on that machine is full (docs/apps.md §16).
    pub const QUOTA: &str = "quota";
    /// Blobs: bytes that do not hash to their id (every holder's copy was bad).
    pub const VERIFY_FAILED: &str = "verify_failed";

    /// Every reason above, in §13 order.
    pub const ALL: &[&str] = &[
        NO_INSTANCE,
        STALE_PLACEMENT,
        PLACEMENT_FROZEN,
        NO_ROUTE,
        LOOP,
        UNSIGNED,
        BAD_SIGNATURE,
        NOT_IN_ROSTER,
        FLEET_MISMATCH,
        DENIED,
        APP_SCOPE,
        GRANT_MISSING,
        CONFLICT,
        LEASE_LOST,
        CRASH_LOOP,
        BUNDLE_SHA,
        BUNDLE_MISSING,
        DRIVER_SHA,
        RESUME_LOST,
        AUTH,
        OLD_DAEMON,
        CONSENT_REQUIRED,
        TOO_LARGE,
        RATE,
        QUOTA,
        VERIFY_FAILED,
    ];
}

/// A fleet failure: `code` + `data = {"reason": reason}` (CONTRACTS §4).
pub fn fleet_error(code: ErrorCode, reason: &str, message: impl Into<String>) -> RpcError {
    RpcError { code, message: message.into(), data: Some(Value::Map(vec![(Value::from("reason"), Value::from(reason))])) }
}

/// Mark only explicit service replies. A service can return the same code and
/// reason as the bus, so neither field alone identifies the origin.
pub fn service_error(code: ErrorCode, reason: Option<&str>, message: String) -> RpcError {
    let mut data = vec![(Value::from("origin"), Value::from("service"))];
    if let Some(reason) = reason {
        data.push((Value::from("reason"), Value::from(reason)));
    }
    RpcError { code, message, data: Some(Value::Map(data)) }
}

pub fn is_service_error(e: &RpcError) -> bool {
    matches!(&e.data, Some(Value::Map(kv)) if kv.iter().any(|(k, v)| k.as_str() == Some("origin") && v.as_str() == Some("service")))
}

/// `data.reason` of an error, if it carries one.
pub fn reason_of(e: &RpcError) -> Option<&str> {
    match e.data.as_ref()? {
        Value::Map(kv) => kv.iter().find(|(k, _)| k.as_str() == Some("reason")).and_then(|(_, v)| v.as_str()),
        _ => None,
    }
}

/// CLI exit codes (CONTRACTS §13), extending `mmux signal`'s.
pub mod exit {
    pub const OK: i32 = 0;
    pub const USAGE: i32 = 2;
    pub const DENIED: i32 = 3;
    pub const RELAY_DOWN: i32 = 4;
    pub const TIMEOUT: i32 = 5;
    /// No handler / no instance.
    pub const NO_INSTANCE: i32 = 6;
    pub const CONSENT_DECLINED: i32 = 7;
    /// Verification failed (signature / sha).
    pub const VERIFY: i32 = 8;
}

/// JSON-RPC error codes on the app socket (CONTRACTS §7.2), beyond
/// `mmux_plugin_sdk::jsonrpc`'s. App socket errors also put
/// `data = {"code": "<ErrorCode snake_case>", "reason": "<§13 reason>"}` so SDKs
/// can tell `RelayDown` / `Timeout` / `Busy` apart (they share numbers there).
///
/// Also the app socket's method and notification names (§7.2), shared by
/// mmuxd (f16) and the SDKs (f31, f32).
pub mod appsock {
    pub const PERMISSION_DENIED: i64 = -32001;
    pub const TIMEOUT: i64 = -32002;
    pub const NOT_FOUND: i64 = -32003;
    pub const BUSY: i64 = -32004;
    pub const RELAY_DOWN: i64 = -32005;

    /// Env var naming the instance socket (§7.1).
    pub const ENV_SOCKET: &str = "MMUX_APP_SOCKET";

    pub const APP_HELLO: &str = "app.hello";
    pub const BUS_REQUEST: &str = "bus.request";
    pub const BUS_SIGNAL: &str = "bus.signal";
    pub const BUS_SERVE: &str = "bus.serve";
    pub const BUS_ON: &str = "bus.on";
    pub const BUS_RESPOND: &str = "bus.respond";
    pub const HEALTH_OK: &str = "health.ok";
    pub const KV_GET: &str = "kv.get";
    pub const KV_PUT: &str = "kv.put";
    pub const KV_DEL: &str = "kv.del";
    pub const KV_LIST: &str = "kv.list";
    pub const KV_WATCH: &str = "kv.watch";
    pub const QUEUE_PUT: &str = "queue.put";
    pub const QUEUE_CLAIM: &str = "queue.claim";
    pub const QUEUE_HEARTBEAT: &str = "queue.heartbeat";
    pub const QUEUE_ACK: &str = "queue.ack";
    pub const QUEUE_NACK: &str = "queue.nack";
    pub const QUEUE_LIST: &str = "queue.list";
    pub const QUEUE_STATS: &str = "queue.stats";
    pub const SECRET_GET: &str = "secret.get";
    pub const PANE_SPAWN: &str = "pane.spawn";
    pub const PANE_WRITE: &str = "pane.write";
    pub const PANE_READ: &str = "pane.read";
    pub const AGENTS_LIST: &str = "agents.list";
    pub const AGENTS_WAIT: &str = "agents.wait";
    pub const STREAM_OPEN: &str = "stream.open";
    pub const STREAM_ACCEPT: &str = "stream.accept";
    pub const LOG: &str = "log";

    /// Every method a service may call.
    pub const METHODS: &[&str] = &[
        APP_HELLO, BUS_REQUEST, BUS_SIGNAL, BUS_SERVE, BUS_ON, BUS_RESPOND, HEALTH_OK, KV_GET, KV_PUT, KV_DEL, KV_LIST, KV_WATCH, QUEUE_PUT, QUEUE_CLAIM, QUEUE_HEARTBEAT, QUEUE_ACK,
        QUEUE_NACK, QUEUE_LIST, QUEUE_STATS, SECRET_GET, PANE_SPAWN, PANE_WRITE, PANE_READ, AGENTS_LIST, AGENTS_WAIT, STREAM_OPEN, STREAM_ACCEPT, LOG,
    ];

    /// Daemon → service notifications: `bus.request{id, msg}`, `bus.signal{msg}`,
    /// `kv.changed{key, rev, value}`, `stream.incoming{stream, name, from, path}`.
    pub const NOTE_BUS_REQUEST: &str = "bus.request";
    pub const NOTE_BUS_SIGNAL: &str = "bus.signal";
    pub const NOTE_KV_CHANGED: &str = "kv.changed";
    pub const NOTE_STREAM_INCOMING: &str = "stream.incoming";
    pub const NOTIFICATIONS: &[&str] = &[NOTE_BUS_REQUEST, NOTE_BUS_SIGNAL, NOTE_KV_CHANGED, NOTE_STREAM_INCOMING];
}

/// Web panel bridge error codes (CONTRACTS §12.2).
pub mod panel_err {
    pub const DENIED: &str = "denied";
    pub const TIMEOUT: &str = "timeout";
    pub const NOT_FOUND: &str = "not_found";
    pub const RELAY_DOWN: &str = "relay_down";
    pub const INVALID: &str = "invalid";
    pub const BUSY: &str = "busy";
    pub const INTERNAL: &str = "internal";
    pub const ALL: &[&str] = &[DENIED, TIMEOUT, NOT_FOUND, RELAY_DOWN, INVALID, BUSY, INTERNAL];
}

// ------------------------------------------------------------------ reserved topics

/// Reserved bus topics for built-in fleet services (CONTRACTS §0 planner 10).
/// App manifests may not declare `mmux.*` topics ([`is_reserved`]).
pub mod topics {
    /// The namespace (first segment).
    pub const NAMESPACE: &str = "mmux";

    pub const BUNDLE_HAVE: &str = "mmux.bundle.have";
    pub const BUNDLE_PUT: &str = "mmux.bundle.put";
    pub const BUNDLE_COMMIT: &str = "mmux.bundle.commit";
    pub const BUNDLE_ACTIVATE: &str = "mmux.bundle.activate";
    pub const BUNDLE_LIST: &str = "mmux.bundle.list";
    pub const BUNDLE_REMOVE: &str = "mmux.bundle.remove";

    pub const FLEET_IDENTITY: &str = "mmux.fleet.identity";
    pub const FLEET_ENROLL: &str = "mmux.fleet.enroll";
    pub const FLEET_PUSH: &str = "mmux.fleet.push";
    pub const FLEET_DOCS: &str = "mmux.fleet.docs";
    pub const FLEET_GET: &str = "mmux.fleet.get";
    pub const FLEET_FACTS: &str = "mmux.fleet.facts";

    pub const APP_STATUS: &str = "mmux.app.status";
    pub const APP_LOGS: &str = "mmux.app.logs";
    pub const APP_RESTART: &str = "mmux.app.restart";
    pub const APP_START: &str = "mmux.app.start";
    pub const APP_STOP: &str = "mmux.app.stop";
    pub const APP_RUN: &str = "mmux.app.run";
    pub const APP_JOB_RUNS: &str = "mmux.app.job_runs";

    pub const NET_STATUS: &str = "mmux.net.status";
    pub const NET_PATH: &str = "mmux.net.path";

    /// docs/logging.md §8: a node's logs, level and bug-report bundle, for the control node.
    pub const LOGS_READ: &str = "mmux.logs.read";
    pub const LOGS_LEVEL: &str = "mmux.logs.level";
    pub const LOGS_BUNDLE: &str = "mmux.logs.bundle";

    pub const KV_GET: &str = "mmux.kv.get";
    pub const KV_PUT: &str = "mmux.kv.put";
    pub const KV_DEL: &str = "mmux.kv.del";
    pub const KV_LIST: &str = "mmux.kv.list";
    pub const KV_WATCH: &str = "mmux.kv.watch";
    /// Signal to subscribed roles (remote watch, §8.1).
    pub const KV_CHANGED: &str = "mmux.kv.changed";

    pub const SECRET_GET: &str = "mmux.secret.get";
    /// Signal `{app, role, epoch}` (§6.2.3).
    pub const ROLE_HOLDER: &str = "mmux.role.holder";
    pub const STREAM_OPEN: &str = "mmux.stream.open";
    pub const EXPOSE_OPEN: &str = "mmux.expose.open";

    /// Prefixes (patterns `<prefix>.**`): `mmux.queue.<q>.<op>` ([`queue`]),
    /// `mmux.report.**`, `mmux.stream.**`.
    pub const QUEUE_PREFIX: &str = "mmux.queue";
    pub const REPORT_PREFIX: &str = "mmux.report";
    pub const STREAM_PREFIX: &str = "mmux.stream";

    /// Queue ops (`mmux.queue.<q>.<op>`, §8.2).
    pub const QUEUE_OPS: &[&str] = &["put", "claim", "heartbeat", "ack", "nack", "list", "stats"];

    /// Every fixed topic above.
    pub const ALL: &[&str] = &[
        BUNDLE_HAVE,
        BUNDLE_PUT,
        BUNDLE_COMMIT,
        BUNDLE_ACTIVATE,
        BUNDLE_LIST,
        BUNDLE_REMOVE,
        FLEET_IDENTITY,
        FLEET_ENROLL,
        FLEET_PUSH,
        FLEET_DOCS,
        FLEET_GET,
        FLEET_FACTS,
        APP_STATUS,
        APP_LOGS,
        APP_RESTART,
        APP_START,
        APP_STOP,
        APP_RUN,
        APP_JOB_RUNS,
        NET_STATUS,
        NET_PATH,
        LOGS_READ,
        LOGS_LEVEL,
        LOGS_BUNDLE,
        KV_GET,
        KV_PUT,
        KV_DEL,
        KV_LIST,
        KV_WATCH,
        KV_CHANGED,
        SECRET_GET,
        ROLE_HOLDER,
        STREAM_OPEN,
        EXPOSE_OPEN,
    ];

    /// Every prefix above.
    pub const PREFIXES: &[&str] = &[QUEUE_PREFIX, REPORT_PREFIX, STREAM_PREFIX];

    /// `mmux.queue.<q>.<op>`.
    pub fn queue(q: &str, op: &str) -> String { format!("{QUEUE_PREFIX}.{q}.{op}") }

    /// The bus topic that carries a daemon method over the bus (`BusLink`, §9.9):
    /// `fleet.push` → `mmux.fleet.push`.
    pub fn for_method(method: &str) -> String { format!("{NAMESPACE}.{method}") }
}

/// Is `topic` (or pattern) in the reserved `mmux.*` namespace?
pub fn is_reserved(topic: &str) -> bool {
    topic == topics::NAMESPACE || topic.strip_prefix(topics::NAMESPACE).is_some_and(|r| r.starts_with('.'))
}

// ------------------------------------------------------------------ enrollment + docs

/// `fleet.identity` / `fleet.enroll` result (CONTRACTS §9.2).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineIdentity {
    pub node: String,
    /// Ed25519 public key, base64 std no pad. `""` before enrollment.
    pub sign_pub: String,
    /// `sha256:<first 16 bytes hex>` of the public key.
    pub fingerprint: String,
    /// mmuxd version.
    pub version: String,
    pub caps: Vec<String>,
    /// Pinned fleet public key fingerprint, if enrolled.
    pub fleet: Option<String>,
}

/// `fleet.enroll{node, fleet_pub}` → [`MachineIdentity`]. A different
/// `fleet_pub` than the pinned one → `PermissionDenied` reason `fleet_mismatch`
/// (the message names `mmux fleet enroll <node> --replace-key`). Also the
/// params of `fleet.replace_key`, which replaces the pin instead.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetEnrollParams {
    pub node: String,
    /// Fleet public key, base64 std no pad.
    pub fleet_pub: String,
}

/// Bytes form of `mmux_fleet::SignedDoc` (CONTRACTS §9.1): `kind` as a string
/// (`roster`, `policy`, `placement`, `network`), `body` = msgpack(named) of the doc.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SignedDocWire {
    pub kind: String,
    pub version: u64,
    pub issued_ms: u64,
    #[serde(with = "serde_bytes")]
    pub body: Vec<u8>,
    /// Fleet key fingerprint.
    pub signer: String,
    /// `ed25519:<b64>` over `msgpack([1, kind, version, issued_ms, sha256(body)])`.
    pub sig: String,
}

/// `fleet.push{docs}` → [`FleetPushResult`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetPushParams {
    pub docs: Vec<SignedDocWire>,
}

/// One doc's outcome in a push.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DocPushOutcome {
    pub kind: String,
    /// The version the daemon holds after the push.
    pub version: u64,
    /// Stored a newer version (false = idempotent re-push or refused).
    pub changed: bool,
    /// §13 reason when refused (`bad_signature`, `fleet_mismatch`, `stale_placement`…).
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetPushResult {
    pub docs: Vec<DocPushOutcome>,
}

/// One held doc.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DocVersion {
    pub kind: String,
    pub version: u64,
    pub issued_ms: u64,
    /// Hex sha256 of the body.
    pub sha: String,
}

/// `fleet.docs {}` → the docs this daemon holds; also topic `fleet.docs` (on change).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetDocsResult {
    /// Pinned fleet key fingerprint.
    pub fleet: Option<String>,
    pub docs: Vec<DocVersion>,
}

/// `fleet.get{kind}` → [`FleetGetResult`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetGetParams {
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetGetResult {
    pub doc: Option<SignedDocWire>,
}

// ------------------------------------------------------------------ facts

/// Power source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Power {
    Ac,
    Battery,
    #[default]
    #[serde(other)]
    Unknown,
}

/// `fleet.facts {}` (CONTRACTS §9.5.3).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    /// `linux` | `macos`.
    pub os: String,
    /// `arm64` | `x86_64`.
    pub arch: String,
    pub cpus: u32,
    pub mem_bytes: u64,
    pub disk_free_bytes: u64,
    pub gpu: Vec<String>,
    pub power: Power,
    /// Tailscale DNS name / IP, if any.
    pub tailscale: Option<String>,
    /// mmuxd version.
    pub mmuxd: String,
    pub caps: Vec<String>,
}

// ------------------------------------------------------------------ apps

/// Instance lifecycle (CONTRACTS §7.3.6). `Unknown` = not reported (node
/// unreachable, or a newer state from a newer daemon).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceState {
    Starting,
    Running,
    Unhealthy,
    Backoff,
    #[default]
    Stopped,
    Failed,
    /// A scheduled job role between runs (`failed` = its last run failed; `running` = a run is going).
    Scheduled,
    #[serde(other)]
    Unknown,
}

impl InstanceState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Unhealthy => "unhealthy",
            Self::Backoff => "backoff",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
            Self::Scheduled => "scheduled",
            Self::Unknown => "unknown",
        }
    }
}

/// One app instance (`app.status` entry; topic `app.instance` on every change).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InstanceStatus {
    pub app: String,
    pub role: String,
    pub node: String,
    /// Bundle tree sha8.
    pub version: String,
    pub state: InstanceState,
    pub pid: Option<u32>,
    pub since_ms: u64,
    pub restarts: u32,
    pub last_exit: Option<i32>,
    /// §13 reason (`crash_loop`, …) or a short text.
    pub reason: Option<String>,
    /// Last health check round trip.
    pub health_ms: Option<u32>,
    /// A scheduled job role: its schedule, next fire and last run (`None` for a service).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<Box<JobStatus>>,
}

/// A job role's schedule and runs on one machine (`InstanceStatus.job`, `mmux apps jobs`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct JobStatus {
    pub cron: String,
    /// `local` or the IANA zone.
    pub tz: String,
    /// `every day at 03:00 local`.
    pub text: String,
    /// Next fire (wall ms, jitter included); `None` = never (or no zone).
    pub next_ms: Option<u64>,
    /// This machine's deterministic jitter.
    pub jitter_ms: u64,
    /// A fire waits for the running one (`overlap = "queue"`).
    pub queued: bool,
    /// The newest run started.
    pub last: Option<JobRun>,
    /// The newest fire that did not run (`overlap = "skip"`, `catch_up = "skip"`).
    pub last_skip: Option<JobRun>,
    /// Runs started on this machine since the schedule was set up.
    pub runs: u64,
}

/// One fire of a job: a run, or a recorded skip.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct JobRun {
    /// ULID; `MMUX_JOB_RUN` in the run's env.
    pub id: String,
    /// The schedule slot it is for (wall ms, before jitter; the fire time for a manual run).
    pub slot_ms: u64,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    /// Exit code (`None` when it ended by a signal or never started).
    pub exit: Option<i32>,
    /// `running` | `ok` | `failed` | `timeout` | `killed` | `interrupted` | `skipped`.
    pub result: String,
    /// `scheduled` | `caught_up` | `manual` | `queued`.
    pub trigger: String,
    /// Why it was skipped / caught up / killed (`missed 3 runs: the machine slept 7h`).
    pub reason: Option<String>,
    /// The job role (history lines name it; status rows have it on the instance).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// The machine it ran on.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub node: String,
    /// The bundle version (tree8) it ran.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// The signal that ended it (9 = SIGKILL).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// Its stored output: `<run id>.log` in `jobs/<role>/runs/` (`app.logs` with `run`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// Bytes of output the run wrote (before the per-run cap).
    #[serde(skip_serializing_if = "is_zero")]
    pub log_bytes: u64,
    /// The stored output dropped its middle (head and tail kept).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

fn is_zero(n: &u64) -> bool { *n == 0 }

/// `app.job_runs{app, role?, limit}`: a job's durable run history on this node, oldest first
/// (`<state>/apps/<app>/jobs/<role>.runs.jsonl`; runs and skips).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppJobRunsParams {
    pub app: String,
    /// `None` = every job role of the app here.
    pub role: Option<String>,
    /// The newest `limit` per role (0 = 20).
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppJobRunsResult {
    pub runs: Vec<JobRun>,
}

/// `app.run{app, role}`: fire a job now on this node (the role's `overlap` applies).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRunParams {
    pub app: String,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRunResult {
    pub node: String,
    /// `started` | `queued` | `skipped` | `restarted` (overlap = kill).
    pub outcome: String,
    /// The run started (empty when skipped or queued).
    pub run: String,
    pub reason: Option<String>,
}

/// `app.status{app?}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppStatusParams {
    /// `None` = every app.
    pub app: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppStatusResult {
    pub instances: Vec<InstanceStatus>,
}

/// Which stream a log line came from; `sup` = supervisor events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogStream {
    #[default]
    Out,
    Err,
    Sup,
}

/// One instance log line (≤ 4 KiB, CONTRACTS §7.3.3).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LogLine {
    pub seq: u64,
    pub t_ms: u64,
    pub stream: LogStream,
    pub text: String,
}

/// `app.logs{app, role, since_seq, max_bytes}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppLogsParams {
    pub app: String,
    pub role: String,
    /// Lines with `seq > since_seq`.
    pub since_seq: u64,
    /// 0 = daemon default.
    pub max_bytes: u64,
    /// A scheduled job's stored run output instead of the live log: a run id or `last`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppLogsResult {
    pub lines: Vec<LogLine>,
    /// Pass as `since_seq` next time.
    pub next_seq: u64,
    /// Lines older than `since_seq + 1` were already dropped from the ring.
    pub truncated: bool,
    /// With `run`: that run's history record (`truncated` then = its output was cut).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<JobRun>,
}

/// `app.restart` / `app.start` / `app.stop {app, role?}` → `{}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppTargetParams {
    pub app: String,
    /// `None` = every role of the app on this node.
    pub role: Option<String>,
}

/// `app.ui.request` (Mac → its own daemon, for panels and `[ui] status`): a bus
/// request with `app` set, `from = mac` (CONTRACTS §7.2.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppUiRequestParams {
    pub app: String,
    /// Role name of that app.
    pub role: String,
    pub topic: String,
    pub data: Value,
    pub timeout_ms: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
}

impl Default for AppUiRequestParams {
    fn default() -> Self {
        Self { app: String::new(), role: String::new(), topic: String::new(), data: Value::Nil, timeout_ms: 0, key: String::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppUiRequestResult {
    pub reply: Value,
}

impl Default for AppUiRequestResult {
    fn default() -> Self { Self { reply: Value::Nil } }
}

// ------------------------------------------------------------------ bundles v2

/// One file of a bundle commit (CONTRACTS §9.7.2).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleEntry {
    /// Relative, no `..`, ≤ 256 B, depth ≤ 16.
    pub path: String,
    pub mode: u32,
    pub size: u64,
    /// Hex sha256 of each chunk, in order.
    pub chunks: Vec<String>,
}

/// An installed bundle version.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleInfo {
    pub app: String,
    /// The app's manifest version.
    pub version: String,
    /// Tree sha (hex sha256, §9.7.2).
    pub tree: String,
    pub active: bool,
    pub files: u32,
    pub bytes: u64,
    pub committed_ms: u64,
}

/// `bundle.have{chunks}` → `{missing}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleHaveParams {
    pub chunks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleHaveResult {
    pub missing: Vec<String>,
}

/// `bundle.put{sha, bytes}` → `{}` (verified on write; mismatch → `bundle_sha`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BundlePutParams {
    pub sha: String,
    #[serde(with = "serde_bytes")]
    pub bytes: Vec<u8>,
}

/// `bundle.commit{app, version, files, tree}` → [`BundleInfo`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleCommitParams {
    pub app: String,
    pub version: String,
    pub files: Vec<BundleEntry>,
    pub tree: String,
}

/// `bundle.activate{app, tree}` → [`BundleInfo`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleActivateParams {
    pub app: String,
    pub tree: String,
}

/// `bundle.list{app?}` → `{bundles}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleListParams {
    pub app: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleListResult {
    pub bundles: Vec<BundleInfo>,
}

/// `bundle.remove{app, tree?}` → `{}`; `tree: None` removes every version.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleRemoveParams {
    pub app: String,
    pub tree: Option<String>,
}

// ------------------------------------------------------------------ net

/// `bus.forward{msg, fabric}` (hub → gateway daemon, relay-only like
/// `bus.deliver`) → [`BusDeliverResult`] of the far side (CONTRACTS §6.6).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BusForwardParams {
    pub msg: BusMsg,
    /// Fabric to re-emit on.
    pub fabric: String,
}

/// Link state of one fabric attachment (`net.status` entry; topic `net.link`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FabricStatus {
    pub fabric: String,
    /// `relay-mac` | `ws` | driver / `[[link]]` name.
    pub link: String,
    /// Hub node or URL.
    pub hub: String,
    /// `connecting` | `up` | `stale` | `down` | `closed`: the link (transport + session) only.
    pub state: String,
    pub since_ms: u64,
    /// The bus routes over this fabric now: the hub's connection is attached over the link's
    /// current session (and the link is `up`). This is the router's own up set, so `up` with
    /// `attached: false` is the window after a (re)dial in which sends get a retryable
    /// `no_route` until the hub re-attaches. `None`: a daemon from before this field.
    pub attached: Option<bool>,
    /// When `attached` last became true (ms since the epoch); 0 while not attached.
    pub attached_since_ms: u64,
    pub rtt_ms: Option<u32>,
    pub retry_in_ms: Option<u64>,
    /// Driver description (`ws wss://hub:8443/bus via proxy:3128`), never tokens.
    pub describe: String,
    /// Durable messages waiting for this fabric.
    pub queued: u32,
    pub last_error: Option<String>,
}

/// `net.status {}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NetStatus {
    pub node: String,
    pub fabrics: Vec<FabricStatus>,
    /// Durable messages queued in total.
    pub queued: u32,
    /// Network doc version in force.
    pub network_version: u64,
}

/// One hop of a path (CONTRACTS §6.6.4): `node ─via→`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PathHop {
    pub node: String,
    /// Link kind leaving this node: `relay-mac`, `ws`, `gateway`, driver name; `""` on the last hop.
    pub via: String,
    pub fabric: String,
}

/// `net.path{from?, to}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NetPathParams {
    /// `None` = this node.
    pub from: Option<String>,
    /// Node or `role:<app>/<role>`.
    pub to: String,
}

/// `net.path` → the hops, the formatted line, and a measured round trip.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NetPath {
    pub hops: Vec<PathHop>,
    /// `omarchy ─relay-mac→ mac ─gateway→ mac ─ws→ beads-hub   2 hops · 61 ms`.
    pub text: String,
    pub ms: Option<u32>,
}

/// Topic `fleet.docs`: a doc changed on this daemon.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetDocsChanged {
    pub doc: DocVersion,
}

// ------------------------------------------------------------------ markers

/// Method markers (they decode as `Call::Unknown`; see [`decode`]).
pub mod m {
    use super::*;
    use crate::methods::Method;

    macro_rules! fleet_methods {
        ($($(#[$doc:meta])* $name:ident = $wire:literal : $p:ty => $r:ty;)*) => {
            $(
                $(#[$doc])*
                #[derive(Debug, Clone, Copy)]
                pub struct $name;
                impl Method for $name {
                    const NAME: &'static str = $wire;
                    type Params = $p;
                    type Result = $r;
                }
            )*
            /// Every method name in this module.
            pub const NAMES: &[&str] = &[$($wire),*];
        };
    }

    fleet_methods! {
        /// This daemon's machine identity.
        FleetIdentity = "fleet.identity": Empty => MachineIdentity;
        /// Pin the fleet key, create the machine key.
        FleetEnroll = "fleet.enroll": FleetEnrollParams => MachineIdentity;
        /// `mmux fleet enroll --replace-key` (GH #6): enroll under `fleet_pub`
        /// even when another fleet key is pinned; that fleet's docs and the app
        /// instances they placed are dropped first. Same caller check as `fleet.enroll`.
        FleetReplaceKey = "fleet.replace_key": FleetEnrollParams => MachineIdentity;
        /// Signed docs from the controller.
        FleetPush = "fleet.push": FleetPushParams => FleetPushResult;
        FleetDocs = "fleet.docs": Empty => FleetDocsResult;
        FleetGet = "fleet.get": FleetGetParams => FleetGetResult;
        FleetFacts = "fleet.facts": Empty => Facts;
        AppStatus = "app.status": AppStatusParams => AppStatusResult;
        AppLogs = "app.logs": AppLogsParams => AppLogsResult;
        AppRestart = "app.restart": AppTargetParams => Empty;
        AppStart = "app.start": AppTargetParams => Empty;
        AppStop = "app.stop": AppTargetParams => Empty;
        /// Fire a scheduled job role now on this node.
        AppRun = "app.run": AppRunParams => AppRunResult;
        /// A scheduled job's durable run history on this node.
        AppJobRuns = "app.job_runs": AppJobRunsParams => AppJobRunsResult;
        AppUiRequest = "app.ui.request": AppUiRequestParams => AppUiRequestResult;
        BundleHave = "bundle.have": BundleHaveParams => BundleHaveResult;
        BundlePut = "bundle.put": BundlePutParams => Empty;
        BundleCommit = "bundle.commit": BundleCommitParams => BundleInfo;
        BundleActivate = "bundle.activate": BundleActivateParams => BundleInfo;
        BundleList = "bundle.list": BundleListParams => BundleListResult;
        BundleRemove = "bundle.remove": BundleRemoveParams => Empty;
        /// Hub → gateway (relay-only).
        BusForward = "bus.forward": BusForwardParams => BusDeliverResult;
        NetStatus = "net.status": Empty => super::NetStatus;
        NetPath = "net.path": NetPathParams => super::NetPath;
    }
}

/// Every method name in this module.
pub const METHODS: &[&str] = m::NAMES;

/// Topic markers (they decode as `EventData::Unknown`; use `Event::decode::<t::X>`).
pub mod t {
    use super::*;
    use crate::events::Topic;

    /// An instance changed state.
    #[derive(Debug, Clone, Copy)]
    pub struct AppInstance;
    impl Topic for AppInstance {
        const NAME: &'static str = "app.instance";
        type Data = InstanceStatus;
    }

    /// A fabric link changed state.
    #[derive(Debug, Clone, Copy)]
    pub struct NetLink;
    impl Topic for NetLink {
        const NAME: &'static str = "net.link";
        type Data = FabricStatus;
    }

    /// A signed doc changed on this daemon.
    #[derive(Debug, Clone, Copy)]
    pub struct FleetDocs;
    impl Topic for FleetDocs {
        const NAME: &'static str = "fleet.docs";
        type Data = FleetDocsChanged;
    }
}

/// Every topic name in this module.
pub const TOPICS: &[&str] = &["app.instance", "net.link", "fleet.docs"];

/// A decoded fleet request.
#[derive(Debug, Clone, PartialEq)]
pub enum FleetCall {
    Identity,
    Enroll(FleetEnrollParams),
    /// `fleet.replace_key` (same params as `fleet.enroll`).
    ReplaceKey(FleetEnrollParams),
    Push(FleetPushParams),
    Docs,
    Get(FleetGetParams),
    Facts,
    AppStatus(AppStatusParams),
    AppLogs(AppLogsParams),
    AppRestart(AppTargetParams),
    AppStart(AppTargetParams),
    AppStop(AppTargetParams),
    AppRun(AppRunParams),
    AppJobRuns(AppJobRunsParams),
    AppUiRequest(AppUiRequestParams),
    BundleHave(BundleHaveParams),
    BundlePut(BundlePutParams),
    BundleCommit(BundleCommitParams),
    BundleActivate(BundleActivateParams),
    BundleList(BundleListParams),
    BundleRemove(BundleRemoveParams),
    BusForward(BusForwardParams),
    NetStatus,
    NetPath(NetPathParams),
}

/// `None` = not a fleet method; `Some(Err)` = fleet method with bad params.
pub fn decode(call: &crate::methods::Call) -> Option<Result<FleetCall, crate::error::ProtoError>> {
    use crate::methods::raw::decode as d;
    macro_rules! try_decode {
        ($($marker:ident => $make:expr;)*) => {
            $(if let Some(r) = d::<m::$marker>(call) {
                return Some(r.map($make));
            })*
        };
    }
    try_decode! {
        FleetIdentity => |_| FleetCall::Identity;
        FleetEnroll => FleetCall::Enroll;
        FleetReplaceKey => FleetCall::ReplaceKey;
        FleetPush => FleetCall::Push;
        FleetDocs => |_| FleetCall::Docs;
        FleetGet => FleetCall::Get;
        FleetFacts => |_| FleetCall::Facts;
        AppStatus => FleetCall::AppStatus;
        AppLogs => FleetCall::AppLogs;
        AppRestart => FleetCall::AppRestart;
        AppStart => FleetCall::AppStart;
        AppStop => FleetCall::AppStop;
        AppRun => FleetCall::AppRun;
        AppJobRuns => FleetCall::AppJobRuns;
        AppUiRequest => FleetCall::AppUiRequest;
        BundleHave => FleetCall::BundleHave;
        BundlePut => FleetCall::BundlePut;
        BundleCommit => FleetCall::BundleCommit;
        BundleActivate => FleetCall::BundleActivate;
        BundleList => FleetCall::BundleList;
        BundleRemove => FleetCall::BundleRemove;
        BusForward => FleetCall::BusForward;
        NetStatus => |_| FleetCall::NetStatus;
        NetPath => FleetCall::NetPath;
    }
    None
}
