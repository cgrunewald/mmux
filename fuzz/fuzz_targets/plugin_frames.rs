//! Plugin process → host messages (mmux-plugin-sdk framing + JSON-RPC classification, then the host's
//! permission check on the method). A plugin that sends garbage: never a panic, framing errors end the stream.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mmux_plugin_host::policy;
use mmux_plugin_sdk::framing::read_message;
use mmux_plugin_sdk::jsonrpc::Message;

fuzz_target!(|data: &[u8]| {
    let mut r = std::io::BufReader::new(data);
    for _ in 0..64 {
        let body = match read_message(&mut r) {
            Ok(Some(b)) => b,
            Ok(None) | Err(_) => break,
        };
        match Message::from_slice(&body) {
            Ok(Message::Request { method, .. }) | Ok(Message::Notification { method, .. }) => {
                let _ = policy::access_for(&method);
                let _ = policy::event_access(&method);
            }
            Ok(_) => {}
            Err(e) => {
                let _ = Message::err(serde_json::Value::Null, e).to_bytes();
            }
        }
    }
});
