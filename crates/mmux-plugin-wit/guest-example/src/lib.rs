//! Example mmux WASM plugin (task H4), the wasm twin of the process fixture.
//!
//! Commands (`<plugin>.<cmd>`, args JSON):
//! * `init`     → the InitializeParams the host sent
//! * `events`   → topics received so far (only gated ones reach us)
//! * `call`     → `{method, params}` forwarded to `host.call`
//! * `refresh`  → `view.update(<plugin>.panel)`
//! * `readfile` → `{path}` read with WASI fs (works only under a pre-opened dir)
//! * `connect`  → `{addr}` TCP connect with WASI sockets (works only with `net`)
//! * `env`      → env vars + args the guest can see
//! * `spin`     → infinite loop (must be interrupted by the host)
//! * `bomb`     → allocate until the memory limit stops it
//!
//! Views: `<plugin>.panel` (markdown).

use std::sync::Mutex;

use serde_json::{json, Value};

wit_bindgen::generate!({
    path: "../wit",
    world: "plugin",
});

use mmux::plugin::host;

static INIT: Mutex<Option<Value>> = Mutex::new(None);
static EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn err(code: i64, message: impl Into<String>) -> RpcError { RpcError { code, message: message.into() } }

fn name() -> String {
    INIT.lock().unwrap().as_ref().and_then(|v| v["plugin"].as_str().map(str::to_owned)).unwrap_or_default()
}

struct Plugin;

impl Guest for Plugin {
    fn initialize(params: String) -> Result<String, RpcError> {
        let v: Value = serde_json::from_str(&params).map_err(|e| err(-32602, e.to_string()))?;
        *INIT.lock().unwrap() = Some(v);
        host::log("initialized");
        Ok(json!({"subscriptions": ["pane.*", "git.*", "worktree.*"]}).to_string())
    }

    fn on_event(topic: String, _data: String) { EVENTS.lock().unwrap().push(topic); }

    fn command(params: String) -> Result<String, RpcError> {
        let p: Value = serde_json::from_str(&params).map_err(|e| err(-32602, e.to_string()))?;
        let id = p["id"].as_str().unwrap_or_default();
        let args = &p["args"];
        let cmd = id.rsplit('.').next().unwrap_or_default();
        let out = match cmd {
            "init" => INIT.lock().unwrap().clone().unwrap_or(Value::Null),
            "events" => json!(*EVENTS.lock().unwrap()),
            "call" => {
                let m = args["method"].as_str().unwrap_or_default();
                let r = host::call(m, &args["params"].to_string())?;
                json!({"ok": serde_json::from_str::<Value>(&r).unwrap_or(Value::Null)})
            }
            "refresh" => {
                host::call("view.update", &json!({"id": format!("{}.panel", name())}).to_string())?;
                Value::Null
            }
            "readfile" => {
                let path = args["path"].as_str().unwrap_or_default();
                match std::fs::read_to_string(path) {
                    Ok(s) => json!({"content": s}),
                    Err(e) => json!({"error": e.to_string()}),
                }
            }
            "connect" => {
                let addr = args["addr"].as_str().unwrap_or_default();
                match std::net::TcpStream::connect(addr) {
                    Ok(_) => json!({"connected": true}),
                    Err(e) => json!({"error": e.to_string()}),
                }
            }
            "env" => json!({"vars": std::env::vars().count(), "args": std::env::args().count()}),
            "spin" => {
                let mut n: u64 = 0;
                loop {
                    n = std::hint::black_box(n.wrapping_add(1));
                }
            }
            "bomb" => {
                let mut hog: Vec<Vec<u8>> = Vec::new();
                loop {
                    hog.push(vec![7u8; 1 << 20]);
                    std::hint::black_box(&hog);
                }
            }
            _ => return Err(err(-32601, format!("unknown command {id}"))),
        };
        Ok(out.to_string())
    }

    fn render_view(params: String) -> Result<String, RpcError> {
        let p: Value = serde_json::from_str(&params).map_err(|e| err(-32602, e.to_string()))?;
        let id = p["id"].as_str().unwrap_or_default();
        if id != format!("{}.panel", name()) {
            return Err(err(-32003, format!("no view {id}")));
        }
        let n = EVENTS.lock().unwrap().len();
        Ok(json!({
            "kind": "markdown",
            "title": "WASM panel",
            "text": format!("# wasm\nevents: {n}\ncontext: {}", p["context"]),
            "actions": [{"command": format!("{}.refresh", name()), "title": "Refresh"}],
        })
        .to_string())
    }
}

export!(Plugin);
