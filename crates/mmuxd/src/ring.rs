//! Replay ring buffer (§5): the last `cap` bytes of pane output, addressed
//! by the pane's running byte offset (`seq`).

use std::collections::VecDeque;

pub const DEFAULT_RING: usize = 256 * 1024;

#[derive(Debug)]
pub struct Ring {
    buf: VecDeque<u8>,
    cap: usize,
    end: u64,
}

impl Ring {
    pub fn new(cap: usize) -> Self { Self::with_start(cap, 0) }

    /// Empty ring whose first byte will have offset `start`.
    pub fn with_start(cap: usize, start: u64) -> Self { Self { buf: VecDeque::with_capacity(cap.min(1 << 20)), cap, end: start } }

    /// Append output; `end_seq` advances by `bytes.len()`.
    pub fn push(&mut self, bytes: &[u8]) {
        self.end += bytes.len() as u64;
        let bytes = if bytes.len() > self.cap { &bytes[bytes.len() - self.cap..] } else { bytes };
        let over = (self.buf.len() + bytes.len()).saturating_sub(self.cap);
        self.buf.drain(..over);
        self.buf.extend(bytes);
    }

    /// Offset one past the last byte (= the pane's current seq).
    pub fn end_seq(&self) -> u64 { self.end }

    /// Offset of the oldest byte still held.
    pub fn start_seq(&self) -> u64 { self.end - self.buf.len() as u64 }

    /// Bytes from `seq` to the end, if `seq` is still in the buffer
    /// (`start_seq ..= end_seq`).
    pub fn since(&self, seq: u64) -> Option<Vec<u8>> {
        if seq < self.start_seq() || seq > self.end {
            return None;
        }
        let skip = (seq - self.start_seq()) as usize;
        Some(self.buf.range(skip..).copied().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_window() {
        let mut r = Ring::new(8);
        r.push(b"abcd");
        assert_eq!(r.since(0).unwrap(), b"abcd");
        assert_eq!(r.since(2).unwrap(), b"cd");
        assert_eq!(r.since(4).unwrap(), b"");
        assert!(r.since(5).is_none());
        r.push(b"efghij");
        assert_eq!((r.start_seq(), r.end_seq()), (2, 10));
        assert!(r.since(1).is_none());
        assert_eq!(r.since(2).unwrap(), b"cdefghij");
        r.push(b"0123456789AB");
        assert_eq!((r.start_seq(), r.end_seq()), (14, 22));
        assert_eq!(r.since(14).unwrap(), b"456789AB");
    }
}
