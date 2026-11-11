//! `mmux blobs` (docs/apps.md §16): an app's content-addressed blobs, from the shell. Every verb
//! talks to this machine's mmuxd (control socket `blobs.*`), which finds and fetches blobs held by
//! other machines itself; `--app` scopes every call to one app (it must hold the `blobs` grant).
//!
//! ```text
//! mmux blobs ls    --app A [--label L] [--json]       this machine: id, size, type, pins, cached
//! mmux blobs put   --app A FILE|- [--type T] [--name N] [--pin LABEL]   → sha256-…
//! mmux blobs get   --app A ID [-o FILE] [--from NODE]  bytes to stdout / FILE (fetched if needed)
//! mmux blobs stat  --app A ID [--json]
//! mmux blobs where --app A ID [--json]                which machines hold it
//! mmux blobs pin   --app A ID [LABEL]                 keep it here (fetched first if needed)
//! mmux blobs unpin --app A ID [LABEL]                 every label when none is given
//! mmux blobs gc    [--json]                           collect unpinned blobs past their ttl now
//!   blobs.put.begin → blobs.put.chunk{bytes} × n → blobs.put.end      (≤ 192 KiB per chunk)
//!   blobs.read{offset, len} pages                                     (never the whole blob in memory)
//! ```

use std::{
    io::{IsTerminal, Read, Write},
    time::Duration,
};

use mmux_core::conn::{ConnError, HostConn};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::reason_of,
    value::Value,
};
use serde_json::{json, Value as Json};

pub const USAGE: &str = "\
usage: mmux blobs ls    --app APP [--label L] [--json]
       mmux blobs put   --app APP FILE|- [--type MIME] [--name NAME] [--pin LABEL]
       mmux blobs get   --app APP ID [-o FILE] [--from NODE]
       mmux blobs stat  --app APP ID [--json]
       mmux blobs where --app APP ID [--json]
       mmux blobs pin   --app APP ID [LABEL]
       mmux blobs unpin --app APP ID [LABEL]
       mmux blobs gc    [--json]

  An app's content-addressed blobs (ID = sha256-<hex>). Calls go to this machine's mmuxd, which
  fetches a blob another machine holds (hash verified, then cached here). Unpinned blobs are
  collected after the app's [blobs] ttl; pinned ones stay.
  exit: 0 ok · 1 error · 2 usage · 3 denied · 4 unreachable · 6 not found · 8 hash mismatch

  docs/apps.md §16";

const NOUN: &str = "blobs";
const CHUNK: usize = mmux_proto::fleet::CHUNK;
const CALL: Duration = Duration::from_secs(60);
/// A read may fetch the whole blob from another machine first.
const READ: Duration = Duration::from_secs(900);

#[derive(Debug, Default)]
struct Args {
    app: Option<String>,
    label: Option<String>,
    type_: Option<String>,
    name: Option<String>,
    pin: Option<String>,
    out: Option<String>,
    from: Option<String>,
    json: bool,
    pos: Vec<String>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        let mut val = |k: &str| it.next().cloned().ok_or_else(|| format!("{k} needs a value"));
        match x.as_str() {
            "--app" => a.app = Some(val(x)?),
            "--label" => a.label = Some(val(x)?),
            "--type" => a.type_ = Some(val(x)?),
            "--name" => a.name = Some(val(x)?),
            "--pin" => a.pin = Some(val(x)?),
            "-o" | "--out" => a.out = Some(val(x)?),
            "--from" => a.from = Some(val(x)?),
            "--json" => a.json = true,
            "-h" | "--help" => return Err(String::new()),
            s if s.starts_with("--") => return Err(format!("unknown flag {s}")),
            s => a.pos.push(s.to_owned()),
        }
    }
    Ok(a)
}

pub fn run(args: &[String]) -> i32 {
    let a = match parse(args) {
        Ok(a) => a,
        Err(e) if e.is_empty() => {
            println!("{USAGE}");
            return 0;
        }
        Err(e) => return usage(&e),
    };
    let verb = a.pos.first().cloned().unwrap_or_default();
    let n = a.pos.len();
    let ok_shape = match verb.as_str() {
        "ls" | "gc" => n == 1,
        "put" | "get" | "stat" | "where" => n == 2,
        "pin" | "unpin" => n == 2 || n == 3,
        "help" => {
            println!("{USAGE}");
            return 0;
        }
        "" => return usage(""),
        v => return usage(&format!("unknown verb {v:?}")),
    };
    if !ok_shape {
        return usage(&format!("wrong arguments for blobs {verb}"));
    }
    if verb != "gc" && a.app.is_none() {
        return usage(&format!("blobs {verb} needs --app APP"));
    }
    match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(rt) => rt.block_on(main(verb, a)),
        Err(e) => {
            eprintln!("mmux blobs: runtime: {e}");
            1
        }
    }
}

