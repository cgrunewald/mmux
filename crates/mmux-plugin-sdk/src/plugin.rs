//! A small blocking plugin runtime: register handlers, then [`Plugin::run`] serves
//! JSON-RPC over stdin/stdout until `shutdown` or EOF.
//!
//! Bus: [`Plugin::on_signal`] handles `event{topic:"bus.message"}` signals,
//! [`Plugin::serve`] answers `bus.request`, [`Ctx::publish`] calls `bus.publish`
//! (needs the `bus.publish` permission). Patterns use the bus grammar
//! (`deploy.*` = one segment, `deploy.**` = one or more).
//!
//! ```no_run
//! use mmux_plugin_sdk::{Plugin, View};
//! Plugin::new()
//!     .command("hello.greet", |ctx, p| {
//!         ctx.notify(mmux_plugin_sdk::NotifyLevel::Info, "hi")?;
//!         Ok(serde_json::json!({"greeting": format!("hello {}", p.args)}))
//!     })
//!     .view("hello.panel", |_ctx, _p| Ok(View::markdown("# Hello")))
//!     .run()
//!     .unwrap();
//! ```

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Write};

use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};

use crate::framing::{read_message, write_message, FramingError};
use crate::jsonrpc::{JsonRpcError, Message};
use crate::protocol::*;
use crate::view::View;

