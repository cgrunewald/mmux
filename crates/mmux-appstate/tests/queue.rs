//! f12: the durable queue (CONTRACTS §8.2). Leases are exclusive, expire at
//! `now >= expires_ms` and are never revived; nack delays; dead letters and
//! requeue; idempotent put; ordering; reopen keeps leases; a proptest against
//! an in-memory model with a fake clock.
//!
//! cargo test -p mmux-appstate --test queue

use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Barrier},
    time::Instant,
};

use mmux_appstate::{queue, AppStore, ItemState, Queue, QueueError, QueueItem, QueueStats};
use proptest::prelude::*;
use serde_json::{json, Value};

fn tmp() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap() }

fn item(data: Value) -> QueueItem { QueueItem { data, ..Default::default() } }

fn stats(ready: u64, leased: u64, done: u64, dead: u64) -> QueueStats { QueueStats { ready, leased, done, dead } }

const SEC: u64 = 1_000;

#[test]
fn concurrent_claimers_get_every_item_exactly_once() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = Arc::new(store.queue("work").unwrap());
    let mut put = BTreeSet::new();
    for i in 0..500 {
        put.insert(q.put(item(json!({ "n": i })), 1).unwrap());
    }
    assert_eq!(put.len(), 500);
    let start = Arc::new(Barrier::new(32));
    let t0 = Instant::now();
    let handles: Vec<_> = (0..32)
        .map(|w| {
            let (q, start) = (q.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                let mut got = Vec::new();
                loop {
                    // Mixed batch sizes: 1, 2, 3.
                    let leases = q.claim(&format!("w{w}"), 1 + w % 3, 60 * SEC, 10).unwrap();
                    if leases.is_empty() {
                        return got;
                    }
                    for l in leases {
                        assert_eq!(l.attempt, 1);
                        got.push(l.id);
                    }
                }
            })
        })
        .collect();
    let mut all = Vec::new();
    for h in handles {
        all.extend(h.join().unwrap());
    }
    let dt = t0.elapsed();
    eprintln!("32 claimers, 500 items (batches of 1-3): {dt:?} = {:.0} items/s durable", 500.0 / dt.as_secs_f64());
    let set: BTreeSet<_> = all.iter().cloned().collect();
    assert_eq!(all.len(), 500, "no item claimed twice");
    assert_eq!(set, put, "none lost");
    assert_eq!(q.stats().unwrap(), stats(0, 500, 0, 0));
    assert!(q.claim("late", 64, 60 * SEC, 10).unwrap().is_empty());
}

#[test]
fn claim_throughput_durable() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap();
    for i in 0..400 {
        q.put(item(json!(i)), 0).unwrap();
    }
    let t0 = Instant::now();
    for _ in 0..200 {
        assert_eq!(q.claim("w", 1, 60 * SEC, 1).unwrap().len(), 1);
    }
    let one = 200.0 / t0.elapsed().as_secs_f64();
    let t1 = Instant::now();
    let mut n = 0;
    while n < 200 {
        n += q.claim("w", 64, 60 * SEC, 1).unwrap().len();
    }
    let batch = 200.0 / t1.elapsed().as_secs_f64();
    eprintln!("claim throughput (durable commit per claim): max=1 {one:.0} items/s, max=64 {batch:.0} items/s");
    assert_eq!(q.stats().unwrap(), stats(0, 400, 0, 0));
}