fn usage(m: &str) -> i32 {
    if !m.is_empty() {
        eprintln!("mmux {NOUN}: {m}");
    }
    eprintln!("{USAGE}");
    2
}

/// Exit code for a daemon error (docs/apps.md §9).
fn code_of(e: &RpcError) -> i32 {
    if let Some(r) = reason_of(e) {
        let c = crate::apps::ctx::reason_exit(r);
        if c != 1 {
            return c;
        }
    }
    match e.code {
        ErrorCode::PermissionDenied => 3,
        ErrorCode::RelayDown => 4,
        ErrorCode::Timeout => 5,
        ErrorCode::NotFound => 6,
        ErrorCode::InvalidParams => 2,
        _ => 1,
    }
}

fn fail(e: &RpcError) -> i32 {
    match reason_of(e) {
        Some(r) if !e.message.contains(r) => eprintln!("mmux {NOUN}: {} ({r})", e.message),
        _ => eprintln!("mmux {NOUN}: {}", e.message),
    }
    code_of(e)
}

async fn call(hc: &HostConn, method: &str, params: Value, wait: Duration) -> Result<Value, RpcError> {
    match tokio::time::timeout(wait, hc.call_raw(method, params)).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(ConnError::Rpc(e) | ConnError::Incompatible(e))) => Err(e),
        Ok(Err(e)) => Err(RpcError::new(ErrorCode::RelayDown, format!("{method}: {e}"))),
        Err(_) => Err(RpcError::new(ErrorCode::Timeout, format!("{method}: no reply within {} s", wait.as_secs()))),
    }
}

fn mp(j: &Json) -> Value { mmux_fleetctl::link::json_to_value(j).unwrap_or(Value::Nil) }

fn js(v: &Value) -> Json { mmux_fleetctl::link::value_to_json(v) }

fn bin_of(v: &Value) -> Vec<u8> {
    let Value::Map(m) = v else { return Vec::new() };
    m.iter().find(|(k, _)| k.as_str() == Some("bytes")).and_then(|(_, v)| match v {
        Value::Binary(b) => Some(b.clone()),
        _ => None,
    })
    .unwrap_or_default()
}

/// `12 B`, `4.2 KB`, `600 KB`, `1.5 MB`.
pub fn human(n: u64) -> String {
    let f = n as f64;
    match n {
        0..1_000 => format!("{n} B"),
        1_000..1_000_000 => format!("{:.1} KB", f / 1e3).replace(".0 ", " "),
        1_000_000..1_000_000_000 => format!("{:.1} MB", f / 1e6).replace(".0 ", " "),
        _ => format!("{:.2} GB", f / 1e9),
    }
}

