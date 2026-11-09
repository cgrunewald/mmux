//! Bus message signatures (CONTRACTS §6.3; bead f04).
//!
//! `signing_bytes(msg) = msgpack([1, id, app, topic, kind, from, to,
//! sha256(msgpack(data)), durable, ttl_ms, sent_ms, key, pv])`; `kind` is its
//! serde string (`signal` / `request`), `to` nil or a string, the sha 32 raw
//! bytes (msgpack bin). `hops`, `route`, `local_done` and `sig` are not signed.

use mmux_proto::{fleet::reason, relay::BusMsg};

use crate::{
    keys::MachineKey,
    signed::{sha256, Bin},
    types::Roster,
};

/// The bytes the `from` machine signs. Empty only if `data` cannot be
/// encoded; [`sign_msg`] then leaves the message unsigned and [`verify_msg`]
/// rejects it.
pub fn signing_bytes(msg: &BusMsg) -> Vec<u8> {
    let Ok(data) = mmux_proto::value::to_msgpack(&msg.data) else { return Vec::new() };
    let sha = sha256(&data);
    let fields = (
        1u8,
        msg.id.as_str(),
        msg.app.as_str(),
        msg.topic.as_str(),
        msg.kind,
        msg.from.as_str(),
        msg.to.as_deref(),
        Bin(&sha),
        msg.durable,
        msg.ttl_ms,
        msg.sent_ms,
        msg.key.as_str(),
        msg.pv,
    );
    rmp_serde::to_vec(&fields).unwrap_or_default()
}

/// Set `msg.sig` with this machine's key.
pub fn sign_msg(msg: &mut BusMsg, key: &MachineKey) {
    let bytes = signing_bytes(msg);
    msg.sig = if bytes.is_empty() { String::new() } else { key.sign(&bytes) };
}

/// Check `msg.sig` against `msg.from`'s roster key. Errors are §13 reasons:
/// `unsigned`, `not_in_roster`, `bad_signature`.
pub fn verify_msg(msg: &BusMsg, roster: &Roster) -> Result<(), &'static str> {
    if msg.sig.is_empty() {
        return Err(reason::UNSIGNED);
    }
    let key = roster.key_of(&msg.from).ok_or(reason::NOT_IN_ROSTER)?;
    let bytes = signing_bytes(msg);
    if bytes.is_empty() {
        return Err(reason::BAD_SIGNATURE);
    }
    key.verify(&bytes, &msg.sig).map_err(|_| reason::BAD_SIGNATURE)
}
