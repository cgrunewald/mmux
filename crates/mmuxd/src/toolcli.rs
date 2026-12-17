//! `mmux tool`: an agent's app tools from inside its pane's shell.
//!
//! ```text
//! mmux tool                          the tools of the agent session in this pane ($MMUX_PANE)
//! mmux tool <name> [<json> | -]      call one: the full name (mmux__<app>__<tool>) or the tool's own
//!     [--pane P | --session ID] [--json]
//!     ─▶ control socket ($MMUXD_SOCKET) agents.tools.list / agents.tools.call {pane|session, name, args}
//!     ─▶ the same path as an MCP tools/call (scoping, rate, routing to the app that gave the tool)
//!     exit 0 ok (prints the result) · 1 the tool failed · 2 usage · 3 denied · 6 no session / no such tool
//! ```
//!
//! Apps give tools to the agent sessions they start (the harness's MCP config reaches them) and to
//! the ones they attach to. An agent someone started by hand has no MCP bridge: it calls the same
//! tools through its shell with this command.

use std::{io::Read, time::Duration};

use mmux_plugin_host::convert::{json_to_mp, mp_to_json};
use mmux_proto::{
    error::{ErrorCode, ProtoError, RpcError},
    frame::FrameKind,
    Envelope, Frame, Request,
};
use serde_json::{json, Value as Json};

use crate::{buscli::exit_code, open::cli_socket, testclient::TestClient};

pub const USAGE: &str = "\
usage: mmux tool                              list the app tools of the agent in this pane
       mmux tool <name> [<json> | -]          call one (name: mmux__<app>__<tool> or just <tool>)
         [--pane P | --session ID] [--json]   another pane / session; --json prints the raw reply
exit: 0 ok · 1 the tool failed · 2 usage · 3 denied · 6 no agent session here / no such tool";

/// Longest wait for a tool's answer (the daemon bounds each call by the tool's own timeout, ≤ 600 s).
const WAIT: Duration = Duration::from_secs(620);

#[derive(Debug, Default, PartialEq)]
struct Args {
    name: Option<String>,
    data: Option<String>,
    pane: Option<String>,
    session: Option<String>,
    json: bool,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut pos = Vec::new();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        let mut val = |f: &str| it.next().cloned().ok_or_else(|| format!("{f} needs a value"));
        match x.as_str() {
            "--pane" => a.pane = Some(val("--pane")?),
            "--session" => a.session = Some(val("--session")?),
            "--json" => a.json = true,
            "-h" | "--help" => return Err(String::new()),
            "-" => pos.push(x.clone()),
            f if f.starts_with("--") => return Err(format!("unknown flag {f}")),
            _ => pos.push(x.clone()),
        }
    }
    if pos.len() > 2 {
        return Err("expected [<name> [<json> | -]] (quote the JSON)".into());
    }
    a.data = if pos.len() == 2 { pos.pop() } else { None };
    a.name = pos.pop();
    Ok(a)
}