/// A type from the file name (the CLI's guess; `--type` wins).
pub fn type_for(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("pdf") => "application/pdf",
        Some("json") => "application/json",
        Some("txt" | "log" | "md") => "text/plain; charset=utf-8",
        Some("html" | "htm") => "text/html; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn main(verb: String, a: Args) -> i32 {
    let hc = match crate::logs::local_daemon().await {
        Ok(h) => h,
        Err(e) => {
            eprintln!("mmux {NOUN}: {e}");
            return 4;
        }
    };
    let app = a.app.clone().unwrap_or_default();
    let id = a.pos.get(1).cloned().unwrap_or_default();
    let r = match verb.as_str() {
        "ls" => ls(&hc, &app, &a).await,
        "put" => put(&hc, &app, &a).await,
        "get" => get(&hc, &app, &id, &a).await,
        "stat" => stat(&hc, &app, &id, &a).await,
        "where" => where_(&hc, &app, &id, &a).await,
        "pin" | "unpin" => {
            let mut p = json!({"app": app, "id": id});
            if let Some(l) = a.pos.get(2) {
                p["label"] = json!(l);
            }
            call(&hc, &format!("blobs.{verb}"), mp(&p), READ).await.map(|v| {
                let r = js(&v);
                let labels: Vec<&str> = r["labels"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
                println!("{id}  {}", if labels.is_empty() { "unpinned (kept until the app's ttl after now)".to_owned() } else { format!("pinned: {}", labels.join(", ")) });
                0
            })
        }
        "gc" => call(&hc, "blobs.gc", Value::Map(Vec::new()), CALL).await.map(|v| {
            let r = js(&v);
            if a.json {
                println!("{r}");
            } else {
                println!("gc: {} refs dropped, {} files deleted ({}), {} stale temp files", r["refs"], r["files"], human(r["bytes"].as_u64().unwrap_or(0)), r["tmp"]);
            }
            0
        }),
        _ => Ok(usage("")),
    };
    hc.close();
    r.unwrap_or_else(|e| fail(&e))
}

async fn ls(hc: &HostConn, app: &str, a: &Args) -> Result<i32, RpcError> {
    let mut p = json!({"app": app, "limit": 1000});
    if let Some(l) = &a.label {
        p["label"] = json!(l);
    }
    let r = js(&call(hc, "blobs.ls", mp(&p), CALL).await?);
    if a.json {
        println!("{r}");
        return Ok(0);
    }
    let blobs = r["blobs"].as_array().cloned().unwrap_or_default();
    println!("{:<71}  {:>9}  {:<24}  PINS", "ID", "SIZE", "TYPE");
    for b in &blobs {
        let labels: Vec<&str> = b["labels"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
        let pins = if labels.is_empty() { "-".to_owned() } else { labels.join(",") };
        let cached = if b["cached"].as_bool() == Some(true) { format!("  (cached from {})", b["origin"].as_str().unwrap_or("?")) } else { String::new() };
        println!("{:<71}  {:>9}  {:<24}  {pins}{cached}", b["id"].as_str().unwrap_or(""), human(b["size"].as_u64().unwrap_or(0)), b["type"].as_str().unwrap_or(""));
    }
    let ttl = mmux_fleet::manifest::ttl_words(r["ttl_ms"].as_u64().unwrap_or(0));
    println!("{} blobs · {} of {} quota on this machine · unpinned kept {ttl}", blobs.len(), human(r["used"].as_u64().unwrap_or(0)), human(r["quota"].as_u64().unwrap_or(0)));
    Ok(0)
}

async fn put(hc: &HostConn, app: &str, a: &Args) -> Result<i32, RpcError> {
    let src = a.pos[1].clone();
    let mut input: Box<dyn Read> = if src == "-" {
        Box::new(std::io::stdin())
    } else {
        Box::new(std::fs::File::open(&src).map_err(|e| RpcError::new(ErrorCode::InvalidParams, format!("{src}: {e}")))?)
    };
    let name = a.name.clone().or_else(|| (src != "-").then(|| std::path::Path::new(&src).file_name().map(|n| n.to_string_lossy().into_owned())).flatten());
    let type_ = a.type_.clone().unwrap_or_else(|| type_for(name.as_deref().unwrap_or("")).to_owned());
    let begin = js(&call(hc, "blobs.put.begin", mp(&json!({"app": app, "type": type_, "name": name})), CALL).await?);
    let upload = begin["upload"].as_str().unwrap_or_default().to_owned();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let mut n = 0;
        while n < buf.len() {
            match input.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(RpcError::new(ErrorCode::Internal, format!("{src}: {e}"))),
            }
        }
        if n == 0 {
            break;
        }
        let p = Value::Map(vec![(Value::from("upload"), Value::from(upload.as_str())), (Value::from("bytes"), Value::Binary(buf[..n].to_vec()))]);
        call(hc, "blobs.put.chunk", p, CALL).await?;
        if n < buf.len() {
            break;
        }
    }
    let r = js(&call(hc, "blobs.put.end", mp(&json!({"upload": upload})), CALL).await?);
    let id = r["id"].as_str().unwrap_or_default().to_owned();
    if let Some(l) = &a.pin {
        call(hc, "blobs.pin", mp(&json!({"app": app, "id": id, "label": l})), CALL).await?;
    }
    if a.json {
        println!("{r}");
    } else {
        println!("{id}");
        eprintln!("{} · {}{}", human(r["size"].as_u64().unwrap_or(0)), r["type"].as_str().unwrap_or(""), a.pin.as_ref().map(|l| format!(" · pinned {l}")).unwrap_or_default());
    }
    Ok(0)
}