pub type HandlerResult<T> = Result<T, JsonRpcError>;
type CommandFn = Box<dyn FnMut(&mut Ctx<'_>, CommandParams) -> HandlerResult<Value>>;
type ViewFn = Box<dyn FnMut(&mut Ctx<'_>, ViewRenderParams) -> HandlerResult<View>>;
type EventFn = Box<dyn FnMut(&mut Ctx<'_>, EventParams)>;
type InitFn = Box<dyn FnMut(&mut Ctx<'_>) -> HandlerResult<()>>;
type SignalFn = Box<dyn FnMut(&mut Ctx<'_>, BusMsg)>;
type ServeFn = Box<dyn FnMut(&mut Ctx<'_>, BusMsg) -> HandlerResult<Value>>;

/// The connection to the host: framed reader/writer plus a backlog of messages
/// that arrived while a handler was waiting for one of its own responses.
struct Io {
    reader: Box<dyn BufRead>,
    writer: Box<dyn Write>,
    next_id: i64,
    backlog: VecDeque<Message>,
}

impl Io {
    fn send(&mut self, m: &Message) -> io::Result<()> { write_message(&mut self.writer, &m.to_bytes()) }

    fn recv(&mut self) -> Result<Option<Message>, FramingError> {
        loop {
            let Some(body) = read_message(&mut self.reader)? else { return Ok(None) };
            match Message::from_slice(&body) {
                Ok(m) => return Ok(Some(m)),
                Err(e) => {
                    // Malformed message: report (id unknown) and keep reading.
                    let _ = self.send(&Message::err(Value::Null, e));
                }
            }
        }
    }
}

/// Handler context: the init params plus calls back into the host.
pub struct Ctx<'a> {
    io: &'a mut Io,
    pub init: &'a InitializeParams,
    /// `hops` of the bus message being handled (0 outside bus handlers);
    /// [`Ctx::publish`] carries it on so a republish loop dies at `MAX_HOPS`.
    hops: u8,
}

impl Ctx<'_> {
    /// Call a host method and wait for its result. Requests the host sends in the
    /// meantime are queued and served after the current handler returns.
    pub fn call(&mut self, method: &str, params: Value) -> HandlerResult<Value> {
        self.io.next_id += 1;
        let id = self.io.next_id;
        self.io.send(&Message::request(id, method, params)).map_err(|e| JsonRpcError::internal(e.to_string()))?;
        loop {
            match self.io.recv() {
                Ok(Some(Message::Response { id: rid, result })) if rid == json!(id) => return result,
                Ok(Some(other)) => self.io.backlog.push_back(other),
                Ok(None) => return Err(JsonRpcError::internal("host closed the connection")),
                Err(e) => return Err(JsonRpcError::internal(e.to_string())),
            }
        }
    }

    /// Typed [`Ctx::call`].
    pub fn call_typed<P: Serialize, R: DeserializeOwned>(&mut self, method: &str, params: &P) -> HandlerResult<R> {
        let p = serde_json::to_value(params).map_err(|e| JsonRpcError::invalid_params(e.to_string()))?;
        let v = self.call(method, p)?;
        serde_json::from_value(v).map_err(|e| JsonRpcError::internal(format!("bad {method} result: {e}")))
    }

    fn notify_host(&mut self, method: &str, params: Value) -> HandlerResult<()> {
        self.io.send(&Message::notification(method, params)).map_err(|e| JsonRpcError::internal(e.to_string()))
    }

    /// Show a notification in the app.
    pub fn notify(&mut self, level: NotifyLevel, text: impl Into<String>) -> HandlerResult<()> {
        let p = serde_json::to_value(NotifyParams { level, text: text.into() }).unwrap();
        self.notify_host(method::NOTIFY, p)
    }

    /// Tell the app a view's content changed.
    pub fn view_update(&mut self, view: &str) -> HandlerResult<()> {
        self.notify_host(method::VIEW_UPDATE, json!({ "id": view }))
    }

    /// Set (or clear with `None`) a pane badge.
    pub fn decorate(&mut self, pane: &str, badge: Option<&str>) -> HandlerResult<()> {
        self.call(method::PANE_DECORATE, json!({"pane": pane, "badge": badge})).map(|_| ())
    }

    /// Replace event subscriptions (topic patterns).
    pub fn subscribe(&mut self, topics: &[&str]) -> HandlerResult<()> {
        self.call(method::SUBSCRIBE, json!({ "topics": topics })).map(|_| ())
    }

    /// Publish on the bus (needs `bus.publish`). Signals return once the daemon
    /// took them; `opts.kind = Request` waits for the reply (`PublishResult::reply`).
    /// Inside an `on_signal` / `serve` handler the incoming message's `hops`
    /// are passed on (the larger of that and `opts.hops`).
    pub fn publish(&mut self, topic: &str, data: Value, mut opts: PublishOpts) -> HandlerResult<PublishResult> {
        opts.hops = opts.hops.max(self.hops);
        self.call_typed(method::BUS_PUBLISH, &PublishParams { topic: topic.into(), data, opts })
    }

    /// Read a file inside a worktree (needs `fs.read`).
    pub fn read_file(&mut self, path: &str) -> HandlerResult<FsReadResult> {
        self.call_typed(method::FS_READ, &FsReadParams { path: path.into() })
    }
}

/// Plugin builder + runtime.
#[derive(Default)]
pub struct Plugin {
    commands: HashMap<String, CommandFn>,
    views: HashMap<String, ViewFn>,
    events: Vec<(String, EventFn)>,
    on_init: Option<InitFn>,
    subscriptions: Vec<String>,
    signals: Vec<(String, SignalFn)>,
    serves: Vec<(String, ServeFn)>,
}

impl Plugin {
    pub fn new() -> Self { Self::default() }

    /// Handle `command{id}`. The result value is returned to the caller.
    pub fn command(
        mut self,
        id: &str,
        f: impl FnMut(&mut Ctx<'_>, CommandParams) -> HandlerResult<Value> + 'static,
    ) -> Self {
        self.commands.insert(id.into(), Box::new(f));
        self
    }

    /// Handle `view.render{id}`.
    pub fn view(mut self, id: &str, f: impl FnMut(&mut Ctx<'_>, ViewRenderParams) -> HandlerResult<View> + 'static) -> Self {
        self.views.insert(id.into(), Box::new(f));
        self
    }

    /// Handle events whose topic matches `pattern` (`exact`, `prefix.*`, `*`). The
    /// pattern is also added to the subscriptions returned from `initialize`.
    pub fn on_event(mut self, pattern: &str, f: impl FnMut(&mut Ctx<'_>, EventParams) + 'static) -> Self {
        self.subscriptions.push(pattern.into());
        self.events.push((pattern.into(), Box::new(f)));
        self
    }

    /// Handle bus signals whose topic matches `pattern` (bus grammar). The
    /// manifest decides which signals reach the plugin (`activation =
    /// ["signal:<pattern>"]`).
    pub fn on_signal(mut self, pattern: &str, f: impl FnMut(&mut Ctx<'_>, BusMsg) + 'static) -> Self {
        self.signals.push((pattern.into(), Box::new(f)));
        self
    }

    /// Answer bus requests whose topic matches `pattern` (bus grammar); the most
    /// specific matching pattern wins. The manifest must list the pattern in
    /// `[bus] serve`. The result is the reply; an error is returned to the caller.
    pub fn serve(mut self, pattern: &str, f: impl FnMut(&mut Ctx<'_>, BusMsg) -> HandlerResult<Value> + 'static) -> Self {
        self.serves.push((pattern.into(), Box::new(f)));
        self
    }

    /// Run while handling `initialize`, before it is answered. An error fails the
    /// handshake.
    pub fn on_initialize(mut self, f: impl FnMut(&mut Ctx<'_>) -> HandlerResult<()> + 'static) -> Self {
        self.on_init = Some(Box::new(f));
        self
    }

    /// Serve on stdin/stdout.
    pub fn run(self) -> Result<(), FramingError> {
        let stdin = BufReader::new(io::stdin());
        self.run_with(stdin, io::stdout())
    }

    /// Serve on any reader/writer (tests).
    pub fn run_with(mut self, reader: impl BufRead + 'static, writer: impl Write + 'static) -> Result<(), FramingError> {
        let mut io = Io { reader: Box::new(reader), writer: Box::new(writer), next_id: 0, backlog: VecDeque::new() };
        let mut init = InitializeParams::default();
        loop {
            let msg = match io.backlog.pop_front() {
                Some(m) => m,
                None => match io.recv()? {
                    Some(m) => m,
                    None => return Ok(()),
                },
            };
            match msg {
                Message::Request { id, method, params } => {
                    let shutdown = method == method::SHUTDOWN;
                    let result = self.dispatch(&mut io, &mut init, &method, params);
                    io.send(&Message::Response { id, result })?;
                    if shutdown {
                        return Ok(());
                    }
                }
                Message::Notification { method, params } => {
                    if method == method::EVENT {
                        if let Ok(ev) = serde_json::from_value::<EventParams>(params) {
                            if ev.topic == BUS_MESSAGE_TOPIC {
                                if let Ok(msg) = serde_json::from_value::<BusMsg>(ev.data.clone()) {
                                    let mut ctx = Ctx { io: &mut io, init: &init, hops: msg.hops };
                                    for (pat, f) in self.signals.iter_mut() {
                                        if mmux_proto::relay::topic_matches(pat, &msg.topic) {
                                            f(&mut ctx, msg.clone());
                                        }
                                    }
                                }
                            }
                            let mut ctx = Ctx { io: &mut io, init: &init, hops: 0 };
                            for (pat, f) in self.events.iter_mut() {
                                if topic_matches(pat, &ev.topic) {
                                    f(&mut ctx, ev.clone());
                                }
                            }
                        }
                    } else if method == "exit" {
                        return Ok(());
                    }
                }
                Message::Response { .. } => {} // stray response: ignore
            }
        }
    }

    fn dispatch(&mut self, io: &mut Io, init: &mut InitializeParams, method: &str, params: Value) -> HandlerResult<Value> {
        fn parse<T: DeserializeOwned + Default>(p: Value) -> HandlerResult<T> {
            if p.is_null() {
                return Ok(T::default());
            }
            serde_json::from_value(p).map_err(|e| JsonRpcError::invalid_params(e.to_string()))
        }
        match method {
            method::INITIALIZE => {
                *init = parse(params)?;
                if let Some(f) = self.on_init.as_mut() {
                    f(&mut Ctx { io, init, hops: 0 })?;
                }
                Ok(serde_json::to_value(InitializeResult { subscriptions: self.subscriptions.clone() }).unwrap())
            }
            method::COMMAND => {
                let p: CommandParams = parse(params)?;
                let f = self
                    .commands
                    .get_mut(&p.id)
                    .ok_or_else(|| JsonRpcError::new(crate::jsonrpc::NOT_FOUND, format!("unknown command `{}`", p.id)))?;
                f(&mut Ctx { io, init, hops: 0 }, p)
            }
            method::VIEW_RENDER => {
                let p: ViewRenderParams = parse(params)?;
                let f = self
                    .views
                    .get_mut(&p.id)
                    .ok_or_else(|| JsonRpcError::new(crate::jsonrpc::NOT_FOUND, format!("unknown view `{}`", p.id)))?;
                let v = f(&mut Ctx { io, init, hops: 0 }, p)?;
                serde_json::to_value(v).map_err(|e| JsonRpcError::internal(e.to_string()))
            }
            method::BUS_REQUEST => {
                let p: BusRequestParams = parse(params)?;
                let topic = p.msg.topic.clone();
                let f = self
                    .serves
                    .iter_mut()
                    .filter(|(pat, _)| mmux_proto::relay::topic_matches(pat, &topic))
                    .max_by_key(|(pat, _)| mmux_proto::relay::pattern_specificity(pat))
                    .map(|(_, f)| f)
                    .ok_or_else(|| JsonRpcError::new(crate::jsonrpc::NOT_FOUND, format!("no handler for {topic}")))?;
                let hops = p.msg.hops;
                f(&mut Ctx { io, init, hops }, p.msg)
            }
            method::SHUTDOWN => Ok(Value::Null),
            other => Err(JsonRpcError::method_not_found(other)),
        }
    }
}

/// Topic pattern match: exact, `prefix.*` (trailing glob), or `*` (same rule as
/// `host.subscribe`).
pub fn topic_matches(pattern: &str, topic: &str) -> bool { mmux_proto::methods::topic_matches(pattern, topic) }

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    /// Writer that appends into a shared buffer.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);
    impl Write for Shared {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }

    fn frames(msgs: &[Message]) -> Vec<u8> {
        msgs.iter().flat_map(|m| crate::framing::encode(&m.to_bytes())).collect()
    }

    fn decode_all(buf: &[u8]) -> Vec<Message> {
        let mut r = Cursor::new(buf);
        let mut out = vec![];
        while let Some(b) = read_message(&mut r).unwrap() {
            out.push(Message::from_slice(&b).unwrap());
        }
        out
    }

    #[test]
    fn serves_initialize_command_view_and_shutdown() {
        let input = frames(&[
            Message::request(1, "initialize", json!({"api_version": 1, "plugin": "t", "permissions": ["git.read"]})),
            Message::notification("event", json!({"topic": "git.changed", "data": {"n": 1}})),
            Message::request(2, "command", json!({"id": "t.echo", "args": {"a": 1}})),
            Message::request(3, "view.render", json!({"id": "t.panel"})),
            Message::request(4, "command", json!({"id": "t.missing"})),
            Message::request(5, "bogus", Value::Null),
            Message::request(6, "shutdown", Value::Null),
            Message::request(7, "command", json!({"id": "t.echo"})), // after shutdown: never served
        ]);
        let out = Shared::default();
        Plugin::new()
            .command("t.echo", |ctx, p| {
                assert_eq!(ctx.init.permissions, vec![Permission::GitRead]);
                Ok(p.args)
            })
            .view("t.panel", |_, _| Ok(View::markdown("hi")))
            .on_event("git.*", |ctx, ev| {
                ctx.notify(NotifyLevel::Info, format!("event {}", ev.topic)).unwrap();
            })
            .run_with(Cursor::new(input), out.clone())
            .unwrap();
        let msgs = decode_all(&out.0.lock().unwrap());
        assert_eq!(msgs[0], Message::ok(json!(1), json!({"subscriptions": ["git.*"]})));
        assert_eq!(msgs[1], Message::notification("notify", json!({"level": "info", "text": "event git.changed"})));
        assert_eq!(msgs[2], Message::ok(json!(2), json!({"a": 1})));
        assert_eq!(msgs[3], Message::ok(json!(3), json!({"kind": "markdown", "text": "hi"})));
        assert!(matches!(&msgs[4], Message::Response { result: Err(e), .. } if e.code == crate::jsonrpc::NOT_FOUND));
        assert!(matches!(&msgs[5], Message::Response { result: Err(e), .. } if e.code == crate::jsonrpc::METHOD_NOT_FOUND));
        assert_eq!(msgs[6], Message::ok(json!(6), Value::Null));
        assert_eq!(msgs.len(), 7);
    }

    #[test]
    fn call_waits_for_its_response_and_queues_others() {
        // Host answers the plugin's call (id 1) only after sending another request.
        let input = frames(&[
            Message::request(10, "command", json!({"id": "t.status"})),
            Message::request(11, "command", json!({"id": "t.echo", "args": 5})),
            Message::ok(json!(1), json!({"branch": "main"})),
        ]);
        let out = Shared::default();
        Plugin::new()
            .command("t.status", |ctx, _| ctx.call("git.status", json!({"worktree": "W"})))
            .command("t.echo", |_, p| Ok(p.args))
            .run_with(Cursor::new(input), out.clone())
            .unwrap();
        let msgs = decode_all(&out.0.lock().unwrap());
        assert_eq!(msgs[0], Message::request(1, "git.status", json!({"worktree": "W"})));
        assert_eq!(msgs[1], Message::ok(json!(10), json!({"branch": "main"})));
        assert_eq!(msgs[2], Message::ok(json!(11), json!(5)));
    }

    #[test]
    fn bus_signals_requests_and_publish() {
        let msg = |topic: &str, data: Value| json!({"id": "01J", "topic": topic, "kind": "request", "from": "atlas", "data": data});
        let input = frames(&[
            Message::notification("event", json!({"topic": "bus.message", "data": msg("deploy.done", json!({"v": 1}))})),
            Message::notification("event", json!({"topic": "bus.message", "data": msg("other.x", json!(0))})),
            Message::request(1, "bus.request", json!({"msg": msg("echo.a.b", json!("hi"))})),
            Message::request(2, "bus.request", json!({"msg": msg("echo.special", json!(1))})),
            Message::request(3, "bus.request", json!({"msg": msg("nobody.home", json!(1))})),
            Message::request(4, "command", json!({"id": "t.pub"})),
            Message::ok(json!(1), json!({"id": "X", "queued": false, "reply": {"r": 1}})),
        ]);
        let out = Shared::default();
        Plugin::new()
            .on_signal("deploy.*", |ctx, m| {
                ctx.notify(NotifyLevel::Info, format!("{} from {} {}", m.topic, m.from, m.data)).unwrap();
            })
            .serve("echo.**", |_, m| Ok(json!({"echo": m.data})))
            .serve("echo.special", |_, _| Ok(json!("special")))
            .command("t.pub", |ctx, _| {
                let r = ctx.publish("db.migrate", json!({"v": 3}), PublishOpts { kind: BusKind::Request, to: Some("forge".into()), ..Default::default() })?;
                Ok(r.reply.unwrap_or_default())
            })
            .run_with(Cursor::new(input), out.clone())
            .unwrap();
        let msgs = decode_all(&out.0.lock().unwrap());
        assert_eq!(msgs[0], Message::notification("notify", json!({"level": "info", "text": "deploy.done from atlas {\"v\":1}"})));
        assert_eq!(msgs[1], Message::ok(json!(1), json!({"echo": "hi"})));
        assert_eq!(msgs[2], Message::ok(json!(2), json!("special")), "most specific pattern wins");
        assert!(matches!(&msgs[3], Message::Response { result: Err(e), .. } if e.code == crate::jsonrpc::NOT_FOUND && e.message == "no handler for nobody.home"));
        let Message::Request { method, params, .. } = &msgs[4] else { panic!("{:?}", msgs[4]) };
        assert_eq!(method, "bus.publish");
        assert_eq!(params["to"], json!("forge"));
        assert_eq!(params["kind"], json!("request"));
        assert_eq!(params["hops"], json!(0), "a command handler publishes a fresh message");
        assert_eq!(msgs[5], Message::ok(json!(4), json!({"r": 1})));
        assert_eq!(msgs.len(), 6);
    }

    #[test]
    fn publish_inside_a_bus_handler_carries_the_hops() {
        let msg = |topic: &str, kind: &str, hops: u8| json!({"id": "01J", "topic": topic, "kind": kind, "from": "atlas", "data": 0, "hops": hops});
        let input = frames(&[
            Message::notification("event", json!({"topic": "bus.message", "data": msg("loop.a", "signal", 3)})),
            Message::ok(json!(1), json!({"id": "A"})),
            Message::request(7, "bus.request", json!({"msg": msg("loop.b", "request", 2)})),
            Message::ok(json!(2), json!({"id": "B"})),
            Message::request(8, "bus.request", json!({"msg": msg("loop.c", "request", 1)})),
            Message::ok(json!(3), json!({"id": "C"})),
        ]);
        let out = Shared::default();
        Plugin::new()
            .on_signal("loop.*", |ctx, m| {
                ctx.publish(&m.topic, json!(1), PublishOpts::default()).unwrap();
            })
            .serve("loop.b", |ctx, m| ctx.publish(&m.topic, json!(1), PublishOpts::default()).map(|r| json!(r.id)))
            // an explicit larger hop count is kept
            .serve("loop.c", |ctx, m| ctx.publish(&m.topic, json!(1), PublishOpts { hops: 4, ..Default::default() }).map(|r| json!(r.id)))
            .run_with(Cursor::new(input), out.clone())
            .unwrap();
        let msgs = decode_all(&out.0.lock().unwrap());
        let hops: Vec<Value> = msgs
            .iter()
            .filter_map(|m| match m {
                Message::Request { method, params, .. } if method == "bus.publish" => Some(params["hops"].clone()),
                _ => None,
            })
            .collect();
        assert_eq!(hops, vec![json!(3), json!(2), json!(4)]);
        assert!(msgs.contains(&Message::ok(json!(7), json!("B"))));
    }
}