/// `mmux tool …` (args after `tool`): exit code.
pub fn run(args: &[String]) -> i32 {
    let a = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("mmux tool: {e}");
            }
            eprintln!("{USAGE}");
            return 2;
        }
    };
    let mut p = json!({});
    match (&a.session, a.pane.clone().or_else(|| std::env::var("MMUX_PANE").ok().filter(|v| !v.is_empty()))) {
        (Some(s), _) => p["session"] = json!(s),
        (None, Some(pane)) => p["pane"] = json!(pane),
        (None, None) => {
            eprintln!("mmux tool: not inside an mmux pane ($MMUX_PANE is not set); give --pane or --session");
            return 2;
        }
    }
    let method = match &a.name {
        None => "agents.tools.list",
        Some(n) => {
            p["name"] = json!(n);
            let text = match a.data.as_deref() {
                None => None,
                Some("-") => {
                    let mut s = String::new();
                    if let Err(e) = std::io::stdin().read_to_string(&mut s) {
                        eprintln!("mmux tool: stdin: {e}");
                        return 2;
                    }
                    Some(s)
                }
                Some(s) => Some(s.to_owned()),
            };
            match text.map(|t| serde_json::from_str::<Json>(&t)) {
                None => {}
                Some(Ok(v @ Json::Object(_))) => p["args"] = v,
                Some(Ok(_)) => {
                    eprintln!("mmux tool: the arguments must be a JSON object, e.g. '{{\"text\": \"…\"}}'");
                    return 2;
                }
                Some(Err(e)) => {
                    eprintln!("mmux tool: the arguments are not JSON: {e}");
                    return 2;
                }
            }
            "agents.tools.call"
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mmux tool: {e}");
            return 1;
        }
    };
    let r = rt.block_on(async {
        let sock = cli_socket();
        let mut c = TestClient::connect(&sock).await.map_err(|e| RpcError::new(ErrorCode::Internal, format!("{}: {e}", sock.display())))?;
        c.hello().await.map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        call(&mut c, method, &p).await
    });
    let v = match r {
        Ok(v) => v,
        Err(e) => {
            eprintln!("mmux tool: {}", e.message);
            return exit_code(&e);
        }
    };
    if a.json {
        println!("{v}");
        return if v.get("ok") == Some(&Json::Bool(false)) { 1 } else { 0 };
    }
    if a.name.is_none() {
        let tools = v["tools"].as_array().cloned().unwrap_or_default();
        if tools.is_empty() {
            println!("no app tools in agent session {} (an app gives tools to the sessions it starts or attaches to)", v["session"].as_str().unwrap_or("?"));
        }
        for t in tools {
            let short = t["name"].as_str().unwrap_or_default().rsplit("__").next().unwrap_or_default().to_owned();
            println!("{short}\t{}\n\t{}\n\targs: {}", t["name"].as_str().unwrap_or_default(), t["description"].as_str().unwrap_or_default(), t["inputSchema"]);
        }
        return 0;
    }
    if v["ok"] == Json::Bool(true) {
        match &v["result"] {
            Json::String(s) => println!("{s}"),
            Json::Null => {}
            r => println!("{r}"),
        }
        0
    } else {
        eprintln!("mmux tool: {}", v["error"].as_str().unwrap_or("the tool failed"));
        1
    }
}

/// One control-socket call, waiting up to [`WAIT`] (TestClient::call_raw gives up after 20 s).
async fn call(c: &mut TestClient, method: &str, p: &Json) -> Result<Json, RpcError> {
    const ID: u64 = 1 << 32;
    let internal = |e: ProtoError| RpcError::new(ErrorCode::Internal, e.to_string());
    let req = Request { id: ID, method: method.into(), params: json_to_mp(p) };
    c.send(Frame::ctrl(&Envelope::Request(req)).map_err(internal)?).await.map_err(internal)?;
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let f = match tokio::time::timeout_at(deadline, c.recv()).await {
            Ok(f) => f.map_err(internal)?,
            Err(_) => return Err(RpcError::new(ErrorCode::Timeout, "no answer from mmuxd")),
        };
        if f.kind != FrameKind::Ctrl {
            continue;
        }
        if let Ok(Envelope::Response(r)) = f.envelope() {
            if r.id == ID {
                return r.result.map(|v| mp_to_json(&v));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Result<Args, String> { parse(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>()) }

    #[test]
    fn parses_list_call_and_flags() {
        assert_eq!(a(&[]).unwrap(), Args::default());
        let c = a(&["project_journal", r#"{"text":"hi"}"#, "--json"]).unwrap();
        assert_eq!((c.name.as_deref(), c.data.as_deref(), c.json), (Some("project_journal"), Some(r#"{"text":"hi"}"#), true));
        assert_eq!(a(&["--pane", "p-3", "x", "-"]).unwrap().pane.as_deref(), Some("p-3"));
        assert!(a(&["x", "{}", "extra"]).is_err());
        assert!(a(&["--bogus"]).is_err());
    }
}
