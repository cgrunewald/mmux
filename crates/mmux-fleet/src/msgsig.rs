//! Bus message signatures (CONTRACTS §6.3; bead f04).
//!
//! `signing_bytes(msg) = msgpack([1, id, app, topic, kind, from, to,
//! sha256(msgpack(data)), durable, ttl_ms, sent_ms, key, pv])`; `hops` and
//! `route` are not signed.

use mmux_proto::{fleet::reason, relay::BusMsg};

use crate::{keys::MachineKey, types::Roster};

/// The bytes the `from` machine signs.
pub fn signing_bytes(msg: &BusMsg) -> Vec<u8> {
    // stub: f04
    let _ = msg;
    Vec::new()
}

/// Set `msg.sig` with this machine's key.
pub fn sign_msg(msg: &mut BusMsg, key: &MachineKey) {
    // stub: f04
    let _ = (msg, key);
}

/// Check `msg.sig` against `msg.from`'s roster key. Errors are §13 reasons:
/// `unsigned`, `not_in_roster`, `bad_signature`.
pub fn verify_msg(msg: &BusMsg, roster: &Roster) -> Result<(), &'static str> {
    // stub: f04 (fails closed until then)
    let _ = roster;
    if msg.sig.is_empty() {
        Err(reason::UNSIGNED)
    } else {
        Err(reason::BAD_SIGNATURE)
    }
}
