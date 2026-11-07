//! f11: per-app KV (CONTRACTS §8.1) on redb: revisions, compare-and-set, prefix listing,
//! watch in commit order, limits, durability across reopen, and a model check.
//!
//! cargo test -p mmux-appstate --test kv

use std::{
    collections::BTreeMap,
    sync::{Arc, Barrier},
    time::Duration,
};

use mmux_appstate::{kv, AppStore, KvError, KvEvent, KvScope};
use proptest::prelude::*;
use serde_json::{json, Value};
use tokio::sync::broadcast::{self, error::TryRecvError};

fn tmp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("mmf")
        .tempdir_in("/tmp")
        .unwrap()
}

async fn next(rx: &mut broadcast::Receiver<KvEvent>) -> KvEvent {
    tokio::time::timeout(Duration::from_secs(15), rx.recv())
        .await
        .expect("watch event within 15 s")
        .expect("watch open")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn create_only_cas_from_16_tasks_has_exactly_one_winner() {
    let dir = tmp();
    let store = Arc::new(AppStore::open(dir.path()).unwrap());
    let mut rx = store.kv(KvScope::Fleet).watch("lock/");
    let gate = Arc::new(Barrier::new(16));
    let mut tasks = Vec::new();
    for i in 0..16u64 {
        let (store, gate) = (store.clone(), gate.clone());
        tasks.push(tokio::task::spawn_blocking(move || {
            gate.wait();
            store
                .kv(KvScope::Fleet)
                .put("lock/leader", &json!({"holder": i}), Some(0), 100 + i)
        }));
    }
    let mut wins = Vec::new();
    let mut conflicts = 0;
    for t in tasks {
        match t.await.unwrap() {
            Ok(rev) => wins.push(rev),
            Err(KvError::Conflict { have }) => {
                assert_eq!(have, 1, "the loser sees the winner's rev");
                conflicts += 1;
            }
            Err(e) => panic!("unexpected {e:?}"),
        }
    }
    assert_eq!(wins, vec![1], "exactly one create wins with rev 1");
    assert_eq!(conflicts, 15);
    let kv = store.kv(KvScope::Fleet);
    let e = kv.get("lock/leader").unwrap().unwrap();
    assert_eq!(e.rev, 1);
    let ev = next(&mut rx).await;
    assert_eq!(
        (ev.key.as_str(), ev.rev, ev.value.as_ref()),
        ("lock/leader", 1, Some(&e.value))
    );
    assert!(
        matches!(rx.try_recv(), Err(TryRecvError::Empty)),
        "15 conflicting writes emitted nothing"
    );
    assert_eq!(kv.len().unwrap(), 1);
    assert!(
        store
            .kv(KvScope::Local)
            .get("lock/leader")
            .unwrap()
            .is_none(),
        "scopes are separate tables"
    );
}

#[test]
fn revisions_increment_and_cas_guards_put_and_delete() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let kv = store.kv(KvScope::Local);
    assert_eq!(kv.get("a").unwrap(), None);
    assert_eq!(kv.put("a", &json!(1), None, 10).unwrap(), 1);
    assert_eq!(kv.put("a", &json!(2), None, 11).unwrap(), 2);
    assert_eq!(kv.put("a", &json!(3), Some(2), 12).unwrap(), 3);
    assert_eq!(
        kv.put("a", &json!(9), Some(2), 13),
        Err(KvError::Conflict { have: 3 }),
        "stale rev"
    );
    assert_eq!(
        kv.put("a", &json!(9), Some(0), 13),
        Err(KvError::Conflict { have: 3 }),
        "create-only on an existing key"
    );
    assert_eq!(
        kv.put("b", &json!(9), Some(4), 13),
        Err(KvError::Conflict { have: 0 }),
        "rev on an absent key"
    );
    let e = kv.get("a").unwrap().unwrap();
    assert_eq!(
        (e.value, e.rev, e.updated_ms),
        (json!(3), 3, 12),
        "refused writes changed nothing"
    );

    assert_eq!(
        kv.delete("a", Some(2)),
        Err(KvError::Conflict { have: 3 }),
        "delete with a stale rev is refused"
    );
    assert!(kv.get("a").unwrap().is_some());
    assert_eq!(kv.delete("a", Some(3)), Ok(true));
    assert_eq!(kv.get("a").unwrap(), None);
    assert_eq!(kv.delete("a", None), Ok(false));
    assert_eq!(
        kv.delete("a", Some(0)),
        Ok(false),
        "Some(0) = must not exist"
    );
    assert_eq!(kv.delete("a", Some(1)), Err(KvError::Conflict { have: 0 }));
    assert_eq!(
        kv.put("a", &json!("again"), Some(0), 20).unwrap(),
        1,
        "rev restarts at 1 after delete"
    );
    assert!(kv.is_empty().is_ok_and(|e| !e));
}

