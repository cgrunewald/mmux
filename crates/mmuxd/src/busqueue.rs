//! Durable bus messages waiting for the relay (docs/relay.html "Durable
//! delivery"): `<state_dir>/bus/queue.jsonl`, replayed on open, compacted like
//! the journal. A message stays until `bus.ack` or its TTL.
//!
//! stub: bead 04 (04-durable).
#![allow(dead_code)] // stub: bead 04

use std::{io, path::Path};

use mmux_proto::relay::BusMsg;

pub struct BusQueue {
    msgs: Vec<BusMsg>,
}

impl BusQueue {
    /// Open (or create) the queue in `dir`.
    pub fn open(_dir: &Path) -> io::Result<BusQueue> {
        Ok(BusQueue { msgs: Vec::new() }) // stub: bead 04
    }

    /// Append durably.
    pub fn push(&mut self, _msg: &BusMsg) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "durable queue not implemented")) // stub: bead 04
    }

    /// Drop delivered / refused ids (unknown ids are ignored).
    pub fn ack(&mut self, _ids: &[String]) {
        // stub: bead 04
    }

    /// Unacked, unexpired messages, oldest first (expired ones are dropped).
    pub fn pending(&mut self, _now_ms: u64) -> Vec<BusMsg> {
        Vec::new() // stub: bead 04
    }

    pub fn len(&self) -> usize { self.msgs.len() }

    pub fn is_empty(&self) -> bool { self.msgs.is_empty() }
}
