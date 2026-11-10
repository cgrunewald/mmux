//! The app SDK socket (mmuxd `apps/appsock.rs`): `Content-Length` frames from an app process (malformed,
//! huge, truncated, many in a row), each body as JSON-RPC, and the per-method grant / scope checks on whatever
//! parses. Invariants: no panic, no allocation beyond the frame cap, framing errors end the stream cleanly.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mmuxd::apps::appsock::{method_meta, need_for, pattern_within, patterns_within, read_frame};
use serde_json::Value;
use tokio::io::BufReader;

fuzz_target!(|data: &[u8]| {
    let rt = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
    rt.block_on(async {
        let mut r = BufReader::new(data);
        for _ in 0..64 {
            let body = match read_frame(&mut r).await {
                Ok(Some(b)) => b,
                Ok(None) | Err(_) => break,
            };
            let Ok(msg) = serde_json::from_slice::<Value>(&body) else { continue };
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let _ = need_for(method, &params);
            let _ = method_meta(method, &params);
            let pats: Vec<String> = params.get("patterns").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
            let allowed: Vec<String> = vec!["demo.*".into(), "*".into(), "a.b".into()];
            let _ = patterns_within(&pats, &allowed);
            for p in &pats {
                let _ = pattern_within(p, method);
            }
        }
    });
});
