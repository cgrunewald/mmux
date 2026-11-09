# talk (B2 core): [talk] → app-scoped fleet rules, the fleet policy check, consent plans and grants
Owns: `crates/mmux-fleet/src/talk.rs`, `crates/mmux-fleet/src/consent.rs`, `crates/mmux-fleet/tests/talk.rs`
Deps: f01-interfaces

Contract: CONTRACTS §6.7, §9.3, §9.4, §7.2.4; today's rule grammar and builtin in `crates/mmux-relay/src/policy.rs` (port its topic-cap matching, do not change that file).

Goal: the pure policy every hub and daemon enforces.
1. `compile_talk(&AppManifest) -> Vec<FleetRule>` per §9.3.2 (`*` from = any role of the app or mac; `mac` ends; rule `text` = `"<app>: worker -> server topic:beads.*"`).
2. `builtin_rules() -> Vec<FleetRule>` = §9.3.3 (control-plane, app-internal kv/queue/stream/holder, agents) with a flag so the existing `builtin = { agents = false }` opt-out still applies to the agents rule only.
3. `FleetPolicy::allows(&MsgCtx{app, from, to, topic}, &Placement, &Roster) -> Decision{allow, rule, reason, hint}`: rule matches when app scope equals (`None` scope only for built-ins), `from`/`to` ends match (role ends via placement; `mac` = roster `control` nodes; `Any`), and a topic cap matches. Deny reasons: `app_scope` (a rule for that edge exists but for another app), `denied`. `hint` = the `[talk]` line to add (`talk "worker -> server" = ["topic:x.*"]` in app.toml) or today's `mmux relay allow '…'` for non-app messages. User `relay.toml` rules stay separate (the relay checks both: allow if either allows; app messages need a fleet rule **or** a user rule naming the nodes explicitly).
4. `consent.rs`: `plan(&AppManifest, &AppPlacement, &Roster, previous: Option<&Consent>) -> ConsentPlan` (per machine: roles, grants, talk lines, drivers with sha, secrets; `diff` vs previous: `added`, `removed`; `needs_prompt` = anything added), `approve(&ConsentPlan, deselected: &[(node, Grant)]) -> Consent`, `grants_for(&Consent, node) -> BTreeSet<Grant>`, `revoke(&Consent, node, Grant) -> Consent`.

Prove: `cargo test -p mmux-fleet --test talk`: beads-fleet talk compiles to the two rules; worker on forge → server on atlas `beads.claim` allowed, `beads.admin` denied (`denied`), the same topic from another app's worker → `app_scope`; non-placed node claiming role worker → denied; `mmux.queue.work.claim` within the app allowed (built-in), across apps denied; control node `mmux.bundle.put` allowed to any node, a non-control node denied; agents builtin on/off; consent diff on a version that adds `pane.write` → `needs_prompt`, same grants → no prompt; revoke removes a grant for one node only; deselecting a grant at approval. Break: ignore the app scope in matching; the cross-app case must fail. Restore.

Done: green, clippy clean.
