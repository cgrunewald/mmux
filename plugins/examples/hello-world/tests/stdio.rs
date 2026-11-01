//! Drive the built plugin over real stdio pipes, as the host does.

use std::io::BufReader;
use std::process::{Command, Stdio};

use mmux_plugin_sdk::framing::{read_message, write_message};
use mmux_plugin_sdk::view::{ValidateCtx, View};
use mmux_plugin_sdk::{Message, ViewKind};
use serde_json::json;

#[test]
fn greet_and_render_over_stdio() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hello-world"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut w = child.stdin.take().unwrap();
    let mut r = BufReader::new(child.stdout.take().unwrap());
    let mut send = |m: Message| write_message(&mut w, &m.to_bytes()).unwrap();
    let mut recv = || Message::from_slice(&read_message(&mut r).unwrap().unwrap()).unwrap();

    send(Message::request(1, "initialize", json!({"api_version": 1, "plugin": "hello-world", "permissions": []})));
    assert_eq!(recv(), Message::ok(json!(1), json!({"subscriptions": []})));

    send(Message::request(2, "command", json!({"id": "hello-world.greet", "args": {"name": "Ada"}})));
    assert_eq!(recv(), Message::notification("notify", json!({"level": "info", "text": "Hello, Ada!"})));
    assert_eq!(recv(), Message::notification("view.update", json!({"id": "hello-world.panel"})));
    assert_eq!(recv(), Message::ok(json!(2), json!({"greeting": "Hello, Ada!"})));

    send(Message::request(3, "view.render", json!({"id": "hello-world.panel", "context": {"branch": "main"}})));
    let Message::Response { result: Ok(v), .. } = recv() else { panic!("view.render failed") };
    let cmds = vec!["hello-world.greet".to_string()];
    let view = View::parse_and_validate(v, ValidateCtx { kind: ViewKind::Markdown, commands: &cmds }).unwrap();
    let text = serde_json::to_value(&view).unwrap()["text"].as_str().unwrap().to_owned();
    assert!(text.contains("Greetings so far: **1**") && text.contains("Last greeted: Ada") && text.contains("`main`"), "{text}");

    send(Message::request(4, "shutdown", serde_json::Value::Null));
    assert_eq!(recv(), Message::ok(json!(4), serde_json::Value::Null));
    drop(w);
    assert!(child.wait().unwrap().success());
}
