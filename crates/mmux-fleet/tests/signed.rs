//! f04 signed (CONTRACTS §6.3, §9.1, §9.2): keys, signed docs with rollback
//! protection, the doc store, roster helpers and bus message signatures.
//!
//! cargo test -p mmux-fleet --test signed

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use mmux_fleet::{
    keys, msgsig,
    signed::{self, DocStore},
    AppPlacement, AuthDecl, AuthKind, Consent, DocKind, End, FabricDecl, FleetError, FleetKey, FleetPolicy, FleetRule, GatewayDecl, Grant, HubDecl, HubTls, Machine, MachineKey,
    MachineNet, NetworkConfig, Placement, PublicKey, RolePlacement, Roster, SignedDoc,
};
use mmux_proto::{
    fleet::reason,
    relay::{BusKind, BusMsg},
    value::Value,
};
use proptest::prelude::*;
use serde::{de::DeserializeOwned, Serialize};

fn tmp() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmf").tempdir_in("/tmp").unwrap() }

fn set(xs: &[&str]) -> BTreeSet<String> { xs.iter().map(|s| (*s).to_owned()).collect() }

#[cfg(unix)]
fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

// ------------------------------------------------------------------ fixtures

fn machine(key: &MachineKey, labels: &[&str], control: bool, hub: bool) -> Machine {
    Machine { sign_pub: key.public().0, labels: set(labels), control, hub, enrolled_ms: 1_700_000_000_000 }
}

struct Fleet {
    fleet: FleetKey,
    mac: MachineKey,
    atlas: MachineKey,
    forge: MachineKey,
    roster: Roster,
}

fn fleet() -> Fleet {
    let fleet = FleetKey::generate().unwrap();
    let (mac, atlas, forge) = (MachineKey::generate().unwrap(), MachineKey::generate().unwrap(), MachineKey::generate().unwrap());
    let roster = Roster {
        fleet: fleet.public().0,
        machines: [
            ("mac".to_owned(), machine(&mac, &[], true, true)),
            ("atlas".to_owned(), machine(&atlas, &["always-on", "linux"], false, true)),
            ("forge".to_owned(), machine(&forge, &["agents"], false, false)),
        ]
        .into(),
    };
    Fleet { fleet, mac, atlas, forge, roster }
}

fn placement(epoch: u64) -> Placement {
    let role = |nodes: &[&str], committed: bool| RolePlacement { nodes: nodes.iter().map(|s| (*s).to_owned()).collect(), epoch, committed };
    Placement {
        frozen_ms: 0,
        apps: [(
            "beads-fleet".to_owned(),
            AppPlacement {
                bundle: "abcd1234".into(),
                bundle_by_node: [("forge".to_owned(), "eeee5678".to_owned())].into(),
                roles: [("server".to_owned(), role(&["atlas"], true)), ("worker".to_owned(), role(&["forge", "mac"], false))].into(),
                ..Default::default()
            },
        )]
        .into(),
    }
}

fn policy() -> FleetPolicy {
    FleetPolicy {
        rules: vec![FleetRule {
            app: Some("beads-fleet".into()),
            from: End::Role { app: "beads-fleet".into(), role: "worker".into() },
            to: End::Role { app: "beads-fleet".into(), role: "server".into() },
            caps: vec!["beads.*".into()],
            text: "beads-fleet: worker -> server topic:beads.*".into(),
        }],
        consent: [(
            "beads-fleet".to_owned(),
            Consent {
                app: "beads-fleet".into(),
                version: "0.1.0".into(),
                grants: [("forge".to_owned(), [Grant::PaneSpawn, Grant::Secrets("DB_TOKEN".into())].into())].into(),
                revoked: [("forge".to_owned(), Grant::PaneWrite)].into(),
                drivers: set(&["ab12"]),
                ..Default::default() // f43: + Consent.tools
            },
        )]
        .into(),
    }
}

