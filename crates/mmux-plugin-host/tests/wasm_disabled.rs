//! H4: without the `wasm` feature a `runtime = "wasm"` plugin is listed but
//! refuses to start with a clear error (nothing else breaks).
#![cfg(not(feature = "wasm"))]

mod common;

use common::*;
use mmux_proto::{ErrorCode, Value};

#[tokio::test]
async fn wasm_runtime_needs_the_feature() {
    let tmp = tempfile::tempdir().unwrap();
    let d = plugins_dir(&tmp).join("wx");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("plugin.wasm"), b"\0asm").unwrap();
    std::fs::write(
        d.join("plugin.toml"),
        "name = \"wx\"\nversion = \"0.0.1\"\nruntime = \"wasm\"\nexec = [\"plugin.wasm\"]\n\n[[contributes.commands]]\nid = \"wx.init\"\ntitle = \"init\"\n",
    )
    .unwrap();
    let cfg = config(&tmp);
    let e = env_with(tmp, cfg).await;
    assert_eq!(e.host.list().len(), 1);
    e.host.enable("wx").await.unwrap();
    let err = e.host.command("wx", "wx.init", &Value::Nil, &Value::Nil).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Internal);
    assert!(err.message.contains("`wasm` feature"), "{}", err.message);
}
