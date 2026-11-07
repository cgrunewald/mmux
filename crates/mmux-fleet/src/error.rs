//! Errors and line-numbered diagnostics (CONTRACTS §9.8, §13). Frozen after f01.

use serde::{Deserialize, Serialize};

use mmux_proto::fleet::reason;

/// One diagnostic in a manifest or network.toml: 1-based `line`/`col`
/// (0 = no position, e.g. a whole-file error).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Diag {
    pub line: u32,
    pub col: u32,
    pub msg: String,
}

impl Diag {
    pub fn new(line: u32, col: u32, msg: impl Into<String>) -> Self { Self { line, col, msg: msg.into() } }

    /// A diagnostic with no position.
    pub fn whole(msg: impl Into<String>) -> Self { Self::new(0, 0, msg) }

    /// Position of byte `offset` in `text` (1-based line and column, columns in chars).
    pub fn at(text: &str, offset: usize, msg: impl Into<String>) -> Self {
        let mut offset = offset.min(text.len());
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
        let before = &text[..offset];
        let line = before.matches('\n').count() as u32 + 1;
        let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) as u32 + 1;
        Self::new(line, col, msg)
    }

    /// From a `toml` parse error (its span start), or a whole-file diag without a span.
    pub fn from_toml(text: &str, e: &toml::de::Error) -> Self {
        let msg = e.message().to_owned();
        match e.span() {
            Some(span) => Self::at(text, span.start, msg),
            None => Self::whole(msg),
        }
    }
}

impl std::fmt::Display for Diag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line == 0 {
            f.write_str(&self.msg)
        } else {
            write!(f, "{}:{}: {}", self.line, self.col, self.msg)
        }
    }
}

/// Errors of the pure fleet crate.
#[derive(Debug, thiserror::Error)]
pub enum FleetError {
    /// A seam not filled yet (the string names the bead, e.g. `"f04"`).
    #[error("not implemented ({0})")]
    NotImplemented(&'static str),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// A manifest / network.toml / doc body failed validation.
    #[error("invalid: {}", .0.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("; "))]
    Invalid(Vec<Diag>),
    #[error("message or doc is unsigned")]
    Unsigned,
    #[error("bad signature")]
    BadSignature,
    #[error("{0} is not in the roster")]
    NotInRoster(String),
    /// A doc or enrollment signed by another fleet key than the pinned one.
    #[error("fleet key mismatch")]
    FleetMismatch,
    /// Rollback: a doc older than the one held.
    #[error("stale doc: have v{have}, got v{got}")]
    Stale { have: u64, got: u64 },
    #[error("key: {0}")]
    Key(String),
    #[error("seal: {0}")]
    Seal(String),
    #[error("encode: {0}")]
    Encode(String),
    #[error("decode: {0}")]
    Decode(String),
    #[error("no route from {from} to {to}")]
    NoRoute { from: String, to: String },
}

impl FleetError {
    /// The §13 `data.reason` for this error, if one fits.
    pub fn reason(&self) -> Option<&'static str> {
        Some(match self {
            Self::Unsigned => reason::UNSIGNED,
            Self::BadSignature => reason::BAD_SIGNATURE,
            Self::NotInRoster(_) => reason::NOT_IN_ROSTER,
            Self::FleetMismatch => reason::FLEET_MISMATCH,
            Self::Stale { .. } => reason::STALE_PLACEMENT,
            Self::NoRoute { .. } => reason::NO_ROUTE,
            _ => return None,
        })
    }
}

pub type Result<T, E = FleetError> = std::result::Result<T, E>;
