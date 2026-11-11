//! Pane actor (§5, task D2; persistence hooks for §15 Y5): one tokio task per pane.
//!
//! ```text
//! master readable → read ≤64 KiB → vt.feed → write vt replies back to the PTY
//!                 → OSC 133/1337 marks, title, cwd, bell → events (+ Dirty note → journal)
//!                 → ring.push, seq += n → push to every subscriber's queue (never blocks)
//! INPUT           → write master (non-blocking, queued)
//! resize          → vt.resize + TIOCSWINSZ
//! EOF/EIO         → waitpid → pane.exited{status}, CLOSE every subscriber
//! tick (100 ms)   → pane.program, child reaping, screen save (2 s idle / ≤ every 30 s)
//!                 → agent-watched panes only: activity / screen-tail notes (agents::screen)
//! ```
//!
//! Attach is handled inside the actor so `(snapshot | replay, seq,
//! subscriber registration)` is atomic with respect to output.

use std::{
    collections::HashMap,
    os::fd::{AsRawFd, OwnedFd, RawFd},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use bytes::{Bytes, BytesMut};
use mmux_proto::{
    envelope::{Envelope, Event},
    events::{self, EventData},
    frame::Frame,
    ids::{PaneId, SessionId},
    methods::{AttachStart, Snapshot},
    model::{ExitStatus, Pane, PaneState, Size},
    stream::CloseReason,
    value::to_value,
    ChannelId,
};
use tokio::{
    io::unix::AsyncFd,
    sync::{broadcast, mpsc, oneshot},
};

use crate::{
    osc::{self, Mark, OscScanner},
    outq::ConnOut,
    pty::{self, ReadResult},
    ring::{Ring, DEFAULT_RING},
    vtstore,
};

/// Scrollback kept by the daemon emulator (§5 default 5k lines).
pub const SCROLLBACK_LINES: usize = 5000;
/// Snapshots larger than this are retried with less scrollback so they fit
/// a 1 MiB CTRL frame.
pub const SNAPSHOT_MAX: usize = 900 * 1024;
const READ_CHUNK: usize = 64 * 1024;
/// Program (foreground pgrp) and exit polling period while the pane is hot…
const TICK: Duration = Duration::from_millis(100);
/// …i.e. within this long of its last output or input. After that the actor
/// sleeps until a deadline (screen save, startup input), SIGCHLD, I/O, or the
/// [`IDLE_POLL`] safety net, so idle panes cost ~nothing (H3 / W8: 100 idle
/// panes went from 1000 wakeups/s to ~10).
const HOT: Duration = Duration::from_secs(3);
/// Idle safety net for a foreground-program change that comes with no I/O.
const IDLE_POLL: Duration = Duration::from_secs(10);
/// Screen save: after this much output silence…
pub const SAVE_IDLE: Duration = Duration::from_secs(2);
/// …or at most this often while output continues.
pub const SAVE_MAX_INTERVAL: Duration = Duration::from_secs(30);
/// Startup input (restore commands) is sent at the first prompt, or after this.
const STARTUP_INPUT_TIMEOUT: Duration = Duration::from_secs(3);

/// A connection's view of a pane channel.
#[derive(Debug, Clone)]
pub struct Subscriber {
    pub out: Arc<ConnOut>,
    pub channel: ChannelId,
}

#[derive(Debug)]
pub enum PaneCmd {
    Input(Bytes),
    Attach { sub: Subscriber, resume_seq: Option<u64>, reply: oneshot::Sender<AttachStart> },
    Detach { conn: u64, channel: ChannelId },
    Resync { conn: u64, channel: ChannelId },
    Resize(Size),
    Snapshot(oneshot::Sender<Snapshot>),
    Signal(i32),
    /// Write the screen file now (shutdown). Replies when done.
    SaveNow(oneshot::Sender<()>),
    /// The pane was removed: close subscribers, hang up, reap.
    Shutdown,
    /// Re-exec handoff (H1): stop without hanging up; hand back the master
    /// (CLOEXEC cleared), pid, seq and the full emulator state.
    Handoff(oneshot::Sender<crate::handoff::Frozen>),
    /// The agent registry marks (`Some`) or unmarks (`None`) this pane as an
    /// agent: only marked panes send `PaneNote::AgentScreen` (a06).
    AgentWatch(Option<crate::agents::screen::Watch>),
}

/// Notes from actors to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneNote {
    Exited(PaneId),
    /// Journaled metadata (title, cwd, command, program, size) changed.
    Dirty(PaneId),
    /// OSC 1337;MmuxOpen=<target> from the pane's output (R-OPEN).
    Open(PaneId, String),
    /// OSC 7501 agent status from the pane's output (h10).
    AgentStatus(PaneId, mmux_proto::labels::AgentState, Option<String>),
    /// OSC 7501 `ended=1`: the agent's session ended (its hook said so).
    AgentEnded(PaneId, Option<String>),
    /// Output activity and the last non-blank screen lines (agents heuristics; sent by a06).
    /// `output_bytes`: non-echo output bytes in the last `active_window_ms` (engine `Obs::Screen`).
    AgentScreen { pane: PaneId, active: bool, output_bytes: u64, last_output_ms: u64, last_input_ms: u64, tail: Vec<String> },
}

