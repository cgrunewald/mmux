//! `mmux pair --qr` (docs/mobile.md): one QR for several hosts, each with a
//! one-time token. Tokens come from MMUX_PAIR_TOKEN_FIXTURE here (the daemon
//! side issues them for real). All state lives in a temp HOME.

use std::process::{Command, Output};

use mmux_quic::PairingPayload;

fn mmux(home: &std::path::Path, fixture: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mmux"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("cfg"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("MMUX_CONFIG", home.join("config.toml"))
        .env("MMUX_PAIR_TOKEN_FIXTURE", fixture)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
}

fn out(o: &Output) -> String { String::from_utf8_lossy(&o.stdout).into_owned() }
fn err(o: &Output) -> String { String::from_utf8_lossy(&o.stderr).into_owned() }

#[test]
fn qr_carries_one_token_per_host() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path();
    std::fs::write(home.join("config.toml"), "[hosts.atlas]\nconnect = \"ssh\"\ntarget = \"atlas\"\n[hosts.box]\nconnect = \"ssh\"\ntarget = \"box\"\n").unwrap();
    let fp = format!("sha256:{}", "ab".repeat(32));
    let tok = |host: &str, t: &str| {
        serde_json::json!({"token": t, "host": host, "label": "x", "daemon_fp": fp, "addrs": [format!("100.101.1.{}:7787", host.len())],
                           "dns_name": format!("{host}.tail1.ts.net."), "port": 7787, "expires_ms": 4_000_000_000_000u64})
    };
    let fixture = home.join("tokens.json");
    std::fs::write(&fixture, serde_json::to_string(&[tok("atlas", "atlasToken000000000000"), tok("box", "boxToken00000000000000")]).unwrap()).unwrap();

    let o = mmux(home, &fixture, &["pair", "--qr", "--json", "--host", "atlas", "--host", "box", "--label", "iPhone"]);
    assert!(o.status.success(), "{}", err(&o));
    let p = PairingPayload::parse(out(&o).trim()).unwrap();
    assert_eq!(p.label.as_deref(), Some("iPhone"));
    let names: Vec<_> = p.hosts.iter().map(|h| (h.endpoint.name.as_str(), h.token.as_str())).collect();
    assert_eq!(names, [("atlas", "atlasToken000000000000"), ("box", "boxToken00000000000000")]);
    assert_eq!(p.hosts[0].endpoint.addr, ["atlas.tail1.ts.net:7787", "100.101.1.5:7787"], "MagicDNS name first");
    assert!(!out(&o).contains("PRIVATE") && !out(&o).contains("key"), "no key material");

    // --all-hosts + terminal QR; a host without a token is reported, the rest still pair
    std::fs::write(home.join("config.toml"), "[hosts.atlas]\nconnect = \"ssh\"\ntarget = \"atlas\"\n[hosts.gone]\nconnect = \"ssh\"\ntarget = \"gone\"\n").unwrap();
    let o = mmux(home, &fixture, &["pair", "--qr", "--all-hosts", "--label", "iPhone"]);
    assert_eq!(o.status.code(), Some(3), "partial: {}", err(&o));
    let text = out(&o);
    assert!(text.contains('▀') || text.contains('▄'), "QR drawn: {text}");
    assert!(text.contains("atlas") && !text.contains("gone "), "{text}");
    assert!(err(&o).contains("gone: not included"), "{}", err(&o));
    let uri = text.split_whitespace().find(|w| w.starts_with(mmux_quic::qr::URI_PREFIX)).expect("paste URI");
    assert_eq!(PairingPayload::parse(uri).unwrap().hosts.len(), 1);

    // --addr overrides the dial addresses (loopback tests)
    let o = mmux(home, &fixture, &["pair", "--qr", "--json", "--host", "atlas", "--addr", "127.0.0.1:7999"]);
    assert_eq!(PairingPayload::parse(out(&o).trim()).unwrap().hosts[0].endpoint.addr, ["127.0.0.1:7999"]);

    // nothing issued a token: an error, no QR
    let o = mmux(home, &fixture, &["pair", "--qr", "--host", "gone"]);
    assert!(!o.status.success() && err(&o).contains("no pairing token"), "{}", err(&o));
}
