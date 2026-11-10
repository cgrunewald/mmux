//! config.toml keys: the key-spec / chord parsers, command chains, `when` expressions (parse, check, eval),
//! and a whole config compiled into the keymap. Invariant: never a panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mmux_model::config::{default_config, merge_settings, parse_config};
use mmux_model::expr::{self, MapContext, Schema};
use mmux_model::keys::{self, Notation};
use mmux_model::{command, keymap};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    for n in [Notation::Both, Notation::Herdr, Notation::Aerospace] {
        let _ = keys::parse_key_spec(text, n);
    }
    let _ = keys::parse_ctl_keys(text);
    let _ = command::parse_chain(text);
    for schema in [Schema::when(), Schema::wait(), Schema::hook()] {
        if let Ok(e) = expr::compile(text, &schema) {
            let mut ctx = MapContext::default();
            ctx.set("focus.pane", "p1").set("mode", "normal");
            let _ = expr::eval(&e, &ctx);
            let _ = expr::specificity(&e);
        }
    }
    let _ = expr::parse(text);
    let defaults = default_config();
    let (cfg, _) = parse_config("config.toml", text);
    if let Some(user) = cfg {
        let (km, _) = keymap::compile(&defaults, Some(&user));
        let _ = km;
        let _ = merge_settings(&defaults, &user);
    }
});
