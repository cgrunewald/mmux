//! "Pair a phone…" sheet (`sheet.pair`; docs/mobile.md): a QR the mmux phone app scans, with one-time
//! tokens from the checked hosts' daemons. Pure state + view; the I/O (`pair_qr`) is mmux-ffi `pair.rs`.
//!
//! ```text
//! pair-phone ─► open: connected hosts checked, label "iPhone" ─► Effect::PairPhone {hosts, label, gen}
//! toggle <host> · label <text> · regenerate ─► gen += 1 ─► Effect::PairPhone (a stale answer is dropped)
//! ffi pair_qr ─► AppState::pair_done(gen, Ok(uri, expires_ms, failed) | Err) ─► view ─► Swift PairOverlay
//! close (Esc) ─► gone (the tokens expire on their own)
//! ```

use serde::{Deserialize, Serialize};

/// The label a new sheet starts with.
pub const DEFAULT_LABEL: &str = "iPhone";
/// The sheet's container element id.
pub const SHEET_ID: &str = "sheet.pair";

/// A finished `pair_qr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairDone {
    pub uri: String,
    pub expires_ms: u64,
    pub failed: Vec<(String, String)>,
}

/// The open sheet (`AppState.pair`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairSheet {
    /// (host, checked), sidebar order.
    pub hosts: Vec<(String, bool)>,
    pub label: String,
    /// Bumped by every request: only the latest answer lands.
    pub generation: u64,
    pub busy: bool,
    pub done: Option<PairDone>,
    /// No host issued a token / none checked.
    pub error: Option<String>,
}

impl PairSheet {
    /// `hosts`: (name, connected) in sidebar order; the connected ones start checked.
    pub fn new(hosts: impl IntoIterator<Item = (String, bool)>) -> PairSheet {
        PairSheet { hosts: hosts.into_iter().collect(), label: DEFAULT_LABEL.into(), generation: 0, busy: false, done: None, error: None }
    }

    pub fn checked(&self) -> Vec<String> {
        self.hosts.iter().filter(|(_, c)| *c).map(|(h, _)| h.clone()).collect()
    }

    /// Flip a host's tick. False: no such host.
    pub fn toggle(&mut self, host: &str) -> bool {
        match self.hosts.iter_mut().find(|(h, _)| h == host) {
            Some((_, c)) => {
                *c = !*c;
                true
            }
            None => false,
        }
    }

    /// Start a new request: Some((hosts, label, generation)) to ask for, None when no host is checked.
    pub fn request(&mut self) -> Option<(Vec<String>, String, u64)> {
        self.generation += 1;
        let hosts = self.checked();
        if hosts.is_empty() {
            self.busy = false;
            self.done = None;
            self.error = Some("Pick at least one machine".into());
            return None;
        }
        self.busy = true;
        self.error = None;
        Some((hosts, self.label.clone(), self.generation))
    }

    /// A `pair_qr` answer. False: stale (a newer request is on its way), dropped.
    pub fn finish(&mut self, generation: u64, r: Result<PairDone, String>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.busy = false;
        match r {
            Ok(d) => {
                self.done = Some(d);
                self.error = None;
            }
            Err(e) => {
                self.done = None;
                self.error = Some(e);
            }
        }
        true
    }

    pub fn view(&self, online: impl Fn(&str) -> bool) -> PairSheetView {
        let d = self.done.as_ref();
        PairSheetView {
            id: SHEET_ID.into(),
            title: "Pair a phone".into(),
            label: self.label.clone(),
            hosts: self.hosts.iter().map(|(h, c)| PairHostView { id: format!("sheet.pair.host:{h}"), name: h.clone(), checked: *c, online: online(h) }).collect(),
            busy: self.busy,
            uri: d.map(|d| d.uri.clone()),
            expires_ms: d.map(|d| d.expires_ms),
            failed: d.map(|d| d.failed.iter().map(|(h, why)| PairFailView { id: format!("sheet.pair.failed:{h}"), host: h.clone(), reason: why.clone() }).collect()).unwrap_or_default(),
            error: self.error.clone(),
        }
    }
}

/// `ViewModel.pair` (Swift `PairSheetModel`, PairSheet.swift).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairSheetView {
    /// `sheet.pair`.
    pub id: String,
    pub title: String,
    /// The phone's name (`sheet.pair.label` → `pair-phone label`).
    pub label: String,
    pub hosts: Vec<PairHostView>,
    /// A request is on its way.
    #[serde(default)]
    pub busy: bool,
    /// `mmux://pair?p=…`: what the QR encodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    /// When the QR stops working (unix ms; the earliest token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    /// Hosts that issued no token.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<PairFailView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairHostView {
    /// `sheet.pair.host:<name>` (click = `pair-phone toggle <name>`).
    pub id: String,
    pub name: String,
    pub checked: bool,
    pub online: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairFailView {
    /// `sheet.pair.failed:<host>` (text).
    pub id: String,
    pub host: String,
    pub reason: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet() -> PairSheet {
        PairSheet::new([("mbp".to_string(), true), ("atlas".to_string(), true), ("prod-box".to_string(), false)])
    }

    #[test]
    fn opens_with_the_connected_hosts_checked() {
        let s = sheet();
        assert_eq!(s.checked(), ["mbp", "atlas"]);
        assert_eq!(s.label, "iPhone");
    }

    #[test]
    fn toggles_and_requests() {
        let mut s = sheet();
        assert!(s.toggle("prod-box"));
        assert!(!s.toggle("nope"));
        let (h, l, g) = s.request().unwrap();
        assert_eq!((h, l.as_str(), g), (vec!["mbp".to_string(), "atlas".into(), "prod-box".into()], "iPhone", 1));
        assert!(s.busy);
    }

    #[test]
    fn nothing_checked_is_an_error_not_a_request() {
        let mut s = sheet();
        s.toggle("mbp");
        s.toggle("atlas");
        assert!(s.request().is_none());
        assert_eq!(s.error.as_deref(), Some("Pick at least one machine"));
        assert!(!s.busy);
    }

    #[test]
    fn a_stale_answer_is_dropped() {
        let mut s = sheet();
        let (_, _, g1) = s.request().unwrap();
        let (_, _, g2) = s.request().unwrap();
        let d = |u: &str| PairDone { uri: u.into(), expires_ms: 5, failed: vec![("atlas".into(), "offline".into())] };
        assert!(!s.finish(g1, Ok(d("old"))));
        assert!(s.busy && s.done.is_none());
        assert!(s.finish(g2, Ok(d("new"))));
        let v = s.view(|h| h != "prod-box");
        assert_eq!(v.uri.as_deref(), Some("new"));
        assert_eq!(v.expires_ms, Some(5));
        assert_eq!(v.failed[0].id, "sheet.pair.failed:atlas");
        assert_eq!(v.hosts[2].id, "sheet.pair.host:prod-box");
        assert!(!v.hosts[2].online && !v.hosts[2].checked);
        assert!(!v.busy);
    }

    #[test]
    fn an_error_clears_the_qr() {
        let mut s = sheet();
        let (_, _, g) = s.request().unwrap();
        s.finish(g, Ok(PairDone { uri: "u".into(), expires_ms: 1, failed: vec![] }));
        let (_, _, g) = s.request().unwrap();
        s.finish(g, Err("atlas: no daemon".into()));
        let v = s.view(|_| true);
        assert!(v.uri.is_none());
        assert_eq!(v.error.as_deref(), Some("atlas: no daemon"));
    }
}
