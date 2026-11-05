//! Incremental OSC scanner for the shell-integration marks the emulator
//! doesn't surface: OSC 133 (A/B/C/D;exit), OSC 1337;MmuxCmd=<base64>, and
//! the herdr agent status OSC `7501;state=<s>:app=<name>` (h10).
//! Title (OSC 0/2) and cwd (OSC 7) come from mmux-vt directly.
//!
//! Sequences may be split across reads; the scanner keeps state between
//! [`OscScanner::feed`] calls. Terminators: BEL or ST (`ESC \`).

use base64::Engine;
use mmux_proto::labels::AgentState;

/// Cap on a captured OSC payload; longer ones are dropped.
const MAX_OSC: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mark {
    /// OSC 133;A
    PromptStart,
    /// OSC 133;B
    PromptEnd,
    /// OSC 133;C
    CommandStart,
    /// OSC 133;D[;exit]
    CommandEnd { exit: Option<i32> },
    /// OSC 1337;MmuxCmd=<base64 command line>
    CommandLine(String),
    /// OSC 1337;MmuxOpen=<path|url> (R-OPEN): open it in the client's inspector.
    Open(String),
    /// OSC 7501;k=v(:k=v)*: `state` (working|blocked|idle|done), `app`.
    /// Unknown keys are ignored; a missing or unknown `state` drops the sequence.
    AgentStatus { state: AgentState, app: Option<String> },
    /// OSC 7501 with `ended=1` (an agent's session-end hook, e.g. through ssh):
    /// the agent left the pane. Older daemons read the same sequence as its `state`.
    AgentEnded { app: Option<String> },
}

/// Longest `app=` value kept (longer ones are cut at a char boundary).
const MAX_APP: usize = 64;

#[derive(Debug, Default)]
enum St {
    #[default]
    Ground,
    Esc,
    Osc,
    OscEsc,
}

#[derive(Debug, Default)]
pub struct OscScanner {
    st: St,
    buf: Vec<u8>,
    overflow: bool,
}

impl OscScanner {
    pub fn new() -> Self { Self::default() }

    /// Scan `bytes`, appending recognised marks to `out`.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Mark>) {
        for &b in bytes {
            match self.st {
                St::Ground => {
                    if b == 0x1b {
                        self.st = St::Esc;
                    }
                }
                St::Esc => self.esc(b),
                St::Osc => match b {
                    0x07 => self.finish(out),
                    0x1b => self.st = St::OscEsc,
                    0x18 | 0x1a => self.st = St::Ground,
                    _ => {
                        if self.buf.len() < MAX_OSC {
                            self.buf.push(b);
                        } else {
                            self.overflow = true;
                        }
                    }
                },
                St::OscEsc => {
                    if b == b'\\' {
                        self.finish(out);
                    } else {
                        self.esc(b);
                    }
                }
            }
        }
    }

    fn esc(&mut self, b: u8) {
        self.st = match b {
            b']' => {
                self.buf.clear();
                self.overflow = false;
                St::Osc
            }
            0x1b => St::Esc,
            _ => St::Ground,
        };
    }

    fn finish(&mut self, out: &mut Vec<Mark>) {
        self.st = St::Ground;
        if self.overflow {
            return;
        }
        if let Some(m) = parse(&self.buf) {
            out.push(m);
        }
        self.buf.clear();
    }
}

fn parse(p: &[u8]) -> Option<Mark> {
    if let Some(rest) = p.strip_prefix(b"133;") {
        let mut it = rest.split(|&c| c == b';');
        return match it.next()? {
            b"A" => Some(Mark::PromptStart),
            b"B" => Some(Mark::PromptEnd),
            b"C" => Some(Mark::CommandStart),
            b"D" => {
                let exit = it.next().and_then(|e| std::str::from_utf8(e).ok()).and_then(|e| e.trim().parse().ok());
                Some(Mark::CommandEnd { exit })
            }
            _ => None,
        };
    }
    if let Some(b64) = p.strip_prefix(b"1337;MmuxCmd=") {
        let raw = base64::engine::general_purpose::STANDARD.decode(b64.trim_ascii()).ok()?;
        return Some(Mark::CommandLine(String::from_utf8_lossy(&raw).into_owned()));
    }
    if let Some(uri) = p.strip_prefix(b"1337;MmuxOpen=") {
        let uri = std::str::from_utf8(uri).ok()?.trim();
        // printable only, bounded (the scanner caps payloads at 64 KiB; paths/URLs are far shorter)
        if uri.is_empty() || uri.len() > 4096 || uri.chars().any(char::is_control) {
            return None;
        }
        return Some(Mark::Open(uri.to_owned()));
    }
    if let Some(kv) = p.strip_prefix(b"7501;") {
        return agent_status(std::str::from_utf8(kv).ok()?);
    }
    None
}