#[test]
fn expiry_at_now_ge_expires_returns_item_with_attempt_2_and_old_lease_is_lost() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap();
    let id = q.put(item(json!({"bead": "bd-142"})), 0).unwrap();
    let l = q.claim("forge", 1, 5 * SEC, 100).unwrap().remove(0);
    assert_eq!((l.id.as_str(), l.attempt, l.expires_ms, l.data.clone()), (id.as_str(), 1, 5_100, json!({"bead": "bd-142"})));
    assert_eq!(l.lease.len(), 26, "lease id is a ULID");
    assert!(q.expire(5_099).unwrap().is_empty(), "not yet expired");
    assert_eq!(q.stats().unwrap(), stats(0, 1, 0, 0));
    assert_eq!(q.expire(5_100).unwrap(), vec![id.clone()], "expires at now == expires_ms");
    assert_eq!(q.stats().unwrap(), stats(1, 0, 0, 0));
    let v = q.get(&id).unwrap().unwrap();
    assert_eq!((v.state, v.attempt, v.lease, v.worker), (ItemState::Ready, 2, None, None));

    let l2 = q.claim("atlas", 1, 5 * SEC, 5_200).unwrap().remove(0);
    assert_eq!((l2.id.as_str(), l2.attempt), (id.as_str(), 2));
    assert_ne!(l2.lease, l.lease);
    assert_eq!(q.heartbeat(&l.lease, None, 5_300), Err(QueueError::LeaseLost));
    assert_eq!(q.ack(&l.lease, Some(json!("late")), 5_300), Err(QueueError::LeaseLost));
    assert_eq!(q.nack(&l.lease, 0, 5_300), Err(QueueError::LeaseLost));
    assert_eq!(q.heartbeat("01ARZ3NDEKTSV4RRFFQ69G5FAV", None, 5_300), Err(QueueError::LeaseLost), "unknown lease");
    assert_eq!(q.heartbeat("nonsense", None, 5_300), Err(QueueError::LeaseLost));
    // The new holder is unaffected.
    q.ack(&l2.lease, Some(json!({"ok": true})), 5_400).unwrap();
    let v = q.get(&id).unwrap().unwrap();
    assert_eq!((v.state, v.result), (ItemState::Done, Some(json!({"ok": true}))));
}

#[test]
fn expired_lease_is_never_revived_even_before_the_sweep() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap();
    let id = q.put(item(json!(1)), 0).unwrap();
    let l = q.claim("forge", 1, SEC, 0).unwrap().remove(0);
    // No expire() has run: the item is still recorded as leased.
    assert_eq!(q.get(&id).unwrap().unwrap().state, ItemState::Leased);
    assert_eq!(q.heartbeat(&l.lease, None, 1_000), Err(QueueError::LeaseLost), "now == expires: lost");
    assert_eq!(q.heartbeat(&l.lease, Some(60 * SEC), 1_500), Err(QueueError::LeaseLost));
    assert_eq!(q.ack(&l.lease, None, 1_500), Err(QueueError::LeaseLost));
    assert_eq!(q.nack(&l.lease, 0, 1_500), Err(QueueError::LeaseLost));
    // Another worker gets it on attempt 2 (claim sweeps first).
    let l2 = q.claim("atlas", 1, SEC, 1_500).unwrap().remove(0);
    assert_eq!((l2.id, l2.attempt), (id, 2));
    assert_eq!(q.heartbeat(&l.lease, None, 1_600), Err(QueueError::LeaseLost));
}

#[test]
fn heartbeat_extends_the_lease() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap();
    let id = q.put(item(json!(1)), 0).unwrap();
    let l = q.claim("forge", 1, SEC, 0).unwrap().remove(0);
    assert_eq!(q.heartbeat(&l.lease, None, 900).unwrap(), 1_900, "default = the lease's own length");
    assert!(q.expire(1_500).unwrap().is_empty());
    assert_eq!(q.heartbeat(&l.lease, Some(5 * SEC), 1_800).unwrap(), 6_800);
    assert!(q.expire(6_799).unwrap().is_empty());
    let v = q.get(&id).unwrap().unwrap();
    assert_eq!((v.state, v.expires_ms, v.worker.as_deref()), (ItemState::Leased, Some(6_800), Some("forge")));
    assert_eq!(q.list(Some(ItemState::Leased), 10).unwrap().len(), 1);
    q.ack(&l.lease, None, 6_000).unwrap();
    assert!(q.expire(10_000).unwrap().is_empty(), "acked: nothing to expire");
    assert_eq!(q.stats().unwrap(), stats(0, 0, 1, 0));
    assert_eq!(q.ack(&l.lease, None, 6_100), Err(QueueError::LeaseLost), "ack twice");
}

