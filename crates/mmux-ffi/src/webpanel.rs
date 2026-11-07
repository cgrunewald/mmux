//! The web panel bridge's enforcement point (harness/apps/CONTRACTS.md §12.2).
//!
//! Swift's `WKScriptMessageHandler` (`mmuxApp`) hands each `{id, op, args}` message here with
//! the panel the web view was opened for; the answer goes back as
//! `window.__mmuxAppReply(id, ok, value)`. The handler ignores whatever app name the page
//! claims and uses the panel's. Errors: `{code: denied|timeout|not_found|relay_down|invalid|
//! busy|internal, message}`; limits 100 calls/s per panel, 64 subscriptions, 256 KiB messages.
//!
//! f01c: every call answers `{code: "internal"}` (`// stub: f34`).

use serde_json::{json, Value};

/// Max bridge message (bytes).
pub const MAX_MESSAGE: usize = 256 * 1024;
/// Calls per second per panel.
pub const MAX_CALLS_PER_SEC: u32 = 100;
/// Subscriptions per panel.
pub const MAX_SUBSCRIPTIONS: usize = 64;

/// A panel the Mac opened: `app` from the tab (`app:<app>/<panel>`), never from the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Panel {
    pub app: String,
    pub panel: String,
}

/// Per-panel bridge state (rate window, subscriptions).
#[derive(Debug, Default)]
pub struct PanelBridge {}

impl PanelBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// Handle one bridge message (`{id, op, args}` JSON) from `panel`; returns the reply JSON
    /// `{id, ok, value}`.
    pub fn call(&self, panel: &Panel, json: &str) -> String {
        let _ = panel;
        let id = serde_json::from_str::<Value>(json).ok().and_then(|v| v.get("id").cloned()).unwrap_or(Value::Null);
        // stub: f34
        json!({"id": id, "ok": false, "value": {"code": mmux_proto::fleet::panel_err::INTERNAL, "message": "not implemented (f34)"}}).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_answers_internal() {
        let b = PanelBridge::new();
        let p = Panel { app: "beads-fleet".into(), panel: "board".into() };
        let r: Value = serde_json::from_str(&b.call(&p, r#"{"id":7,"op":"status","args":[]}"#)).unwrap();
        assert_eq!(r["id"], 7);
        assert_eq!(r["ok"], false);
        assert_eq!(r["value"]["code"], "internal");
    }
}