#[test]
fn list_pages_by_after_return_every_key_once_in_order() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let kv = store.kv(KvScope::Fleet);
    let mut want = Vec::new();
    for i in (0..23).rev() {
        let k = format!("bead/{i:03}");
        kv.put(&k, &json!({"i": i}), None, 1).unwrap();
        want.push(k);
    }
    // Neighbours outside the prefix on both sides.
    for k in ["bead", "bea", "beads/x", "bead0", "a", "z"] {
        kv.put(k, &json!(null), None, 1).unwrap();
    }
    want.sort();
    let mut got = Vec::new();
    let mut after: Option<String> = None;
    let mut pages = 0;
    loop {
        let page = kv.list("bead/", after.as_deref(), 5).unwrap();
        if page.is_empty() {
            break;
        }
        assert!(page.len() <= 5);
        pages += 1;
        after = Some(page.last().unwrap().key.clone());
        got.extend(page.into_iter().map(|e| e.key));
    }
    assert_eq!(got, want, "every key once, in order");
    assert_eq!(pages, 5);
    // `after` before the prefix starts at the prefix; limit is clamped; 0 is empty.
    assert_eq!(kv.list("bead/", Some("a"), 1).unwrap()[0].key, "bead/000");
    assert_eq!(kv.list("", None, 10_000).unwrap().len(), 29);
    assert!(kv.list("", None, 0).unwrap().is_empty());
    assert!(kv.list("nope/", None, 10).unwrap().is_empty());
    assert_eq!(kv.len().unwrap(), 29);
    // A scope never written lists empty.
    assert!(store
        .kv(KvScope::Local)
        .list("", None, 10)
        .unwrap()
        .is_empty());
    assert_eq!(store.kv(KvScope::Local).len().unwrap(), 0);
}

#[test]
fn list_clamps_to_max_list() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    // Seed 600 keys in one transaction straight into the scope's table.
    {
        let def: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("kv_fleet");
        let w = store.db().begin_write().unwrap();
        {
            let mut t = w.open_table(def).unwrap();
            let mut v = Vec::new();
            v.extend_from_slice(&1u64.to_be_bytes());
            v.extend_from_slice(&0u64.to_be_bytes());
            v.extend_from_slice(b"1");
            for i in 0..600 {
                t.insert(format!("k{i:04}").as_str(), v.as_slice()).unwrap();
            }
        }
        w.commit().unwrap();
    }
    assert_eq!(
        store.kv(KvScope::Fleet).list("k", None, 600).unwrap().len(),
        kv::MAX_LIST
    );
}