fn network() -> NetworkConfig {
    NetworkConfig {
        fabric: vec![
            FabricDecl { name: "home".into(), machines: vec!["mac".into(), "atlas".into()], link: "relay-mac".into(), hub: "mac".into(), ..Default::default() },
            FabricDecl {
                name: "devboxes".into(),
                machines: vec!["label:agents".into()],
                link: "ws".into(),
                hub: "wss://atlas:8443/bus".into(),
                auth: AuthDecl { kind: AuthKind::Token, env: Some("MMUX_HUB_TOKEN".into()), file: None },
                heartbeat: Some("15s".into()),
                resume: Some(true),
                hub_pin: Some("sha256:00".into()),
                proxy: None,
            },
        ],
        hub: vec![HubDecl { fabric: "devboxes".into(), on: "atlas".into(), listen: "wss://0.0.0.0:8443/bus".into(), tls: HubTls::Files { cert: "c.pem".into(), key: "k.pem".into() } }],
        gateway: vec![GatewayDecl { on: "mac".into(), fabrics: vec!["home".into(), "devboxes".into()] }],
        link: vec![],
        driver: vec![],
        machines: [("forge".to_owned(), MachineNet { links: vec!["devboxes".into()] })].into(),
    }
}

// ------------------------------------------------------------------ keys

#[test]
fn keys_sign_verify_and_reject_malformed_signatures() {
    let k = MachineKey::generate().unwrap();
    let pk = k.public();
    assert_eq!(pk.raw().map(|r| r.len()), Some(32));
    let sig = k.sign(b"hello");
    assert!(sig.starts_with("ed25519:") && !sig.ends_with('='), "{sig}");
    pk.verify(b"hello", &sig).unwrap();
    assert_eq!(sig, k.sign(b"hello"), "deterministic");
    assert!(matches!(pk.verify(b"hellO", &sig), Err(FleetError::BadSignature)));
    let other = MachineKey::generate().unwrap().public();
    assert!(matches!(other.verify(b"hello", &sig), Err(FleetError::BadSignature)));
    let b64 = sig.strip_prefix("ed25519:").unwrap();
    for bad in [
        String::new(),
        "ed25519:".into(),
        format!("rsa:{b64}"),
        b64.to_owned(),
        format!("ed25519:{b64}=="),
        format!("ed25519:{}", &b64[1..]),
        format!("ed25519:{}!", &b64[..b64.len() - 1]),
        "ed25519:AAAA".into(),
        "ed25519:\u{1F600}".into(),
    ] {
        assert!(matches!(pk.verify(b"hello", &bad), Err(FleetError::BadSignature)), "{bad:?}");
    }
    for bad_key in ["", "AAAA", "not base64!", &format!("{}AA", pk.0)] {
        assert!(matches!(PublicKey(bad_key.into()).verify(b"hello", &sig), Err(FleetError::BadSignature)), "{bad_key:?}");
    }
    // fingerprint: sha256 of the raw 32 bytes, first 16 bytes hex
    let fp = pk.fingerprint();
    assert_eq!(fp, keys::fingerprint(&pk.raw().unwrap()));
    assert!(fp.starts_with("sha256:") && fp.len() == 7 + 32 && fp[7..].chars().all(|c| c.is_ascii_hexdigit()), "{fp}");
    assert_ne!(fp, other.fingerprint());
    // pkcs8 round trip, clone keeps the key, Debug never prints key material
    let again = MachineKey::from_pkcs8(k.pkcs8()).unwrap();
    assert_eq!(again.public(), pk);
    assert_eq!(k.clone().sign(b"x"), k.sign(b"x"));
    assert!(MachineKey::from_pkcs8(b"garbage").is_err());
    let dbg = format!("{k:?}");
    assert!(dbg.contains(&pk.0) && !dbg.contains("pkcs8"), "{dbg}");
}

#[test]
fn key_file_created_0600_reloaded_and_world_readable_refused() {
    let dir = tmp();
    let path = dir.path().join("state/fleet/machine.key");
    let k = MachineKey::load_or_create(&path).unwrap();
    #[cfg(unix)]
    {
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700, "parent created 0700");
    }
    let again = MachineKey::load_or_create(&path).unwrap();
    assert_eq!(again.public(), k.public(), "loaded, not regenerated");
    assert_eq!(std::fs::read(&path).unwrap(), k.pkcs8());
    // no temp files left behind
    let names: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, ["machine.key"]);

    let fpath = dir.path().join("fleet.key");
    let f = FleetKey::load_or_create(&fpath).unwrap();
    assert_eq!(FleetKey::load_or_create(&fpath).unwrap().public(), f.public());
    assert_ne!(f.public(), k.public());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let e = MachineKey::load_or_create(&path).unwrap_err();
        assert!(matches!(&e, FleetError::Key(m) if m.contains("0644")), "{e}");
        assert_eq!(std::fs::read(&path).unwrap(), k.pkcs8(), "a refused key is left alone, not replaced");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(matches!(MachineKey::load_or_create(&path), Err(FleetError::Key(_))), "group-readable refused too");
    }
    // a corrupt key file is an error, never silently replaced
    let bad = dir.path().join("bad.key");
    {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        o.open(&bad).unwrap().write_all(b"not a key").unwrap();
    }
    assert!(matches!(MachineKey::load_or_create(&bad), Err(FleetError::Key(_))));
    assert_eq!(std::fs::read(&bad).unwrap(), b"not a key");
}