#[test]
fn nack_with_delay_respects_not_before() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap();
    let id = q.put(item(json!(1)), 0).unwrap();
    let l = q.claim("forge", 1, SEC, 0).unwrap().remove(0);
    q.nack(&l.lease, 2_000, 100).unwrap();
    let v = q.get(&id).unwrap().unwrap();
    assert_eq!((v.state, v.attempt, v.not_before_ms), (ItemState::Ready, 2, Some(2_100)));
    assert!(q.claim("forge", 1, SEC, 2_099).unwrap().is_empty());
    let l2 = q.claim("forge", 1, SEC, 2_100).unwrap().remove(0);
    assert_eq!((l2.id.as_str(), l2.attempt), (id.as_str(), 2));
    // nack without delay: ready at once.
    q.nack(&l2.lease, 0, 2_200).unwrap();
    assert_eq!(q.claim("forge", 1, SEC, 2_200).unwrap()[0].attempt, 3);
}

#[test]
fn put_with_not_before_waits() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap();
    let later = q.put(QueueItem { data: json!("later"), not_before_ms: Some(500), priority: 9, ..Default::default() }, 0).unwrap();
    let now = q.put(item(json!("now")), 0).unwrap();
    let got: Vec<_> = q.claim("w", 64, SEC, 499).unwrap().into_iter().map(|l| l.id).collect();
    assert_eq!(got, vec![now], "the high-priority delayed item is skipped, not blocking");
    assert_eq!(q.claim("w", 64, SEC, 500).unwrap()[0].id, later);
}

#[test]
fn five_expiries_go_dead_and_requeue_revives() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap();
    assert_eq!(q.max_attempts(), 5);
    let id = q.put(item(json!(1)), 0).unwrap();
    let mut now = 0;
    for attempt in 1..=5 {
        let l = q.claim("w", 1, SEC, now).unwrap();
        assert_eq!(l.len(), 1, "attempt {attempt}");
        assert_eq!(l[0].attempt, attempt);
        now += SEC;
        assert_eq!(q.expire(now).unwrap(), vec![id.clone()]);
    }
    let v = q.get(&id).unwrap().unwrap();
    assert_eq!((v.state, v.attempt), (ItemState::Dead, 6));
    assert_eq!(q.stats().unwrap(), stats(0, 0, 0, 1));
    assert!(q.claim("w", 64, SEC, now).unwrap().is_empty(), "dead items are not claimed");
    assert_eq!(q.list(Some(ItemState::Dead), 10).unwrap()[0].id, id);

    q.requeue(&id).unwrap();
    assert_eq!(q.stats().unwrap(), stats(1, 0, 0, 0));
    let l = q.claim("w", 1, SEC, now).unwrap().remove(0);
    assert_eq!((l.id.as_str(), l.attempt), (id.as_str(), 1));
    assert!(matches!(q.requeue(&id), Err(QueueError::NotFound(_))), "leased, not dead");
    assert!(matches!(q.requeue("nope"), Err(QueueError::NotFound(_))));
}

#[test]
fn max_attempts_is_per_queue_and_nack_counts() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("flaky").unwrap().with_max_attempts(2);
    let id = q.put(item(json!(1)), 0).unwrap();
    let l = q.claim("w", 1, SEC, 0).unwrap().remove(0);
    q.nack(&l.lease, 0, 1).unwrap();
    let l = q.claim("w", 1, SEC, 1).unwrap().remove(0);
    assert_eq!(l.attempt, 2);
    q.nack(&l.lease, 0, 2).unwrap();
    assert_eq!(q.get(&id).unwrap().unwrap().state, ItemState::Dead);
    // Another queue in the same store keeps the default and its own tables.
    let other = store.queue("work").unwrap();
    assert_eq!(other.stats().unwrap(), stats(0, 0, 0, 0));
    assert_eq!(other.get(&id).unwrap(), None);
}

