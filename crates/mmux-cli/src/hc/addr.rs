//! Terminal addresses: `t<n>` (this machine's daemon), `<machine>/t<n>` (the
//! daemon of a host from the mmux config). A pane id (ULID) works in place of
//! `t<n>`. `local/t<n>` is the same as `t<n>`.

use std::fmt;

/// A parsed address. `machine: None` = this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub machine: Option<String>,
    /// `t<n>` or a pane id, as the daemon accepts it (no machine prefix).
    pub term: String,
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.machine {
            Some(m) => write!(f, "{m}/{}", self.term),
            None => f.write_str(&self.term),
        }
    }
}

/// `[A-Za-z0-9][A-Za-z0-9_.-]{0,63}`: a host name from the mmux config.
pub fn valid_machine(m: &str) -> bool {
    let b = m.as_bytes();
    !b.is_empty() && b.len() <= 64 && b[0].is_ascii_alphanumeric() && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

/// `t<n>` with n ≥ 1, no leading zeros.
fn valid_t(t: &str) -> bool {
    let Some(n) = t.strip_prefix('t') else { return false };
    !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) && !n.starts_with('0')
}

/// A pane id: 26 Crockford base32 characters.
fn valid_pane_id(t: &str) -> bool { t.len() == 26 && t.parse::<mmux_proto::ids::PaneId>().is_ok() }

pub fn parse(s: &str) -> Result<Address, String> {
    let (machine, term) = match s.split_once('/') {
        Some((m, t)) => {
            if !valid_machine(m) {
                return Err(format!("bad machine name in address {s:?}"));
            }
            (if m == "local" { None } else { Some(m.to_owned()) }, t)
        }
        None => (None, s),
    };
    if !(valid_t(term) || valid_pane_id(term)) {
        return Err(format!("bad terminal address {s:?} (want t<n> or <machine>/t<n>)"));
    }
    Ok(Address { machine, term: term.to_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(parse("t7").unwrap(), Address { machine: None, term: "t7".into() });
        assert_eq!(parse("local/t7").unwrap(), Address { machine: None, term: "t7".into() });
        assert_eq!(parse("vps/t12").unwrap().to_string(), "vps/t12");
        for bad in ["", "t", "t0", "t07", "7", "x7", "vps/", "/t1", "a/b/t1", "vps/t1x", "-x/t1", "t1/"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
