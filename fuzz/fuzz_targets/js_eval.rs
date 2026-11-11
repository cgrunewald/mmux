//! mmux-js (key bindings, `mmux js`, hook `js`): arbitrary source and arbitrary `mmux` API calls through the
//! real engine (budget, natives, prelude, bounded JSON). Invariants: no panic / abort, every run ends (a hang
//! past the ceiling is reported as a crash), the outcome is an `Outcome` the host can show.
#![no_main]

#[path = "common.rs"]
mod common;

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use arbitrary::Arbitrary;
use common::{Arg, FRAGMENTS};
use libfuzzer_sys::fuzz_target;
use mmux_js::{Engine, EngineConfig, Host, HostCall, HostError, Reply, Script};
use serde_json::{json, Value};

struct Echo;

impl Host for Echo {
    fn sync(&self, call: HostCall) -> Result<Value, HostError> {
        match call {
            HostCall::Nodes { .. } => Ok(json!(["a", "b"])),
            HostCall::CommandsList { .. } => Ok(json!([{"name": "split"}])),
            HostCall::State => Ok(json!({"pane": "p1", "deep": {"a": [1, {"b": null}]}})),
            HostCall::UiSheet { .. } => Ok(json!(1)),
            _ => Ok(Value::Null),
        }
    }
    fn start(&self, call: HostCall, reply: Reply) {
        match call {
            HostCall::Prompt { .. } => drop(reply),
            HostCall::ShRun { .. } => {
                for i in 0..3 {
                    reply.progress(json!(format!("chunk {i}\n")));
                }
                reply.send(Ok(json!({"code": 0, "stdout": "", "stderr": ""})))
            }
            HostCall::Call { method, .. } if method.len() % 3 == 0 => reply.send(Err(HostError::new("unreachable", "gone"))),
            c => reply.send(Ok(json!({"call": c.name(), "big": "x".repeat(64)}))),
        }
    }
}

fn engine() -> &'static Engine {
    static E: OnceLock<Engine> = OnceLock::new();
    E.get_or_init(|| Engine::new(EngineConfig { budget_ms: 50, memory_mb: mmux_js::DEFAULT_MEMORY_MB, config_dir: None }, Arc::new(Echo)))
}

const NATIVES: &[&str] = &[
    "mmux.notify", "mmux.sleep", "mmux.prompt", "mmux.state", "mmux.machine", "mmux.machines", "mmux.commands.run",
    "mmux.commands.list", "mmux.machine().call", "mmux.machine('a').request", "mmux.machines('*').signal",
    "mmux.machine().agents.send", "mmux.machine().agents.list", "mmux.machine().panes.write",
    "mmux.machine().apps.logs", "mmux.sh.run", "mmux.ui.sheet", "mmux.ui.toast", "console.log", "JSON.stringify",
    "Array.prototype.sort.call", "String.prototype.repeat.call",
];

#[derive(Arbitrary, Debug)]
enum Piece {
    Raw(String),
    Frag(u8),
    Call { native: u8, args: Vec<Arg>, awaited: bool },
    Deep { open: u8, n: u16 },
}

#[derive(Arbitrary, Debug)]
struct Input {
    pieces: Vec<Piece>,
}

fuzz_target!(|inp: Input| {
    let mut src = String::new();
    for p in inp.pieces.iter().take(64) {
        match p {
            Piece::Raw(s) => src.push_str(s),
            Piece::Frag(i) => src.push_str(FRAGMENTS[*i as usize % FRAGMENTS.len()]),
            Piece::Call { native, args, awaited } => {
                let f = NATIVES[*native as usize % NATIVES.len()];
                let a: Vec<String> = args.iter().take(4).map(|a| a.js(0)).collect();
                src.push_str(&format!(";{}{f}({});", if *awaited { "await " } else { "" }, a.join(",")));
            }
            Piece::Deep { open, n } => {
                let (o, c) = [("(", ")"), ("[", "]"), ("{a:", "}"), ("!", ""), ("`${", "}`"), ("a=>", ""), ("f()", "")][*open as usize % 7];
                let n = (*n as usize).min(20_000);
                src.push_str(&format!("return {}1{}", o.repeat(n), c.repeat(n)));
            }
        }
    }
    // waiting on the host (`mmux.sleep`) is free by design, so a slow run is cancelled (Esc); after that it
    // must end at once
    let (id, rx) = engine().run_notify(Script::Inline(src), json!({"pane": "p1"}));
    if rx.recv_timeout(Duration::from_secs(10)).is_err() {
        engine().cancel_run(id);
        assert!(rx.recv_timeout(Duration::from_secs(30)).is_ok(), "js run did not end after cancel (budget 50 ms)");
    }
});
