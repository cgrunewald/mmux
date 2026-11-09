//! f26 sealed secrets (harness/apps/CONTRACTS.md §8.3, §0 planner 5):
//! ephemeral X25519 on both sides + HKDF-SHA256 + ChaCha20-Poly1305, and the
//! controller's authorization rule.
//!
//! cargo test -p mmux-fleet --test seal

use base64::{engine::general_purpose::STANDARD_NO_PAD as B64, Engine};
use mmux_fleet::{
    seal::{self, aad, authorize, EphemeralOpenKey, Sealed, SecretDocs, SecretGetParams},
    AppPlacement, Consent, FleetError, FleetPolicy, Grant, Machine, Placement, RolePlacement, Roster, SecretDecl,
};
use mmux_proto::{error::ErrorCode, fleet::reason_of};

const VALUE: &[u8] = b"pg://u:hunter2@db/prod";

fn flip(s: &str, i: usize) -> String {
    let mut b = B64.decode(s).unwrap();
    let i = i % b.len();
    b[i] ^= 1;
    B64.encode(b)
}

#[test]
fn round_trip() {
    let a = aad("demo", "atlas", "DB_TOKEN");
    assert_eq!(a, "demo/atlas/DB_TOKEN");
    let (k, epk) = EphemeralOpenKey::new().unwrap();
    assert_eq!(B64.decode(&epk).unwrap().len(), 32);
    let s = seal::seal(&epk, a.as_bytes(), VALUE).unwrap();
    assert_eq!(B64.decode(&s.nonce).unwrap().len(), 12, "96-bit nonce");
    assert_eq!(B64.decode(&s.ct).unwrap().len(), VALUE.len() + 16, "ct + tag");
    assert_ne!(s.epk, epk, "the sender uses its own ephemeral key");
    for field in [&s.epk, &s.nonce, &s.ct] {
        assert!(!field.contains("hunter2"));
    }
    assert_eq!(seal::open(k, &s, a.as_bytes()).unwrap(), VALUE);
    // empty values seal too
    let (k, epk) = EphemeralOpenKey::new().unwrap();
    let s = seal::seal(&epk, b"a/n/x", b"").unwrap();
    assert_eq!(seal::open(k, &s, b"a/n/x").unwrap(), b"");
    // the wire shape is the three base64 strings
    let j = serde_json::to_value(&s).unwrap();
    assert_eq!(j.as_object().unwrap().keys().cloned().collect::<Vec<_>>(), ["ct", "epk", "nonce"]);
}

#[test]
fn two_seals_of_the_same_value_differ() {
    let (_k, epk) = EphemeralOpenKey::new().unwrap();
    let a = seal::seal(&epk, b"demo/atlas/DB", VALUE).unwrap();
    let b = seal::seal(&epk, b"demo/atlas/DB", VALUE).unwrap();
    assert_ne!(a.nonce, b.nonce, "nonces are random");
    assert_ne!(a.epk, b.epk, "a fresh sender key per seal");
    assert_ne!(a.ct, b.ct, "two seals of one value must not look alike");
}

#[test]
fn wrong_aad_is_refused() {
    for wrong in ["demo/forge/DB", "other/atlas/DB", "demo/atlas/DB2", ""] {
        let (k, epk) = EphemeralOpenKey::new().unwrap();
        let s = seal::seal(&epk, b"demo/atlas/DB", VALUE).unwrap();
        let e = seal::open(k, &s, wrong.as_bytes()).unwrap_err();
        assert!(matches!(e, FleetError::Seal(_)), "{wrong:?}: {e}");
        assert!(!e.to_string().contains("hunter2"));
    }
}

#[test]
fn tampered_or_misaddressed_seals_are_refused() {
    let a = b"demo/atlas/DB";
    type Tamper = Box<dyn Fn(&Sealed) -> Sealed>;
    let cases: Vec<(&str, Tamper)> = vec![
        ("ct first byte", Box::new(|s| Sealed { ct: flip(&s.ct, 0), ..s.clone() })),
        ("ct tag byte", Box::new(|s| Sealed { ct: flip(&s.ct, usize::MAX - 1), ..s.clone() })),
        ("nonce", Box::new(|s| Sealed { nonce: flip(&s.nonce, 3), ..s.clone() })),
        ("sender epk", Box::new(|s| Sealed { epk: flip(&s.epk, 5), ..s.clone() })),
        ("truncated ct", Box::new(|s| Sealed { ct: B64.encode(&B64.decode(&s.ct).unwrap()[..10]), ..s.clone() })),
        ("short nonce", Box::new(|s| Sealed { nonce: B64.encode([0u8; 8]), ..s.clone() })),
        ("not base64", Box::new(|s| Sealed { ct: "!!".into(), ..s.clone() })),
        ("empty", Box::new(|_| Sealed::default())),
    ];
    for (what, tamper) in cases {
        let (k, epk) = EphemeralOpenKey::new().unwrap();
        let s = seal::seal(&epk, a, VALUE).unwrap();
        assert!(seal::open(k, &tamper(&s), a).is_err(), "{what} opened");
    }
    // sealed to someone else's key
    let (_k1, epk1) = EphemeralOpenKey::new().unwrap();
    let (k2, _epk2) = EphemeralOpenKey::new().unwrap();
    let s = seal::seal(&epk1, a, VALUE).unwrap();
    assert!(seal::open(k2, &s, a).is_err(), "another key opened it");
    // bad recipient keys are refused before sealing
    for bad in ["", "!!", &B64.encode([1u8; 16])] {
        assert!(matches!(seal::seal(bad, a, VALUE), Err(FleetError::Seal(_))), "{bad:?}");
    }
}

