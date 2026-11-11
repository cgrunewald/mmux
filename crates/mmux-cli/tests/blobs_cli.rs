//! `mmux blobs` against a fake fleet (docs/apps.md §16): put on atlas, get on omarchy (the
//! daemon fetches it from atlas), where / ls / stat / pin / unpin / gc, and the exit codes.
//!
//! cargo nextest run -p mmux-cli --test blobs_cli

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

use mmux_fakefleet::{FakeFleet, FleetSpec, MachineSpec};
use serde_json::Value;

const APP_TOML: &str = r#"name = "shots"
version = "0.1.0"

[roles.cam]
place = { every = true, where = ["label:cam"] }
service = { exec = ["sh", "idle.sh"] }
grants = ["blobs"]

[blobs]
quota_mb = 4
ttl = "2h"
"#;

fn tmp(prefix: &str) -> tempfile::TempDir { tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").unwrap() }

/// `mmux blobs <args>` against `sock` with a throwaway HOME: (exit, stdout bytes, stderr).
fn mmux(home: &Path, sock: &Path, args: &[&str]) -> (i32, Vec<u8>, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_mmux"));
    c.arg("blobs").args(args).current_dir(home).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, sub) in [("HOME", "home"), ("XDG_CONFIG_HOME", "cfg"), ("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state"), ("XDG_RUNTIME_DIR", "run")] {
        let p = home.join(sub);
        std::fs::create_dir_all(&p).unwrap();
        c.env(k, p);
    }
    c.env("MMUX_SOCKET", sock).env("MMUX_BOOTSTRAP", "never").env("MMUX_CTL", home.join("no-app.sock")).env_remove("MMUXD_SOCKET");
    let o = c.output().unwrap();
    let r = (o.status.code().unwrap_or(-1), o.stdout, String::from_utf8_lossy(&o.stderr).into_owned());
    eprintln!("$ mmux blobs {}\n-> {} {}", args.join(" "), r.0, r.2);
    r
}

async fn run(home: &Path, sock: &Path, args: &[&str]) -> (i32, Vec<u8>, String) {
    let (h, s, a): (PathBuf, PathBuf, Vec<String>) = (home.to_owned(), sock.to_owned(), args.iter().map(|x| x.to_string()).collect());
    tokio::task::spawn_blocking(move || mmux(&h, &s, &a.iter().map(String::as_str).collect::<Vec<_>>())).await.unwrap()
}

fn text(b: &[u8]) -> String { String::from_utf8_lossy(b).into_owned() }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn put_get_where_ls_pin_gc() {
    let machines = vec![MachineSpec::labels("atlas", &["cam"]), MachineSpec::labels("omarchy", &["cam"])];
    let f = Arc::new(FakeFleet::start(FleetSpec { machines, network: None, mac: true }).await.expect("fleet"));
    let src = tmp("blc");
    std::fs::write(src.path().join("app.toml"), APP_TOML).unwrap();
    std::fs::write(src.path().join("idle.sh"), "exec sleep 100000\n").unwrap();
    f.install(src.path()).await.expect("install");
    f.wait_running("shots", Duration::from_secs(45)).await.expect("running");
    let home = tmp("blh");
    let h = home.path();
    let (atlas, omarchy) = (f.socket("atlas"), f.socket("omarchy"));

    // put a 500 KB file on atlas (3 chunks), pinned
    let data: Vec<u8> = (0..500 * 1024u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let file = h.join("shot-1.png");
    std::fs::write(&file, &data).unwrap();
    let (code, out, err) = run(h, &atlas, &["put", "--app", "shots", file.to_str().unwrap(), "--pin", "keep"]).await;
    assert_eq!(code, 0, "{err}");
    let id = text(&out).trim().to_owned();
    assert_eq!(id, mmux_appstate::blobs::id_for(&data));
    assert!(err.contains("image/png") && err.contains("pinned keep"), "{err}");

    // get on omarchy: fetched from atlas, same bytes
    let dst = h.join("got.png");
    let (code, _, err) = run(h, &omarchy, &["get", "--app", "shots", &id, "-o", dst.to_str().unwrap()]).await;
    assert_eq!(code, 0, "{err}");
    assert!(std::fs::read(&dst).unwrap() == data);
    // to a pipe (stdout)
    let (code, out, _) = run(h, &omarchy, &["get", "--app", "shots", &id]).await;
    assert_eq!(code, 0);
    assert!(out == data);

    // where: both hold it now (atlas pinned, omarchy cached)
    let (code, out, _) = run(h, &omarchy, &["where", "--app", "shots", &id, "--json"]).await;
    assert_eq!(code, 0);
    let w: Value = serde_json::from_slice(&out).unwrap();
    let mut nodes: Vec<(String, bool, bool)> = w["holders"].as_array().unwrap().iter().map(|x| (x["node"].as_str().unwrap().to_owned(), x["pinned"].as_bool().unwrap_or(false), x["cached"].as_bool().unwrap_or(false))).collect();
    nodes.sort();
    assert_eq!(nodes, [("atlas".to_owned(), true, false), ("omarchy".to_owned(), false, true)], "{w}");
    let (_, out, _) = run(h, &omarchy, &["where", "--app", "shots", &id]).await;
    assert!(text(&out).contains("atlas") && text(&out).contains("pinned"), "{}", text(&out));

    // ls / stat
    let (code, out, _) = run(h, &atlas, &["ls", "--app", "shots"]).await;
    assert_eq!(code, 0);
    let ls = text(&out);
    assert!(ls.contains(&id) && ls.contains("keep") && ls.contains("1 blobs") && ls.contains("unpinned kept 2h"), "{ls}");
    let (_, out, _) = run(h, &atlas, &["ls", "--app", "shots", "--json"]).await;
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!((v["used"].as_u64(), v["quota"].as_u64()), (Some(data.len() as u64), Some(4 << 20)));
    let (code, out, _) = run(h, &omarchy, &["stat", "--app", "shots", &id]).await;
    assert_eq!(code, 0);
    assert!(text(&out).contains("cached from atlas"), "{}", text(&out));

    // pin / unpin
    let (code, out, _) = run(h, &atlas, &["unpin", "--app", "shots", &id]).await;
    assert_eq!(code, 0);
    assert!(text(&out).contains("unpinned"), "{}", text(&out));
    let (code, out, _) = run(h, &atlas, &["pin", "--app", "shots", &id, "feed"]).await;
    assert_eq!(code, 0);
    assert!(text(&out).contains("pinned: feed"), "{}", text(&out));
    let (code, out, _) = run(h, &atlas, &["gc"]).await;
    assert_eq!(code, 0);
    assert!(text(&out).starts_with("gc: 0 refs dropped"), "{}", text(&out));

    // exit codes: unknown blob 6, an app without the grant 3, usage 2, bad id 2
    let missing = format!("sha256-{}", "0".repeat(64));
    assert_eq!(run(h, &omarchy, &["stat", "--app", "shots", &missing]).await.0, 6);
    assert_eq!(run(h, &omarchy, &["get", "--app", "nobody", &id, "-o", "/dev/null"]).await.0, 3);
    assert_eq!(run(h, &omarchy, &["get", &id]).await.0, 2);
    assert_eq!(run(h, &omarchy, &["stat", "--app", "shots", "sha256-nope"]).await.0, 2);
    f.shutdown().await;
}
