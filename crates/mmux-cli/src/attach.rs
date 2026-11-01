//! `mmux attach`: raw mode, snapshot then live bytes to stdout, stdin as
//! INPUT, detach with `C-\ d` (`C-\ C-\` sends a literal C-\), SIGWINCH →
//! `pane.resize`. The user's terminal is the renderer (§17). Reconnects are
//! handled by HostConn; output resumes without loss.

use std::{
    io::{Read, Write},
    os::fd::AsFd,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use anyhow::Result;
use mmux_core::{
    conn::{AttachedPane, PaneOutput},
    connector::ui::{set_tty_lease, TtyLease},
};
use mmux_proto::model::Size;
use nix::sys::termios;
use tokio::sync::{mpsc, Notify};

/// Detach prefix (C-\).
pub const PREFIX: u8 = 0x1c;

/// Terminal size of stdout (or stdin).
pub fn term_size() -> Option<Size> {
    for fd in [libc::STDOUT_FILENO, libc::STDIN_FILENO] {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: TIOCGWINSZ fills a winsize.
        if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
            return Some(Size { cols: ws.ws_col, rows: ws.ws_row });
        }
    }
    None
}

/// Restores the terminal on drop.
struct RawMode(Option<termios::Termios>);

impl RawMode {
    fn enable() -> Self {
        let stdin = std::io::stdin();
        let Ok(orig) = termios::tcgetattr(stdin.as_fd()) else { return Self(None) };
        let mut raw = orig.clone();
        termios::cfmakeraw(&mut raw);
        let _ = termios::tcsetattr(stdin.as_fd(), termios::SetArg::TCSANOW, &raw);
        Self(Some(orig))
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        if let Some(t) = &self.0 {
            let _ = termios::tcsetattr(std::io::stdin().as_fd(), termios::SetArg::TCSANOW, t);
        }
    }
}

/// What the input filter decided for a chunk of stdin.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyAction {
    Send(Vec<u8>),
    Detach,
}

/// `C-\ d` detach filter, state carried across reads.
#[derive(Default)]
pub struct DetachFilter {
    pending: bool,
}

impl DetachFilter {
    pub fn feed(&mut self, input: &[u8]) -> Vec<KeyAction> {
        let mut out = Vec::new();
        let mut buf = Vec::new();
        for &b in input {
            if self.pending {
                self.pending = false;
                match b {
                    b'd' => {
                        if !buf.is_empty() {
                            out.push(KeyAction::Send(std::mem::take(&mut buf)));
                        }
                        out.push(KeyAction::Detach);
                        return out;
                    }
                    PREFIX => buf.push(PREFIX),
                    other => {
                        buf.push(PREFIX);
                        buf.push(other);
                    }
                }
            } else if b == PREFIX {
                self.pending = true;
            } else {
                buf.push(b);
            }
        }
        if !buf.is_empty() {
            out.push(KeyAction::Send(buf));
        }
        out
    }
}

/// The attach session's hold on the terminal, lent to prompts and
/// interactive `before` steps (reauth, session_ttl refresh) — F10.
struct AttachTty {
    tty: bool,
    paused: AtomicBool,
    /// Held by the stdin pump around each read, so `suspend` returns only
    /// once the pump is no longer consuming keystrokes.
    reading: Mutex<()>,
    orig: Mutex<Option<termios::Termios>>,
    redraw: Notify,
}

impl TtyLease for AttachTty {
    fn suspend(&self) {
        self.paused.store(true, Ordering::SeqCst);
        let _g = self.reading.lock().unwrap();
        if self.tty {
            write_raw(RESTORE); // leave the alt screen, reset modes
            if let Some(t) = &*self.orig.lock().unwrap() {
                let _ = termios::tcsetattr(std::io::stdin().as_fd(), termios::SetArg::TCSANOW, t);
            }
        }
    }

    fn resume(&self) {
        if self.tty {
            let stdin = std::io::stdin();
            if let Ok(mut raw) = termios::tcgetattr(stdin.as_fd()) {
                termios::cfmakeraw(&mut raw);
                let _ = termios::tcsetattr(stdin.as_fd(), termios::SetArg::TCSANOW, &raw);
            }
            write_raw(b"\x1b[?1049h\x1b[H\x1b[2J");
        }
        self.paused.store(false, Ordering::SeqCst);
        self.redraw.notify_one();
    }
}

/// Stdin pump: reads only while not paused (poll with a short timeout so a
/// pause takes effect without a keystroke being stolen).
fn pump_stdin(lease: Arc<AttachTty>, tx: mpsc::Sender<Vec<u8>>) {
    let mut stdin = std::io::stdin().lock();
    let mut buf = [0u8; 4096];
    loop {
        if lease.paused.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        let mut pfd = libc::pollfd { fd: libc::STDIN_FILENO, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        let r = unsafe { libc::poll(&mut pfd, 1, 50) };
        if r <= 0 {
            if r < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return;
            }
            continue;
        }
        let g = lease.reading.lock().unwrap();
        if lease.paused.load(Ordering::SeqCst) {
            continue;
        }
        let n = match stdin.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        drop(g);
        if tx.blocking_send(buf[..n].to_vec()).is_err() {
            return;
        }
    }
}

