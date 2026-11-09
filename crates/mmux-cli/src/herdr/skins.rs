//! Skins: `mmux herdr enable | disable | toggle | rm | restore | trash` and the skins part of `list`. The store,
//! the skin grouping and the trash live in `mmux_herdr::skins`.
//!
//! ```text
//! mmux herdr list [--json]                 ● on / ○ off, * showing, approval status
//! mmux herdr enable <skin> [--use]         back on (never shown by itself; --use shows it)
//! mmux herdr disable <skin>                off: layouts hidden, its mods do not load, its themes not offered;
//!                                          the showing skin → mmux's own UI (`use off`)
//! mmux herdr toggle <skin>
//! mmux herdr rm|uninstall <skin> [--yes] [--purge]   its own files → <home>/.trash/<skin>-<UTC>/ (asks first)
//! mmux herdr restore <skin>                the latest trashed copy back (approval record too)
//! mmux herdr trash [--empty [--yes]]
//! ```
//!
//! `<skin>`: a skin, or a layout / mod / theme of one (a bare name is the layout, like `check`; `mods/<n>` the
//! mod). A running app follows at once (its ctl socket: `herdr enable|disable|skins`).

use std::collections::BTreeSet;

use anyhow::{anyhow, bail, Result};
use mmux_herdr::audit::bundle;
use mmux_herdr::audit::state::{self, BundleRec, State, Status};
use mmux_herdr::skins::{self, Skin};
use mmux_herdr::Home;
use serde_json::{json, Value};

use super::audit::{confirm, embedded, EXIT_FOUND};
use super::{
    current_layout, current_theme, defaults, set_top_key, tell_app, theme_names, top_str,
    use_layout, ThemeSource, PICKS_FILE,
};

fn load_state(home: &Home) -> Result<State> {
    Ok(state::load(home.root())
        .map_err(|e| anyhow!(e))?
        .unwrap_or_else(State::fresh))
}

/// Every skin of the home, with its on/off state.
pub fn all(home: &Home) -> Result<(State, Vec<Skin>)> {
    let st = load_state(home)?;
    let off = skins::disabled(home.root()).map_err(|e| anyhow!(e))?;
    let seeded = skins::seeded_layouts(defaults::FILES);
    let v = skins::skins(home.root(), &st, &off, &seeded);
    Ok((st, v))
}

