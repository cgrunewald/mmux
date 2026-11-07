//! Sealed secrets: ephemeral X25519 on both sides + HKDF-SHA256 (salt
//! `mmux-seal-v1`, info = aad) + ChaCha20-Poly1305 (CONTRACTS §8.3, §0 planner
//! 5; bead f26). aad = `"<app>/<node>/<name>"` ([`aad`]).
//!
//! ```text
//!  daemon (requester)                          control node (controller)
//!  EphemeralOpenKey::new() ─► (key, epk) ──►  mmux.secret.get{app, role, name, epk}
//!   key stays in memory, single use            authorize(roster, placement, policy, decl)
//!                                              seal(epk, aad, value): its own ephemeral key,
//!  open(key, &sealed, aad) ◄── {epk, nonce, ct, persist} ◄── random 96-bit nonce
//!   (key consumed: forward secrecy per request)
//! ```
//!
//! ring cannot import a stored X25519 scalar, so both sides are ephemeral:
//! a captured reply cannot be opened later, even with every key on disk.
//!
//! The key is consumed by [`open`]; a second open does not compile:
//!
//! ```compile_fail
//! let (k, epk) = mmux_fleet::seal::EphemeralOpenKey::new().unwrap();
//! let s = mmux_fleet::seal::seal(&epk, b"a/n/x", b"v").unwrap();
//! let _ = mmux_fleet::seal::open(k, &s, b"a/n/x");
//! let _ = mmux_fleet::seal::open(k, &s, b"a/n/x"); // use of moved value
//! ```

use base64::{engine::general_purpose::STANDARD_NO_PAD as B64, Engine};
use mmux_proto::{
    error::{ErrorCode, RpcError},
    fleet::{fleet_error, reason},
};
use ring::{
    aead, agreement, hkdf,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};

use crate::{
    consent::grants_for,
    error::{FleetError, Result},
    FleetPolicy, Grant, Placement, Roster, SecretDecl,
};

/// HKDF salt.
pub const SALT: &[u8] = b"mmux-seal-v1";
/// X25519 public key length.
const PUB_LEN: usize = 32;
/// ChaCha20-Poly1305 nonce length.
const NONCE_LEN: usize = 12;

/// A sealed value: sender's ephemeral public key, nonce, ciphertext (base64).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Sealed {
    pub epk: String,
    pub nonce: String,
    pub ct: String,
}

/// `mmux.secret.get` request data (daemon → control node). `role` is the
/// requesting instance's role (additive: empty = any role of the node).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretGetParams {
    pub app: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub role: String,
    pub name: String,
    /// The requester's ephemeral X25519 public key (base64).
    pub epk: String,
}

/// `mmux.secret.get` reply: the sealed value and whether the requester may
/// keep it on disk (`[[secrets]] persist = true`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretGetReply {
    #[serde(flatten)]
    pub sealed: Sealed,
    pub persist: bool,
}

/// The aad (and HKDF info) binding a sealed value to one app, node and name.
pub fn aad(app: &str, node: &str, name: &str) -> String { format!("{app}/{node}/{name}") }

/// The requester's single-use private key. Consumed by [`open`]; neither
/// `Clone` nor `Copy`, and its `Debug` shows nothing.
pub struct EphemeralOpenKey {
    key: agreement::EphemeralPrivateKey,
}

impl std::fmt::Debug for EphemeralOpenKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("EphemeralOpenKey(..)") }
}

impl EphemeralOpenKey {
    /// A new key and its public half (base64) to send with the request.
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> Result<(EphemeralOpenKey, String)> {
        let rng = SystemRandom::new();
        let key = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng).map_err(|_| seal_err("key generation failed"))?;
        let public = key.compute_public_key().map_err(|_| seal_err("public key failed"))?;
        Ok((EphemeralOpenKey { key }, B64.encode(public.as_ref())))
    }
}

fn seal_err(m: &str) -> FleetError { FleetError::Seal(m.to_owned()) }

fn b64(field: &str, s: &str) -> Result<Vec<u8>> { B64.decode(s.trim_end_matches('=')).map_err(|_| seal_err(&format!("{field} is not base64"))) }

fn public(field: &str, s: &str) -> Result<Vec<u8>> {
    let b = b64(field, s)?;
    if b.len() != PUB_LEN {
        return Err(seal_err(&format!("{field} is {} bytes (want {PUB_LEN})", b.len())));
    }
    Ok(b)
}

struct Len(usize);
impl hkdf::KeyType for Len {
    fn len(&self) -> usize { self.0 }
}

/// HKDF-SHA256(salt [`SALT`], ikm = shared, info = aad) → ChaCha20-Poly1305 key.
fn aead_key(shared: &[u8], aad: &[u8]) -> Result<aead::LessSafeKey> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, SALT).extract(shared);
    let info = [aad];
    let okm = prk.expand(&info, Len(32)).map_err(|_| seal_err("hkdf"))?;
    let mut k = [0u8; 32];
    okm.fill(&mut k).map_err(|_| seal_err("hkdf"))?;
    let unbound = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &k).map_err(|_| seal_err("aead key"))?;
    Ok(aead::LessSafeKey::new(unbound))
}

