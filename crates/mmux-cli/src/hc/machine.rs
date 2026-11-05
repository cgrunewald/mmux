//! `hc machine ls|add|rename|rm`: the hosts of the mmux config
//! (`$MMUX_CONFIG`, else `~/.config/mmux/config.toml`). Edits are textual, so
//! comments and the rest of the file stay as written; every edit is parsed
//! back with the mmux config parser before it is written (atomic rename).

use std::path::Path;

use mmux_core::connector::config::{Config, HostConfig};

/// A name `add`/`rename` accept: `[a-z0-9][a-z0-9_.-]{0,31}`, not `local`.
pub fn valid_new_name(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty() && b.len() <= 32 && n != "local" && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-'))
}

/// A host that is this computer, not a remote machine: named `local` or reached with the `local`
/// connector (the app's own rule for which config hosts get a sidebar line).
pub fn is_this_computer(h: &HostConfig) -> bool { h.name == "local" || h.connect == "local" }

/// Default name for `add <target>`: `user@box.example.com:22` → `box`.
pub fn default_name(target: &str) -> String {
    let host = target.rsplit('@').next().unwrap_or(target);
    let host = host.split([':', '.']).next().unwrap_or(host);
    let mut n: String = host.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' }).collect();
    n.truncate(32);
    n.trim_start_matches(['-', '_']).to_owned()
}

/// If `line` is the header of `[hosts.<name>]` or one of its sub-tables:
/// what follows the name (`""`, `.env`).
fn header_of(line: &str, name: &str) -> Option<String> {
    let l = line.trim();
    let inner = l.strip_prefix('[')?.split_once(']')?.0;
    let rest = inner.trim().strip_prefix("hosts.")?.trim_start();
    [name.to_owned(), format!("\"{name}\""), format!("'{name}'")].iter().find_map(|q| {
        let after = rest.strip_prefix(q.as_str())?.trim();
        (after.is_empty() || after.starts_with('.')).then(|| after.to_owned())
    })
}

fn is_header_of(line: &str, name: &str) -> bool { header_of(line, name).is_some() }

fn is_header(line: &str) -> bool { line.trim_start().starts_with('[') }

fn reparse(text: &str) -> Result<Config, String> { Config::parse(text).map_err(|e| format!("the edited config doesn't parse ({e}); nothing written")) }