#[tokio::test]
async fn watch_sees_commits_in_order_and_nothing_from_aborted_writes() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let kv = store.kv(KvScope::Local);
    let mut all = kv.watch("");
    let mut beads = kv.watch("bead/");
    kv.put("bead/1", &json!("a"), Some(0), 1).unwrap();
    kv.put("other", &json!("x"), None, 2).unwrap();
    // Aborted: conflicting CAS put and delete, oversize value. None may emit.
    assert!(matches!(
        kv.put("bead/1", &json!("lost"), Some(0), 3),
        Err(KvError::Conflict { have: 1 })
    ));
    assert!(matches!(
        kv.put("bead/1", &json!("lost"), Some(7), 3),
        Err(KvError::Conflict { have: 1 })
    ));
    assert!(matches!(
        kv.delete("bead/1", Some(5)),
        Err(KvError::Conflict { have: 1 })
    ));
    assert!(matches!(
        kv.put("bead/1", &json!("x".repeat(kv::MAX_VALUE)), None, 3),
        Err(KvError::TooLarge(_))
    ));
    assert_eq!(
        kv.delete("bead/none", None),
        Ok(false),
        "deleting nothing emits nothing"
    );
    kv.put("bead/1", &json!("b"), Some(1), 4).unwrap();
    kv.delete("bead/1", Some(2)).unwrap();

    let want = [
        ("bead/1", 1, Some(json!("a"))),
        ("other", 1, Some(json!("x"))),
        ("bead/1", 2, Some(json!("b"))),
        ("bead/1", 2, None),
    ];
    for (k, rev, v) in want.clone() {
        assert_eq!(
            next(&mut all).await,
            KvEvent {
                key: k.into(),
                rev,
                value: v
            }
        );
    }
    for (k, rev, v) in want.into_iter().filter(|w| w.0 != "other") {
        assert_eq!(
            next(&mut beads).await,
            KvEvent {
                key: k.into(),
                rev,
                value: v
            },
            "prefix watch"
        );
    }
    assert!(
        matches!(all.try_recv(), Err(TryRecvError::Empty)),
        "aborted writes emitted nothing"
    );
    assert!(matches!(beads.try_recv(), Err(TryRecvError::Empty)));
    // A watcher only sees changes after it subscribed.
    let mut late = kv.watch("");
    assert!(matches!(late.try_recv(), Err(TryRecvError::Empty)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watch_order_matches_commit_order_under_concurrent_writers() {
    let dir = tmp();
    let store = Arc::new(AppStore::open(dir.path()).unwrap());
    let mut rx = store.kv(KvScope::Fleet).watch("");
    let mut tasks = Vec::new();
    for t in 0..8u64 {
        let store = store.clone();
        tasks.push(tokio::task::spawn_blocking(move || {
            for i in 0..5u64 {
                // Every writer bumps one shared counter key: its revs give the commit order.
                store
                    .kv(KvScope::Fleet)
                    .put("ctr", &json!({"t": t, "i": i}), None, i)
                    .unwrap();
            }
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    for rev in 1..=40 {
        assert_eq!(next(&mut rx).await.rev, rev, "events in commit order");
    }
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
}

#[tokio::test]
async fn a_lagging_watcher_gets_lagged_and_relists() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    // Seed WATCH_CAP + 5 events quickly: one key per commit would be slow, so lag one watcher
    // behind a capacity's worth of puts on a small key set.
    let kv = store.kv(KvScope::Local);
    let mut rx = kv.watch("");
    for i in 0..(kv::WATCH_CAP + 5) as u64 {
        kv.put(&format!("k{}", i % 3), &json!(i), None, i).unwrap();
    }
    match rx.recv().await {
        Err(broadcast::error::RecvError::Lagged(n)) => assert_eq!(n, 5),
        other => panic!("expected Lagged, got {other:?}"),
    }
    // The documented recovery: re-list, then keep receiving.
    assert_eq!(kv.list("", None, kv::MAX_LIST).unwrap().len(), 3);
    assert!(rx.recv().await.is_ok());
}

#[test]
fn reopen_keeps_data() {
    let dir = tmp();
    {
        let store = AppStore::open(dir.path()).unwrap();
        store
            .kv(KvScope::Fleet)
            .put("bead/bd-142", &json!({"state": "leased"}), None, 7)
            .unwrap();
        store
            .kv(KvScope::Fleet)
            .put("bead/bd-142", &json!({"state": "done"}), Some(1), 8)
            .unwrap();
        store
            .kv(KvScope::Local)
            .put("cfg", &json!([1, 2]), None, 9)
            .unwrap();
        store
            .kv(KvScope::Local)
            .put("gone", &json!(0), None, 9)
            .unwrap();
        store.kv(KvScope::Local).delete("gone", None).unwrap();
    }
    let store = AppStore::open(dir.path()).unwrap();
    let e = store
        .kv(KvScope::Fleet)
        .get("bead/bd-142")
        .unwrap()
        .unwrap();
    assert_eq!(
        (e.value, e.rev, e.updated_ms),
        (json!({"state": "done"}), 2, 8)
    );
    assert_eq!(
        store.kv(KvScope::Local).get("cfg").unwrap().unwrap().value,
        json!([1, 2])
    );
    assert_eq!(store.kv(KvScope::Local).get("gone").unwrap(), None);
    assert_eq!(store.kv(KvScope::Local).len().unwrap(), 1);
    assert_eq!(
        store
            .kv(KvScope::Fleet)
            .put("bead/bd-142", &json!(1), None, 10)
            .unwrap(),
        3,
        "revs continue after reopen"
    );
}

#[test]
fn limits() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let kv = store.kv(KvScope::Local);
    // A JSON string of n chars serializes to n + 2 bytes.
    let at_limit = json!("x".repeat(kv::MAX_VALUE - 2));
    let over = json!("x".repeat(kv::MAX_VALUE - 1));
    assert_eq!(serde_json::to_vec(&over).unwrap().len(), 64 * 1024 + 1);
    assert_eq!(
        kv.put("v", &at_limit, None, 1).unwrap(),
        1,
        "exactly 64 KiB is allowed"
    );
    assert!(
        matches!(kv.put("v", &over, None, 1), Err(KvError::TooLarge(_))),
        "64 KiB + 1 is too large"
    );
    assert_eq!(kv.get("v").unwrap().unwrap().rev, 1);
    let k256 = "k".repeat(kv::MAX_KEY);
    assert_eq!(kv.put(&k256, &json!(1), None, 1).unwrap(), 1);
    assert!(matches!(
        kv.put(&format!("{k256}k"), &json!(1), None, 1),
        Err(KvError::TooLarge(_))
    ));
    assert!(matches!(
        kv.delete(&format!("{k256}k"), None),
        Err(KvError::TooLarge(_))
    ));
    assert!(matches!(
        kv.put("", &json!(1), None, 1),
        Err(KvError::InvalidKey(_))
    ));
}

#[test]
fn too_many_keys_refuses_new_keys_only() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    store
        .kv(KvScope::Fleet)
        .put("keep", &json!(0), None, 1)
        .unwrap();
    // Fill the scope to MAX_KEYS in one transaction straight into its table (100 000 durable
    // puts would take minutes).
    {
        let def: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("kv_fleet");
        let w = store.db().begin_write().unwrap();
        {
            let mut t = w.open_table(def).unwrap();
            let mut v = Vec::new();
            v.extend_from_slice(&1u64.to_be_bytes());
            v.extend_from_slice(&0u64.to_be_bytes());
            v.extend_from_slice(b"0");
            for i in 1..kv::MAX_KEYS {
                t.insert(format!("fill/{i:06}").as_str(), v.as_slice())
                    .unwrap();
            }
        }
        w.commit().unwrap();
    }
    let kv = store.kv(KvScope::Fleet);
    assert_eq!(kv.len().unwrap(), kv::MAX_KEYS);
    assert_eq!(kv.put("new", &json!(1), None, 2), Err(KvError::TooMany));
    assert_eq!(
        kv.put("keep", &json!(1), None, 2).unwrap(),
        2,
        "updating an existing key is fine at the cap"
    );
    assert_eq!(kv.delete("keep", None), Ok(true));
    assert_eq!(
        kv.put("new", &json!(1), None, 3).unwrap(),
        1,
        "room again after a delete"
    );
    assert_eq!(
        store
            .kv(KvScope::Local)
            .put("new", &json!(1), None, 3)
            .unwrap(),
        1,
        "the cap is per scope"
    );
}

// ---- model check ----------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Op {
    Put {
        key: u8,
        val: u8,
        if_rev: Option<u64>,
    },
    Del {
        key: u8,
        if_rev: Option<u64>,
    },
    List {
        prefix: u8,
        after: Option<u8>,
        limit: usize,
    },
}

fn key(k: u8) -> String {
    format!("{}/{}", if k % 2 == 0 { "a" } else { "b" }, k % 5)
}

fn op() -> impl Strategy<Value = Op> {
    let rev = prop_oneof![Just(None), (0u64..4).prop_map(Some)];
    prop_oneof![
        3 => (any::<u8>(), any::<u8>(), rev.clone()).prop_map(|(key, val, if_rev)| Op::Put { key, val, if_rev }),
        2 => (any::<u8>(), rev).prop_map(|(key, if_rev)| Op::Del { key, if_rev }),
        1 => (0u8..3, proptest::option::of(any::<u8>()), 0usize..5).prop_map(|(prefix, after, limit)| Op::List { prefix, after, limit }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    #[test]
    fn random_ops_match_a_btreemap_model(ops in proptest::collection::vec(op(), 1..40)) {
        let dir = tmp();
        let store = AppStore::open(dir.path()).unwrap();
        let kv = store.kv(KvScope::Local);
        let mut model: BTreeMap<String, (Value, u64, u64)> = BTreeMap::new();
        for (now, op) in ops.into_iter().enumerate() {
            let now = now as u64;
            match op {
                Op::Put { key: k, val, if_rev } => {
                    let k = key(k);
                    let have = model.get(&k).map_or(0, |e| e.1);
                    let want = match if_rev {
                        Some(r) if r != have => Err(KvError::Conflict { have }),
                        _ => Ok(have + 1),
                    };
                    let got = kv.put(&k, &json!(val), if_rev, now);
                    prop_assert_eq!(&got, &want);
                    if let Ok(rev) = want {
                        model.insert(k, (json!(val), rev, now));
                    }
                }
                Op::Del { key: k, if_rev } => {
                    let k = key(k);
                    let have = model.get(&k).map_or(0, |e| e.1);
                    let want = match if_rev {
                        Some(r) if r != have => Err(KvError::Conflict { have }),
                        _ => Ok(have != 0),
                    };
                    prop_assert_eq!(&kv.delete(&k, if_rev), &want);
                    if want.is_ok() {
                        model.remove(&k);
                    }
                }
                Op::List { prefix, after, limit } => {
                    let prefix = ["", "a/", "b/"][prefix as usize];
                    let after = after.map(key);
                    let want: Vec<_> = model
                        .iter()
                        .filter(|(k, _)| k.starts_with(prefix) && after.as_ref().is_none_or(|a| *k > a))
                        .take(limit)
                        .map(|(k, (v, rev, ms))| (k.clone(), v.clone(), *rev, *ms))
                        .collect();
                    let got: Vec<_> = kv.list(prefix, after.as_deref(), limit).unwrap().into_iter().map(|e| (e.key, e.value, e.rev, e.updated_ms)).collect();
                    prop_assert_eq!(got, want);
                }
            }
            prop_assert_eq!(kv.len().unwrap(), model.len() as u64);
        }
        for (k, (v, rev, ms)) in &model {
            let e = kv.get(k).unwrap().unwrap();
            prop_assert_eq!((&e.value, e.rev, e.updated_ms), (v, *rev, *ms));
        }
        let all: Vec<_> = kv.list("", None, kv::MAX_LIST).unwrap().into_iter().map(|e| e.key).collect();
        prop_assert_eq!(all, model.keys().cloned().collect::<Vec<_>>());
    }
}