/// Modes a pane may have turned on that must not leak into the user's shell.
const RESTORE: &[u8] = b"\x1b[?1049l\x1b[0m\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1l\x1b>";

pub async fn attach(mut ap: AttachedPane) -> Result<i32> {
    let tty = nix::unistd::isatty(libc::STDIN_FILENO).unwrap_or(false);
    let raw = if tty { Some(RawMode::enable()) } else { None };
    let lease = Arc::new(AttachTty {
        tty,
        paused: AtomicBool::new(false),
        reading: Mutex::new(()),
        orig: Mutex::new(raw.as_ref().and_then(|r| r.0.clone())),
        redraw: Notify::new(),
    });
    set_tty_lease(Some(lease.clone() as Arc<dyn TtyLease>));
    let paused = |l: &AttachTty| l.paused.load(Ordering::SeqCst);
    let mut stdout = std::io::stdout().lock();
    // alternate screen so the user's scrollback is restored on detach
    if tty {
        let _ = stdout.write_all(b"\x1b[?1049h\x1b[H\x1b[2J");
        let _ = stdout.flush();
    }
    drop(stdout);

    // stdin on a plain thread (a blocking read must not hold the runtime)
    let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(64);
    let l2 = lease.clone();
    std::thread::spawn(move || pump_stdin(l2, in_tx));
    let mut winch = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
    let mut filter = DetachFilter::default();
    let mut stdin_open = true;

    let (code, msg) = loop {
        tokio::select! {
            o = ap.recv() => match o {
                None => break (1, "connection closed".to_owned()),
                Some(PaneOutput::Reset(s)) => if !paused(&lease) { write_out(&[b"\x1b[H\x1b[2J", &s.bytes[..]].concat()) },
                Some(PaneOutput::Data { bytes, .. }) => if !paused(&lease) { write_out(&bytes) },
                Some(PaneOutput::Reconnecting(why)) => if !paused(&lease) { set_title(&format!("mmux: reconnecting ({why})")) },
                Some(PaneOutput::Reconnected { .. }) => if !paused(&lease) { set_title("mmux") },
                Some(PaneOutput::InputDropped(n)) => if !paused(&lease) { set_title(&format!("mmux: pane busy, {n} input bytes dropped")) },
                Some(PaneOutput::Closed(r)) => break (0, if r.message.is_empty() { "pane closed".into() } else { r.message }),
                Some(PaneOutput::Failed(why)) => break (1, format!("connection failed: {why}")),
            },
            k = in_rx.recv(), if stdin_open => match k {
                None => stdin_open = false,
                Some(bytes) => {
                    let mut detach = false;
                    for a in filter.feed(&bytes) {
                        match a {
                            KeyAction::Send(b) => { let _ = ap.input(&b).await; }
                            KeyAction::Detach => detach = true,
                        }
                    }
                    if detach {
                        break (0, "detached".to_owned());
                    }
                }
            },
            _ = winch.recv() => if let Some(sz) = term_size() { let _ = ap.resize(sz.cols, sz.rows).await; },
            _ = lease.redraw.notified() => { let _ = ap.refresh().await; },
        }
    };
    set_tty_lease(None);
    let pane = ap.pane;
    let host = ap.conn().name().to_owned();
    if msg == "detached" {
        let _ = ap.detach().await;
    }
    if tty {
        write_out(RESTORE);
    }
    drop(raw);
    eprintln!("[mmux: {msg} from {host}:{pane}]");
    Ok(code)
}

fn write_raw(b: &[u8]) { write_out(b) }

fn write_out(b: &[u8]) {
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(b);
    let _ = o.flush();
}

fn set_title(t: &str) { write_out(format!("\x1b]2;{t}\x07").as_bytes()); }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detach_key() {
        let mut f = DetachFilter::default();
        assert_eq!(f.feed(b"ls\r"), [KeyAction::Send(b"ls\r".to_vec())]);
        assert_eq!(f.feed(b"ab\x1cd"), [KeyAction::Send(b"ab".to_vec()), KeyAction::Detach]);
        // split across reads
        let mut f = DetachFilter::default();
        assert_eq!(f.feed(b"x\x1c"), [KeyAction::Send(b"x".to_vec())]);
        assert_eq!(f.feed(b"d"), [KeyAction::Detach]);
        // C-\ C-\ = literal, C-\ other = both
        let mut f = DetachFilter::default();
        assert_eq!(f.feed(b"\x1c\x1c\x1cq"), [KeyAction::Send(b"\x1c\x1cq".to_vec())]);
    }
}
