//! Chunked snapshots (review F1, docs/BUILD.md): a snapshot over 512 KiB
//! arrives as `Snapshot{bytes: first part, total_len, chunk_id}` in the
//! carrying message (`pane.attach` / `pane.snapshot` result, `pane.resync`
//! event), followed by `snapshot.chunk {chunk_id, offset, bytes, last}`
//! events, in order, before any DATA of that pane channel.
//!
//! The client reader feeds chunks here as they arrive; whoever holds the
//! partial snapshot calls [`Assembler::complete`] (via
//! `Client::complete_snapshot`) to get the whole one. Chunks may complete
//! before or after that call.

use std::collections::{HashMap, VecDeque};

use mmux_proto::{events::SnapshotChunk, methods::Snapshot};
use tokio::sync::oneshot;

/// Completed-but-unclaimed snapshots kept (bytes); oldest dropped beyond.
const DONE_CAP: usize = 64 << 20;

#[derive(Default)]
pub struct Assembler {
    /// chunk_id → (offset of the first chunk, bytes so far)
    partial: HashMap<u64, (u64, Vec<u8>)>,
    done: HashMap<u64, (u64, Vec<u8>)>,
    done_order: VecDeque<u64>,
    done_bytes: usize,
    waiters: HashMap<u64, oneshot::Sender<(u64, Vec<u8>)>>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SnapError {
    #[error("snapshot chunk {0}: gap or overlap at offset {1}")]
    Gap(u64, u64),
    #[error("snapshot {0}: got {1} bytes, expected {2}")]
    Length(u64, u64, u64),
}

impl Assembler {
    /// A `snapshot.chunk` event (reader task, in arrival order).
    pub fn feed(&mut self, c: SnapshotChunk) {
        let e = self.partial.entry(c.chunk_id).or_insert_with(|| (c.offset, Vec::new()));
        if e.0 + e.1.len() as u64 != c.offset {
            // out of order / duplicate: poison (complete() reports the gap)
            e.1.clear();
            e.0 = u64::MAX;
        } else {
            e.1.extend_from_slice(&c.bytes);
        }
        if c.last {
            let v = self.partial.remove(&c.chunk_id).unwrap();
            match self.waiters.remove(&c.chunk_id) {
                Some(w) => {
                    let _ = w.send(v);
                }
                None => {
                    self.done_bytes += v.1.len();
                    self.done.insert(c.chunk_id, v);
                    self.done_order.push_back(c.chunk_id);
                    while self.done_bytes > DONE_CAP {
                        let Some(old) = self.done_order.pop_front() else { break };
                        if let Some((_, b)) = self.done.remove(&old) {
                            self.done_bytes -= b.len();
                        }
                    }
                }
            }
        }
    }

    /// The rest of `chunk_id`: now if complete, else a receiver.
    #[allow(clippy::type_complexity)]
    pub fn claim(&mut self, chunk_id: u64) -> Result<(u64, Vec<u8>), oneshot::Receiver<(u64, Vec<u8>)>> {
        if let Some(v) = self.done.remove(&chunk_id) {
            self.done_bytes -= v.1.len();
            self.done_order.retain(|x| *x != chunk_id);
            return Ok(v);
        }
        let (tx, rx) = oneshot::channel();
        self.waiters.insert(chunk_id, tx);
        Err(rx)
    }
}

/// Join the inline part and the chunks; checks offsets and total length.
pub fn join(mut s: Snapshot, rest: (u64, Vec<u8>)) -> Result<Snapshot, SnapError> {
    let id = s.chunk_id.unwrap_or(0);
    let total = s.total_len.unwrap_or(0);
    if rest.0 != s.bytes.len() as u64 {
        return Err(SnapError::Gap(id, rest.0));
    }
    s.bytes.extend_from_slice(&rest.1);
    if s.bytes.len() as u64 != total {
        return Err(SnapError::Length(id, s.bytes.len() as u64, total));
    }
    s.total_len = None;
    s.chunk_id = None;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(id: u64, offset: u64, b: &[u8], last: bool) -> SnapshotChunk { SnapshotChunk { chunk_id: id, offset, bytes: b.to_vec(), last } }

    #[test]
    fn before_and_after_claim_and_errors() {
        let snap = |id| Snapshot { seq: 9, bytes: b"abc".to_vec(), total_len: Some(9), chunk_id: Some(id), ..Default::default() };
        let mut a = Assembler::default();
        // chunks complete before the claim
        a.feed(chunk(1, 3, b"def", false));
        a.feed(chunk(1, 6, b"ghi", true));
        let s = join(snap(1), a.claim(1).unwrap()).unwrap();
        assert_eq!((s.bytes.as_slice(), s.chunk_id, s.total_len), (&b"abcdefghi"[..], None, None));
        // claim first, chunks later
        let mut rx = a.claim(2).unwrap_err();
        a.feed(chunk(2, 3, b"def", false));
        assert!(rx.try_recv().is_err());
        a.feed(chunk(2, 6, b"ghi", true));
        assert_eq!(join(snap(2), rx.try_recv().unwrap()).unwrap().bytes, b"abcdefghi");
        // gap
        a.feed(chunk(3, 3, b"def", false));
        a.feed(chunk(3, 7, b"hi", true));
        assert!(join(snap(3), a.claim(3).unwrap()).is_err());
        // short
        a.feed(chunk(4, 3, b"de", true));
        assert_eq!(join(snap(4), a.claim(4).unwrap()), Err(SnapError::Length(4, 5, 9)));
    }
}
