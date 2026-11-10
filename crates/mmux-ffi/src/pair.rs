//! The "Pair a phone…" sheet, the app side (docs/mobile.md): `Effect::PairPhone` → one-time tokens from
//! the checked hosts' daemons (`mmux_core::connector::pair::pair_qr`, off the core lock) → the model
//! ([`mmux_model::store::AppState::pair_done`]). The sheet's state and view are mmux-model `pair.rs`;
//! Swift draws it (PairSheet.swift). Tests / the ui-test golden: `MMUX_PAIR_TOKEN_FIXTURE` serves the tokens.

use std::sync::Arc;

use mmux_core::connector::{pair, Config, Registry, Ui};
use mmux_model::pair::PairDone;

use crate::core::Inner;

/// `Effect::PairPhone`.
pub fn generate(i: &Arc<Inner>, hosts: Vec<String>, label: String, generation: u64) {
    let text = i.config_text.lock().unwrap().clone().unwrap_or_default();
    let w = Arc::downgrade(i);
    i.spawn(async move {
        let reg = Registry::new(Config::parse(&text).unwrap_or_default());
        let ui: Ui = Arc::new(mmux_core::connector::ui::NullUi);
        let r = pair::pair_qr(&reg, &hosts, &label, pair::TTL, &[], &ui).await.map(|q| PairDone { uri: q.uri, expires_ms: q.expires_ms, failed: q.failed });
        if let Some(i) = w.upgrade() {
            i.mutate(move |s| s.pair_done(generation, r));
        }
    });
}