/// Seal `plaintext` to the requester's `recipient_epk` with a fresh sender
/// key and a random nonce (two seals of one value never look alike).
pub fn seal(recipient_epk: &str, aad: &[u8], plaintext: &[u8]) -> Result<Sealed> {
    let peer = public("epk", recipient_epk)?;
    let rng = SystemRandom::new();
    let sender = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng).map_err(|_| seal_err("key generation failed"))?;
    let sender_pub = sender.compute_public_key().map_err(|_| seal_err("public key failed"))?;
    let mut nonce = [0u8; NONCE_LEN];
    rng.fill(&mut nonce).map_err(|_| seal_err("rng"))?;
    let ct = agreement::agree_ephemeral(sender, &agreement::UnparsedPublicKey::new(&agreement::X25519, &peer), |shared| -> Result<Vec<u8>> {
        let key = aead_key(shared, aad)?;
        let mut buf = plaintext.to_vec();
        key.seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::from(aad), &mut buf).map_err(|_| seal_err("seal"))?;
        Ok(buf)
    })
    .map_err(|_| seal_err("key agreement failed"))??;
    Ok(Sealed { epk: B64.encode(sender_pub.as_ref()), nonce: B64.encode(nonce), ct: B64.encode(ct) })
}

/// Open with the single-use key. A wrong aad, another key, or any tampered
/// byte → `FleetError::Seal` (the message never contains the value).
pub fn open(key: EphemeralOpenKey, sealed: &Sealed, aad: &[u8]) -> Result<Vec<u8>> {
    let peer = public("sealed epk", &sealed.epk)?;
    let nonce: [u8; NONCE_LEN] = b64("nonce", &sealed.nonce)?.try_into().map_err(|_| seal_err("nonce is not 12 bytes"))?;
    let mut buf = b64("ct", &sealed.ct)?;
    agreement::agree_ephemeral(key.key, &agreement::UnparsedPublicKey::new(&agreement::X25519, &peer), |shared| -> Result<Vec<u8>> {
        let key = aead_key(shared, aad)?;
        let plain = key.open_in_place(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::from(aad), &mut buf).map_err(|_| seal_err("cannot open: wrong key, aad, or tampered"))?;
        Ok(plain.to_vec())
    })
    .map_err(|_| seal_err("key agreement failed"))?
}

/// The signed docs the controller decides with.
#[derive(Debug, Clone, Copy)]
pub struct SecretDocs<'a> {
    pub roster: &'a Roster,
    pub placement: &'a Placement,
    pub policy: &'a FleetPolicy,
}

/// The controller's rule for `mmux.secret.get` from `requester` (CONTRACTS
/// §8.3), checked before any value is read:
///
/// 1. `requester` is in the roster, else `PermissionDenied` `denied`;
/// 2. the signed consent for `app` grants `secrets:<name>` on `requester`
///    (minus revocations), else `PermissionDenied` `grant_missing`;
/// 3. `decl` (the app's `[[secrets]]` entry) exists and `requester` hosts,
///    per `placement` (committed), a role named in `decl.roles`; when `role`
///    is given it must be one of those roles and hosted there. Else
///    `PermissionDenied` `denied`.
pub fn authorize(docs: &SecretDocs<'_>, decl: Option<&SecretDecl>, requester: &str, req: &SecretGetParams) -> std::result::Result<(), RpcError> {
    let SecretDocs { roster, placement, policy } = *docs;
    let (app, role, name) = (req.app.as_str(), req.role.as_str(), req.name.as_str());
    let deny = |r: &str, m: String| fleet_error(ErrorCode::PermissionDenied, r, m);
    if requester.is_empty() || roster.machine(requester).is_none() {
        return Err(deny(reason::DENIED, format!("{requester:?} is not in the roster")));
    }
    let grant = Grant::Secrets(name.to_owned());
    if !policy.consent.get(app).is_some_and(|c| grants_for(c, requester).contains(&grant)) {
        return Err(deny(reason::GRANT_MISSING, format!("{app} has no `{grant}` grant on {requester}")));
    }
    let Some(decl) = decl.filter(|d| d.name == name) else {
        return Err(deny(reason::DENIED, format!("{app} declares no secret {name}")));
    };
    let hosts = |r: &str| placement.apps.get(app).and_then(|a| a.roles.get(r)).is_some_and(|rp| rp.committed && rp.nodes.iter().any(|n| n == requester));
    let ok = if role.is_empty() { decl.roles.iter().any(|r| hosts(r)) } else { decl.roles.iter().any(|r| r == role) && hosts(role) };
    if !ok {
        let who = if role.is_empty() { requester.to_owned() } else { format!("{app}/{role} on {requester}") };
        return Err(deny(reason::DENIED, format!("{who} hosts none of the roles secret {name} is for ({:?})", decl.roles)));
    }
    Ok(())
}