#[test]
fn put_is_idempotent_by_key_for_24h() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap();
    let k = |key: &str, d: Value| QueueItem { data: d, key: Some(key.into()), ..Default::default() };
    let a = q.put(k("bd-142", json!(1)), 0).unwrap();
    assert_eq!(q.put(k("bd-142", json!(2)), 1_000).unwrap(), a);
    assert_eq!(q.stats().unwrap(), stats(1, 0, 0, 0), "no second item");
    assert_eq!(q.get(&a).unwrap().unwrap().data, json!(1), "first put wins");
    // Still the same id after it is done.
    let l = q.claim("w", 1, SEC, 2_000).unwrap().remove(0);
    q.ack(&l.lease, None, 2_000).unwrap();
    assert_eq!(q.put(k("bd-142", json!(3)), queue::PUT_KEY_TTL_MS - 1).unwrap(), a);
    assert_eq!(q.stats().unwrap(), stats(0, 0, 1, 0));
    // After 24 h the key is forgotten: a new item.
    let b = q.put(k("bd-142", json!(4)), queue::PUT_KEY_TTL_MS).unwrap();
    assert_ne!(a, b);
    assert_eq!(q.stats().unwrap(), stats(1, 0, 1, 0));
    // An explicit id that exists: that id, no second item.
    let c = q.put(QueueItem { data: json!(5), id: Some("bd-7".into()), ..Default::default() }, 0).unwrap();
    assert_eq!(c, "bd-7");
    assert_eq!(q.put(QueueItem { data: json!(6), id: Some("bd-7".into()), ..Default::default() }, 0).unwrap(), "bd-7");
    assert_eq!(q.stats().unwrap(), stats(2, 0, 1, 0));
}

#[test]
fn claim_order_is_priority_desc_then_not_before_then_put_order() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap();
    let p = |name: &str, priority: i32, nb: Option<u64>| QueueItem { data: json!(name), id: Some(name.into()), priority, not_before_ms: nb, ..Default::default() };
    for it in [
        p("low-1", -5, None),
        p("mid-1", 0, None),
        p("mid-nb20", 0, Some(20)),
        p("high-1", 7, None),
        p("mid-nb10", 0, Some(10)),
        p("mid-2", 0, None),
        p("high-2", 7, None),
        p("max", i32::MAX, None),
        p("min", i32::MIN, None),
    ] {
        q.put(it, 0).unwrap();
    }
    let ids: Vec<_> = q.list(Some(ItemState::Ready), 100).unwrap().into_iter().map(|v| v.id).collect();
    let want = ["max", "high-1", "high-2", "mid-1", "mid-2", "mid-nb10", "mid-nb20", "low-1", "min"];
    assert_eq!(ids, want, "list(ready) shows claim order");
    let mut got = Vec::new();
    for _ in 0..3 {
        got.extend(q.claim("w", 3, SEC, 100).unwrap().into_iter().map(|l| l.id));
    }
    assert_eq!(got, want);
}

#[test]
fn reopen_mid_lease_keeps_the_lease_and_its_expiry() {
    let dir = tmp();
    let (a, b, la, lb) = {
        let store = AppStore::open(dir.path()).unwrap();
        let q = store.queue("work").unwrap();
        let a = q.put(item(json!("a")), 0).unwrap();
        let b = q.put(item(json!("b")), 0).unwrap();
        let ls = q.claim("forge", 2, 10 * SEC, 0).unwrap();
        (a, b, ls[0].lease.clone(), ls[1].lease.clone())
    };
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap();
    assert_eq!(q.stats().unwrap(), stats(0, 2, 0, 0));
    let v = q.get(&a).unwrap().unwrap();
    assert_eq!((v.state, v.lease.as_deref(), v.expires_ms, v.worker.as_deref()), (ItemState::Leased, Some(la.as_str()), Some(10_000), Some("forge")));
    q.ack(&la, Some(json!("ok")), 9_999).unwrap();
    assert!(q.expire(9_999).unwrap().is_empty());
    assert_eq!(q.expire(10_000).unwrap(), vec![b.clone()]);
    assert_eq!(q.heartbeat(&lb, None, 10_000), Err(QueueError::LeaseLost));
    assert_eq!(q.stats().unwrap(), stats(1, 0, 1, 0));
}