/// `EphemeralOpenKey` is neither `Clone` nor `Copy`: an open key cannot be
/// used twice (`open` takes it by value; the compile_fail doctest in
/// `seal.rs` shows the second use does not compile). This resolves only
/// when the type does not implement `Clone`.
#[test]
fn open_key_is_single_use_by_type() {
    trait AmbiguousIfClone<A> {
        fn check() {}
    }
    impl<T> AmbiguousIfClone<()> for T {}
    #[allow(dead_code)]
    struct IsClone;
    impl<T: Clone> AmbiguousIfClone<IsClone> for T {}
    <EphemeralOpenKey as AmbiguousIfClone<_>>::check();
    let (k, _) = EphemeralOpenKey::new().unwrap();
    assert_eq!(format!("{k:?}"), "EphemeralOpenKey(..)", "Debug shows no key material");
}

// ------------------------------------------------------------------ authorize

fn docs() -> (Roster, Placement, FleetPolicy) {
    let m = Machine { sign_pub: "k".into(), ..Default::default() };
    let roster = Roster { fleet: "f".into(), machines: [("atlas".to_owned(), m.clone()), ("forge".to_owned(), m.clone()), ("mac".to_owned(), Machine { control: true, ..m })].into() };
    let rp = |n: &[&str]| RolePlacement { nodes: n.iter().map(|s| s.to_string()).collect(), epoch: 1, committed: true };
    let placement = Placement {
        frozen_ms: 0,
        apps: [("demo".to_owned(), AppPlacement { bundle: "t".into(), roles: [("server".to_owned(), rp(&["atlas"])), ("worker".to_owned(), rp(&["forge"]))].into(), ..Default::default() })].into(),
    };
    let g = Grant::Secrets("DB".into());
    let consent = Consent { app: "demo".into(), version: "1".into(), grants: [("atlas".to_owned(), [g.clone()].into()), ("forge".to_owned(), [g].into())].into(), ..Default::default() };
    (roster, placement, FleetPolicy { rules: vec![], consent: [("demo".to_owned(), consent)].into() })
}

fn req(app: &str, role: &str, name: &str) -> SecretGetParams { SecretGetParams { app: app.into(), role: role.into(), name: name.into(), epk: String::new() } }

#[test]
fn authorize_needs_roster_grant_and_a_hosted_role() {
    let (roster, mut placement, mut policy) = docs();
    let decl = SecretDecl { name: "DB".into(), roles: vec!["server".into()], persist: false };
    let check = |p: &Placement, pol: &FleetPolicy, d: Option<&SecretDecl>, who: &str, r: SecretGetParams| {
        authorize(&SecretDocs { roster: &roster, placement: p, policy: pol }, d, who, &r).map_err(|e| (e.code, reason_of(&e).map(str::to_owned)))
    };
    let denied = Err((ErrorCode::PermissionDenied, Some("denied".to_owned())));
    let missing = Err((ErrorCode::PermissionDenied, Some("grant_missing".to_owned())));
    assert_eq!(check(&placement, &policy, Some(&decl), "atlas", req("demo", "server", "DB")), Ok(()));
    assert_eq!(check(&placement, &policy, Some(&decl), "atlas", req("demo", "", "DB")), Ok(()), "no role: any hosted role of the node");
    // forge has the grant but hosts only the worker
    assert_eq!(check(&placement, &policy, Some(&decl), "forge", req("demo", "worker", "DB")), denied);
    assert_eq!(check(&placement, &policy, Some(&decl), "forge", req("demo", "", "DB")), denied);
    // atlas asking as a role the secret is not for (it hosts server, but claims worker)
    assert_eq!(check(&placement, &policy, Some(&decl), "atlas", req("demo", "worker", "DB")), denied);
    // not in the roster
    assert_eq!(check(&placement, &policy, Some(&decl), "stranger", req("demo", "server", "DB")), denied);
    assert_eq!(check(&placement, &policy, Some(&decl), "", req("demo", "server", "DB")), denied);
    // no such declared secret / another app's secret
    assert_eq!(check(&placement, &policy, None, "atlas", req("demo", "server", "DB")), denied);
    assert_eq!(check(&placement, &policy, Some(&decl), "atlas", req("other", "server", "DB")), missing, "another app: no consent");
    let other = SecretDecl { name: "OTHER".into(), ..decl.clone() };
    assert_eq!(check(&placement, &policy, Some(&other), "atlas", req("demo", "server", "DB")), denied, "decl of another name");
    // revoked grant
    let c = policy.consent.get_mut("demo").unwrap();
    c.revoked.insert(("atlas".into(), Grant::Secrets("DB".into())));
    assert_eq!(check(&placement, &policy, Some(&decl), "atlas", req("demo", "server", "DB")), missing);
    policy.consent.get_mut("demo").unwrap().revoked.clear();
    // fenced during failover: not hosted
    placement.apps.get_mut("demo").unwrap().roles.get_mut("server").unwrap().committed = false;
    assert_eq!(check(&placement, &policy, Some(&decl), "atlas", req("demo", "server", "DB")), denied);
    // a grant for another secret does not cover this one
    let (_, placement, policy) = docs();
    assert_eq!(check(&placement, &policy, Some(&SecretDecl { name: "API".into(), ..decl }), "atlas", req("demo", "server", "API")), missing);
}