#[test]
fn concurrent_creators_agree_on_one_key() {
    let dir = tmp();
    let path = dir.path().join("fleet/machine.key");
    let pubs: Vec<PublicKey> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..8).map(|_| s.spawn(|| MachineKey::load_or_create(&path).unwrap().public())).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert!(pubs.windows(2).all(|w| w[0] == w[1]), "{pubs:?}");
    assert_eq!(MachineKey::load_or_create(&path).unwrap().public(), pubs[0]);
}

// ------------------------------------------------------------------ signed docs

fn canonical<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(doc: &T) {
    let a = signed::encode_body(doc).unwrap();
    let back: T = signed::decode_body(&a).unwrap();
    assert_eq!(&back, doc);
    assert_eq!(signed::encode_body(&back).unwrap(), a, "encode → decode → encode is byte-identical");
}

fn sign_verify<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(kind: DocKind, doc: &T, f: &Fleet) {
    canonical(doc);
    let d = signed::sign_doc(kind, 7, doc, &f.fleet, 1234).unwrap();
    assert_eq!((d.kind, d.version, d.issued_ms), (kind, 7, 1234));
    assert_eq!(d.signer, f.fleet.public().fingerprint());
    assert_eq!(signed::verify_doc::<T>(&d, &f.fleet.public()).unwrap(), *doc);
    assert_eq!(signed::sign_doc(kind, 7, doc, &f.fleet, 1234).unwrap(), d, "deterministic");
    // the wire form (SignedDocWire) carries it intact
    let wire = rmp_serde::to_vec_named(&d).unwrap();
    let back: SignedDoc = rmp_serde::from_slice(&wire).unwrap();
    assert_eq!(signed::verify_doc::<T>(&back, &f.fleet.public()).unwrap(), *doc);
}

#[test]
fn docs_of_every_kind_sign_and_verify_canonically() {
    let f = fleet();
    sign_verify(DocKind::Roster, &f.roster, &f);
    sign_verify(DocKind::Policy, &policy(), &f);
    sign_verify(DocKind::Placement, &placement(3), &f);
    sign_verify(DocKind::Network, &network(), &f);
    sign_verify(DocKind::Placement, &Placement::default(), &f);
    // signing bytes: msgpack([1, kind, version, issued_ms, bin(sha256(body))])
    let d = signed::sign_doc(DocKind::Roster, 2, &f.roster, &f.fleet, 9).unwrap();
    let sb = signed::signing_bytes(&d);
    assert_eq!(sb[0], 0x95, "fixarray of 5");
    assert_eq!(sb[1], 0x01);
    assert_eq!(&sb[2..9], b"\xa6roster");
    assert_eq!(&sb[sb.len() - 34..sb.len() - 32], b"\xc4\x20", "sha is bin 32");
}

#[test]
fn tampered_or_foreign_docs_are_rejected() {
    let f = fleet();
    let pk = f.fleet.public();
    let d = signed::sign_doc(DocKind::Placement, 3, &placement(1), &f.fleet, 100).unwrap();
    let bad = |d: &SignedDoc| signed::verify_doc::<Placement>(d, &pk).unwrap_err();

    let mut t = d.clone();
    t.body = signed::encode_body(&placement(2)).unwrap();
    assert!(matches!(bad(&t), FleetError::BadSignature), "body");
    let mut t = d.clone();
    t.version = 4;
    assert!(matches!(bad(&t), FleetError::BadSignature), "version");
    let mut t = d.clone();
    t.kind = DocKind::Roster;
    assert!(matches!(bad(&t), FleetError::BadSignature), "kind");
    let mut t = d.clone();
    t.issued_ms = 101;
    assert!(matches!(bad(&t), FleetError::BadSignature), "issued_ms");
    let mut t = d.clone();
    t.sig = String::new();
    assert!(matches!(bad(&t), FleetError::Unsigned), "unsigned");
    let mut t = d.clone();
    t.sig.push('A');
    assert!(matches!(bad(&t), FleetError::BadSignature), "garbled sig");
    assert!(matches!(bad(&signed::unsigned_doc(DocKind::Placement, 3, &placement(1), 100).unwrap()), FleetError::Unsigned));

    // signed by another fleet key → bad signature (with its own signer, or claiming ours)
    let other = FleetKey::generate().unwrap();
    let mut foreign = signed::sign_doc(DocKind::Placement, 3, &placement(1), &other, 100).unwrap();
    assert!(matches!(bad(&foreign), FleetError::BadSignature));
    assert_eq!(foreign.signer, other.public().fingerprint());
    foreign.signer = pk.fingerprint();
    assert!(matches!(bad(&foreign), FleetError::BadSignature));
    assert_eq!(FleetError::BadSignature.reason(), Some(reason::BAD_SIGNATURE));
}