/// Mutable pane metadata shared between the actor and the daemon.
#[derive(Debug, Clone, Default)]
pub struct PaneInfo {
    /// `pane.last_command` (OSC 1337;MmuxCmd) and `pane.command_running`
    /// (between OSC 133;C and D) feed restore's "was running" (§15).
    pub pane: Pane,
    pub seq: u64,
    /// Screen file path (None: never saved, e.g. scrollback opt-out / private).
    pub vt_path: Option<PathBuf>,
    /// Scrollback lines written to the screen file.
    pub max_lines: usize,
}

impl PaneInfo {
    pub fn saving(&self) -> bool { self.vt_path.is_some() && !self.pane.private }
}

/// A client's size request + activity for the latest-active size policy.
#[derive(Debug, Clone, Copy, Default)]
pub struct View {
    pub size: Option<Size>,
    pub active_at: u64,
}

#[derive(Debug)]
pub struct PaneHandle {
    pub id: PaneId,
    pub session: SessionId,
    pub info: Arc<Mutex<PaneInfo>>,
    pub tx: mpsc::UnboundedSender<PaneCmd>,
    /// conn id → view.
    pub views: Mutex<HashMap<u64, View>>,
    /// `pane.kill` was called: drop the pane once it exits.
    pub remove_on_exit: AtomicBool,
    /// Activity tick of the last focus/input (nvim.open routing).
    pub focused_at: AtomicU64,
    /// Input bytes queued for the PTY (in the command channel + not yet
    /// written), bounded by [`INPUT_CAP`] (review F8).
    pub input_queued: Arc<AtomicUsize>,
    /// Size of the last `Resize` queued to the actor (or the spawn size).
    /// `info.pane.size` lags queued commands, so it can't decide whether a
    /// resize is redundant (see [`PaneHandle::request_size`]).
    pub size_sent: Mutex<Size>,
}

/// Max input bytes queued per pane; further INPUT is refused until the
/// program reads (a stopped job can't make the daemon grow without bound).
pub const INPUT_CAP: usize = 1 << 20;

impl PaneHandle {
    pub fn send(&self, c: PaneCmd) -> bool { self.tx.send(c).is_ok() }

    /// Queue input unless [`INPUT_CAP`] bytes are already waiting. `false`:
    /// refused (backpressure) or the pane is gone.
    pub fn try_input(&self, b: Bytes) -> bool {
        let n = b.len();
        let prev = self.input_queued.fetch_add(n, Ordering::AcqRel);
        if prev + n > INPUT_CAP && prev > 0 {
            self.input_queued.fetch_sub(n, Ordering::AcqRel);
            return false;
        }
        if !self.send(PaneCmd::Input(b)) {
            self.input_queued.fetch_sub(n, Ordering::AcqRel);
            return false;
        }
        true
    }
    pub fn snapshot_info(&self) -> PaneInfo { self.info.lock().unwrap().clone() }

    /// Start (`Some`, or retime) / stop (`None`) agent activity + screen-tail
    /// notes for this pane. `false`: the pane is gone. Not kept across handoff.
    pub fn agent_watch(&self, w: Option<crate::agents::screen::Watch>) -> bool { self.send(PaneCmd::AgentWatch(w)) }

    /// Queue `Resize(want)` unless `want` is already the last size queued.
    /// Compared against what was *sent*, not `info.pane.size`: the actor
    /// updates that only when it handles the command, so A→B→A with B still
    /// queued would see "already A" and drop the final resize (pane left at B).
    pub fn request_size(&self, want: Size) {
        let mut sent = self.size_sent.lock().unwrap();
        if *sent != want && self.send(PaneCmd::Resize(want)) {
            *sent = want;
        }
    }
}

pub fn emit(bus: &broadcast::Sender<Event>, data: EventData) {
    if let Ok(ev) = Event::from_data(&data) {
        let _ = bus.send(ev);
    }
}