#[test]
fn limits() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap().with_max_items(3);
    let big = json!("x".repeat(queue::MAX_DATA));
    assert!(matches!(q.put(item(big.clone()), 0), Err(QueueError::TooLarge(_))));
    assert!(matches!(q.put(QueueItem { key: Some("k".repeat(257)), ..Default::default() }, 0), Err(QueueError::TooLarge(_))));
    assert!(matches!(q.put(QueueItem { id: Some(String::new()), ..Default::default() }, 0), Err(QueueError::TooLarge(_))));
    assert!(matches!(q.claim("w", queue::MAX_CLAIM + 1, SEC, 0), Err(QueueError::TooLarge(_))));
    assert!(matches!(q.claim("w", 1, queue::MIN_LEASE_MS - 1, 0), Err(QueueError::BadLease(_))));
    assert!(matches!(q.claim("w", 1, queue::MAX_LEASE_MS + 1, 0), Err(QueueError::BadLease(_))));
    assert!(q.claim("w", 0, SEC, 0).unwrap().is_empty());
    assert_eq!(q.stats().unwrap(), stats(0, 0, 0, 0), "rejected puts leave nothing");

    let ids: Vec<_> = (0..3).map(|i| q.put(item(json!(i)), 0).unwrap()).collect();
    assert_eq!(q.put(item(json!(3)), 0), Err(QueueError::Full));
    assert_eq!(q.put(QueueItem { data: json!(0), id: Some(ids[0].clone()), ..Default::default() }, 0).unwrap(), ids[0], "an existing id is not a new item");
    let ls = q.claim("w", 2, SEC, 0).unwrap();
    assert!(matches!(q.heartbeat(&ls[0].lease, Some(10), 1), Err(QueueError::BadLease(_))));
    assert!(matches!(q.ack(&ls[0].lease, Some(big), 1), Err(QueueError::TooLarge(_))));
    q.ack(&ls[0].lease, None, 1).unwrap();
    q.put(item(json!(4)), 2).expect("done items do not count");
    assert_eq!(q.put(item(json!(5)), 2), Err(QueueError::Full));
}

#[test]
fn keeps_the_newest_1000_done_items() {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q = store.queue("work").unwrap();
    let ids: Vec<_> = (0..1003).map(|i| q.put(item(json!(i)), 0).unwrap()).collect();
    let mut leases = Vec::new();
    while leases.len() < ids.len() {
        leases.extend(q.claim("w", 64, 60 * SEC, 0).unwrap());
    }
    for l in &leases {
        q.ack(&l.lease, None, 1).unwrap();
    }
    assert_eq!(q.stats().unwrap(), stats(0, 0, queue::KEEP_DONE as u64, 0));
    for old in &ids[..3] {
        assert_eq!(q.get(old).unwrap(), None, "oldest done trimmed");
    }
    let done = q.list(Some(ItemState::Done), 2).unwrap();
    assert_eq!(done.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), [ids[1002].as_str(), ids[1001].as_str()], "newest first");
}

// ---------------------------------------------------------------- model check

#[derive(Debug, Clone)]
enum Op {
    Put { priority: i32, delay: Option<u64>, key: Option<u8> },
    Claim { max: usize, lease_ms: u64 },
    Heartbeat { pick: usize, lease_ms: Option<u64> },
    Ack { pick: usize },
    Nack { pick: usize, retry: u64 },
    Expire,
    Advance(u64),
    Requeue { pick: usize },
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (-2i32..=2, proptest::option::of(0u64..3_000), proptest::option::of(0u8..3)).prop_map(|(priority, delay, key)| Op::Put { priority, delay, key }),
        3 => (1usize..=4, prop_oneof![Just(1_000u64), Just(2_500)]).prop_map(|(max, lease_ms)| Op::Claim { max, lease_ms }),
        2 => (any::<usize>(), proptest::option::of(prop_oneof![Just(1_000u64), Just(4_000)])).prop_map(|(pick, lease_ms)| Op::Heartbeat { pick, lease_ms }),
        2 => any::<usize>().prop_map(|pick| Op::Ack { pick }),
        1 => (any::<usize>(), prop_oneof![Just(0u64), 1u64..3_000]).prop_map(|(pick, retry)| Op::Nack { pick, retry }),
        1 => Just(Op::Expire),
        3 => (0u64..2_500).prop_map(Op::Advance),
        1 => any::<usize>().prop_map(|pick| Op::Requeue { pick }),
    ]
}