// ------------------------------------------------------------------ doc store

#[test]
fn doc_store_verifies_refuses_rollback_and_survives_reopen() {
    let f = fleet();
    let pk = f.fleet.public();
    let dir = tmp();
    let sdir = dir.path().join("fleet");
    let p = |v: u64, e: u64| signed::sign_doc(DocKind::Placement, v, &placement(e), &f.fleet, 1000 + v).unwrap();
    {
        let store = DocStore::open(&sdir).unwrap();
        #[cfg(unix)]
        assert_eq!(mode(&sdir), 0o700);
        assert!(store.pinned().is_none());
        assert!(matches!(store.accept(&p(1, 1), &pk), Err(FleetError::Key(_))), "nothing accepted before a pin");
        store.pin(&pk).unwrap();
        store.pin(&pk).unwrap();
        assert!(matches!(store.pin(&FleetKey::generate().unwrap().public()), Err(FleetError::FleetMismatch)));
        assert_eq!(store.pinned(), Some(pk.clone()));

        // v3 then v2 → Stale (rollback); v3 again → changed:false; v4 → changed
        let a = store.accept(&p(3, 3), &pk).unwrap();
        assert_eq!((a.kind, a.version, a.changed), (DocKind::Placement, 3, true));
        assert!(matches!(store.accept(&p(2, 2), &pk), Err(FleetError::Stale { have: 3, got: 2 })));
        let a = store.accept(&p(3, 3), &pk).unwrap();
        assert_eq!((a.version, a.changed), (3, false));
        // same version, different body → Stale
        assert!(matches!(store.accept(&p(3, 9), &pk), Err(FleetError::Stale { have: 3, got: 3 })));
        // same body re-issued later (other issued_ms, so other sig) is still idempotent
        let reissued = signed::sign_doc(DocKind::Placement, 3, &placement(3), &f.fleet, 99_999).unwrap();
        assert!(!store.accept(&reissued, &pk).unwrap().changed);
        assert_eq!(store.get(DocKind::Placement).unwrap(), p(3, 3), "the first copy is kept");
        let a = store.accept(&p(4, 4), &pk).unwrap();
        assert_eq!((a.version, a.changed), (4, true));

        // unverified docs never land, even if newer
        let mut forged = p(9, 9);
        forged.body = signed::encode_body(&placement(42)).unwrap();
        assert!(matches!(store.accept(&forged, &pk), Err(FleetError::BadSignature)));
        assert!(matches!(store.accept(&signed::unsigned_doc(DocKind::Placement, 9, &placement(9), 0).unwrap(), &pk), Err(FleetError::Unsigned)));
        let other = FleetKey::generate().unwrap();
        let foreign = signed::sign_doc(DocKind::Placement, 9, &placement(9), &other, 0).unwrap();
        assert!(matches!(store.accept(&foreign, &other.public()), Err(FleetError::FleetMismatch)), "only the pinned key");
        assert!(matches!(store.accept(&foreign, &pk), Err(FleetError::BadSignature)));
        assert_eq!(store.versions(), [(DocKind::Placement, 4)].into());

        // every kind
        store.accept(&signed::sign_doc(DocKind::Roster, 1, &f.roster, &f.fleet, 1).unwrap(), &pk).unwrap();
        store.accept(&signed::sign_doc(DocKind::Policy, 5, &policy(), &f.fleet, 1).unwrap(), &pk).unwrap();
        store.accept(&signed::sign_doc(DocKind::Network, 2, &network(), &f.fleet, 1).unwrap(), &pk).unwrap();
        assert_eq!(store.versions(), [(DocKind::Roster, 1), (DocKind::Policy, 5), (DocKind::Placement, 4), (DocKind::Network, 2)].into());
    }
    #[cfg(unix)]
    for name in ["placement.signed", "roster.signed", "policy.signed", "network.signed", "fleet.pub"] {
        assert_eq!(mode(&sdir.join(name)), 0o600, "{name}");
    }
    let mut names: Vec<_> = std::fs::read_dir(&sdir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["fleet.pub", "network.signed", "placement.signed", "policy.signed", "roster.signed"], "no temp files left");

    // reopen: pin and docs come back, still verified, rollback still refused
    let store = DocStore::open(&sdir).unwrap();
    assert_eq!(store.pinned(), Some(pk.clone()));
    assert_eq!(store.current::<Placement>(DocKind::Placement), Some((4, placement(4))));
    assert_eq!(store.current::<Roster>(DocKind::Roster), Some((1, f.roster.clone())));
    assert_eq!(store.current::<FleetPolicy>(DocKind::Policy), Some((5, policy())));
    assert_eq!(store.current::<NetworkConfig>(DocKind::Network), Some((2, network())));
    assert!(matches!(store.accept(&p(3, 3), &pk), Err(FleetError::Stale { have: 4, got: 3 })));
    drop(store);

    // corrupted stored files are ignored on open (with a warning), the rest load
    std::fs::write(sdir.join("roster.signed"), b"garbage").unwrap();
    let mut pol = std::fs::read(sdir.join("policy.signed")).unwrap();
    let n = pol.len();
    pol[n / 2] ^= 0x01; // a flipped bit inside the stored doc
    std::fs::write(sdir.join("policy.signed"), &pol).unwrap();
    // a placement doc swapped in under the network name: wrong kind
    std::fs::copy(sdir.join("placement.signed"), sdir.join("network.signed")).unwrap();
    let store = DocStore::open(&sdir).unwrap();
    assert!(store.get(DocKind::Roster).is_none(), "garbage ignored");
    assert!(store.get(DocKind::Policy).is_none(), "tampered doc fails re-verification");
    assert!(store.get(DocKind::Network).is_none(), "wrong kind ignored");
    assert_eq!(store.versions(), [(DocKind::Placement, 4)].into());
    // an ignored kind can be replaced by any verified version again
    store.accept(&signed::sign_doc(DocKind::Roster, 1, &f.roster, &f.fleet, 1).unwrap(), &pk).unwrap();
}