/// Approval status of a skin: `first-party`, `approved`, `grandfathered`, `changed`, `pending`, `revoked`, or
/// `layout only` (a layout no bundle lists: no code of its own).
pub fn status(home: &Home, st: &State, s: &Skin) -> String {
    if s.first_party {
        return "first-party".into();
    }
    let Some(rec) = st.bundles.get(&s.name) else {
        return "layout only".into();
    };
    let mods: Vec<String> = rec.mods.keys().cloned().collect();
    let now = bundle::mod_hashes(home.root(), &mods);
    if now != rec.mods && matches!(rec.status, Status::Approved | Status::Grandfathered) {
        "changed".into()
    } else {
        rec.status.as_str().into()
    }
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

fn what(s: &Skin) -> String {
    let mut v = Vec::new();
    match s.layouts.as_slice() {
        [] => {}
        [l] => v.push(format!("layout {l}")),
        ls => v.push(format!("layouts {}", ls.join(", "))),
    }
    if !s.mods.is_empty() {
        v.push(plural(s.mods.len(), "mod"));
    }
    match s.themes.as_slice() {
        [] => {}
        [t] => v.push(format!("theme {t}")),
        ts => v.push(format!("themes {}", ts.join(", "))),
    }
    v.join(" · ")
}

/// `mmux herdr list [--json]`.
pub fn list(home: &Home, as_json: bool) -> Result<i32> {
    let (st, all) = all(home)?;
    let hidden = skins::hidden(home.root(), &all);
    let layout = current_layout(home);
    let theme = current_theme(home);
    let showing = |s: &Skin| layout.as_ref().is_some_and(|l| s.layouts.contains(l));
    if as_json {
        let out = json!({
            "home": home.root().display().to_string(),
            "layout": layout,
            "theme": theme,
            "skins": all.iter().map(|s| json!({
                "name": s.name,
                "enabled": s.enabled,
                "showing": showing(s),
                "status": status(home, &st, s),
                "first_party": s.first_party,
                "layouts": s.layouts,
                "mods": s.mods,
                "themes": s.themes,
            })).collect::<Vec<_>>(),
            "layouts": home.layouts().iter().map(|l| json!({
                "name": l,
                "showing": layout.as_deref() == Some(l.as_str()),
                "off": hidden.layout(l).is_some(),
                "skin": hidden.layout(l),
            })).collect::<Vec<_>>(),
            "themes": theme_names(home).iter().map(|(t, src)| json!({
                "name": t,
                "source": match src { ThemeSource::File => "file", ThemeSource::Preset => "built-in" },
                "picked": theme.as_deref() == Some(t.as_str()),
                "off": hidden.theme(t).is_some(),
            })).collect::<Vec<_>>(),
            "mods": home.mods(),
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(0);
    }
    let mark = |cur: &Option<String>, n: &str| if cur.as_deref() == Some(n) { "*" } else { " " };
    println!("home {}", home.root().display());
    println!("skins (● on  ○ off  * showing)");
    let w = all.iter().map(|s| s.name.len()).max().unwrap_or(0);
    let sw = all
        .iter()
        .map(|s| status(home, &st, s).len())
        .max()
        .unwrap_or(0);
    for s in &all {
        println!(
            "  {} {} {:<w$}  {:<sw$}  {}",
            if s.enabled { "●" } else { "○" },
            if showing(s) { "*" } else { " " },
            s.name,
            status(home, &st, s),
            what(s)
        );
    }
    println!(
        "layouts{}",
        if layout.is_none() {
            " (none in use: mmux's own UI)"
        } else {
            ""
        }
    );
    for l in home.layouts() {
        let off = hidden
            .layout(&l)
            .map(|s| format!(" (off: skin {s})"))
            .unwrap_or_default();
        println!("  {} {l}{off}", mark(&layout, &l));
    }
    println!("themes");
    for (t, src) in theme_names(home) {
        let note = match src {
            ThemeSource::File => "",
            ThemeSource::Preset => " (built-in)",
        };
        let off = hidden
            .theme(&t)
            .map(|s| format!(" (off: skin {s})"))
            .unwrap_or_default();
        println!("  {} {t}{note}{off}", mark(&theme, &t));
    }
    println!("mods");
    for m in home.mods() {
        let off = hidden
            .module(&m)
            .map(|s| format!(" (off: skin {s})"))
            .unwrap_or_default();
        println!("    {m}{off}");
    }
    Ok(0)
}

/// `use off` without the message: `picks.json` layout off, `shared.json` layout gone.
fn fall_back(home: &Home) -> Result<()> {
    set_top_key(&home.root().join("shared.json"), "layout", None)?;
    set_top_key(
        &home.root().join(PICKS_FILE),
        "layout",
        Some(Value::String("off".into())),
    )
}

/// Drops theme picks (`picks.json`, `settings.json`) that name a theme `gone` says is gone.
fn drop_theme_picks(home: &Home, gone: impl Fn(&str) -> bool) -> Result<Vec<String>> {
    let mut dropped = Vec::new();
    for file in [PICKS_FILE, "settings.json"] {
        let p = home.root().join(file);
        if let Some(t) = top_str(&p, "theme").filter(|t| gone(t)) {
            set_top_key(&p, "theme", None)?;
            dropped.push(format!("{file} theme {t}"));
        }
    }
    Ok(dropped)
}

/// `mmux herdr enable|disable|toggle <skin>`: `on` = `None` toggles.
pub fn set(home: &Home, arg: &str, on: Option<bool>, show: bool) -> Result<i32> {
    let (_, all) = all(home)?;
    let s = skins::resolve(&all, arg).map_err(|e| anyhow!(e))?.clone();
    let on = on.unwrap_or(!s.enabled);
    let changed = skins::set_enabled(home.root(), &s.name, on).map_err(|e| anyhow!(e))?;
    let name = &s.name;
    let again = if changed { "" } else { " (already)" };
    if on {
        println!("{name} on{again}");
        tell_app(&format!("herdr enable {}", crate::app::quote(name)));
        if show {
            let Some(l) = s.layouts.first() else {
                bail!("{name} has no layout to show");
            };
            return use_layout(home, l);
        }
        if let Some(l) = s.layouts.first() {
            println!("show it: mmux herdr use {l}");
        }
        return Ok(0);
    }
    println!(
        "{name} off{again}: its layouts are hidden, its mods do not load, its themes are not offered (approval kept; \
         back on: mmux herdr enable {name})"
    );
    if let Some(cur) = current_layout(home).filter(|l| s.layouts.contains(l)) {
        fall_back(home)?;
        println!(
            "{cur} was showing: switched to mmux's own UI (mmux herdr use <layout> picks another)"
        );
    }
    let hidden = skins::hidden_in(home.root());
    for d in drop_theme_picks(home, |t| hidden.theme(t).is_some())? {
        println!("dropped the pick {d} (its skin is off)");
    }
    tell_app(&format!("herdr disable {}", crate::app::quote(name)));
    Ok(0)
}

/// `use` / `theme` of something a turned-off skin hides: the message, exit 1.
pub fn refuse_hidden(home: &Home, layout: Option<&str>, theme: Option<&str>) -> Option<i32> {
    let h = skins::hidden_in(home.root());
    let (what, skin) = match (
        layout.and_then(|l| h.layout(l).map(|s| (l, s))),
        theme.and_then(|t| h.theme(t).map(|s| (t, s))),
    ) {
        (Some((l, s)), _) => (format!("layout {l}"), s.to_string()),
        (_, Some((t, s))) => (format!("theme {t}"), s.to_string()),
        _ => return None,
    };
    eprintln!("{}", skins::off_message(&what, &skin));
    Some(1)
}

/// `mmux herdr rm <skin> [--yes] [--purge]`.
pub fn rm(home: &Home, arg: &str, yes: bool, purge: bool) -> Result<i32> {
    let (mut st, all) = all(home)?;
    let s = skins::resolve(&all, arg).map_err(|e| anyhow!(e))?.clone();
    let plan =
        skins::plan_remove(home.root(), &all, &s, &st, &embedded()).map_err(|e| anyhow!(e))?;
    let name = &s.name;
    let whereto = if purge {
        "deleted for good".to_string()
    } else {
        format!("moved to {}/{name}-<time>/", skins::TRASH)
    };
    println!(
        "rm {name}: {} {whereto}:",
        plural(plan.remove.len(), "path")
    );
    for r in &plan.remove {
        println!("  - {r}");
    }
    for (f, key) in &plan.keys {
        println!("  - {f} [{key}] (its key section)");
    }
    for (r, why) in &plan.kept {
        println!("  kept {r} ({why})");
    }
    if st.bundles.contains_key(name) {
        println!("  and its approval record and on/off state");
    }
    if !yes
        && !confirm(&format!(
            "Remove {name}{}?",
            if purge { " for good (no trash)" } else { "" }
        ))
    {
        eprintln!(
            "not removed{}: run mmux herdr rm {name} --yes{}",
            if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                ""
            } else {
                " (no terminal to ask on)"
            },
            if purge { " --purge" } else { "" }
        );
        return Ok(EXIT_FOUND);
    }
    let rec: Option<BundleRec> = st.bundles.get(name).cloned();
    let dir =
        skins::remove(home.root(), &plan, rec.clone(), s.enabled, purge).map_err(|e| anyhow!(e))?;
    if let Some(rec) = &rec {
        st.bundles.remove(name);
        let layouts_of = |to: &str| {
            all.iter()
                .find(|x| x.name == to)
                .map(|x| x.layouts.clone())
                .unwrap_or_default()
        };
        skins::hand_over(home.root(), &mut st, rec, &plan.handed, layouts_of);
        state::save(home.root(), &st).map_err(|e| anyhow!(e))?;
        for (m, to) in &plan.handed {
            if matches!(rec.status, Status::Approved | Status::Grandfathered) {
                println!("mods/{m} now belongs to skin {to} (approved as it was)");
            }
        }
    }
    skins::set_enabled(home.root(), name, true).map_err(|e| anyhow!(e))?;
    let showing = current_layout(home).filter(|l| s.layouts.contains(l));
    if let Some(cur) = &showing {
        fall_back(home)?;
        println!("{cur} was showing: switched to mmux's own UI");
    }
    let gone: BTreeSet<String> = plan
        .remove
        .iter()
        .filter_map(|r| {
            r.strip_prefix("themes/")?
                .strip_suffix(".json")
                .map(str::to_string)
        })
        .collect();
    for d in drop_theme_picks(home, |t| gone.contains(t))? {
        println!("dropped the pick {d} (removed)");
    }
    match dir {
        Some(d) => println!(
            "removed {name}: in {} (mmux herdr restore {name} brings it back; mmux herdr trash --empty deletes it)",
            d.display()
        ),
        None => println!("removed {name} for good"),
    }
    tell_app("herdr skins");
    Ok(0)
}

/// `mmux herdr restore <skin>`.
pub fn restore(home: &Home, name: &str) -> Result<i32> {
    let r = skins::restore(home.root(), name).map_err(|e| anyhow!(e))?;
    println!(
        "restored {name}: {} back{}",
        plural(r.files.len(), "path"),
        if r.enabled {
            ""
        } else {
            " (off, as it was: mmux herdr enable it)"
        }
    );
    for k in &r.keys {
        println!("key section back: {k}");
    }
    for k in &r.keys_kept {
        println!("key section not put back: {k} is there again (yours kept)");
    }
    let (st, all) = all(home)?;
    if let Some(s) = all.iter().find(|s| s.name == name) {
        let status = status(home, &st, s);
        match r.approval {
            Some(_) if status == "changed" => println!(
                "its files changed since they were approved: review with mmux herdr audit {name}, then mmux herdr approve {name}"
            ),
            Some(_) => println!("approval back: {status}"),
            None if st.bundles.contains_key(name) => println!("approval: {status} (the record already there kept)"),
            None => {}
        }
        if let Some(l) = s.layouts.first() {
            println!("show it: mmux herdr use {l}");
        }
    }
    tell_app("herdr skins");
    Ok(0)
}

/// `mmux herdr trash [--empty [--yes]]`.
pub fn trash(home: &Home, empty: bool, yes: bool) -> Result<i32> {
    let items = skins::trash(home.root());
    if !empty {
        if items.is_empty() {
            println!(
                "the trash is empty ({})",
                home.root().join(skins::TRASH).display()
            );
        }
        for t in &items {
            println!(
                "  {:<16} {}  {}  {}",
                t.manifest.skin,
                skins::stamp(t.manifest.at),
                plural(t.manifest.files.len(), "path"),
                t.dir.display()
            );
        }
        if !items.is_empty() {
            println!(
                "restore one: mmux herdr restore <skin>; delete them: mmux herdr trash --empty"
            );
        }
        return Ok(0);
    }
    if items.is_empty() {
        println!("the trash is empty");
        return Ok(0);
    }
    if !yes
        && !confirm(&format!(
            "Delete {} in the trash for good?",
            plural(items.len(), "skin")
        ))
    {
        eprintln!("not emptied: run mmux herdr trash --empty --yes");
        return Ok(EXIT_FOUND);
    }
    let n = skins::empty_trash(home.root()).map_err(|e| anyhow!(e))?;
    println!("deleted {} for good", plural(n, "trashed skin"));
    Ok(0)
}