#[derive(Debug, Clone)]
struct MItem {
    id: String,
    priority: i32,
    nb: Option<u64>,
    seq: usize,
    state: ItemState,
    attempt: u32,
    lease: Option<String>,
    expires: u64,
    lease_ms: u64,
}

/// The queue as plain data: what §8.2 says, nothing redb.
struct Model {
    items: Vec<MItem>,
    keys: HashMap<u8, String>,
    max_attempts: u32,
}

impl Model {
    fn live(&self, lease: &str, now: u64) -> Option<usize> {
        self.items.iter().position(|i| i.state == ItemState::Leased && i.lease.as_deref() == Some(lease) && now < i.expires)
    }
    fn fail(&mut self, ix: usize, nb: Option<u64>) {
        let max = self.max_attempts;
        let i = &mut self.items[ix];
        i.lease = None;
        i.attempt += 1;
        if i.attempt > max {
            i.state = ItemState::Dead;
        } else {
            i.state = ItemState::Ready;
            i.nb = nb;
        }
    }
    fn expire(&mut self, now: u64) -> BTreeSet<String> {
        let gone: Vec<usize> = (0..self.items.len()).filter(|&ix| self.items[ix].state == ItemState::Leased && self.items[ix].expires <= now).collect();
        let mut ids = BTreeSet::new();
        for ix in gone {
            let nb = self.items[ix].nb;
            self.fail(ix, nb);
            ids.insert(self.items[ix].id.clone());
        }
        ids
    }
    fn claim(&mut self, max: usize, now: u64) -> Vec<usize> {
        self.expire(now);
        let mut ready: Vec<usize> = (0..self.items.len()).filter(|&ix| self.items[ix].state == ItemState::Ready && self.items[ix].nb.unwrap_or(0) <= now).collect();
        ready.sort_by_key(|&ix| {
            let i = &self.items[ix];
            (std::cmp::Reverse(i.priority), i.nb.unwrap_or(0), i.seq)
        });
        ready.truncate(max);
        ready
    }
    fn stats(&self) -> QueueStats {
        let n = |s| self.items.iter().filter(|i| i.state == s).count() as u64;
        stats(n(ItemState::Ready), n(ItemState::Leased), n(ItemState::Done), n(ItemState::Dead))
    }
}