#[test]
fn doc_store_drops_docs_signed_by_anything_but_the_stored_pin() {
    let f = fleet();
    let dir = tmp();
    {
        let store = DocStore::open(dir.path()).unwrap();
        store.pin(&f.fleet.public()).unwrap();
        store.accept(&signed::sign_doc(DocKind::Roster, 2, &f.roster, &f.fleet, 1).unwrap(), &f.fleet.public()).unwrap();
    }
    // an attacker with file access swaps the pin: the stored doc no longer verifies
    let evil = FleetKey::generate().unwrap();
    std::fs::write(dir.path().join("fleet.pub"), evil.public().0).unwrap();
    let store = DocStore::open(dir.path()).unwrap();
    assert!(store.get(DocKind::Roster).is_none());
    // no pin at all: nothing is trusted
    std::fs::remove_file(dir.path().join("fleet.pub")).unwrap();
    let store2 = DocStore::open(dir.path()).unwrap();
    assert!(store2.pinned().is_none() && store2.versions().is_empty());
    drop(store);
    // a garbled pin is ignored like no pin
    std::fs::write(dir.path().join("fleet.pub"), "not a key").unwrap();
    assert!(DocStore::open(dir.path()).unwrap().pinned().is_none());
    // bad key text cannot be pinned
    let fresh = tmp();
    assert!(matches!(DocStore::open(fresh.path()).unwrap().pin(&PublicKey("AAAA".into())), Err(FleetError::Key(_))));
}

