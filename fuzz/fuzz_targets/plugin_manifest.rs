//! Plugin manifests (`plugin.toml`, mmux-plugin-host): parse + validate, then the policy functions over what it
//! declares (activation patterns against triggers, implied subscriptions, globs). Invariant: no panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mmux_plugin_host::manifest::{valid_name, Manifest};
use mmux_plugin_host::policy::{self, Trigger};
use serde_json::json;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let _ = valid_name(text);
    let _ = policy::access_for(text);
    let _ = policy::event_access(text);
    let _ = policy::event_permission(text);
    let _ = policy::is_worktree_topic(text);
    if let Some((a, b)) = text.split_once('\n') {
        let _ = policy::glob(a, b);
    }
    let Ok(m) = Manifest::parse(text) else { return };
    let pats = m.activation.clone();
    let _ = policy::implied_subscriptions(&pats);
    let data = json!({"path": "/tmp/x", "branch": "main"});
    for t in [
        Trigger::Startup,
        Trigger::Event { topic: "worktree.created", data: &data },
        Trigger::Command("x.y"),
        Trigger::View("v"),
        Trigger::Signal("demo.ping"),
    ] {
        let _ = policy::activation_matches(&pats, t);
    }
});
