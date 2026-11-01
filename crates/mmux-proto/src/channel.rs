//! Channel ids. Channel 0 is reserved for CTRL; pane / FETCH / PORTFWD
//! channels are allocated per connection by the side that owns the
//! connection's channel space (the daemon, see `pane.spawn` / `pane.attach`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChannelId(pub u32);

impl ChannelId {
    /// The CTRL channel.
    pub const CTRL: ChannelId = ChannelId(0);
    pub const fn is_ctrl(self) -> bool { self.0 == 0 }
}

impl std::fmt::Display for ChannelId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "ch{}", self.0) }
}

/// Per-connection allocator. Ids are handed out monotonically starting at 1
/// and never reused within a connection, so late frames for a closed channel
/// can't be confused with a new one.
#[derive(Debug, Clone)]
pub struct ChannelAllocator {
    next: u32,
}

impl Default for ChannelAllocator {
    fn default() -> Self { Self { next: 1 } }
}

impl ChannelAllocator {
    pub fn new() -> Self { Self::default() }

    /// Next free channel, or `None` when the u32 space is exhausted
    /// (the connection must then be re-established).
    pub fn allocate(&mut self) -> Option<ChannelId> {
        if self.next == 0 {
            return None; // wrapped
        }
        let id = ChannelId(self.next);
        self.next = self.next.wrapping_add(1);
        Some(id)
    }
}