/// GH #6: `replace_pin` drops every doc of the old fleet (memory and disk) and
/// pins the new key; the same key or no pin drops nothing; bad key text changes nothing.
#[test]
fn doc_store_replace_pin_drops_the_old_fleet() {
    let f = fleet();
    let dir = tmp();
    let store = DocStore::open(dir.path()).unwrap();
    store.pin(&f.fleet.public()).unwrap();
    store.accept(&signed::sign_doc(DocKind::Roster, 3, &f.roster, &f.fleet, 1).unwrap(), &f.fleet.public()).unwrap();
    store.accept(&signed::sign_doc(DocKind::Placement, 2, &placement(1), &f.fleet, 1).unwrap(), &f.fleet.public()).unwrap();

    assert!(matches!(store.replace_pin(&PublicKey("AAAA".into())), Err(FleetError::Key(_))));
    assert_eq!(store.pinned(), Some(f.fleet.public()), "bad key text: nothing changed");
    assert!(!store.replace_pin(&f.fleet.public()).unwrap(), "same key: nothing dropped");
    assert_eq!(store.versions().len(), 2);

    let new = FleetKey::generate().unwrap();
    assert!(matches!(store.pin(&new.public()), Err(FleetError::FleetMismatch)), "pin never replaces");
    assert!(store.replace_pin(&new.public()).unwrap(), "another key: the old docs are dropped");
    assert_eq!(store.pinned(), Some(new.public()));
    assert!(store.versions().is_empty(), "{:?}", store.versions());
    assert!(!dir.path().join("roster.signed").exists() && !dir.path().join("placement.signed").exists());
    // v1 of the new fleet is accepted (no stale v3 held); the old fleet's docs are refused
    store.accept(&signed::sign_doc(DocKind::Roster, 1, &f.roster, &new, 2).unwrap(), &new.public()).unwrap();
    assert!(matches!(store.accept(&signed::sign_doc(DocKind::Roster, 9, &f.roster, &f.fleet, 3).unwrap(), &f.fleet.public()), Err(FleetError::FleetMismatch)));
    let reopened = DocStore::open(dir.path()).unwrap();
    assert_eq!((reopened.pinned(), reopened.versions().get(&DocKind::Roster).copied()), (Some(new.public()), Some(1)), "the new pin and doc survive a reopen");

    let fresh = tmp();
    let s = DocStore::open(fresh.path()).unwrap();
    assert!(!s.replace_pin(&new.public()).unwrap(), "no pin yet: a plain pin");
    assert_eq!(s.pinned(), Some(new.public()));
}

// ------------------------------------------------------------------ roster

#[test]
fn roster_queries_and_controller_edits() {
    let f = fleet();
    let r = &f.roster;
    assert_eq!(r.controls(), ["mac"]);
    assert_eq!(r.hubs(), ["atlas", "mac"]);
    assert_eq!(r.key_of("atlas"), Some(f.atlas.public()));
    assert_eq!(r.key_of("nope"), None);
    assert_eq!(r.machine("forge").unwrap().labels, set(&["agents"]));
    assert_eq!(r.fleet_key(), f.fleet.public());

    let k = MachineKey::generate().unwrap();
    let r2 = r.with_machine("devbox-7", machine(&k, &["gpu"], false, false));
    assert_eq!(r2.key_of("devbox-7"), Some(k.public()));
    assert!(r.machine("devbox-7").is_none(), "edits return a copy");
    let r3 = r2.set_labels("devbox-7", set(&["gpu", "linux"]));
    assert_eq!(r3.machine("devbox-7").unwrap().labels, set(&["gpu", "linux"]));
    assert_eq!(r3.set_labels("ghost", set(&["x"])), r3, "unknown name → unchanged");
    let r4 = r3.without_machine("devbox-7");
    assert_eq!(&r4, r);
    // an unenrolled entry (no key) has no key
    let r5 = r.with_machine("new", Machine::default());
    assert_eq!(r5.key_of("new"), None);
    // a bumped roster signs as the next version and the store takes it
    let dir = tmp();
    let store = DocStore::open(dir.path()).unwrap();
    store.pin(&f.fleet.public()).unwrap();
    store.accept(&signed::sign_doc(DocKind::Roster, 1, r, &f.fleet, 1).unwrap(), &f.fleet.public()).unwrap();
    let a = store.accept(&signed::sign_doc(DocKind::Roster, 2, &r2, &f.fleet, 2).unwrap(), &f.fleet.public()).unwrap();
    assert!(a.changed);
    assert_eq!(store.current::<Roster>(DocKind::Roster).unwrap().1.key_of("devbox-7"), Some(k.public()));
}

// ------------------------------------------------------------------ message signatures

