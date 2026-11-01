//! Docker e2e client for H2 (scripts in e2e/quic/): mmux-core's HostConn
//! over the `quic` connector against a real `mmuxd serve --quic`.
//!
//! ```text
//! quic_e2e_client id   --dir D                         print this client's cert fingerprint
//! quic_e2e_client run  --dir D --addr A --fingerprint F --lines N [--sleep S]
//! ```
//! `run` spawns a pane printing `line-1..line-N` (one per S seconds), prints
//! `progress line-K` as output arrives and, at the end, one `RESULT {json}`
//! line: every line exactly once? DATA seq contiguous? connects, Reconnecting /
//! Reconnected / Reset events. Exit 0 = connected and streamed; 3 = connect
//! failed (the error is printed, e.g. a fingerprint mismatch).

use std::{sync::Arc, time::Duration};

use mmux_core::{
    conn::{ConnectOpts, HostConn, PaneOutput},
    connector::{quic::QuicConnector, ui::NullUi, Ui},
};
use mmux_proto::{
    methods::{m, PaneSpawnParams, SessionCreateParams},
    model::{PaneKind, Size},
};
use mmux_quic::Identity;

fn arg(args: &[String], k: &str) -> Option<String> { args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned() }

fn now() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    format!("{}.{:03}", t.as_secs(), t.subsec_millis())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(arg(&args, "--dir").unwrap_or_else(|| "/tmp/mmux-quic-client".into()));
    match args.get(1).map(String::as_str) {
        Some("id") => println!("{}", Identity::load_or_create(&dir, "client").unwrap().fingerprint()),
        Some("run") => std::process::exit(run(&args, dir).await),
        _ => {
            eprintln!("usage: quic_e2e_client id|run --dir D [--addr A --fingerprint F --lines N --sleep S]");
            std::process::exit(2)
        }
    }
}

async fn run(args: &[String], dir: std::path::PathBuf) -> i32 {
    let addr = arg(args, "--addr").expect("--addr");
    let pin = arg(args, "--fingerprint").expect("--fingerprint").parse().expect("fingerprint");
    let n: u32 = arg(args, "--lines").map(|s| s.parse().unwrap()).unwrap_or(500);
    let sleep = arg(args, "--sleep").unwrap_or_else(|| "0.02".into());
    let mut k = QuicConnector::new("e2e", &addr, pin);
    k.identity_dir = Some(dir);
    let ui: Ui = Arc::new(NullUi);
    let opts = ConnectOpts { client_name: "quic-e2e".into(), bootstrap: None, reconnect_deadline: Some(Duration::from_secs(180)), ..Default::default() };
    let hc = match HostConn::connect("atlas", Arc::new(k), ui, opts).await {
        Ok(h) => h,
        Err(f) => {
            println!("CONNECT-FAILED {f}");
            return 3;
        }
    };
    println!("{} connected", now());
    let s = hc.call::<m::SessionCreate>(&SessionCreateParams { name: format!("quic-e2e-{}", std::process::id()), worktree: None, cwd: None }).await.unwrap();
    let script = format!("i=0; while [ $i -lt {n} ]; do i=$((i+1)); echo line-$i; sleep {sleep}; done; echo END; sleep 1");
    let (_p, mut ap) = hc
        .spawn(&PaneSpawnParams {
            session: s.id,
            kind: PaneKind::Command,
            argv: Some(vec!["sh".into(), "-c".into(), script]),
            cwd: None,
            env: None,
            size: Size { cols: 80, rows: 24 },
            private: false,
        })
        .await
        .unwrap();
    let (mut out, mut next, mut events, mut gaps) = (Vec::<u8>::new(), None::<u64>, Vec::<String>::new(), 0u32);
    let mut last_progress = 0usize;
    loop {
        let o = match tokio::time::timeout(Duration::from_secs(120), ap.recv()).await {
            Ok(Some(o)) => o,
            Ok(None) => break,
            Err(_) => {
                events.push("TIMEOUT".into());
                break;
            }
        };
        match o {
            PaneOutput::Data { seq, bytes } => {
                if next.is_some_and(|n| n != seq) {
                    gaps += 1;
                }
                next = Some(seq + bytes.len() as u64);
                out.extend_from_slice(&bytes);
                let text = String::from_utf8_lossy(&out);
                let lines = text.matches('\n').count();
                if lines / 50 != last_progress / 50 {
                    let last = text.lines().rev().find(|l| l.starts_with("line-")).unwrap_or("").trim_end_matches('\r').to_owned();
                    println!("{} progress {last}", now());
                }
                last_progress = lines;
                if text.contains("END") {
                    break;
                }
            }
            PaneOutput::Closed(_) => break,
            other => {
                let e = match &other {
                    PaneOutput::Reset(s) => format!("Reset(seq={})", s.seq),
                    o => format!("{o:?}"),
                };
                println!("{} event {e}", now());
                events.push(e);
            }
        }
    }
    let text = String::from_utf8_lossy(&out);
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).filter(|l| l.starts_with("line-")).collect();
    let want: Vec<String> = (1..=n).map(|i| format!("line-{i}")).collect();
    let exact = lines.len() == want.len() && lines.iter().zip(&want).all(|(a, b)| a == b);
    let st = hc.stats();
    println!(
        "RESULT {{\"lines\":{},\"want\":{n},\"exactly_once_in_order\":{exact},\"seq_gaps\":{gaps},\"connects\":{},\"retries\":{},\"events\":{:?}}}",
        lines.len(),
        st.connects,
        st.retries,
        events
    );
    hc.close();
    0
}
