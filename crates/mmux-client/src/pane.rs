//! [`PaneStream`]: one attached pane as an ordered event stream for a
//! terminal surface (Ghostty), plus its input/resize/detach.
//!
//! ```text
//! Snapshot{bytes, seq, cols, rows}   reset the surface (size it cols×rows), feed bytes
//! Data{bytes, seq}                   feed; seq is contiguous with the previous event
//! Reconnecting{reason}               keep showing the stale screen
//! Reconnected{resumed}               resumed=true: nothing was lost; false: a Snapshot came first
//! Exited{code, signal} | Detached{reason} | Failed{reason}   last event; then next() = None
//! ```
//!
//! The pump task owns the [`AttachedPane`] (its output survives reconnects:
//! `pane.attach{resume_seq}`, overlap trimmed by seq), so `next()` and
//! `input()` never wait on each other.

use std::{collections::HashMap, sync::Arc, time::Duration};

use mmux_core::conn::{AttachedPane, PaneOutput};
use mmux_proto::{ids::PaneId, model::ExitStatus};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex, Notify};

use crate::Error;

/// What the surface does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneEvent {
    /// Reset the terminal (or make a fresh one) at `cols`×`rows` and feed
    /// `bytes`: they rebuild the screen, scrollback, modes and cursor. Live
    /// [`PaneEvent::Data`] continues at byte offset `seq`.
    Snapshot { bytes: Vec<u8>, seq: u64, cols: u16, rows: u16 },
    /// Pane output starting at byte offset `seq` (contiguous: each byte once, in order).
    Data { bytes: Vec<u8>, seq: u64 },
    /// The connection dropped; input is refused until [`PaneEvent::Reconnected`].
    Reconnecting { reason: String },
    /// Back. `resumed = false`: the gap was too large, a Snapshot preceded this.
    Reconnected { resumed: bool },
    /// The daemon refused `bytes` of input (the pane's input queue stayed full).
    InputDropped { bytes: u64 },
    /// The pane's process ended. Last event.
    Exited { code: Option<i32>, signal: Option<i32> },
    /// This stream stopped (our `detach()`, the pane was killed, or the daemon closed it). Last event.
    Detached { reason: String },
    /// Gave up reconnecting (e.g. the phone was revoked). Last event.
    Failed { reason: String },
}

impl PaneEvent {
    pub fn is_terminal(&self) -> bool { matches!(self, PaneEvent::Exited { .. } | PaneEvent::Detached { .. } | PaneEvent::Failed { .. }) }
}

enum Cmd {
    Input(Vec<u8>, oneshot::Sender<Result<(), Error>>),
    Resize(u16, u16, oneshot::Sender<Result<(), Error>>),
    Detach(oneshot::Sender<Result<(), Error>>),
}

/// Exit statuses from `pane.exited` events, shared with every stream of a connection.
#[derive(Default)]
pub(crate) struct Exits {
    pub map: std::sync::Mutex<HashMap<PaneId, ExitStatus>>,
    pub changed: Notify,
}

impl Exits {
    pub fn record(&self, pane: PaneId, st: ExitStatus) {
        self.map.lock().unwrap().insert(pane, st);
        self.changed.notify_waiters();
    }

    /// The pane's status; waits briefly when the CLOSE raced ahead of the event.
    async fn wait(&self, pane: PaneId) -> Option<ExitStatus> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        loop {
            let n = self.changed.notified();
            if let Some(s) = self.map.lock().unwrap().get(&pane) {
                return Some(*s);
            }
            if tokio::time::timeout_at(deadline, n).await.is_err() {
                return None;
            }
        }
    }
}

/// One attached pane. Dropping it detaches (like [`PaneStream::detach`], without waiting).
pub struct PaneStream {
    pane: PaneId,
    events: AsyncMutex<mpsc::Receiver<PaneEvent>>,
    cmds: mpsc::Sender<Cmd>,
}

impl std::fmt::Debug for PaneStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "PaneStream({})", self.pane) }
}

impl PaneStream {
    /// `want`: the size the caller asked for; the first snapshot is refreshed
    /// once if the daemon had not applied it yet. `spawned`: a new pane (no
    /// daemon snapshot): a blank one is synthesized so every stream starts
    /// with Snapshot.
    pub(crate) fn start(ap: AttachedPane, want: Option<(u16, u16)>, spawned: bool, exits: Arc<Exits>, epoch: tokio::sync::watch::Receiver<u64>) -> Self {
        let pane = ap.pane;
        let (etx, erx) = mpsc::channel(256);
        let (ctx, crx) = mpsc::channel(64);
        if spawned {
            let (cols, rows) = want.unwrap_or((80, 24));
            let _ = etx.try_send(PaneEvent::Snapshot { bytes: Vec::new(), seq: 0, cols, rows });
        }
        tokio::spawn(pump(ap, etx, crx, want, exits, epoch));
        Self { pane, events: AsyncMutex::new(erx), cmds: ctx }
    }

    pub fn pane_id(&self) -> PaneId { self.pane }

    /// Next event; `None` after the last one ([`PaneEvent::is_terminal`]).
    pub async fn next(&self) -> Option<PaneEvent> { self.events.lock().await.recv().await }

    /// Keystrokes / paste, already encoded by the terminal (Ghostty's key
    /// encoder, bracketed paste). While reconnecting (or suspended) up to
    /// [`PENDING_INPUT_MAX`] bytes are kept and sent once the pane is back.
    pub async fn input(&self, bytes: &[u8]) -> Result<(), Error> {
        let (tx, rx) = oneshot::channel();
        self.cmds.send(Cmd::Input(bytes.to_vec(), tx)).await.map_err(|_| Error::Closed("pane stream ended".into()))?;
        rx.await.map_err(|_| Error::Closed("pane stream ended".into()))?
    }

