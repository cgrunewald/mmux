//! Test fixture plugin for mmux-plugin-host tests (built with the Rust SDK).
//!
//! `mmux-plugin-fixture [normal|crash-on-init|memhog|cpuhog|garbage|flood]` (`garbage`: a malformed frame on
//! stdout during `initialize`; `flood`: 20 000 `notify` notifications before answering it). Command/view ids are
//! prefixed with `$MMUX_PLUGIN_NAME.`:
//! * `.init` → the `initialize` params it received
//! * `.echo` → its args
//! * `.call` `{method, params}` → `{ok: result}` or `{err: {code, message}}`
//! * `.hang` → never answers; `.crash` → exits 7
//! * `.notify` → sends `notify` + `view.update(<name>.good)`
//! * `.events` → topics received so far
//! * `.burst` `{method, params, n, notification}` → writes `n` requests (or notifications) at once without
//!   waiting for answers, then makes one more call and returns it like `.call` (request limits)
//! * `.flood` `{method, secs}` → a thread sends `method` notifications as fast as it can for `secs` seconds
//! * bus signals: recorded in `.events` as `signal:<topic>` + a `notify`
//!   `signal <topic> from <from> <data>`
//! * bus requests (any served topic), by first segment: `crash.*` exits 9,
//!   `hang.*` never answers, `fail.*` answers an error, else `{echo, topic, from}`
//! * views: `.good` (markdown), `.bad` (tree with duplicate ids), `.wrongkind` (markdown
//!   rendered for a view declared as tree)

use std::cell::RefCell;
use std::rc::Rc;

