//! Realm isolation for mods (docs/fuzzing.md F11).
//!
//! ```text
//!  host realm (prelude, kit, `herdr` module: frozen at the first mod load)
//!     ▲ shared, hardened objects only
//!     ├── realm "first-party"     mmux's seeded mods (workspace-chrome, files, changes, …)
//!     ├── realm "bundle:<name>"   every mod of one installed bundle (`.state/approvals.json`)
//!     └── realm "mod:<name>"      a mod no bundle lists
//! ```
//!
//! Each mod realm has its own intrinsics and global object (built-ins re-installed from `builtins.js`, host
//! globals — `console`, `fetch`, `localStorage`, `process`, `window` — copied in; `window` is a per-realm
//! object). A mod that patches `Array.prototype.map` or sets `globalThis.x` changes only its own bundle.
//! The host realm is locked down ([`lockdown`], `lockdown.js`) before any mod code runs, and every native
//! module's exports are hardened when built, so nothing shared can be patched from a mod realm.
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use boa_engine::realm::Realm;
use boa_engine::{js_error, js_string, Context, JsObject, JsResult, JsValue, Source};

const LOCKDOWN: &str = include_str!("lockdown.js");

/// The mods mmux seeds (`defaults/mods/`): unless a bundle owns one, they share the "first-party" realm.
/// `tests/runtime.rs` checks this list against the folder.
pub const FIRST_PARTY_MODS: &[&str] = &[
    "changes",
    "confirm",
    "files",
    "machine-add",
    "menu",
    "new-menu",
    "pane",
    "picker",
    "prompt",
    "spaces",
    "tabs",
    "toast",
    "workspace-chrome",
    "workspace-status",
    "worktree",
];

/// Realm bookkeeping, in the context's host data.
pub struct Realms {
    host: Realm,
    lockdown: JsObject,
    harden: JsObject,
    locked: bool,
    /// Shared objects not reachable from the host global (Context prototype, element prototypes, …).
    roots: Vec<JsObject>,
    adopt: JsObject,
    by_key: Vec<(String, Realm)>,
}

pub type RealmsRef = Rc<RefCell<Realms>>;

/// Sets up realm bookkeeping on a fresh context (call in the host realm, before the prelude).
pub fn install(ctx: &mut Context) -> JsResult<()> {
    let f =
        ctx.eval(Source::from_bytes(LOCKDOWN.as_bytes()).with_path(Path::new("mmux:lockdown.js")))?;
    let f = f
        .as_callable()
        .ok_or_else(|| js_error!(TypeError: "lockdown.js is not a function"))?;
    let o = f.call(&JsValue::undefined(), &[], ctx)?;
    let o = o
        .as_object()
        .ok_or_else(|| js_error!(TypeError: "lockdown.js returned nothing"))?;
    let get = |k: &str, ctx: &mut Context| -> JsResult<JsObject> {
        o.get(js_string!(k), ctx)?
            .as_object()
            .ok_or_else(|| js_error!(TypeError: "lockdown.js: no {}", k))
    };
    let lockdown = get("lockdown", ctx)?;
    let harden = get("harden", ctx)?;
    let adopt = get("adopt", ctx)?;
    let r = Realms {
        adopt,
        host: ctx.realm().clone(),
        lockdown,
        harden,
        locked: false,
        roots: Vec::new(),
        by_key: Vec::new(),
    };
    ctx.insert_data::<RealmsRef>(Rc::new(RefCell::new(r)));
    Ok(())
}

fn realms(ctx: &Context) -> Option<RealmsRef> {
    ctx.get_data::<RealmsRef>().cloned()
}

/// The host realm (`None` for a context without realm bookkeeping, e.g. a bare smoke context).
pub fn host_realm(ctx: &Context) -> Option<Realm> {
    realms(ctx).map(|r| r.borrow().host.clone())
}

