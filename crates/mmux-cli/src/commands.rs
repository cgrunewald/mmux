//! f62 (harness/apps/CONTRACTS.md §19.1): `mmux commands [--json] [--source <s>]` — the command
//! registry: every builtin with its typed args, plus the commands apps, plugins and the user
//! registered in the running app.
//!
//! ```text
//! mmux commands                      builtins + (when the app runs) app / plugin / user commands
//! mmux commands --source builtin     builtins only (never asks the app)
//! mmux commands --source app:gh-prs  one source (asks the app over its ctl socket)
//! mmux commands --json               the same as JSON: [CommandSpec, …]
//! ```
//! Exit: 0 ok, 2 usage, 4 a runtime source was asked for and the app isn't reachable.

use mmux_model::registry::{CommandSpec, Registry, Source};
use serde_json::json;

struct Opts {
    json: bool,
    /// None = all sources.
    source: Option<Source>,
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts { json: false, source: None };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => o.json = true,
            "--source" => {
                i += 1;
                let v = args.get(i).ok_or("--source needs a value (builtin | app:<name> | plugin:<id> | user | all)")?;
                o.source = if v == "all" { None } else { Some(v.parse::<Source>()?) };
            }
            s if s.starts_with("--source=") => {
                let v = &s["--source=".len()..];
                o.source = if v == "all" { None } else { Some(v.parse::<Source>()?) };
            }
            "-h" | "--help" => return Err("usage: mmux commands [--json] [--source builtin|app:<name>|plugin:<id>|user|all]".into()),
            other => return Err(format!("unexpected `{other}` (usage: mmux commands [--json] [--source <s>])")),
        }
        i += 1;
    }
    Ok(o)
}

/// The app's runtime commands of `source` (None = all), over the ctl socket.
fn runtime(source: Option<&Source>) -> anyhow::Result<Vec<CommandSpec>> {
    let sock = crate::app::default_socket();
    let args = match source {
        Some(s) => json!({"source": s.to_string()}),
        None => json!({}),
    };
    let v = crate::app::ctl_call(&sock, "commands", args)?;
    let all: Vec<CommandSpec> = serde_json::from_value(v)?;
    Ok(all.into_iter().filter(|c| c.source != Source::Builtin).collect())
}

/// The listing for `o`: builtins (local) + runtime commands (from the app when it runs).
fn collect(o: &Opts) -> Result<(Vec<CommandSpec>, Option<String>), (i32, String)> {
    let mut out = Registry::default().list(Some(&Source::Builtin));
    match &o.source {
        Some(Source::Builtin) => {}
        Some(s) => {
            out.clear();
            let r = runtime(Some(s)).map_err(|e| (4, format!("mmux commands --source {s}: {e}")))?;
            out.extend(r);
        }
        None => match runtime(None) {
            Ok(r) => out.extend(r),
            Err(_) => return Ok((out, Some("the app isn't running: builtin commands only".into()))),
        },
    }
    Ok((out, None))
}

fn arg_text(c: &CommandSpec) -> String {
    c.args
        .iter()
        .map(|a| {
            let t = match a.kind {
                mmux_model::registry::ArgKind::Enum => a.values.join("|"),
                k => serde_json::to_value(k).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default(),
            };
            let body = if a.switch { a.name.clone() } else if a.name.starts_with("--") { format!("{} <{t}>", a.name) } else { format!("<{}: {t}>", a.name) };
            let body = if a.rest { format!("{body}…") } else { body };
            if a.required {
                body
            } else {
                format!("[{body}]")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn render(list: &[CommandSpec]) -> String {
    let mut s = String::new();
    for c in list {
        let title = if c.title.is_empty() { String::new() } else { format!(" — {}", c.title) };
        s.push_str(&format!("{}{title}  [{}]\n", c.name, c.source));
        if !c.usage.is_empty() && c.usage != c.name {
            s.push_str(&format!("    usage: {}\n", c.usage));
        }
        if !c.args.is_empty() {
            s.push_str(&format!("    args: {}\n", arg_text(c)));
        }
        if !c.description.is_empty() {
            s.push_str(&format!("    {}\n", c.description));
        }
    }
    s
}

pub fn run(args: &[String]) -> i32 {
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let (list, note) = match collect(&o) {
        Ok(x) => x,
        Err((code, e)) => {
            eprintln!("{e}");
            return code;
        }
    };
    if let Some(n) = note {
        eprintln!("mmux commands: {n}");
    }
    if o.json {
        println!("{}", serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".into()));
    } else {
        print!("{}", render(&list));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_flags() {
        let o = parse(&w(&["--json", "--source", "app:gh-prs"])).unwrap();
        assert!(o.json);
        assert_eq!(o.source, Some(Source::App("gh-prs".into())));
        assert_eq!(parse(&w(&["--source=all"])).unwrap().source, None);
        assert!(parse(&w(&["--source", "nope:x"])).is_err());
        assert!(parse(&w(&["extra"])).is_err());
    }

    #[test]
    fn builtin_json_lists_every_builtin_with_typed_args() {
        let (list, note) = collect(&Opts { json: true, source: Some(Source::Builtin) }).unwrap();
        assert!(note.is_none());
        let v = serde_json::to_value(&list).unwrap();
        let arr = v.as_array().unwrap();
        assert_eq!(arr.len(), Registry::builtins().len());
        for b in Registry::builtins() {
            let e = arr.iter().find(|e| e["name"] == b.name).unwrap_or_else(|| panic!("{} missing", b.name));
            assert_eq!(e["source"], "builtin");
            assert_eq!(e["args"].as_array().unwrap().len(), b.args.len(), "{}", b.name);
            for a in e["args"].as_array().unwrap() {
                assert!(a["type"].is_string() && a["name"].is_string(), "{}: {a}", b.name);
            }
        }
        let split = arr.iter().find(|e| e["name"] == "split").unwrap();
        assert_eq!(split["args"][0]["type"], "enum");
        assert_eq!(split["args"][1]["name"], "--host");
        // and it reads back (f63/f64 send the same shape)
        let back: Vec<CommandSpec> = serde_json::from_value(v).unwrap();
        assert_eq!(back, list);
    }

    #[test]
    fn text_listing_shows_args() {
        let (list, _) = collect(&Opts { json: false, source: Some(Source::Builtin) }).unwrap();
        let t = render(&list);
        assert!(t.contains("resize  [builtin]"), "{t}");
        assert!(t.contains("args: <target: left|down|up|right|smart|smart-opposite> <amount: int>"), "{t}");
    }
}
