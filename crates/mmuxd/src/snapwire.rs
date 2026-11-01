//! Snapshots larger than a frame (review F1). A 400x120 truecolor screen
//! alone is ~1.8 MB, over the 1 MiB frame cap, so snapshots are chunked:
//!
//! - The message carrying the snapshot (`pane.attach` / `pane.snapshot`
//!   result, `pane.resync` event) holds the first [`INLINE`] bytes in
//!   `snapshot.bytes` plus `Snapshot.total_len` (full byte length) and
//!   `Snapshot.chunk_id`. Both are absent (= complete) for small snapshots.
//! - The remaining bytes follow as CTRL events, topic `snapshot.chunk`,
//!   `{chunk_id, offset, bytes, last}`, in order. They are sent to the
//!   requesting connection regardless of `host.subscribe`, immediately after
//!   the carrying frame, before any DATA for that pane channel.
//! - The client appends chunks until `offset + len(bytes) == total_len`
//!   (`last == true`), then feeds the whole snapshot.

use std::sync::atomic::{AtomicU64, Ordering};

use mmux_proto::{
    envelope::{Envelope, Event},
    events::{EventData, SnapshotChunk},
    frame::Frame,
    methods::Snapshot,
};

/// Snapshot bytes kept inline in the carrying message.
pub const INLINE: usize = 512 * 1024;
/// Bytes per `snapshot.chunk` event.
pub const CHUNK: usize = 768 * 1024;
pub const TOPIC: &str = "snapshot.chunk";

static NEXT: AtomicU64 = AtomicU64::new(1);

/// The part of a snapshot that did not fit inline.
#[derive(Debug)]
pub struct Rest {
    pub chunk_id: u64,
    pub offset: usize,
    pub bytes: Vec<u8>,
}

/// Truncate `snap.bytes` to [`INLINE`] and set `total_len` / `chunk_id`;
/// returns the remainder if any.
pub fn split(snap: &mut Snapshot) -> Option<Rest> {
    if snap.bytes.len() <= INLINE {
        return None;
    }
    let chunk_id = NEXT.fetch_add(1, Ordering::Relaxed);
    snap.total_len = Some(snap.bytes.len() as u64);
    snap.chunk_id = Some(chunk_id);
    let bytes = snap.bytes.split_off(INLINE);
    Some(Rest { chunk_id, offset: INLINE, bytes })
}

/// `snapshot.chunk` CTRL frames for `rest`.
pub fn frames(rest: Rest) -> Vec<Frame> {
    let mut out = Vec::new();
    let n = rest.bytes.len();
    let mut off = 0;
    while off < n {
        let end = (off + CHUNK).min(n);
        let data = EventData::SnapshotChunk(SnapshotChunk {
            chunk_id: rest.chunk_id,
            offset: (rest.offset + off) as u64,
            bytes: rest.bytes[off..end].to_vec(),
            last: end == n,
        });
        match Event::from_data(&data).and_then(|e| Frame::ctrl(&Envelope::Event(e))) {
            Ok(f) => out.push(f),
            Err(e) => tracing::error!("snapshot chunk encode: {e}"),
        }
        off = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_annotate_and_reassemble() {
        let full: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
        let mut s = Snapshot { seq: 7, bytes: full.clone(), ..Default::default() };
        let rest = split(&mut s).unwrap();
        assert_eq!(s.bytes.len(), INLINE);
        assert_eq!(s.total_len, Some(full.len() as u64));
        let id = rest.chunk_id;
        assert_eq!(s.chunk_id, Some(id));
        let fs = frames(rest);
        assert_eq!(fs.len(), 2);
        let mut got = s.bytes.clone();
        for f in &fs {
            assert!(f.wire_len() <= mmux_proto::frame::MAX_FRAME_LEN);
            let Ok(Envelope::Event(e)) = f.envelope() else { panic!() };
            assert_eq!(e.topic, TOPIC);
            let c = e.decode::<mmux_proto::events::t::SnapshotChunk>().unwrap();
            assert_eq!(c.chunk_id, id);
            assert_eq!(c.offset, got.len() as u64);
            got.extend_from_slice(&c.bytes);
        }
        assert_eq!(got, full);
        let mut small = Snapshot { bytes: vec![1; 10], ..Default::default() };
        assert!(split(&mut small).is_none());
    }
}
