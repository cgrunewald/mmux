//! Input larger than the terminal's input queue reaches a quiet program in full.
//!
//! A pty takes about 1 KB of input (macOS TTYHOG) before a write would block; the daemon keeps
//! the rest and writes it as the program reads. The program here prints nothing while it reads,
//! so nothing else wakes the pane: the rest must still go out (a long agent prompt typed into a
//! TUI that waits silently was cut at ~1 KB on macOS).

mod common;

use std::time::{Duration, Instant};

use common::*;
use mmux_proto::methods::{m, Empty, PaneWriteParams};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_input_reaches_a_quiet_raw_mode_program() {
    let env = start().await;
    let mut c = env.client().await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("got");
    const N: usize = 20_000;
    let sid = session(&mut c, None).await;
    // raw mode, then read exactly N bytes without printing anything
    let ready = dir.path().join("ready");
    let script = format!("stty raw -echo; : > '{}'; head -c {N} > '{}'", ready.display(), out.display());
    let pane = spawn(&mut c, sid, sh(&script), (80, 24)).await.pane.id;
    let end = Instant::now() + Duration::from_secs(30);
    while !ready.exists() {
        assert!(Instant::now() < end, "the program did not start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let bytes: Vec<u8> = (0..N).map(|i| b'a' + (i % 26) as u8).collect();
    let _: Empty = c.ok::<m::PaneWrite>(&PaneWriteParams { pane, bytes: bytes.clone() }).await;
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let got = std::fs::read(&out).unwrap_or_default();
        if got.len() == N {
            assert_eq!(got, bytes);
            break;
        }
        assert!(Instant::now() < end, "only {} of {N} bytes reached the program", got.len());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
