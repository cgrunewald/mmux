//! hello-world: the smallest useful mmux plugin, written with the Rust SDK.
//!
//! * command `hello-world.greet {name?}` → `{greeting}`, plus a notification and a
//!   `view.update` so the panel re-renders.
//! * view `hello-world.panel` (markdown): greeting count, last name, a Greet button.

use std::cell::RefCell;
use std::rc::Rc;

use mmux_plugin_sdk::{Action, NotifyLevel, Plugin, View};
use serde_json::json;

#[derive(Default)]
struct State {
    count: u64,
    last: Option<String>,
}

fn main() {
    let state = Rc::new(RefCell::new(State::default()));
    let (s1, s2) = (state.clone(), state);
    let res = Plugin::new()
        .command("hello-world.greet", move |ctx, p| {
            let name = p.args.get("name").and_then(|n| n.as_str()).unwrap_or("world").to_owned();
            let greeting = format!("Hello, {name}!");
            {
                let mut s = s1.borrow_mut();
                s.count += 1;
                s.last = Some(name);
            }
            ctx.notify(NotifyLevel::Info, greeting.clone())?;
            ctx.view_update("hello-world.panel")?;
            Ok(json!({ "greeting": greeting }))
        })
        .view("hello-world.panel", move |ctx, p| {
            let s = s2.borrow();
            let mut text = format!("# Hello from `{}`\n\nGreetings so far: **{}**\n", ctx.init.plugin, s.count);
            if let Some(n) = &s.last {
                text += &format!("\nLast greeted: {n}\n");
            }
            if let Some(b) = &p.context.branch {
                text += &format!("\nBranch: `{b}`\n");
            }
            Ok(View::markdown(text).with_action(Action::new("hello-world.greet").title("Greet").args(json!({"name": "mmux"}))))
        })
        .run();
    if let Err(e) = res {
        eprintln!("hello-world: {e}");
        std::process::exit(1);
    }
}
