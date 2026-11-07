//! f01: the app state seams compile; `AppStore::open` is real (one redb file
//! per app, one owner, dir `0700`); KV (f11) and queue (f12) keep their
//! seams (scopes, names, limits).

use mmux_appstate::{queue, AppStore, KvScope, QueueError, StoreError, STATE_FILE};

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
fn kv_and_queue_seams_hold() {
    // Behaviour is proven in tests/kv.rs (f11) and tests/queue.rs (f12); this
    // keeps only the seam facts later beads rely on.
    let tmp = tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap();
    let store = AppStore::open(tmp.path()).unwrap();
    for scope in [KvScope::Local, KvScope::Fleet] {
        assert_eq!(store.kv(scope).scope(), scope);
    }
    assert_eq!(KvScope::Fleet.as_str(), "fleet");
    let q = store.queue("work").unwrap();
    assert_eq!((q.name(), q.max_attempts()), ("work", queue::DEFAULT_MAX_ATTEMPTS));
    for bad in ["", "Work", "a b", &"q".repeat(33)] {
        assert!(matches!(store.queue(bad), Err(QueueError::InvalidName(_))), "{bad:?}");
    }
}
