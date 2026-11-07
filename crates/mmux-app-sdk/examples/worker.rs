//! The design's worker loop (harness/apps/design.html, "The worker's code is
//! the same in both"), in Rust. Run as the `worker` role of an app whose
//! `server` role serves `beads.claim`, `beads.renew`, `beads.done`:
//!
//! ```text
//! [roles.worker]
//! service = { exec = ["worker"] }
//! grants  = ["pane.spawn", "agents.read"]
//! ```
//!
//! Nothing names a host, port or protocol: `Target::role("server")` is
//! resolved by the bus, and the claim's key makes a replayed claim harmless.

use std::time::Duration;

use mmux_app_sdk::{App, AppError, ReqOpts, SpawnOpts, Target};
use serde_json::json;

fn main() -> Result<(), AppError> {
    let app = App::from_env()?;
    let server = Target::role("server");
    let agent_cmd = app.config()["agent_cmd"].as_str().unwrap_or("claude").to_owned();

    app.run_loop(move |app| {
        let bead = app.request(
            &server,
            "beads.claim",
            json!({"worker": app.node(), "max": app.config()["max_agents"]}),
            ReqOpts::timeout(Duration::from_secs(30)).key(app.new_key()), // idempotent
        )?;
        if bead.is_null() {
            app.sleep(Duration::from_secs(10));
            return Ok(());
        }

        let lease = app.keep_alive(server.clone(), "beads.renew", json!({"id": bead["id"]}), Duration::from_secs(60))?;
        let prompt = bead["prompt"].as_str().unwrap_or_default();
        let repo = bead["repo"].as_str().unwrap_or(".");
        let pane = app.panes_spawn(&[agent_cmd.as_str(), prompt], SpawnOpts::cwd(repo))?;
        let out = app.agents_wait_done(&pane.pane, None)?;
        lease.stop();
        app.request(&server, "beads.done", json!({"id": bead["id"], "summary": out["detail"]}), ReqOpts::default().durable())?;
        Ok(())
    })
}
