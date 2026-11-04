//! 04-durable: the daemon's on-disk queue of durable bus messages
//! (`crates/mmuxd/src/busqueue.rs`). Real files in temp dirs; "crashes" are
//! simulated by editing the file between opens, like the journal tests.

use std::{
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use mmux_proto::relay::{BusMsg, DEFAULT_TTL_MS};
use mmuxd::busqueue::{parse_log, BusQueue, Limits, Rec, QUEUE_DIR, QUEUE_FILE, QUEUE_TMP};

fn msg(id: &str, sent_ms: u64, ttl_ms: u64) -> BusMsg {
    BusMsg {
        id: id.into(),
        topic: "deploy.done".into(),
        durable: true,
        sent_ms,
        ttl_ms,
        data: mmux_proto::value::Value::from(format!("payload-{id}")),
        ..Default::default()
    }
}

fn ids(v: &[BusMsg]) -> Vec<&str> { v.iter().map(|m| m.id.as_str()).collect() }

fn file(d: &Path) -> PathBuf { d.join(QUEUE_DIR).join(QUEUE_FILE) }

fn append(p: &Path, bytes: &[u8]) { std::fs::OpenOptions::new().append(true).open(p).unwrap().write_all(bytes).unwrap() }

const NOW: u64 = 1_000_000;

#[test]
fn push_ack_reopen_keeps_only_unacked_in_order() {
    let d = tempfile::tempdir().unwrap();
    let mut q = BusQueue::open(d.path()).unwrap();
    for id in ["a", "b", "c", "d"] {
        q.push(&msg(id, NOW, 0)).unwrap();
    }
    q.push(&msg("b", NOW, 0)).unwrap(); // duplicate id: ignored
    q.ack(&["b".into(), "nope".into()]); // unknown id: no-op
    q.ack(&[]);
    assert_eq!(q.len(), 3);
    drop(q);
    let mut q = BusQueue::open(d.path()).unwrap();
    let p = q.pending(NOW);
    assert_eq!(ids(&p), ["a", "c", "d"]);
    assert_eq!(p[0], msg("a", NOW, 0), "message round-trips intact");
    q.ack(&["a".into(), "d".into()]);
    drop(q);
    let mut q = BusQueue::open(d.path()).unwrap();
    assert_eq!(ids(&q.pending(NOW)), ["c"]);
    q.ack(&["c".into()]);
    drop(q);
    assert!(BusQueue::open(d.path()).unwrap().is_empty());
}

#[test]
fn ttl_expiry_drops_and_persists() {
    let d = tempfile::tempdir().unwrap();
    let mut q = BusQueue::open(d.path()).unwrap();
    q.push(&msg("short", NOW, 1_000)).unwrap(); // expires after NOW+1000
    q.push(&msg("default", NOW, 0)).unwrap(); // ttl 0 → DEFAULT_TTL_MS
    q.push(&msg("long", NOW, 10 * DEFAULT_TTL_MS)).unwrap();
    assert_eq!(ids(&q.pending(NOW + 1_000)), ["short", "default", "long"], "sent+ttl == now is not expired");
    assert_eq!(ids(&q.pending(NOW + 1_001)), ["default", "long"]);
    assert_eq!(ids(&q.pending(NOW + DEFAULT_TTL_MS)), ["default", "long"]);
    assert_eq!(ids(&q.pending(NOW + DEFAULT_TTL_MS + 1)), ["long"]);
    assert_eq!(q.len(), 1);
    drop(q);
    // expiry was written down: a reopen with an earlier clock does not resurrect them
    let mut q = BusQueue::open(d.path()).unwrap();
    assert_eq!(ids(&q.pending(NOW)), ["long"]);
}

#[test]
fn torn_tail_and_garbage_are_discarded() {
    let d = tempfile::tempdir().unwrap();
    let mut q = BusQueue::open(d.path()).unwrap();
    q.push(&msg("a", NOW, 0)).unwrap();
    q.push(&msg("b", NOW, 0)).unwrap();
    drop(q);
    // a garbage line, then a push killed mid-write (no newline)
    append(&file(d.path()), b"not json\n{\"op\":\"ack\",\"ids\":[\"a\"]}\n{\"op\":\"push\",\"msg\":{\"id\":\"c\",\"top");
    let mut q = BusQueue::open(d.path()).unwrap();
    assert_eq!(ids(&q.pending(NOW)), ["b"], "complete ack applied, torn push dropped");
    // open compacted: every line is a whole valid record
    let bytes = std::fs::read(file(d.path())).unwrap();
    let (recs, bad) = parse_log(&bytes);
    assert_eq!(bad, 0);
    assert_eq!(recs, vec![Rec::Push { msg: msg("b", NOW, 0) }]);
    // appends after recovery land on a clean line
    q.push(&msg("d", NOW, 0)).unwrap();
    drop(q);
    assert_eq!(ids(&BusQueue::open(d.path()).unwrap().pending(NOW)), ["b", "d"]);
}

#[test]
fn compaction_keeps_state_across_crash_between_rename_and_truncate() {
    let d = tempfile::tempdir().unwrap();
    let mut q = BusQueue::open(d.path()).unwrap();
    for id in ["a", "b", "c"] {
        q.push(&msg(id, NOW, 0)).unwrap();
    }
    q.ack(&["a".into()]);
    let before = std::fs::read(file(d.path())).unwrap();
    q.compact().unwrap();
    let after = std::fs::read(file(d.path())).unwrap();
    assert!(after.len() < before.len());
    assert_eq!(parse_log(&after).0.len(), 2, "only the live pushes");
    drop(q);
    // reopen straight after compaction: acked ids stay gone
    assert_eq!(ids(&BusQueue::open(d.path()).unwrap().pending(NOW)), ["b", "c"]);
    // crash between rename and truncate: the old records are replayed again over the compacted file
    append(&file(d.path()), &before);
    let mut q = BusQueue::open(d.path()).unwrap();
    assert_eq!(ids(&q.pending(NOW)), ["b", "c"]);
    drop(q);
    // crash before rename: a stale half-written tmp is ignored and removed
    let tmp = d.path().join(QUEUE_DIR).join(QUEUE_TMP);
    std::fs::write(&tmp, b"{\"op\":\"push\",\"msg\":{\"id\":\"zombie\"}}\n{\"op\":").unwrap();
    let mut q = BusQueue::open(d.path()).unwrap();
    assert_eq!(ids(&q.pending(NOW)), ["b", "c"]);
    assert!(!tmp.exists());
}

#[test]
fn compacts_when_file_passes_threshold() {
    let d = tempfile::tempdir().unwrap();
    let lim = Limits { compact_at: 8 * 1024, ..Limits::default() };
    let mut q = BusQueue::open_with(d.path(), lim).unwrap();
    for i in 0..500u32 {
        let id = format!("m{i:04}");
        q.push(&msg(&id, NOW, 0)).unwrap();
        if i % 50 != 0 {
            q.ack(&[id]);
        }
        assert!(q.file_len() <= lim.compact_at + 1024, "file grew to {} at {i}", q.file_len());
    }
    assert_eq!(q.len(), 10);
    assert_eq!(q.file_len(), std::fs::metadata(file(d.path())).unwrap().len());
    drop(q);
    let mut q = BusQueue::open_with(d.path(), lim).unwrap();
    let want: Vec<String> = (0..500u32).filter(|i| i % 50 == 0).map(|i| format!("m{i:04}")).collect();
    assert_eq!(ids(&q.pending(NOW)), want);
}

#[test]
fn cap_on_count_evicts_oldest_and_counts() {
    let d = tempfile::tempdir().unwrap();
    let lim = Limits { max_msgs: 5, ..Limits::default() };
    let mut q = BusQueue::open_with(d.path(), lim).unwrap();
    for i in 0..8 {
        q.push(&msg(&format!("m{i}"), NOW, 0)).unwrap();
    }
    assert_eq!(q.evicted(), 3);
    assert_eq!(ids(&q.pending(NOW)), ["m3", "m4", "m5", "m6", "m7"]);
    drop(q);
    let mut q = BusQueue::open_with(d.path(), lim).unwrap();
    assert_eq!(ids(&q.pending(NOW)), ["m3", "m4", "m5", "m6", "m7"], "eviction persisted");
    drop(q);
    // a file written under a bigger cap is cut down on open, and counted
    let mut q = BusQueue::open_with(d.path(), Limits { max_msgs: 2, ..lim }).unwrap();
    assert_eq!(q.evicted(), 3);
    assert_eq!(ids(&q.pending(NOW)), ["m6", "m7"]);
}

#[test]
fn cap_on_bytes_evicts_oldest() {
    let d = tempfile::tempdir().unwrap();
    let big = |id: &str| BusMsg { data: mmux_proto::value::Value::from("x".repeat(10_000)), ..msg(id, NOW, 0) };
    let lim = Limits { max_bytes: 35_000, ..Limits::default() };
    let mut q = BusQueue::open_with(d.path(), lim).unwrap();
    for id in ["a", "b", "c", "d", "e"] {
        q.push(&big(id)).unwrap();
    }
    assert_eq!(ids(&q.pending(NOW)), ["c", "d", "e"]);
    assert_eq!(q.evicted(), 2);
}

#[test]
fn production_count_cap_is_ten_thousand() {
    let d = tempfile::tempdir().unwrap();
    let mut q = BusQueue::open(d.path()).unwrap();
    for i in 0..10_003u32 {
        q.push(&msg(&format!("m{i:05}"), NOW, 0)).unwrap();
    }
    assert_eq!(q.len(), 10_000);
    assert_eq!(q.evicted(), 3);
    let p = q.pending(NOW);
    assert_eq!(p.first().unwrap().id, "m00003");
    assert_eq!(p.last().unwrap().id, "m10002");
    drop(q);
    assert_eq!(BusQueue::open(d.path()).unwrap().len(), 10_000);
}

#[test]
fn file_modes_are_private() {
    let d = tempfile::tempdir().unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let mut q = BusQueue::open(d.path()).unwrap();
    q.push(&msg("a", NOW, 0)).unwrap();
    assert_eq!(q.path(), file(d.path()));
    assert_eq!(mode(&d.path().join(QUEUE_DIR)), 0o700);
    assert_eq!(mode(&file(d.path())), 0o600);
    q.compact().unwrap();
    assert_eq!(mode(&file(d.path())), 0o600, "after compaction");
    drop(q);
    // loosened by someone else: open tightens the dir and rewrites the file 0600
    std::fs::set_permissions(d.path().join(QUEUE_DIR), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(file(d.path()), std::fs::Permissions::from_mode(0o644)).unwrap();
    let _q = BusQueue::open(d.path()).unwrap();
    assert_eq!(mode(&d.path().join(QUEUE_DIR)), 0o700);
    assert_eq!(mode(&file(d.path())), 0o600);
}