async fn get(hc: &HostConn, app: &str, id: &str, a: &Args) -> Result<i32, RpcError> {
    let mut out: Box<dyn Write> = match &a.out {
        Some(p) if p != "-" => Box::new(std::fs::File::create(p).map_err(|e| RpcError::new(ErrorCode::InvalidParams, format!("{p}: {e}")))?),
        _ => {
            if std::io::stdout().is_terminal() {
                return Err(RpcError::new(ErrorCode::InvalidParams, "the blob would go to a terminal: use -o FILE (or a pipe)"));
            }
            Box::new(std::io::stdout().lock())
        }
    };
    let mut off: u64 = 0;
    loop {
        let mut p = json!({"app": app, "id": id, "offset": off, "len": CHUNK});
        if let Some(f) = &a.from {
            p["from"] = json!(f);
        }
        let v = call(hc, "blobs.read", mp(&p), READ).await?;
        let size = js(&v)["size"].as_u64().unwrap_or(0);
        let b = bin_of(&v);
        out.write_all(&b).map_err(|e| RpcError::new(ErrorCode::Internal, format!("write: {e}")))?;
        off += b.len() as u64;
        if b.is_empty() || off >= size {
            break;
        }
    }
    out.flush().map_err(|e| RpcError::new(ErrorCode::Internal, format!("write: {e}")))?;
    if let Some(p) = a.out.as_ref().filter(|p| *p != "-") {
        eprintln!("{id} → {p} ({})", human(off));
    }
    Ok(0)
}

async fn stat(hc: &HostConn, app: &str, id: &str, a: &Args) -> Result<i32, RpcError> {
    let r = js(&call(hc, "blobs.stat", mp(&json!({"app": app, "id": id})), CALL).await?);
    if a.json {
        println!("{r}");
        return Ok(0);
    }
    let labels: Vec<&str> = r["labels"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
    println!("{}", r["id"].as_str().unwrap_or(id));
    println!("  size    {} ({} bytes)", human(r["size"].as_u64().unwrap_or(0)), r["size"]);
    println!("  type    {}", r["type"].as_str().unwrap_or(""));
    if let Some(n) = r["name"].as_str() {
        println!("  name    {n}");
    }
    match r["local"].as_bool() {
        Some(true) => println!("  here    yes{}", if r["cached"].as_bool() == Some(true) { format!(" (cached from {})", r["origin"].as_str().unwrap_or("?")) } else { String::new() }),
        _ => println!("  here    no (held by {})", r["holder"].as_str().unwrap_or("?")),
    }
    if !labels.is_empty() {
        println!("  pinned  {}", labels.join(", "));
    }
    Ok(0)
}

async fn where_(hc: &HostConn, app: &str, id: &str, a: &Args) -> Result<i32, RpcError> {
    let r = js(&call(hc, "blobs.where", mp(&json!({"app": app, "id": id})), CALL).await?);
    if a.json {
        println!("{r}");
        return Ok(0);
    }
    let holders = r["holders"].as_array().cloned().unwrap_or_default();
    for h in &holders {
        let mut tags = Vec::new();
        if h["pinned"].as_bool() == Some(true) {
            tags.push("pinned");
        }
        if h["cached"].as_bool() == Some(true) {
            tags.push("cached");
        }
        println!("{:<20}  {:>9}  {}", h["node"].as_str().unwrap_or(""), human(h["size"].as_u64().unwrap_or(0)), tags.join(", "));
    }
    for u in r["unreachable"].as_array().into_iter().flatten() {
        println!("{:<20}  unreachable: {}", u["node"].as_str().unwrap_or(""), u["error"].as_str().unwrap_or(""));
    }
    if holders.is_empty() {
        eprintln!("mmux {NOUN}: no machine holds {id} for {app}");
        return Ok(6);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_types() {
        assert_eq!(human(12), "12 B");
        assert_eq!(human(4_200), "4.2 KB");
        assert_eq!(human(600_000), "600 KB");
        assert_eq!(human(1_500_000), "1.5 MB");
        assert_eq!(type_for("shot.PNG"), "image/png");
        assert_eq!(type_for("clip.mp4"), "video/mp4");
        assert_eq!(type_for("noext"), "application/octet-stream");
    }

    #[test]
    fn args() {
        let a = parse(&["put".into(), "--app".into(), "shots".into(), "x.png".into(), "--pin".into(), "keep".into()]).unwrap();
        assert_eq!((a.app.as_deref(), a.pin.as_deref(), a.pos.as_slice()), (Some("shots"), Some("keep"), ["put".to_owned(), "x.png".to_owned()].as_slice()));
        assert!(parse(&["--bogus".into()]).is_err());
        assert_eq!(run(&["get".into()]), 2, "get needs an id and --app");
        assert_eq!(run(&["frob".into()]), 2);
    }
}