fn write(path: &Path, text: &str) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let tmp = path.with_extension(format!("toml.hc{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

fn read(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Append `[hosts.<name>]`.
pub fn add(path: &Path, name: &str, target: &str, connect: Option<&str>) -> Result<HostConfig, String> {
    if !valid_new_name(name) {
        return Err(format!("bad machine name {name:?} (want [a-z0-9][a-z0-9_.-]{{0,31}}, not \"local\")"));
    }
    if target.is_empty() || target.contains(['"', '\\', '\n']) {
        return Err(format!("bad target {target:?}"));
    }
    let text = read(path)?;
    let cfg0 = reparse(&text)?;
    if cfg0.hosts.contains_key(name) {
        return Err(format!("machine {name} already exists"));
    }
    let mut out = text.clone();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&format!("[hosts.{name}]\ntarget = \"{target}\"\n"));
    if let Some(c) = connect {
        if cfg0.connector(c).is_none() {
            return Err(format!("unknown connector {c:?} (ssh, local, or a [connectors.X] in the config)"));
        }
        out.push_str(&format!("connect = \"{c}\"\n"));
    }
    let cfg = reparse(&out)?;
    write(path, &out)?;
    Ok(cfg.host(name))
}

/// `[hosts.<from>]` → `[hosts.<to>]` (sub-tables too). A host without an
/// explicit `target` keeps its old one (the name was the target).
pub fn rename(path: &Path, from: &str, to: &str) -> Result<HostConfig, String> {
    if !valid_new_name(to) {
        return Err(format!("bad machine name {to:?} (want [a-z0-9][a-z0-9_.-]{{0,31}}, not \"local\")"));
    }
    let text = read(path)?;
    let cfg = reparse(&text)?;
    let Some(old) = cfg.hosts.get(from) else { return Err(format!("no machine {from}")) };
    if cfg.hosts.contains_key(to) {
        return Err(format!("machine {to} already exists"));
    }
    let keep_target = !old.table.contains_key("target");
    let mut out = String::with_capacity(text.len() + 32);
    let mut found = false;
    for line in text.split_inclusive('\n') {
        if let Some(sub) = header_of(line, from) {
            out.push_str(&format!("[hosts.{to}{sub}]\n"));
            if !found && sub.is_empty() && keep_target {
                out.push_str(&format!("target = \"{}\"\n", old.target.replace('\\', "\\\\").replace('"', "\\\"")));
            }
            found = true;
        } else {
            out.push_str(line);
        }
    }
    if !found {
        return Err(format!("[hosts.{from}] isn't written as a table header in {}; rename it there by hand", path.display()));
    }
    let cfg = reparse(&out)?;
    if cfg.hosts.contains_key(from) || !cfg.hosts.contains_key(to) {
        return Err(format!("couldn't rename {from} in {} (written another way); nothing written", path.display()));
    }
    write(path, &out)?;
    Ok(cfg.host(to))
}

/// Remove `[hosts.<name>]` and its sub-tables.
pub fn rm(path: &Path, name: &str) -> Result<(), String> {
    let text = read(path)?;
    if !reparse(&text)?.hosts.contains_key(name) {
        return Err(format!("no machine {name}"));
    }
    let mut out = String::with_capacity(text.len());
    let mut skipping = false;
    let mut found = false;
    for line in text.split_inclusive('\n') {
        if is_header(line) {
            skipping = is_header_of(line, name);
            found |= skipping;
        }
        if !skipping {
            out.push_str(line);
        }
    }
    if !found {
        return Err(format!("[hosts.{name}] isn't written as a table header in {}; remove it there by hand", path.display()));
    }
    if reparse(&out)?.hosts.contains_key(name) {
        return Err(format!("couldn't remove {name} from {} (written another way); nothing written", path.display()));
    }
    write(path, &out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_headers() {
        assert!(valid_new_name("vps") && valid_new_name("a.b-c_9") && !valid_new_name("local") && !valid_new_name("Vps") && !valid_new_name("-x"));
        assert_eq!(default_name("me@Box.example.com"), "box");
        assert_eq!(default_name("vps:2222"), "vps");
        assert!(is_header_of("[hosts.vps]", "vps") && is_header_of(" [ hosts.\"vps\" ] # x", "vps") && is_header_of("[hosts.vps.env]", "vps"));
        assert!(!is_header_of("[hosts.vps2]", "vps") && !is_header_of("[connectors.vps]", "vps") && !is_header_of("target = 1", "vps"));
    }

    #[test]
    fn this_computer_is_not_a_machine() {
        let cfg = Config::parse("[hosts.local]\n[hosts.box]\nconnect = \"local\"\n[hosts.vps]\ntarget = \"me@vps\"\n").unwrap();
        let remote: Vec<&str> = cfg.hosts.values().filter(|h| !is_this_computer(h)).map(|h| h.name.as_str()).collect();
        assert_eq!(remote, vec!["vps"]);
    }

    #[test]
    fn add_rename_rm() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c/config.toml");
        add(&p, "vps", "me@vps.example.com", None).unwrap();
        std::fs::write(&p, format!("# mine\n{}[hosts.atlas]\nssh_args = [\"-F\", \"/x\"]\n", std::fs::read_to_string(&p).unwrap())).unwrap();
        assert!(add(&p, "vps", "x", None).unwrap_err().contains("already exists"));
        assert!(add(&p, "b", "x", Some("nope")).unwrap_err().contains("unknown connector"));
        let h = rename(&p, "atlas", "box").unwrap();
        assert_eq!((h.name.as_str(), h.target.as_str()), ("box", "atlas"), "implicit target kept");
        let t = std::fs::read_to_string(&p).unwrap();
        assert!(t.starts_with("# mine\n") && t.contains("[hosts.box]\ntarget = \"atlas\"\nssh_args"), "{t}");
        rm(&p, "vps").unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!(c.hosts.keys().collect::<Vec<_>>(), vec!["box"]);
        assert!(rm(&p, "vps").unwrap_err().contains("no machine"));
    }
}
