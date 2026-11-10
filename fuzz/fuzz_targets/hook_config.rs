//! Lifecycle hooks: `[[hook]]` tables in config.toml (events, `when`, actions, timeouts) and their `when`
//! expressions. Invariant: any text is a config or diagnostics, never a panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mmux_model::config::parse_config;
use mmux_model::expr::{self, MapContext, Schema};
use mmux_model::hooks;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let _ = hooks::HookEvent::parse(text);
    let _ = hooks::Signal::parse(text);
    let _ = hooks::slug(text);
    let _ = hooks::valid_name(text);
    if let Ok(e) = expr::compile(text, &Schema::hook()) {
        let mut ctx = MapContext::default();
        ctx.set("host", "devbox").set("away_s", "3600");
        let _ = expr::eval_bool(&e, &ctx);
        let _ = expr::specificity(&e);
    }
    // as a [[hook]] table and as a whole config
    let wrapped = format!("[[hook]]\n{text}\n");
    let _ = parse_config("config.toml", &wrapped);
    let (cfg, _diags) = parse_config("config.toml", text);
    if let Some(c) = cfg {
        let _ = (c.hook.len(), c.hooks.len());
    }
});