fn msg() -> BusMsg {
    BusMsg {
        id: "01JABCDEF0123456789ABCDEFG".into(),
        topic: "beads.claim".into(),
        kind: BusKind::Request,
        from: "forge".into(),
        to: Some("role:beads-fleet/server".into()),
        data: Value::Map(vec![(Value::from("bead"), Value::from("mr-1")), (Value::from("n"), Value::from(3))]),
        durable: false,
        ttl_ms: 30_000,
        sent_ms: 1_700_000_000_123,
        hops: 0,
        app: "beads-fleet".into(),
        key: "01JKEY".into(),
        pv: 7,
        ..Default::default()
    }
}

#[test]
fn verify_msg_rejects_every_signed_field_flipped() {
    let f = fleet();
    let mut m = msg();
    msgsig::sign_msg(&mut m, &f.forge);
    assert!(m.sig.starts_with("ed25519:"));
    assert_eq!(msgsig::verify_msg(&m, &f.roster), Ok(()));
    let sig = m.sig.clone();
    msgsig::sign_msg(&mut m, &f.forge);
    assert_eq!(m.sig, sig, "deterministic: same key + msg → same sig");

    type Flip = (&'static str, fn(&mut BusMsg));
    let flips: [Flip; 12] = [
        ("id", |m| m.id.push('X')),
        ("app", |m| m.app = "other-app".into()),
        ("topic", |m| m.topic = "beads.drop".into()),
        ("kind", |m| m.kind = BusKind::Signal),
        ("from", |m| m.from = "atlas".into()),
        ("to", |m| m.to = Some("role:beads-fleet/worker".into())),
        ("data", |m| m.data = Value::Map(vec![(Value::from("bead"), Value::from("mr-2")), (Value::from("n"), Value::from(3))])),
        ("durable", |m| m.durable = true),
        ("ttl", |m| m.ttl_ms += 1),
        ("sent_ms", |m| m.sent_ms -= 1),
        ("key", |m| m.key = "01JKEZ".into()),
        ("pv", |m| m.pv = 8),
    ];
    for (name, flip) in flips {
        let mut t = m.clone();
        flip(&mut t);
        assert_ne!(msgsig::signing_bytes(&t), msgsig::signing_bytes(&m), "{name} is signed");
        assert_eq!(msgsig::verify_msg(&t, &f.roster), Err(reason::BAD_SIGNATURE), "{name}");
    }
    // other shapes of the same fields
    for t in [
        BusMsg { to: None, ..m.clone() },
        BusMsg { key: String::new(), ..m.clone() },
        BusMsg { app: String::new(), ..m.clone() },
        BusMsg { pv: 0, ..m.clone() },
        BusMsg { data: Value::Nil, ..m.clone() },
    ] {
        assert_eq!(msgsig::verify_msg(&t, &f.roster), Err(reason::BAD_SIGNATURE), "{t:?}");
    }

    // hops / route / local_done change in transit and still verify
    let mut t = m.clone();
    t.hops = 3;
    t.route = vec!["mac".into(), "atlas".into()];
    t.local_done = true;
    assert_eq!(msgsig::signing_bytes(&t), msgsig::signing_bytes(&m));
    assert_eq!(msgsig::verify_msg(&t, &f.roster), Ok(()));

    // unsigned / unknown signer / forged from / garbled sig
    assert_eq!(msgsig::verify_msg(&BusMsg { sig: String::new(), ..m.clone() }, &f.roster), Err(reason::UNSIGNED));
    assert_eq!(msgsig::verify_msg(&BusMsg { from: "devbox-9".into(), ..m.clone() }, &f.roster), Err(reason::NOT_IN_ROSTER));
    let unenrolled = f.roster.with_machine("devbox-9", Machine::default());
    assert_eq!(msgsig::verify_msg(&BusMsg { from: "devbox-9".into(), ..m.clone() }, &unenrolled), Err(reason::NOT_IN_ROSTER), "no key = not enrolled");
    let mut forged = BusMsg { from: "atlas".into(), ..m.clone() };
    msgsig::sign_msg(&mut forged, &f.forge); // forge signs a claim as atlas
    assert_eq!(msgsig::verify_msg(&forged, &f.roster), Err(reason::BAD_SIGNATURE));
    for sig in ["ed25519:", "ed25519:!!!", "rsa:AAAA", "garbage"] {
        assert_eq!(msgsig::verify_msg(&BusMsg { sig: sig.into(), ..m.clone() }, &f.roster), Err(reason::BAD_SIGNATURE), "{sig}");
    }
    // mac and atlas sign their own messages
    for (name, key) in [("mac", &f.mac), ("atlas", &f.atlas)] {
        let mut t = BusMsg { from: name.into(), ..msg() };
        msgsig::sign_msg(&mut t, key);
        assert_eq!(msgsig::verify_msg(&t, &f.roster), Ok(()), "{name}");
    }
    // signature survives the msgpack wire
    let wire = mmux_proto::value::to_msgpack(&m).unwrap();
    let back: BusMsg = mmux_proto::value::from_msgpack(&wire).unwrap();
    assert_eq!(msgsig::verify_msg(&back, &f.roster), Ok(()));
}

#[test]
fn signing_bytes_shape() {
    let m = msg();
    let b = msgsig::signing_bytes(&m);
    assert_eq!(b[0], 0x9d, "fixarray of 13");
    assert_eq!(b[1], 0x01, "version 1");
    let data = mmux_proto::value::to_msgpack(&m.data).unwrap();
    let sha = ring::digest::digest(&ring::digest::SHA256, &data);
    let mut needle = vec![0xc4, 0x20];
    needle.extend_from_slice(sha.as_ref());
    assert!(b.windows(needle.len()).any(|w| w == needle.as_slice()), "sha256(msgpack(data)) as bin 32");
}

fn arb_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Nil),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        ".{0,12}".prop_map(Value::from),
        proptest::collection::vec(any::<u8>(), 0..16).prop_map(Value::from),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            proptest::collection::vec(("[a-z]{1,6}", inner), 0..4).prop_map(|kv| Value::Map(kv.into_iter().map(|(k, v)| (Value::from(k), v)).collect())),
        ]
    })
}

