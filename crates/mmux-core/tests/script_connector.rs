//! Script connector protocol (§7) against tests/fixtures/fake-connector:
//! fd 3 host JSON, fd 4 prompts/progress, fd 5 answers, exit-code classes.

use std::{path::PathBuf, sync::Arc};

use bytes::Bytes;
use mmux_core::connector::{
    classify, config::Config, script::ScriptConnector, ui::ScriptedUi, Class, Connector, Need, Ui,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn fixture() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-connector") }

fn connector(name: &str) -> ScriptConnector { connector_with(name, "") }

fn connector_with(name: &str, extra: &str) -> ScriptConnector {
    let cfg = Config::parse(&format!(
        r#"
[hosts.vault-box]
connect = "{name}"
target = "vault-17.internal"
region = "eu-1"
{extra}
[connectors.{name}]
kind = "script"
path = "{}"
"#,
        fixture().display()
    ))
    .unwrap();
    let host = cfg.host("vault-box");
    ScriptConnector {
        name: name.into(),
        path: fixture(),
        host,
        rules: classify::parse_rules::<&str>(&[]).unwrap(),
        session_ttl: None,
        last_ui: Default::default(),
    }
}

fn ui(otp: &str) -> (Arc<ScriptedUi>, Ui) {
    let s = Arc::new(ScriptedUi::new([("otp".to_owned(), otp.to_owned())]));
    (s.clone(), s)
}

#[tokio::test]
async fn prepare_reports_steps_urls_notes() {
    let c = connector("vault-prep");
    let (s, u) = ui("482913");
    c.prepare(&u, Need::Cached).await.unwrap();
    let ev = s.events();
    for want in [
        "step Checking VPN Running",
        "step Checking VPN Ok",
        "open_url https://login.corp/device?code=WXYZ",
        "notify Cert valid until 18:40",
        "log prepared vault-box",
    ] {
        assert!(ev.iter().any(|e| e == want), "missing {want:?} in {ev:?}");
    }
    // shared/cached: a second prepare does not run the script again
    let n = ev.len();
    c.prepare(&u, Need::Cached).await.unwrap();
    assert_eq!(s.events().len(), n);
}

#[tokio::test]
async fn exec_gets_host_json_prompt_answer_and_cmd() {
    let c = connector("vault-exec");
    let (s, u) = ui("482913");
    let out = c.exec_ui(&["sh", "-c", "printf '%s' \"$0\"", "it's here"], None, &u).await.unwrap();
    assert_eq!(out.status, 0, "stderr: {}", out.stderr);
    let text = out.stdout_str();
    let host_line = text.lines().find(|l| l.starts_with("host=")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&host_line[5..]).unwrap();
    assert_eq!(json["target"], "vault-17.internal");
    assert_eq!(json["region"], "eu-1");
    assert_eq!(json["name"], "vault-box");
    assert!(text.ends_with("it's here"), "{text}");
    assert!(s.events().iter().any(|e| e == "prompt otp secret=true Okta verification code"), "{:?}", s.events());

    // stdin passthrough
    let out = c.exec_ui(&["cat"], Some(Bytes::from_static(b"via stdin")), &u).await.unwrap();
    assert!(out.stdout_str().ends_with("via stdin"));
}

#[tokio::test]
async fn stream_after_prompt() {
    let c = connector("vault-stream");
    let (s, u) = ui("482913");
    let st = c.open_stream(&u).await.unwrap();
    let (r, mut w) = tokio::io::split(st.io);
    w.write_all(b"hello bridge\n").await.unwrap();
    let mut lines = BufReader::new(r).lines();
    assert_eq!(lines.next_line().await.unwrap().unwrap(), "hello bridge");
    assert!(s.events().iter().any(|e| e == "step Connected Ok"), "{:?}", s.events());
}

#[tokio::test]
async fn exit_codes_classify() {
    let c = connector("vault-codes");
    let (_s, u) = ui("482913");
    // wrong OTP -> script exits 77 -> Reauth
    let (_s2, bad) = ui("000000");
    let out = c.exec_ui(&["true"], None, &bad).await.unwrap();
    assert_eq!(out.status, 77);
    assert!(out.stderr.contains("token expired"), "{}", out.stderr);
    let f = out.check("exec").unwrap_err();
    assert_eq!(c.classify(&f), Class::Reauth);

    // stream that dies during setup: failure carries exit + stderr
    let st = c.open_stream(&bad).await.unwrap();
    let (io, mut diag) = st.split();
    drop(io);
    let f = diag.failure("handshake", "EOF").await;
    assert_eq!(f.exit, Some(77));
    assert!(f.stderr.contains("token expired"));
    assert_eq!(c.classify(&f), Class::Reauth);

    for (code, class) in [("75", Class::Retry), ("77", Class::Reauth), ("1", Class::Fatal)] {
        let c = connector_with("vault-codes", &format!("fake_exit = \"{code}\""));
        let out = c.exec_ui(&["true"], None, &u).await.unwrap();
        assert!(out.stderr.contains("forced exit"));
        assert_eq!(c.classify(&out.check("exec").unwrap_err()), class, "exit {code}");
    }
}

#[tokio::test]
async fn cancelled_prompt_is_fatal() {
    let c = connector("vault-cancel");
    let s: Ui = Arc::new(ScriptedUi::default()); // no answers -> cancelled
    let out = c.exec_ui(&["true"], None, &s).await.unwrap();
    assert_eq!(out.status, 1);
    assert!(out.stderr.contains("cancelled"));
    assert_eq!(c.classify(&out.check("exec").unwrap_err()), Class::Fatal);
}