use mmux_plugin_sdk::view::TreeItem;
use mmux_plugin_sdk::{JsonRpcError, NotifyLevel, Plugin, View};
use serde_json::{json, Value};

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "normal".into());
    let name = std::env::var("MMUX_PLUGIN_NAME").unwrap_or_else(|_| "fixture".into());
    let id = |s: &str| format!("{name}.{s}");
    let init_seen = Rc::new(RefCell::new(Value::Null));
    let events = Rc::new(RefCell::new(Vec::<String>::new()));

    let (i1, i2, e1, e2, e3) = (init_seen.clone(), init_seen.clone(), events.clone(), events.clone(), events.clone());
    let good = id("good");
    let plugin = Plugin::new()
        .on_initialize(move |ctx| {
            *i1.borrow_mut() = serde_json::to_value(ctx.init).unwrap();
            match mode.as_str() {
                "crash-on-init" => std::process::exit(3),
                "garbage" => {
                    use std::io::Write;
                    let mut o = std::io::stdout().lock();
                    let _ = o.write_all(b"Content-Length: 999999999999999999999\r\n\r\n\xff\xfe{not json");
                    let _ = o.flush();
                }
                "flood" => {
                    use std::io::Write;
                    let mut o = std::io::stdout().lock();
                    let body = br#"{"jsonrpc":"2.0","method":"notify","params":{"level":"info","text":"flood"}}"#;
                    for _ in 0..20_000 {
                        let _ = o.write_all(&mmux_plugin_sdk::framing::encode(body));
                    }
                    let _ = o.flush();
                }
                "memhog" => {
                    std::thread::spawn(|| {
                        let mut hog: Vec<Vec<u8>> = vec![];
                        for _ in 0..1024 {
                            hog.push(vec![1u8; 4 << 20]); // 4 MiB, touched
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        std::thread::sleep(std::time::Duration::from_secs(3600));
                    });
                }
                "cpuhog" => {
                    std::thread::spawn(|| {
                        let mut x: u64 = 0;
                        loop {
                            x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
                        }
                    });
                }
                _ => {}
            }
            Ok(())
        })
        .command(&id("init"), move |_, _| Ok(i2.borrow().clone()))
        .command(&id("echo"), |_, p| Ok(json!({"args": p.args, "context": p.context})))
        .command(&id("call"), |ctx, p| {
            let m = p.args["method"].as_str().unwrap_or_default().to_owned();
            Ok(match ctx.call(&m, p.args["params"].clone()) {
                Ok(v) => json!({"ok": v}),
                Err(e) => json!({"err": {"code": e.code, "message": e.message}}),
            })
        })
        .command(&id("burst"), |ctx, p| {
            use std::io::Write;
            let m = p.args["method"].as_str().unwrap_or_default().to_owned();
            let params = p.args["params"].clone();
            let n = p.args["n"].as_u64().unwrap_or(0);
            let note = p.args["notification"].as_bool().unwrap_or(false);
            let mut o = std::io::stdout().lock();
            for i in 0..n {
                let msg = if note {
                    mmux_plugin_sdk::jsonrpc::Message::notification(&m, params.clone())
                } else {
                    mmux_plugin_sdk::jsonrpc::Message::request(1_000_000 + i as i64, &m, params.clone())
                };
                let _ = o.write_all(&mmux_plugin_sdk::framing::encode(&msg.to_bytes()));
            }
            let _ = o.flush();
            drop(o);
            Ok(match ctx.call(&m, params) {
                Ok(v) => json!({"ok": v}),
                Err(e) => json!({"err": {"code": e.code, "message": e.message}}),
            })
        })
        .command(&id("flood"), |_, p| {
            let m = p.args["method"].as_str().unwrap_or_default().to_owned();
            let secs = p.args["secs"].as_u64().unwrap_or(1);
            std::thread::spawn(move || {
                use std::io::Write;
                let body = mmux_plugin_sdk::jsonrpc::Message::notification(&m, json!({"level": "info", "text": "flood"})).to_bytes();
                let frame = mmux_plugin_sdk::framing::encode(&body);
                let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
                while std::time::Instant::now() < end {
                    if std::io::stdout().lock().write_all(&frame).is_err() {
                        return;
                    }
                }
            });
            Ok(Value::Null)
        })
        .command(&id("hang"), |_, _| {
            std::thread::sleep(std::time::Duration::from_secs(3600));
            Ok(Value::Null)
        })
        .command(&id("crash"), |_, _| std::process::exit(7))
        .command(&id("notify"), move |ctx, _| {
            ctx.notify(NotifyLevel::Warn, "fixture says hi")?;
            ctx.view_update(&good)?;
            Ok(Value::Null)
        })
        .command(&id("events"), move |_, _| Ok(json!(e1.borrow().clone())))
        .on_event("*", move |ctx, ev| {
            e2.borrow_mut().push(ev.topic.clone());
            let _ = ctx.notify(NotifyLevel::Info, format!("event {}", ev.topic));
        })
        .on_signal("**", move |ctx, m| {
            e3.borrow_mut().push(format!("signal:{}", m.topic));
            let _ = ctx.notify(NotifyLevel::Info, format!("signal {} from {} {}", m.topic, m.from, m.data));
        })
        .serve("**", |_, m| match m.topic.split('.').next().unwrap_or_default() {
            "crash" => std::process::exit(9),
            "hang" => {
                std::thread::sleep(std::time::Duration::from_secs(3600));
                Ok(Value::Null)
            }
            "fail" => Err(JsonRpcError::new(mmux_plugin_sdk::jsonrpc::NOT_FOUND, format!("fixture refuses {}", m.topic))),
            _ => Ok(json!({"echo": m.data, "topic": m.topic, "from": m.from})),
        })
        .view(&id("good"), |_, p| Ok(View::markdown(format!("# good\ncontext: {}", json!(p.context)))))
        .view(&id("bad"), |_, _| Ok(View::tree(vec![TreeItem::new("dup", "a"), TreeItem::new("dup", "b")])))
        .view(&id("wrongkind"), |_, _| Ok(View::markdown("not a tree")));
    if let Err(e) = plugin.run() {
        eprintln!("fixture: {e}");
        std::process::exit(1);
    }
}