prop_compose! {
    fn arb_msg()(
        id in "[0-9A-Z]{0,26}", app in "[a-z-]{0,12}", topic in "[a-z.]{0,16}", request in any::<bool>(),
        from in prop::sample::select(vec!["mac", "atlas", "forge"]), to in proptest::option::of("[a-z:/-]{0,20}"),
        data in arb_value(), durable in any::<bool>(), ttl_ms in any::<u64>(), sent_ms in any::<u64>(),
        hops in any::<u8>(), key in "[A-Za-z0-9._:-]{0,64}", pv in any::<u64>(), route in proptest::collection::vec("[a-z]{1,6}", 0..3),
    ) -> BusMsg {
        BusMsg { id, app, topic, kind: if request { BusKind::Request } else { BusKind::Signal }, from: from.into(), to, data, durable, ttl_ms, sent_ms, hops, key, pv, route, ..Default::default() }
    }
}

fn key_for<'a>(f: &'a Fleet, name: &str) -> &'a MachineKey {
    match name {
        "mac" => &f.mac,
        "atlas" => &f.atlas,
        _ => &f.forge,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn random_messages_round_trip_sign_verify(m in arb_msg(), hops in any::<u8>()) {
        let f = fleet();
        let mut m = m;
        let k = key_for(&f, &m.from).clone();
        msgsig::sign_msg(&mut m, &k);
        prop_assert_eq!(msgsig::verify_msg(&m, &f.roster), Ok(()));
        // through the wire and a hop later
        let wire = mmux_proto::value::to_msgpack(&m).unwrap();
        let mut back: BusMsg = mmux_proto::value::from_msgpack(&wire).unwrap();
        back.hops = hops;
        back.route.push("hub".into());
        prop_assert_eq!(msgsig::verify_msg(&back, &f.roster), Ok(()));
        // and the same message signed by someone else's key fails
        let other = if m.from == "forge" { &f.atlas } else { &f.forge };
        let mut wrong = m.clone();
        msgsig::sign_msg(&mut wrong, other);
        prop_assert_eq!(msgsig::verify_msg(&wrong, &f.roster), Err(reason::BAD_SIGNATURE));
    }

    #[test]
    fn random_doc_bodies_are_canonical_and_verify(nodes in proptest::collection::btree_map("[a-z]{1,8}", proptest::collection::btree_set("[a-z]{1,6}", 0..3), 0..6), version in any::<u64>(), issued in any::<u64>()) {
        let f = fleet();
        let roster = Roster { fleet: f.fleet.public().0, machines: nodes.into_iter().map(|(n, labels)| (n, Machine { sign_pub: f.mac.public().0, labels, ..Default::default() })).collect::<BTreeMap<_, _>>() };
        canonical(&roster);
        let d = signed::sign_doc(DocKind::Roster, version, &roster, &f.fleet, issued).unwrap();
        prop_assert_eq!(signed::verify_doc::<Roster>(&d, &f.fleet.public()).unwrap(), roster);
    }
}