fn run_model(ops: Vec<Op>) -> Result<(), TestCaseError> {
    let dir = tmp();
    let store = AppStore::open(dir.path()).unwrap();
    let q: Queue = store.queue("model").unwrap().with_max_attempts(3);
    let mut m = Model { items: Vec::new(), keys: HashMap::new(), max_attempts: 3 };
    let mut leases: Vec<String> = Vec::new();
    let mut now: u64 = 1_000;
    let pick_lease = |leases: &Vec<String>, pick: usize| if leases.is_empty() { "01ARZ3NDEKTSV4RRFFQ69G5FAV".to_owned() } else { leases[pick % leases.len()].clone() };
    for op in ops {
        match op {
            Op::Put { priority, delay, key } => {
                let nb = delay.map(|d| now + d);
                let got = q.put(QueueItem { data: json!({"p": priority}), priority, not_before_ms: nb, key: key.map(|k| format!("k{k}")), ..Default::default() }, now).unwrap();
                match key.and_then(|k| m.keys.get(&k)) {
                    Some(want) => prop_assert_eq!(&got, want, "same key, same id"),
                    None => {
                        prop_assert!(m.items.iter().all(|i| i.id != got));
                        let seq = m.items.len();
                        m.items.push(MItem { id: got.clone(), priority, nb, seq, state: ItemState::Ready, attempt: 1, lease: None, expires: 0, lease_ms: 0 });
                        if let Some(k) = key {
                            m.keys.insert(k, got);
                        }
                    }
                }
            }
            Op::Claim { max, lease_ms } => {
                let want = m.claim(max, now);
                let got = q.claim("w", max, lease_ms, now).unwrap();
                prop_assert_eq!(got.len(), want.len());
                for (l, ix) in got.iter().zip(want) {
                    let i = &mut m.items[ix];
                    prop_assert_eq!(&l.id, &i.id);
                    prop_assert_eq!(l.attempt, i.attempt);
                    prop_assert_eq!(l.expires_ms, now + lease_ms);
                    i.state = ItemState::Leased;
                    i.lease = Some(l.lease.clone());
                    i.expires = now + lease_ms;
                    i.lease_ms = lease_ms;
                    leases.push(l.lease.clone());
                }
            }
            Op::Heartbeat { pick, lease_ms } => {
                let lease = pick_lease(&leases, pick);
                let got = q.heartbeat(&lease, lease_ms, now);
                match m.live(&lease, now) {
                    Some(ix) => {
                        let i = &mut m.items[ix];
                        i.lease_ms = lease_ms.unwrap_or(i.lease_ms);
                        i.expires = now + i.lease_ms;
                        prop_assert_eq!(got, Ok(i.expires));
                    }
                    None => prop_assert_eq!(got, Err(QueueError::LeaseLost)),
                }
            }
            Op::Ack { pick } => {
                let lease = pick_lease(&leases, pick);
                let got = q.ack(&lease, None, now);
                match m.live(&lease, now) {
                    Some(ix) => {
                        prop_assert_eq!(got, Ok(()));
                        m.items[ix].state = ItemState::Done;
                        m.items[ix].lease = None;
                    }
                    None => prop_assert_eq!(got, Err(QueueError::LeaseLost)),
                }
            }
            Op::Nack { pick, retry } => {
                let lease = pick_lease(&leases, pick);
                let got = q.nack(&lease, retry, now);
                match m.live(&lease, now) {
                    Some(ix) => {
                        prop_assert_eq!(got, Ok(()));
                        let nb = if retry > 0 { Some(now + retry) } else { m.items[ix].nb };
                        m.fail(ix, nb);
                    }
                    None => prop_assert_eq!(got, Err(QueueError::LeaseLost)),
                }
            }
            Op::Expire => {
                let got: BTreeSet<String> = q.expire(now).unwrap().into_iter().collect();
                prop_assert_eq!(got, m.expire(now));
            }
            Op::Advance(ms) => now += ms,
            Op::Requeue { pick } => {
                if m.items.is_empty() {
                    continue;
                }
                let ix = pick % m.items.len();
                let got = q.requeue(&m.items[ix].id.clone());
                if m.items[ix].state == ItemState::Dead {
                    prop_assert_eq!(got, Ok(()));
                    let i = &mut m.items[ix];
                    i.state = ItemState::Ready;
                    i.attempt = 1;
                    i.nb = None;
                } else {
                    prop_assert!(matches!(got, Err(QueueError::NotFound(_))));
                }
            }
        }
        prop_assert_eq!(q.stats().unwrap(), m.stats());
        for i in &m.items {
            let v = q.get(&i.id).unwrap().unwrap();
            prop_assert_eq!((v.state, v.attempt, v.priority), (i.state, i.attempt, i.priority), "item {}", i.id);
            if i.state == ItemState::Leased {
                prop_assert_eq!((v.lease.as_deref(), v.expires_ms), (i.lease.as_deref(), Some(i.expires)));
            } else {
                prop_assert_eq!(v.lease, None);
            }
            if i.state == ItemState::Ready {
                prop_assert_eq!(v.not_before_ms, i.nb);
            }
        }
        // Exclusivity: no item is held by two leases.
        let held: Vec<_> = q.list(Some(ItemState::Leased), 1_000).unwrap().into_iter().map(|v| v.id).collect();
        let uniq: BTreeSet<_> = held.iter().collect();
        prop_assert_eq!(held.len(), uniq.len());
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn matches_the_in_memory_model(ops in proptest::collection::vec(op(), 1..40)) {
        run_model(ops)?;
    }
}
