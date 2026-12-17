//! `mmux apps config <app> [k=v…] [--unset k]… [--on N]` (docs/apps.md "Settings"): live
//! `[config]` values, app-wide or per machine, kept in the signed placement (no re-install).
//!
//! ```text
//!  no k=v / --unset ─► Controller::app_config (headless) | ctl apps.config ─► table (or --json)
//!  k=v… / --unset k ─► Controller::set_app_config | ctl apps.config.set ─► what changes where
//!                      a bad key or value: exit 2, nothing changed (the ctl error starts `invalid:`)
//! ```

use std::collections::BTreeSet;

use mmux_fleet::config::{self as cfg, Edit};
use mmux_fleetctl::settings::{ConfigChange, ConfigView, FieldView};
use mmux_proto::fleet::exit;
use serde_json::{json, Value};

use super::ctx::{self, fail, Args, Headless};

const NOUN: &str = "apps";

/// The edit `a` asks for (`None`: show the table).
pub fn edit_of(a: &Args) -> Option<Edit> {
    let set: Vec<(String, String)> = a.pos.iter().skip(2).filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.trim().to_owned(), v.to_owned()))).collect();
    (!set.is_empty() || !a.unsets.is_empty()).then(|| Edit { on: a.on.first().cloned(), set, unset: a.unsets.clone() })
}

/// The headless controller.
pub async fn headless(h: &Headless, a: &Args) -> i32 {
    let app = a.pos[1].as_str();
    let Some(edit) = edit_of(a) else {
        return match h.ctl.app_config(app) {
            Ok(v) => show(&v, a),
            Err(e) => fail(NOUN, &e),
        };
    };
    h.connect_roster().await;
    h.warn_failures(NOUN);
    match h.ctl.set_app_config(app, &edit).await {
        Ok(c) => changed(&c, a.json),
        Err(e) => fail(NOUN, &e),
    }
}

/// The running app's controller (`apps.config`, `apps.config.set`).
pub fn ctl(sock: &std::path::Path, a: &Args) -> i32 {
    let app = a.pos[1].as_str();
    let edit = edit_of(a);
    let r = match &edit {
        None => ctx::ctl(sock, "apps.config", json!({"app": app})),
        Some(e) => ctx::ctl(sock, "apps.config.set", json!({"app": app, "on": e.on, "set": e.set.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(), "unset": e.unset})),
    };
    match r {
        Ok(v) if edit.is_none() => match serde_json::from_value::<ConfigView>(v) {
            Ok(view) => show(&view, a),
            Err(e) => {
                eprintln!("mmux {NOUN}: apps.config: {e}");
                ctx::ERROR
            }
        },
        Ok(v) => match serde_json::from_value::<ConfigChange>(v) {
            Ok(c) => changed(&c, a.json),
            Err(e) => {
                eprintln!("mmux {NOUN}: apps.config.set: {e}");
                ctx::ERROR
            }
        },
        Err(e) => {
            eprintln!("mmux {NOUN}: {e}");
            // the app's controller says `invalid: …` for an unknown key, a bad value, an unknown machine
            if e.contains("invalid:") { exit::USAGE } else { ctx::ctl_exit(&e) }
        }
    }
}

fn show(v: &ConfigView, a: &Args) -> i32 {
    if a.json {
        println!("{}", serde_json::to_value(v).unwrap_or_default());
    } else {
        print!("{}", table(v));
    }
    exit::OK
}

fn changed(c: &ConfigChange, json_out: bool) -> i32 {
    if json_out {
        println!("{}", serde_json::to_value(c).unwrap_or_default());
        return exit::OK;
    }
    let on = c.on.as_deref().map_or_else(|| "every machine".to_owned(), |n| n.to_owned());
    if !c.changed {
        println!("{}: nothing changed on {on} (the values were already so)", c.app);
    } else {
        println!("{}: settings for {on} saved (placement v{})", c.app, c.version);
        if c.applies.is_empty() {
            println!("  no instance's values change");
        }
        for (n, keys) in &c.applies {
            println!("  {n}: {}", keys.join(", "));
        }
        if !c.applies.is_empty() {
            println!("  services restart where their values changed; jobs use them from their next run");
        }
    }
    for w in &c.warnings {
        println!("  warning: {w}");
    }
    exit::OK
}

/// A value as the table shows it.
fn val(v: &Value) -> String { cfg::show(v).unwrap_or_else(|| format!("({} chars)", v.as_str().map_or_else(|| v.to_string().len(), |s| s.chars().count()))) }

/// `int 1–8`, `string: a|b`, `bool`.
fn ty(f: &FieldView) -> String {
    let mut t = serde_json::to_value(f.ty).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    match (f.min, f.max) {
        (Some(lo), Some(hi)) => t.push_str(&format!(" {lo}–{hi}")),
        (Some(lo), None) => t.push_str(&format!(" ≥{lo}")),
        (None, Some(hi)) => t.push_str(&format!(" ≤{hi}")),
        _ => {}
    }
    if !f.choices.is_empty() {
        t.push_str(&format!(": {}", f.choices.iter().map(val).collect::<Vec<_>>().join("|")));
    }
    t
}

/// The settings table: key, type, bundle default, app-wide and per-machine overrides, the value
/// each machine gets, description.
pub fn table(v: &ConfigView) -> String {
    if v.fields.is_empty() {
        return format!("{} has no [config] (nothing to set)\n", v.app);
    }
    let mut rows: Vec<[String; 7]> = vec![["KEY", "TYPE", "DEFAULT", "ALL MACHINES", "PER MACHINE", "VALUE", "DESCRIPTION"].map(str::to_owned)];
    for f in &v.fields {
        let distinct: BTreeSet<String> = f.effective.values().map(val).collect();
        let value = match distinct.len() {
            0 if v.machines.is_empty() => "(runs nowhere)".to_owned(),
            0 => "-".to_owned(),
            1 => format!("{} (all)", distinct.into_iter().next().unwrap_or_default()),
            _ => f.effective.iter().map(|(n, x)| format!("{n}={}", val(x))).collect::<Vec<_>>().join(" "),
        };
        let mut desc = f.description.clone().unwrap_or_default();
        if f.per_machine {
            desc = if desc.is_empty() { "usually set per machine".into() } else { format!("{desc} (usually set per machine)") };
        }
        rows.push([
            f.key.clone(),
            ty(f),
            f.default.as_ref().map_or_else(|| "-".into(), val),
            f.app.as_ref().map_or_else(|| "-".into(), val),
            if f.on.is_empty() { "-".into() } else { f.on.iter().map(|(n, x)| format!("{n}={}", val(x))).collect::<Vec<_>>().join(" ") },
            value,
            desc,
        ]);
    }
    let w: Vec<usize> = (0..6).map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0)).collect();
    let mut out = format!("{}: {} setting{} · runs on {}\n", v.app, v.fields.len(), if v.fields.len() == 1 { "" } else { "s" }, if v.machines.is_empty() { "no machine".to_owned() } else { v.machines.join(", ") });
    for r in &rows {
        let mut line = String::new();
        for (i, c) in r.iter().enumerate() {
            if i < 6 {
                let width = w[i];
                line.push_str(&format!("{c:<width$}  "));
            } else {
                line.push_str(c);
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}
