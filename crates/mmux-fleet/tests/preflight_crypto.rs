//! Preflight (orchestrator-owned, harness/apps/CONTRACTS.md §11): ring gives us
//! Ed25519 (fleet + machine signatures) and X25519 + HKDF + ChaCha20-Poly1305
//! (sealed secrets), with no new crypto dependency.
//!
//! cargo test -p mmux-fleet --test preflight_crypto

use ring::{
    aead, agreement, hkdf,
    rand::SystemRandom,
    signature::{self, Ed25519KeyPair, KeyPair},
};

#[test]
fn ed25519_sign_verify_and_tamper() {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let msg = b"roster v9: atlas forge devbox-7";
    let sig = kp.sign(msg);
    assert_eq!(sig.as_ref().len(), 64);
    assert_eq!(kp.public_key().as_ref().len(), 32);
    let pk = signature::UnparsedPublicKey::new(&signature::ED25519, kp.public_key().as_ref().to_vec());
    pk.verify(msg, sig.as_ref()).expect("valid signature");
    let mut bad = msg.to_vec();
    bad[0] ^= 1;
    assert!(pk.verify(&bad, sig.as_ref()).is_err(), "tampered message verified");
    // Reload from the stored pkcs8 bytes: same public key.
    let again = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    assert_eq!(again.public_key().as_ref(), kp.public_key().as_ref());
    // Deterministic: same key + message = same signature (canonical docs sign stably).
    assert_eq!(again.sign(msg).as_ref(), sig.as_ref());
}

struct Len(usize);
impl hkdf::KeyType for Len {
    fn len(&self) -> usize { self.0 }
}

fn key_from(shared: &[u8], info: &[u8]) -> aead::LessSafeKey {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, b"mmux-seal-v1").extract(shared);
    let infos = [info];
    let okm = prk.expand(&infos, Len(32)).unwrap();
    let mut k = [0u8; 32];
    okm.fill(&mut k).unwrap();
    aead::LessSafeKey::new(aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &k).unwrap())
}

#[test]
fn x25519_hkdf_chacha_seal_open() {
    let rng = SystemRandom::new();
    // ring has no static X25519 keys (no import of stored scalars), so the contract
    // (§8 secrets) uses ephemeral keys on both sides: the requesting daemon puts a
    // fresh public key in its signed `secret.get`, keeps the private key in memory,
    // and the Mac seals the reply to it with its own ephemeral key. This is that flow.
    let recipient = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng).unwrap();
    let recipient_pub = recipient.compute_public_key().unwrap();
    let sender = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng).unwrap();
    let sender_pub = sender.compute_public_key().unwrap();

    let info = b"beads-fleet/server:DB_TOKEN";
    let sealed = agreement::agree_ephemeral(sender, &agreement::UnparsedPublicKey::new(&agreement::X25519, recipient_pub.as_ref()), |shared| {
        let key = key_from(shared, info);
        let mut buf = b"s3cr3t-value".to_vec();
        let nonce = aead::Nonce::assume_unique_for_key([7u8; 12]);
        key.seal_in_place_append_tag(nonce, aead::Aad::from(info), &mut buf).unwrap();
        buf
    })
    .unwrap();
    assert_ne!(&sealed[..12], b"s3cr3t-value");

    let opened = agreement::agree_ephemeral(recipient, &agreement::UnparsedPublicKey::new(&agreement::X25519, sender_pub.as_ref()), |shared| {
        let key = key_from(shared, info);
        let mut buf = sealed.clone();
        let nonce = aead::Nonce::assume_unique_for_key([7u8; 12]);
        key.open_in_place(nonce, aead::Aad::from(info), &mut buf).map(|p| p.to_vec())
    })
    .unwrap();
    assert_eq!(opened.unwrap(), b"s3cr3t-value");
}

#[test]
fn sha256_and_base64_for_fingerprints() {
    use base64::Engine;
    let d = ring::digest::digest(&ring::digest::SHA256, b"abc");
    let hex: String = d.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    let b = base64::engine::general_purpose::STANDARD_NO_PAD.encode(d.as_ref());
    assert_eq!(base64::engine::general_purpose::STANDARD_NO_PAD.decode(&b).unwrap(), d.as_ref());
}