/// `state=working:app=claude` (`;` also separates pairs); `ended=1` → [`Mark::AgentEnded`].
fn agent_status(kv: &str) -> Option<Mark> {
    let (mut state, mut app, mut ended) = (None, None, false);
    for pair in kv.split([':', ';']) {
        let Some((k, v)) = pair.split_once('=') else { continue };
        match k.trim() {
            "state" => state = Some(AgentState::parse(v.trim())?),
            "ended" => ended = v.trim() == "1",
            "app" => {
                let v = v.trim();
                if !v.is_empty() && !v.chars().any(char::is_control) {
                    let mut end = v.len().min(MAX_APP);
                    while !v.is_char_boundary(end) {
                        end -= 1;
                    }
                    app = Some(v[..end].to_owned());
                }
            }
            _ => {}
        }
    }
    let state = state?;
    if ended {
        return Some(Mark::AgentEnded { app });
    }
    Some(Mark::AgentStatus { state, app })
}

/// `file://host/path%20x` → `/path x`. Plain paths pass through.
pub fn file_url_path(uri: &str) -> String {
    let path = match uri.strip_prefix("file://") {
        Some(rest) => match rest.find('/') {
            Some(i) => &rest[i..],
            None => "/",
        },
        None => uri,
    };
    percent_decode(path)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan_chunks(chunks: &[&[u8]]) -> Vec<Mark> {
        let mut s = OscScanner::new();
        let mut out = Vec::new();
        for c in chunks {
            s.feed(c, &mut out);
        }
        out
    }

    #[test]
    fn marks_bel_and_st() {
        let cmd = base64::engine::general_purpose::STANDARD.encode("cargo test -p mmuxd");
        let s = format!("x\x1b]133;A\x07$ \x1b]133;B\x1b\\\x1b]1337;MmuxCmd={cmd}\x1b\\\x1b]133;C\x07out\x1b]133;D;2\x1b\\");
        assert_eq!(
            scan_chunks(&[s.as_bytes()]),
            vec![
                Mark::PromptStart,
                Mark::PromptEnd,
                Mark::CommandLine("cargo test -p mmuxd".into()),
                Mark::CommandStart,
                Mark::CommandEnd { exit: Some(2) }
            ]
        );
    }

    #[test]
    fn split_across_reads_byte_by_byte() {
        let s = b"\x1b]133;D;0\x1b\\\x1b]2;title\x07\x1b[31m\x1b]133;D\x07";
        let chunks: Vec<&[u8]> = s.chunks(1).collect();
        assert_eq!(scan_chunks(&chunks), vec![Mark::CommandEnd { exit: Some(0) }, Mark::CommandEnd { exit: None }]);
    }

    #[test]
    fn mmux_open_request() {
        let s = b"a\x1b]1337;MmuxOpen=out/report.html\x07b\x1b]1337;MmuxOpen=http://localhost:5173/\x1b\\\x1b]1337;MmuxOpen=\x07";
        let chunks: Vec<&[u8]> = s.chunks(3).collect();
        assert_eq!(scan_chunks(&chunks), vec![Mark::Open("out/report.html".into()), Mark::Open("http://localhost:5173/".into())]);
    }

    fn agent(state: AgentState, app: Option<&str>) -> Mark { Mark::AgentStatus { state, app: app.map(str::to_owned) } }

    #[test]
    fn agent_status_bel_and_st() {
        let s = b"\x1b]7501;state=working:app=claude\x07x\x1b]7501;state=done:app=codex\x1b\\";
        assert_eq!(scan_chunks(&[s]), vec![agent(AgentState::Working, Some("claude")), agent(AgentState::Done, Some("codex"))]);
    }

    #[test]
    fn agent_status_split_and_unknown_keys() {
        let s = b"\x1b]7501;turn=3:state=blocked:foo=bar:app=hermes\x1b\\\x1b]7501;app=x\x07\x1b]7501;state=busy:app=y\x07\x1b]7501;state=idle\x07";
        for n in [1, 2, 5, 7] {
            let chunks: Vec<&[u8]> = s.chunks(n).collect();
            assert_eq!(scan_chunks(&chunks), vec![agent(AgentState::Blocked, Some("hermes")), agent(AgentState::Idle, None)], "chunk {n}");
        }
    }

    /// What hooks print through ssh / tmux passthrough (`mmux agents hooks install --tty`): the
    /// tmux DCS wrapper (doubled ESC) still yields the inner OSC, and `ended=1` ends the agent.
    #[test]
    fn agent_status_ended_and_tmux_wrapped() {
        let s = b"\x1bPtmux;\x1b\x1b]7501;state=working:app=claude\x07\x1b\\\x1b]7501;state=idle:app=claude:ended=1\x07\x1b]7501;state=idle:ended=0\x07";
        assert_eq!(scan_chunks(&[s]), vec![agent(AgentState::Working, Some("claude")), Mark::AgentEnded { app: Some("claude".into()) }, agent(AgentState::Idle, None)]);
    }

    #[test]
    fn file_urls() {
        assert_eq!(file_url_path("file://host/tmp/a%20b"), "/tmp/a b");
        assert_eq!(file_url_path("file:///x"), "/x");
        assert_eq!(file_url_path("/plain"), "/plain");
        assert_eq!(file_url_path("file://h/100%"), "/100%");
    }
}
