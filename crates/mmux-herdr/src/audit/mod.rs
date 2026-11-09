//! Third-party code review gate for herdr mods (mod-audit).
//!
//! Mods are third-party JavaScript. Once loaded, `exec` runs any command with the login shell's environment,
//! `hc` drives every pane (`hc send` types into a shell), `fetch` reaches the network and `writeTextFile`
//! writes any file of the user. This module lets a person see those calls before a bundle runs, and makes the
//! app run them only for bundles that were approved.
//!
//! ```text
//!  bundle files ──► scan (Boa parser, imports followed) ──► findings (file:line:col, literal argv/URL, link)
//!        │                                                        │
//!        └──► content hash (every file of each mod + imports) ────┴──► .state/approvals.json
//!                                                                          │
//!  mod code ─ exec/hc/fetch/writeTextFile ─► gate (calling mod → bundle → hash ok? kind approved?) ─► run | deny
//! ```
//!
//! - [`scan`]: the static scanner (one file / a set of files with cross-file imports).
//! - [`bundle`]: which files a mod loads, content hashes, auditing a folder.
//! - [`state`]: the approvals store, grandfathering on upgrade, first-party (seeded) mods.
//! - [`gate`]: the runtime check the engine calls before each capability call.

pub mod bundle;
pub mod gate;
pub mod scan;
pub mod state;

use serde::{Deserialize, Serialize};

/// What a call can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// Runs a program (`exec`, `child_process`).
    Exec,
    /// Runs `hc` (labels, `hc send` types into panes).
    Hc,
    /// Network (`fetch`, `http`).
    Fetch,
    /// Writes a file (`writeTextFile`, `fs.writeFile`, …).
    FsWrite,
    /// Not statically known: computed member access, a capability passed as a value, `eval`, `Function`,
    /// dynamic `import()`, a file that does not parse. Review by hand.
    Dynamic,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Exec,
        Kind::Hc,
        Kind::Fetch,
        Kind::FsWrite,
        Kind::Dynamic,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Exec => "exec",
            Kind::Hc => "hc",
            Kind::Fetch => "fetch",
            Kind::FsWrite => "fs-write",
            Kind::Dynamic => "dynamic",
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One capability use found in the code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub kind: Kind,
    /// Path relative to the bundle (or home) root, `/`-separated: `mods/x/main.js`.
    pub file: String,
    pub line: u32,
    pub col: u32,
    /// How it is called: `exec`, `herdr.exec`, `fetch`, `eval`, `import()`, …
    pub call: String,
    /// The command + argv / hc argv / URL / path when statically known, else the expression's source.
    pub detail: String,
    /// `detail` is fully literal (no expression parts).
    pub literal: bool,
    /// Extra context: "via alias e", "remote machine", "capability used as a value", …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Where to read the code: a GitHub blob URL pinned to a commit, or `file://`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// Counts per kind, in [`Kind::ALL`] order.
pub fn kind_counts(fs: &[Finding]) -> Vec<(Kind, usize)> {
    Kind::ALL
        .iter()
        .map(|k| (*k, fs.iter().filter(|f| f.kind == *k).count()))
        .filter(|(_, n)| *n > 0)
        .collect()
}

/// `"12 exec, 3 hc, 1 dynamic"` (or `"none"`).
pub fn kind_summary(fs: &[Finding]) -> String {
    let c = kind_counts(fs);
    if c.is_empty() {
        return "none".into();
    }
    c.iter()
        .map(|(k, n)| format!("{n} {k}"))
        .collect::<Vec<_>>()
        .join(", ")
}