/// Restore / startup options for [`start`].
#[derive(Default)]
pub struct StartOpts {
    /// Prefilled emulator (saved screen + scrollback).
    pub vt: Option<mmux_vt::Terminal>,
    /// First seq (restored panes start past anything the old daemon sent).
    pub seq_base: u64,
    /// Bytes fed into the emulator and stream before any child output
    /// (restore divider, "was running").
    pub banner: Vec<u8>,
    /// Typed into the PTY at the first prompt (OSC 133;A) or after 3 s.
    pub startup_input: Option<Vec<u8>>,
}

/// Start the actor for an already spawned PTY child.
pub fn start(
    info: PaneInfo,
    child: pty::PtyChild,
    opts: StartOpts,
    bus: broadcast::Sender<Event>,
    notes: mpsc::UnboundedSender<PaneNote>,
) -> std::io::Result<Arc<PaneHandle>> {
    let size = info.pane.size;
    let (cols, rows) = (size.cols.max(1), size.rows.max(1));
    let vt = match opts.vt {
        Some(mut t) => {
            if t.cols() != cols || t.rows() != rows {
                let _ = t.resize(cols, rows);
            }
            t
        }
        None => mmux_vt::Terminal::new(cols, rows, SCROLLBACK_LINES).map_err(|e| std::io::Error::other(format!("vt: {e}")))?,
    };
    let id = info.pane.id;
    let session = info.pane.session_id;
    let info = Arc::new(Mutex::new(info));
    let (tx, rx) = mpsc::unbounded_channel();
    let master_raw = child.master.as_raw_fd();
    // SAFETY: the OwnedFd is moved into the AsyncFd and never closed or replaced elsewhere.
    let afd = unsafe { AsyncFd::register(child.master)? };
    let input_queued = Arc::new(AtomicUsize::new(0));
    let mut actor = Actor {
        id,
        pid: child.pid,
        master: master_raw,
        vt,
        ring: Ring::with_start(DEFAULT_RING, opts.seq_base),
        seq: opts.seq_base,
        subs: Vec::new(),
        scanner: OscScanner::new(),
        pending: BytesMut::new(),
        input_queued: input_queued.clone(),
        info: info.clone(),
        bus,
        notes,
        alive: true,
        reading: true,
        last_pgrp: None,
        last_output: Instant::now(),
        born: Instant::now(),
        last_input: Instant::now(),
        last_save: Instant::now(),
        unsaved: !opts.banner.is_empty(),
        agent: None,
        startup_input: opts.startup_input.map(|b| (b, Instant::now() + STARTUP_INPUT_TIMEOUT)),
    };
    info.lock().unwrap().seq = opts.seq_base;
    if !opts.banner.is_empty() {
        actor.on_output(&opts.banner);
    }
    let size_sent = Mutex::new(info.lock().unwrap().pane.size);
    tracing::info!(pane = %id, session = %session, pid = child.pid, cols, rows, seq = opts.seq_base, "pane: started");
    tokio::spawn(actor.run(afd, rx));
    Ok(Arc::new(PaneHandle {
        id,
        session,
        info,
        tx,
        views: Mutex::new(HashMap::new()),
        remove_on_exit: AtomicBool::new(false),
        focused_at: AtomicU64::new(0),
        input_queued,
        size_sent,
    }))
}

struct Actor {
    id: PaneId,
    pid: i32,
    master: RawFd,
    vt: mmux_vt::Terminal,
    ring: Ring,
    seq: u64,
    subs: Vec<Subscriber>,
    scanner: OscScanner,
    pending: BytesMut,
    /// Shared with [`PaneHandle::input_queued`]: in-flight input + `pending.len()`.
    input_queued: Arc<AtomicUsize>,
    info: Arc<Mutex<PaneInfo>>,
    bus: broadcast::Sender<Event>,
    notes: mpsc::UnboundedSender<PaneNote>,
    alive: bool,
    reading: bool,
    last_pgrp: Option<i32>,
    last_output: Instant,
    /// When the actor started (the `pane: exited` line's `dur_ms`).
    born: Instant,
    last_input: Instant,
    last_save: Instant,
    /// Output since the last screen save.
    unsaved: bool,
    /// Set only for panes the agent registry watches (zero cost otherwise).
    agent: Option<crate::agents::screen::Watcher>,
    startup_input: Option<(Vec<u8>, Instant)>,
}

