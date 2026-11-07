//! f01: the app state seams compile; `AppStore::open` is real (one redb file
//! per app, one owner, dir `0700`); KV (f11) and queue (f12) answer "not
//! implemented" instead of panicking.

use mmux_appstate::{kv, queue, AppStore, ItemState, KvError, KvScope, QueueError, QueueItem, StoreError, STATE_FILE};
use serde_json::json;

#[test]
fn open_creates_one_private_file_with_one_owner() {
    let tmp = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap();
    let dir = tmp.path().join("apps/beads-fleet");
    let store = AppStore::open(&dir).unwrap();
    assert!(dir.join(STATE_FILE).exists());
    assert_eq!(store.dir(), dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    }
    assert!(matches!(AppStore::open(&dir), Err(StoreError::Db(_))), "a second owner of state.redb is refused");
    drop(store);
    AppStore::open(&dir).expect("reopen after the owner closed");
}

#[test]
fn kv_and_queue_stubs_answer_not_implemented() {
    let tmp = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap();
    let store = AppStore::open(tmp.path()).unwrap();
    for scope in [KvScope::Local, KvScope::Fleet] {
        let kv = store.kv(scope);
        assert_eq!(kv.scope(), scope);
        assert_eq!(kv.get("a"), Err(KvError::NotImplemented("f11")));
        assert!(kv.put("a", &json!({"x": 1}), Some(0), 5).is_err());
        assert!(kv.delete("a", None).is_err());
        assert!(kv.list("", None, kv::MAX_LIST).is_err());
        assert!(kv.len().is_err());
        let _watch = kv.watch("bead/");
    }
    assert_eq!(KvScope::Fleet.as_str(), "fleet");
    let q = store.queue("work").unwrap();
    assert_eq!((q.name(), q.max_attempts()), ("work", queue::DEFAULT_MAX_ATTEMPTS));
    assert_eq!(q.put(QueueItem { data: json!({"bead": "bd-142"}), ..Default::default() }, 1), Err(QueueError::NotImplemented("f12")));
    assert!(q.claim("forge", 1, queue::DEFAULT_LEASE_MS, 1).is_err());
    assert!(q.heartbeat("l", None, 1).is_err());
    assert!(q.ack("l", None, 1).is_err());
    assert!(q.nack("l", 0, 1).is_err());
    assert!(q.expire(1).is_err());
    assert!(q.list(Some(ItemState::Ready), 10).is_err());
    assert!(q.stats().is_err());
    assert!(q.get("x").is_err());
    assert!(q.requeue("x").is_err());
    for bad in ["", "Work", "a b", &"q".repeat(33)] {
        assert!(matches!(store.queue(bad), Err(QueueError::InvalidName(_))), "{bad:?}");
    }
}