/// Whether the host realm is locked down.
pub fn locked(ctx: &Context) -> bool {
    realms(ctx).is_some_and(|r| r.borrow().locked)
}

/// Adds a shared object to harden at [`lockdown`] (hardened at once when the lockdown already happened).
pub fn add_root(obj: JsObject, ctx: &mut Context) -> JsResult<()> {
    let Some(r) = realms(ctx) else { return Ok(()) };
    if r.borrow().locked {
        return harden(&obj.into(), ctx);
    }
    r.borrow_mut().roots.push(obj);
    Ok(())
}

/// Deep-freezes `v` (own properties, accessors and prototype chain). No-op without realm bookkeeping.
pub fn harden(v: &JsValue, ctx: &mut Context) -> JsResult<()> {
    let Some(r) = realms(ctx) else { return Ok(()) };
    let (f, host) = {
        let r = r.borrow();
        (r.harden.clone(), r.host.clone())
    };
    let saved = ctx.enter_realm(host);
    let out = f.call(&JsValue::undefined(), std::slice::from_ref(v), ctx);
    ctx.enter_realm(saved);
    out.map(|_| ())
}

/// Freezes the host realm (intrinsics, global object, registered roots). Idempotent; runs before the first
/// mod's code.
pub fn lockdown(ctx: &mut Context) -> JsResult<()> {
    let Some(r) = realms(ctx) else { return Ok(()) };
    let (f, host, roots) = {
        let mut r = r.borrow_mut();
        if r.locked {
            return Ok(());
        }
        r.locked = true;
        (
            r.lockdown.clone(),
            r.host.clone(),
            std::mem::take(&mut r.roots),
        )
    };
    let saved = ctx.enter_realm(host);
    let arr =
        boa_engine::object::builtins::JsArray::from_iter(roots.into_iter().map(JsValue::from), ctx);
    let out = f.call(&JsValue::undefined(), &[arr.into()], ctx);
    ctx.enter_realm(saved);
    out.map(|_| ())
}

/// The realm key of mod `name`: its bundle's, the first-party realm for an unbundled seeded mod, else its own.
pub fn key_for(root: &Path, name: &str) -> String {
    if let Ok(Some(st)) = crate::audit::state::load(root) {
        if let Some((b, _)) = st.owner(name) {
            return format!("bundle:{b}");
        }
    }
    if FIRST_PARTY_MODS.contains(&name) {
        return "first-party".into();
    }
    format!("mod:{name}")
}

/// The realm for `key`, created on first use. `None` without realm bookkeeping (the caller uses the current
/// realm).
pub fn realm_for(key: &str, ctx: &mut Context) -> JsResult<Option<Realm>> {
    let Some(r) = realms(ctx) else {
        return Ok(None);
    };
    if let Some((_, realm)) = r.borrow().by_key.iter().find(|(k, _)| k == key) {
        return Ok(Some(realm.clone()));
    }
    lockdown(ctx)?;
    let realm = ctx.create_realm()?;
    let (host, adopt) = {
        let r = r.borrow();
        (r.host.clone(), r.adopt.clone())
    };
    let saved = ctx.enter_realm(realm.clone());
    let out = setup(&adopt, host, ctx);
    ctx.enter_realm(saved);
    out?;
    r.borrow_mut().by_key.push((key.to_string(), realm.clone()));
    Ok(Some(realm))
}

/// In the (entered) new realm: mmux's built-in replacements, then the host globals (`adopt` in lockdown.js).
fn setup(adopt: &JsObject, host: Realm, ctx: &mut Context) -> JsResult<()> {
    ctx.eval(
        Source::from_bytes(mmux_js::BUILTINS_JS.as_bytes())
            .with_path(Path::new("mmux:builtins.js")),
    )?;
    let g = ctx.global_object();
    let saved = ctx.enter_realm(host);
    let out = adopt.call(&JsValue::undefined(), &[g.into()], ctx);
    ctx.enter_realm(saved);
    out.map(|_| ())
}
