//! {{name}}: one service for every role ({{role_list}}); MMUX_ROLE says which one
//! this instance is.

use std::time::Duration;

use mmux_app_sdk::{App, AppError, ReqOpts, Target};
use serde_json::json;

fn main() -> Result<(), AppError> {
    let app = App::from_env()?;
    if app.role() == "{{first}}" {
        let node = app.node().to_owned();
        app.serve("{{name}}.ping", move |msg| Ok(json!({"pong": node, "got": msg.data})))?;
        println!("serving {{name}}.* as {} on {}", app.role(), app.node());
        return app.run();
    }
    let server = Target::role("{{first}}");
    app.run_loop(move |app| {
        let reply = app.request(&server, "{{name}}.ping", json!({"from": app.node()}), ReqOpts::timeout(Duration::from_secs(10)))?;
        println!("reply {reply}");
        app.sleep(Duration::from_secs(30));
        Ok(())
    })
}
