//! Preflight (orchestrator-owned, harness/apps/CONTRACTS.md §11): redb opens,
//! commits durably (fsync'd at commit), survives reopen, and serves readers while
//! a writer runs, in a temp dir.
//!
//! cargo test -p mmux-appstate --test preflight_redb

use std::{sync::Arc, time::Instant};

use redb::{Database, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition};

const KV: TableDefinition<&str, &[u8]> = TableDefinition::new("kv");

#[test]
fn open_commit_reopen_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.redb");
    {
        let db = Database::create(&path).unwrap();
        let t0 = Instant::now();
        let w = db.begin_write().unwrap();
        {
            let mut t = w.open_table(KV).unwrap();
            t.insert("bead/bd-142", b"{\"state\":\"leased\"}".as_slice()).unwrap();
        }
        w.commit().unwrap(); // Durability::Immediate (default): fsync before returning
        eprintln!("first durable commit: {:?}", t0.elapsed());
        let t1 = Instant::now();
        for i in 0..100 {
            let w = db.begin_write().unwrap();
            {
                let mut t = w.open_table(KV).unwrap();
                t.insert(format!("k{i}").as_str(), b"v".as_slice()).unwrap();
            }
            w.commit().unwrap();
        }
        eprintln!("100 durable commits: {:?}", t1.elapsed());
    }
    assert!(path.exists());
    let db = Database::create(&path).unwrap(); // reopen
    let r = db.begin_read().unwrap();
    let t = r.open_table(KV).unwrap();
    assert_eq!(t.get("bead/bd-142").unwrap().unwrap().value(), b"{\"state\":\"leased\"}");
    assert_eq!(t.len().unwrap(), 101);
}

#[test]
fn readers_run_while_a_writer_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::create(dir.path().join("s.redb")).unwrap());
    let w = db.begin_write().unwrap();
    {
        let mut t = w.open_table(KV).unwrap();
        t.insert("a", b"1".as_slice()).unwrap();
    }
    w.commit().unwrap();

    let w2 = db.begin_write().unwrap();
    {
        let mut t = w2.open_table(KV).unwrap();
        t.insert("a", b"2".as_slice()).unwrap();
    }
    // A reader started while w2 is uncommitted sees the last committed value.
    let db2 = db.clone();
    let seen = std::thread::spawn(move || {
        let r = db2.begin_read().unwrap();
        let t = r.open_table(KV).unwrap();
        let v = t.get("a").unwrap().unwrap().value().to_vec();
        v
    })
    .join()
    .unwrap();
    assert_eq!(seen, b"1");
    w2.commit().unwrap();
    let r = db.begin_read().unwrap();
    assert_eq!(r.open_table(KV).unwrap().get("a").unwrap().unwrap().value(), b"2");
}

#[test]
fn second_process_style_open_is_refused() {
    // One daemon owns a store; a second open of the same file must fail, not corrupt.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("s.redb");
    let _a = Database::create(&p).unwrap();
    assert!(Database::create(&p).is_err(), "redb allowed two owners of one file");
}