impl Actor {
    async fn run(mut self, afd: AsyncFd<OwnedFd>, mut rx: mpsc::UnboundedReceiver<PaneCmd>) {
        let mut buf = vec![0u8; READ_CHUNK];
        // Exit detection: SIGCHLD (any child of the daemon) → try_wait; the
        // PTY EOF path and the hot-tick poll cover a missed signal.
        let mut sigchld = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::child()).ok();
        let mut last_poll = Instant::now();
        let mut handoff = None;
        loop {
            let want_write = self.alive && !self.pending.is_empty();
            let wake = tokio::time::Instant::from_std(self.next_wake(last_poll));
            tokio::select! {
                cmd = rx.recv() => match cmd {
                    Some(PaneCmd::Shutdown) | None => break,
                    Some(PaneCmd::Handoff(reply)) => { handoff = Some(reply); break }
                    Some(c) => self.handle(c),
                },
                r = afd.readable(), if self.reading => {
                    let Ok(mut guard) = r else { self.reading = false; continue };
                    match pty::read_master(self.master, &mut buf) {
                        Ok(ReadResult::Data(n)) => self.on_output(&buf[..n]),
                        Ok(ReadResult::WouldBlock) => guard.clear_ready(),
                        Ok(ReadResult::Eof) | Err(_) => {
                            tracing::debug!(pane = %self.id, "pty master: EOF or read error; checking for exit");
                            self.reading = false;
                            self.check_exit(false);
                        }
                    }
                },
                w = afd.writable(), if want_write => {
                    let Ok(mut guard) = w else { self.clear_pending(); continue };
                    if !self.flush_input() {
                        guard.clear_ready();
                    }
                },
                Some(()) = async { sigchld.as_mut()?.recv().await }, if self.alive && sigchld.is_some() => {
                    self.check_exit(true);
                },
                _ = tokio::time::sleep_until(wake) => {
                    last_poll = Instant::now();
                    if self.alive {
                        self.poll_program();
                        self.poll_agent();
                        self.check_exit(true);
                        if let Some((_, deadline)) = &self.startup_input {
                            if Instant::now() >= *deadline {
                                self.send_startup_input();
                            }
                        }
                    }
                    self.maybe_save(false);
                }
            }
        }
        if let Some(reply) = handoff {
            return self.hand_off(afd, reply);
        }
        // Handle dropped: the pane was removed.
        for s in self.subs.drain(..) {
            close_sub(&s, "pane removed");
        }
        if self.alive {
            tracing::info!(pane = %self.id, pid = self.pid, "pane: removed while running; SIGHUP to the child");
            if let Err(e) = pty::signal(self.pid, libc::SIGHUP) {
                tracing::debug!(pane = %self.id, pid = self.pid, err = %e, "SIGHUP");
            }
            let pid = self.pid;
            let pane = self.id;
            drop(afd); // hang up the master
            // Async reaper (review F18): poll WNOHANG, escalate SIGHUP →
            // SIGTERM (5 s) → SIGKILL (10 s); never pins a blocking thread.
            tokio::spawn(async move {
                let t0 = Instant::now();
                let (mut termed, mut killed) = (false, false);
                loop {
                    if pty::try_wait(pid).is_some() {
                        break;
                    }
                    let e = t0.elapsed();
                    if !termed && e > Duration::from_secs(5) {
                        tracing::warn!(pane = %pane, pid, "pane child ignored SIGHUP for 5 s; SIGTERM");
                        let _ = pty::signal(pid, libc::SIGTERM);
                        termed = true;
                    }
                    if !killed && e > Duration::from_secs(10) {
                        tracing::warn!(pane = %pane, pid, "pane child ignored SIGTERM; SIGKILL");
                        let _ = pty::signal(pid, libc::SIGKILL);
                        killed = true;
                    }
                    if e > Duration::from_secs(60) {
                        tracing::error!(pane = %pane, pid, "pane child not reaped 60 s after SIGKILL; giving up");
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            });
        }
    }

    /// H1: give the PTY to the next daemon image. Pending input is written
    /// first (best effort); subscribers are closed (their connections die
    /// with the exec anyway); the child is neither signalled nor reaped.
    fn hand_off(mut self, afd: AsyncFd<OwnedFd>, reply: oneshot::Sender<crate::handoff::Frozen>) {
        use std::os::fd::IntoRawFd;
        if self.alive {
            for _ in 0..20 {
                if self.flush_input() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            // output already in the kernel buffer goes into the snapshot
            let mut buf = vec![0u8; READ_CHUNK];
            for _ in 0..64 {
                match pty::read_master(self.master, &mut buf) {
                    Ok(ReadResult::Data(n)) => self.on_output(&buf[..n]),
                    _ => break,
                }
            }
        }
        self.maybe_save(true);
        tracing::debug!(pane = %self.id, pid = self.pid, alive = self.alive, seq = self.seq, "pane: frozen for handoff");
        for s in self.subs.drain(..) {
            close_sub(&s, "daemon upgrade");
        }
        let vt = self.vt.snapshot_encode().unwrap_or_default();
        let pane = self.info.lock().unwrap().pane.clone();
        let fd = if self.alive {
            let fd = afd.into_inner().into_raw_fd();
            if let Err(e) = crate::handoff::set_cloexec(fd, false) {
                tracing::warn!(pane = %self.id, err = %e, "handoff: clearing FD_CLOEXEC on the pty master");
            }
            fd
        } else {
            drop(afd);
            -1
        };
        let frozen = crate::handoff::Frozen { pane, fd, pid: if self.alive { self.pid } else { -1 }, seq: self.seq, vt };
        if let Err(f) = reply.send(frozen) {
            // nobody wants it: hang up like a removed pane
            if f.fd >= 0 {
                unsafe { libc::close(f.fd) };
            }
        }
    }

    /// When the actor next has timed work: the program/exit poll (every
    /// [`TICK`] while hot, else [`IDLE_POLL`]), startup input, screen save.
    fn next_wake(&self, last_poll: Instant) -> Instant {
        let now = Instant::now();
        let hot = self.alive && (self.last_output.max(self.last_input) + HOT > now || self.startup_input.is_some());
        let mut t = last_poll + if hot { TICK } else { IDLE_POLL };
        if let Some((_, d)) = &self.startup_input {
            t = t.min(*d);
        }
        if self.unsaved && self.info.lock().unwrap().saving() {
            t = t.min((self.last_output + SAVE_IDLE).min(self.last_save + SAVE_MAX_INTERVAL));
        }
        if let Some(due) = self.agent.as_ref().filter(|_| self.alive).and_then(|w| w.next_due()) {
            t = t.min(now + Duration::from_millis(due.saturating_sub(crate::now_ms())));
        }
        // never spin on a deadline that is already past
        t.max(now + Duration::from_millis(5))
    }

    /// Save the screen file if due (or `force`d). Encoding is done here;
    /// compression + write happen on a blocking thread unless `force`d.
    fn maybe_save(&mut self, force: bool) {
        let (path, max_lines) = {
            let i = self.info.lock().unwrap();
            if !i.saving() {
                return;
            }
            (i.vt_path.clone().unwrap(), i.max_lines)
        };
        if !force {
            if !self.unsaved {
                return;
            }
            let idle = self.last_output.elapsed() >= SAVE_IDLE;
            let overdue = self.last_save.elapsed() >= SAVE_MAX_INTERVAL;
            if !idle && !overdue {
                return;
            }
        }
        let data = vtstore::encode(&self.vt, max_lines);
        self.unsaved = false;
        self.last_save = Instant::now();
        if force {
            if let Err(e) = vtstore::write(&path, &data) {
                tracing::warn!(pane = %self.id, err = %e, "save screen");
            }
        } else {
            let id = self.id;
            tokio::task::spawn_blocking(move || {
                if let Err(e) = vtstore::write(&path, &data) {
                    tracing::warn!(pane = %id, err = %e, "save screen");
                }
            });
        }
    }

    fn send_startup_input(&mut self) {
        if let Some((b, _)) = self.startup_input.take() {
            if self.alive {
                self.push_pending(&b);
                self.flush_input();
            }
        }
    }

    /// Reap the child if it exited. With `drain`, read what is left on the
    /// master first (a grandchild may keep the slave open, so no EOF).
    fn check_exit(&mut self, drain: bool) {
        if !self.alive {
            return;
        }
        let Some(status) = pty::try_wait(self.pid) else { return };
        if drain && self.reading {
            let mut buf = vec![0u8; READ_CHUNK];
            for _ in 0..64 {
                match pty::read_master(self.master, &mut buf) {
                    Ok(ReadResult::Data(n)) => self.on_output(&buf[..n]),
                    _ => break,
                }
            }
        }
        self.reading = false;
        self.finish(status);
    }

    fn finish(&mut self, status: ExitStatus) {
        tracing::info!(pane = %self.id, pid = self.pid, code = ?status.code, signal = ?status.signal, dur_ms = self.born.elapsed().as_millis() as u64, "pane: exited");
        self.alive = false;
        self.clear_pending();
        {
            let mut i = self.info.lock().unwrap();
            i.pane.state = PaneState::Exited;
            i.pane.exit_status = Some(status);
            i.pane.program = None;
            i.pane.command_running = false;
        }
        emit(&self.bus, EventData::PaneExited(events::PaneExited { pane: self.id, status }));
        let subs: Vec<_> = self.subs.drain(..).collect();
        for s in subs {
            // A lagging subscriber dropped its queue and waits for credit to be
            // resynced, but the writer never resyncs a closing channel: give it
            // the final state now, ahead of the CLOSE (E2-flake-rca.txt, case g).
            if s.out.stats(s.channel).is_some_and(|st| st.lagging) {
                match resync_frame(self.id, s.channel, self.snapshot()) {
                    Ok(fs) => s.out.apply_resync(s.channel, fs),
                    Err(e) => tracing::warn!(pane = %self.id, "final resync encode: {e}"),
                }
            }
            close_sub(&s, "exited");
        }
        let _ = self.notes.send(PaneNote::Dirty(self.id));
        let _ = self.notes.send(PaneNote::Exited(self.id));
    }

    fn handle(&mut self, c: PaneCmd) {
        match c {
            PaneCmd::Input(b) => {
                self.last_input = Instant::now();
                if let Some(w) = &mut self.agent {
                    w.activity.on_input(crate::now_ms());
                }
                // counted by try_input; moves from in-flight to pending
                if self.alive {
                    self.pending.extend_from_slice(&b);
                    self.flush_input();
                } else {
                    self.input_queued.fetch_sub(b.len(), Ordering::AcqRel);
                }
            }
            PaneCmd::Attach { sub, resume_seq, reply } => {
                let replay = resume_seq.and_then(|s| self.ring.since(s).map(|b| (s, b)));
                let start = match replay {
                    Some((s, bytes)) => {
                        // also when the program already ended: `pane.spawn` attaches its caller from byte 0
                        // only after the child started, and a quick `sh -c 'echo …'` can print and exit
                        // first. The replay goes out ahead of the CLOSE below (one ordered queue).
                        sub.out.push_data(sub.channel, s, Bytes::from(bytes));
                        AttachStart::Resumed { seq: s }
                    }
                    None => AttachStart::Snapshot(self.snapshot()),
                };
                if self.alive {
                    self.subs.retain(|s| !(s.out.id == sub.out.id && s.channel == sub.channel));
                    self.subs.push(sub);
                } else {
                    close_sub(&sub, "exited");
                }
                let _ = reply.send(start);
            }
            PaneCmd::Detach { conn, channel } => self.subs.retain(|s| !(s.out.id == conn && s.channel == channel)),
            PaneCmd::Resync { conn, channel } => {
                if let Some(s) = self.subs.iter().find(|s| s.out.id == conn && s.channel == channel) {
                    let snap = self.snapshot();
                    match resync_frame(self.id, channel, snap) {
                        Ok(fs) => s.out.apply_resync(channel, fs),
                        Err(e) => tracing::warn!(pane = %self.id, "resync encode: {e}"),
                    }
                }
            }
            PaneCmd::Resize(size) => {
                let (cols, rows) = (size.cols.max(1), size.rows.max(1));
                if let Err(e) = self.vt.resize(cols, rows) {
                    tracing::warn!(pane = %self.id, "vt resize: {e}");
                }
                if self.alive {
                    let _ = pty::set_winsize(self.master, cols, rows);
                }
                if let Some(w) = &mut self.agent {
                    w.activity.on_resize(crate::now_ms()); // the SIGWINCH redraw is not agent work
                }
                self.info.lock().unwrap().pane.size = Size { cols, rows };
                self.unsaved = true;
                let _ = self.notes.send(PaneNote::Dirty(self.id));
            }
            PaneCmd::Snapshot(reply) => {
                let _ = reply.send(self.snapshot());
            }
            PaneCmd::Signal(sig) => {
                if self.alive {
                    let _ = pty::signal(self.pid, sig);
                }
            }
            PaneCmd::SaveNow(reply) => {
                self.unsaved = true;
                self.maybe_save(true);
                let _ = reply.send(());
            }
            PaneCmd::AgentWatch(w) => match (w, &mut self.agent) {
                (None, _) => self.agent = None,
                (Some(w), Some(cur)) => cur.watch = w,
                (Some(w), None) => {
                    let now = crate::now_ms();
                    // last_input is seeded at spawn, not by typing: input starts unknown (0)
                    let out = now.saturating_sub(self.last_output.elapsed().as_millis() as u64);
                    self.agent = Some(crate::agents::screen::Watcher::new(w, now, out, 0));
                }
            },
            PaneCmd::Shutdown | PaneCmd::Handoff(_) => {}
        }
    }

    /// Daemon-generated input (terminal replies, restore command).
    fn push_pending(&mut self, b: &[u8]) {
        self.input_queued.fetch_add(b.len(), Ordering::AcqRel);
        self.pending.extend_from_slice(b);
    }

    fn clear_pending(&mut self) {
        let n = self.pending.len();
        self.pending.clear();
        self.input_queued.fetch_sub(n, Ordering::AcqRel);
    }

    /// Write queued input; `false` if the master would block.
    fn flush_input(&mut self) -> bool {
        while !self.pending.is_empty() {
            match pty::write_master(self.master, &self.pending) {
                Ok(0) => return false,
                Ok(n) => {
                    let _ = self.pending.split_to(n);
                    self.input_queued.fetch_sub(n, Ordering::AcqRel);
                }
                Err(e) => {
                    tracing::debug!(pane = %self.id, "pty write: {e}");
                    self.clear_pending();
                }
            }
        }
        true
    }

    fn on_output(&mut self, bytes: &[u8]) {
        self.vt.feed(bytes);
        self.last_output = Instant::now();
        if let Some(w) = &mut self.agent {
            w.activity.on_output(bytes.len(), crate::now_ms());
        }
        self.unsaved = true;
        // Terminal query answers (DA1, CPR, DECRQM…) go straight back to the
        // program: fish 4 blocks until DA1 is answered.
        let replies = self.vt.take_replies();
        if !replies.is_empty() && self.alive {
            self.push_pending(&replies);
            self.flush_input();
        }

        let mut marks = Vec::new();
        self.scanner.feed(bytes, &mut marks);
        let mut evs = Vec::new();
        let mut dirty = false;
        let mut prompt = false;
        {
            let mut i = self.info.lock().unwrap();
            for m in marks {
                match m {
                    Mark::CommandLine(c) => {
                        i.pane.last_command = Some(c);
                        dirty = true;
                    }
                    Mark::CommandStart => {
                        i.pane.command_running = true;
                        dirty = true;
                        evs.push(EventData::PaneCommandStarted(events::PaneCommandStarted {
                            pane: self.id,
                            command: i.pane.last_command.clone(),
                        }));
                    }
                    Mark::CommandEnd { exit } => {
                        i.pane.command_running = false;
                        dirty = true;
                        evs.push(EventData::PaneCommandFinished(events::PaneCommandFinished {
                            pane: self.id,
                            exit,
                            command: i.pane.last_command.clone(),
                        }));
                    }
                    Mark::PromptStart => prompt = true,
                    Mark::PromptEnd => {}
                    Mark::Open(t) => {
                        let _ = self.notes.send(PaneNote::Open(self.id, t));
                    }
                    Mark::AgentStatus { state, app } => {
                        let _ = self.notes.send(PaneNote::AgentStatus(self.id, state, app));
                    }
                    Mark::AgentEnded { app } => {
                        let _ = self.notes.send(PaneNote::AgentEnded(self.id, app));
                    }
                }
            }
            if self.vt.take_title_changed() {
                let title = self.vt.title().unwrap_or_default();
                i.pane.title = title.clone();
                dirty = true;
                evs.push(EventData::PaneTitle(events::PaneTitle { pane: self.id, title }));
            }
            if self.vt.take_pwd_changed() {
                if let Some(uri) = self.vt.pwd() {
                    let cwd = osc::file_url_path(&uri);
                    i.pane.osc7_cwd = Some(cwd.clone());
                    dirty = true;
                    evs.push(EventData::PaneCwd(events::PaneCwd { pane: self.id, cwd }));
                }
            }
            for _ in 0..self.vt.take_bells().min(1) {
                evs.push(EventData::PaneBell(events::PaneOnly { pane: self.id }));
            }
            i.pane.last_activity = crate::now_ms();
            self.ring.push(bytes);
            i.seq = self.ring.end_seq();
        }
        for e in evs {
            emit(&self.bus, e);
        }
        if dirty {
            let _ = self.notes.send(PaneNote::Dirty(self.id));
        }
        if prompt && self.startup_input.is_some() {
            self.send_startup_input();
        }

        let seq = self.seq;
        self.seq += bytes.len() as u64;
        let b = Bytes::copy_from_slice(bytes);
        self.subs.retain(|s| s.out.push_data(s.channel, seq, b.clone()));
    }

    fn poll_program(&mut self) {
        let pg = pty::foreground_pgrp(self.master);
        // The name is re-read even when the pgrp is unchanged: a job shell
        // hands the terminal to its forked child *before* the child execs, so
        // the first read can still see the shell's name ("bash" for `ssh …`),
        // and `exec` keeps the pgrp. Caching by pgrp alone pinned that stale
        // name for the job's lifetime (E2-flake-rca.txt, e3).
        if pg == self.last_pgrp && pg.is_none_or(|p| p == self.pid) {
            return;
        }
        self.last_pgrp = pg;
        let program = match pg {
            Some(p) if p != self.pid => pty::process_name(p),
            _ => None,
        };
        let changed = {
            let mut i = self.info.lock().unwrap();
            let changed = i.pane.program != program;
            i.pane.program = program.clone();
            changed
        };
        if changed {
            emit(&self.bus, EventData::PaneProgram(events::PaneProgram { pane: self.id, program }));
            let _ = self.notes.send(PaneNote::Dirty(self.id));
        }
    }

    /// Agent-watched panes: activity / screen-tail note when due (never logged).
    fn poll_agent(&mut self) {
        let Some(w) = &mut self.agent else { return };
        let vt = &self.vt;
        if let Some(n) = w.poll(crate::now_ms(), || vt.text(mmux_vt::TextRange::Viewport)) {
            let _ = self.notes.send(PaneNote::AgentScreen {
                pane: self.id,
                active: n.active,
                output_bytes: n.output_bytes,
                last_output_ms: n.last_output_ms,
                last_input_ms: n.last_input_ms,
                tail: n.tail,
            });
        }
    }

    fn snapshot(&self) -> Snapshot {
        let mut bytes = self.vt.snapshot_vt(true);
        for cap in [1000, 200, 0] {
            if bytes.len() <= SNAPSHOT_MAX {
                break;
            }
            bytes = self.vt.snapshot_vt_capped(cap);
        }
        Snapshot { seq: self.seq, size: Size { cols: self.vt.cols(), rows: self.vt.rows() }, bytes , ..Default::default() }
    }
}

fn close_sub(s: &Subscriber, why: &str) {
    if let Ok(f) = Frame::close(s.channel, &CloseReason { code: None, message: why.to_owned() }) {
        s.out.close_channel(s.channel, f);
    }
}

/// `pane.resync` CTRL frame `{pane, seq, channel, snapshot}`, followed by
/// `snapshot.chunk` frames when the snapshot exceeds one frame
/// ([`crate::snapwire`]). The client resets the surface, feeds the snapshot,
/// and continues with DATA from `seq`.
pub fn resync_frame(pane: PaneId, channel: ChannelId, mut snap: Snapshot) -> Result<Vec<Frame>, mmux_proto::ProtoError> {
    let rest = crate::snapwire::split(&mut snap);
    let data = to_value(&events::PaneResync { pane, seq: snap.seq, channel, snapshot: Some(snap) })?;
    let mut out = vec![Frame::ctrl(&Envelope::Event(Event { topic: "pane.resync".into(), data }))?];
    if let Some(r) = rest {
        out.extend(crate::snapwire::frames(r));
    }
    Ok(out)
}

#[cfg(test)]
mod size_tests {
    use super::*;

    /// A handle whose actor never runs: `info.pane.size` stays at the spawn
    /// size, i.e. the actor is maximally behind (a busy pane under load).
    fn lagging_handle(spawn: Size) -> (PaneHandle, mpsc::UnboundedReceiver<PaneCmd>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let info = Arc::new(Mutex::new(PaneInfo::default()));
        info.lock().unwrap().pane.size = spawn;
        let h = PaneHandle {
            id: PaneId::default(),
            session: SessionId::default(),
            info,
            tx,
            views: Mutex::new(HashMap::new()),
            remove_on_exit: AtomicBool::new(false),
            focused_at: AtomicU64::new(0),
            input_queued: Arc::new(AtomicUsize::new(0)),
            size_sent: Mutex::new(spawn),
        };
        (h, rx)
    }

    fn resizes(rx: &mut mpsc::UnboundedReceiver<PaneCmd>) -> Vec<Size> {
        let mut v = Vec::new();
        while let Ok(c) = rx.try_recv() {
            if let PaneCmd::Resize(s) = c {
                v.push(s);
            }
        }
        v
    }

    #[test]
    fn resize_back_to_spawn_size_is_not_dropped_while_actor_lags() {
        let a = Size { cols: 120, rows: 36 };
        let b = Size { cols: 100, rows: 30 };
        let (h, mut rx) = lagging_handle(a);
        h.request_size(b);
        h.request_size(a); // info.pane.size still reads A: the old check dropped this
        assert_eq!(resizes(&mut rx), vec![b, a], "last queued resize must be the latest wanted size");
    }

    #[test]
    fn redundant_resizes_are_coalesced() {
        let a = Size { cols: 80, rows: 24 };
        let b = Size { cols: 90, rows: 20 };
        let (h, mut rx) = lagging_handle(a);
        h.request_size(a);
        h.request_size(b);
        h.request_size(b);
        assert_eq!(resizes(&mut rx), vec![b]);
    }
}