    /// The surface's grid changed (rotation, keyboard, font size). Remembered
    /// and re-applied after a reconnect.
    pub async fn resize(&self, cols: u16, rows: u16) -> Result<(), Error> {
        let (tx, rx) = oneshot::channel();
        self.cmds.send(Cmd::Resize(cols, rows, tx)).await.map_err(|_| Error::Closed("pane stream ended".into()))?;
        rx.await.map_err(|_| Error::Closed("pane stream ended".into()))?
    }

    /// Stop following the pane (it keeps running on the host). The stream
    /// ends with [`PaneEvent::Detached`].
    pub async fn detach(&self) -> Result<(), Error> {
        let (tx, rx) = oneshot::channel();
        if self.cmds.send(Cmd::Detach(tx)).await.is_err() {
            return Ok(()); // already ended
        }
        rx.await.unwrap_or(Ok(()))
    }
}

/// Input typed while reconnecting is kept (up to this much) and sent once back.
pub const PENDING_INPUT_MAX: usize = 64 * 1024;

async fn pump(mut ap: AttachedPane, tx: mpsc::Sender<PaneEvent>, mut cmds: mpsc::Receiver<Cmd>, want: Option<(u16, u16)>, exits: Arc<Exits>, epoch: tokio::sync::watch::Receiver<u64>) {
    let pane = ap.pane;
    let mut refreshed = false;
    let mut online = true;
    // the connection this pane last (re)attached on; a newer epoch = we closed it
    let mut attached_epoch = *epoch.borrow();
    let mut pending: Vec<u8> = Vec::new();
    loop {
        tokio::select! {
            out = ap.recv() => {
                let Some(out) = out else {
                    let _ = tx.send(PaneEvent::Detached { reason: "connection closed".into() }).await;
                    return;
                };
                let ev = match out {
                    PaneOutput::Reset(s) => {
                        let mismatch = want.is_some_and(|(c, r)| (c, r) != (s.size.cols, s.size.rows));
                        let ev = PaneEvent::Snapshot { bytes: s.bytes, seq: s.seq, cols: s.size.cols, rows: s.size.rows };
                        if tx.send(ev).await.is_err() {
                            return;
                        }
                        // attach raced our pane.resize: fetch one snapshot at the asked size
                        if mismatch && !refreshed {
                            refreshed = true;
                            tokio::time::sleep(Duration::from_millis(30)).await;
                            if let Err(e) = ap.refresh().await {
                                tracing::debug!(pane = %pane, err = %e, "snapshot refresh after resize failed");
                            }
                        }
                        continue;
                    }
                    PaneOutput::Data { seq, bytes } => PaneEvent::Data { bytes: bytes.to_vec(), seq },
                    PaneOutput::Reconnecting(reason) => {
                        online = false;
                        PaneEvent::Reconnecting { reason }
                    }
                    PaneOutput::Reconnected { resumed } => {
                        online = true;
                        attached_epoch = *epoch.borrow();
                        if !pending.is_empty() {
                            let b = std::mem::take(&mut pending);
                            if let Err(e) = ap.input(&b).await {
                                tracing::debug!(pane = %pane, err = %e, bytes = b.len(), "queued input lost");
                            }
                        }
                        PaneEvent::Reconnected { resumed }
                    }
                    PaneOutput::InputDropped(bytes) => PaneEvent::InputDropped { bytes },
                    PaneOutput::Closed(r) if r.code.is_none() && r.message == "exited" => {
                        let st = exits.wait(pane).await.unwrap_or_default();
                        PaneEvent::Exited { code: st.code, signal: st.signal }
                    }
                    PaneOutput::Closed(r) => PaneEvent::Detached { reason: if r.message.is_empty() { "closed by the host".into() } else { r.message } },
                    PaneOutput::Failed(reason) => PaneEvent::Failed { reason },
                };
                let last = ev.is_terminal();
                if tx.send(ev).await.is_err() || last {
                    return;
                }
            }
            cmd = cmds.recv() => match cmd {
                None => return, // PaneStream dropped: AttachedPane's drop detaches
                Some(Cmd::Input(b, r)) => {
                    if *epoch.borrow() != attached_epoch {
                        online = false;
                    }
                    let res = if online { ap.input(&b).await.map_err(Error::from) } else { Err(Error::Closed("reconnecting".into())) };
                    let res = match res {
                        // offline: keep it for the reconnect (bounded; the oldest bytes go first)
                        Err(Error::Closed(_)) => {
                            online = false;
                            pending.extend_from_slice(&b);
                            if pending.len() > PENDING_INPUT_MAX {
                                let cut = pending.len() - PENDING_INPUT_MAX;
                                pending.drain(..cut);
                                let _ = tx.try_send(PaneEvent::InputDropped { bytes: cut as u64 });
                            }
                            Ok(())
                        }
                        r => r,
                    };
                    let _ = r.send(res);
                }
                Some(Cmd::Resize(c, rws, r)) => {
                    let _ = r.send(ap.resize(c, rws).await.map_err(Error::from));
                }
                Some(Cmd::Detach(r)) => {
                    // AttachedPane::detach drops the channel first (CLOSE = detach), so the
                    // daemon may already have let go: "not attached" is success too
                    let res = match ap.detach().await {
                        Err(e) if e.rpc_code() == Some(mmux_proto::error::ErrorCode::NotFound) => Ok(()),
                        r => r.map_err(Error::from),
                    };
                    let _ = tx.send(PaneEvent::Detached { reason: "detached".into() }).await;
                    let _ = r.send(res);
                    return;
                }
            }
        }
    }
}
