//! Data model (§4), git types (§8), resources (§11), plugin metadata (§10).
//!
//! All structs use `#[serde(default)]` so fields can be added without breaking
//! older peers (missing -> default, unknown -> ignored). Timestamps are unix
//! milliseconds (u64).

use std::{collections::BTreeMap, fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{
    ids::{ClientId, HostId, PaneId, RepoId, SessionId, WorktreeId},
    value::Value,
};

/// A known machine (app side).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Host {
    pub id: HostId,
    pub name: String,
    pub ssh_target: Option<String>,
    pub os: String,
    pub arch: String,
    pub daemon_version: String,
}

/// `host.info` result: the daemon describing itself.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HostInfo {
    pub host_id: HostId,
    /// hostname
    pub name: String,
    pub os: String,
    pub arch: String,
    pub daemon_version: String,
    pub ghostty_rev: String,
    pub caps: Vec<String>,
    pub started_at: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Remote {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Repo {
    pub id: RepoId,
    /// Path of the main worktree.
    pub path: String,
    pub name: String,
    pub remotes: Vec<Remote>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Worktree {
    pub id: WorktreeId,
    pub repo_id: RepoId,
    pub path: String,
    pub branch: Option<String>,
    pub head_oid: String,
    pub is_main: bool,
    pub dirty: bool,
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    #[default]
    Live,
    Dead,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub id: SessionId,
    pub name: String,
    pub worktree_id: Option<WorktreeId>,
    pub cwd: String,
    pub panes: Vec<PaneId>,
    /// Opaque layout (owned by mmux-core), see `layout.get/put`.
    #[serde(with = "serde_bytes")]
    pub layout_blob: Option<Vec<u8>>,
    pub created_at: u64,
    pub state: SessionState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneKind {
    #[default]
    Shell,
    Nvim,
    Command,
    Plugin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneState {
    #[default]
    Running,
    Exited,
    /// Rebuilt from the journal, process not yet respawned (§15).
    Restored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

/// Process exit: exactly one of `code` / `signal` is normally set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExitStatus {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Pane {
    pub id: PaneId,
    pub session_id: SessionId,
    pub kind: PaneKind,
    pub argv: Vec<String>,
    pub cwd: String,
    pub env_overrides: BTreeMap<String, String>,
    pub size: Size,
    pub title: String,
    pub osc7_cwd: Option<String>,
    pub pid: Option<u32>,
    pub exit_status: Option<ExitStatus>,
    pub last_activity: u64,
    /// Foreground program name (tcgetpgrp + title heuristics, §13).
    pub program: Option<String>,
    pub state: PaneState,
    /// Never written to the journal (§15).
    pub private: bool,
    /// Last command line from shell integration (OSC 1337 MmuxCmd), for "was running" on restore (§15).
    pub last_command: Option<String>,
    /// True between OSC 133 C and D.
    pub command_running: bool,
    /// Worktree containing the pane's cwd (daemon-derived, §8).
    pub worktree: Option<WorktreeId>,
    /// `pane.decorate` badges by source (plugin name), §10.
    pub badges: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Client {
    pub id: ClientId,
    pub name: String,
    pub attached_panes: Vec<PaneId>,
    pub active_pane: Option<PaneId>,
    pub focused_at: u64,
}

// ---------------------------------------------------------------- git (§8)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    #[default]
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Untracked,
    Conflicted,
}

/// One entry of `GitSummary.files`. `index` = HEAD vs index (staged),
/// `worktree` = index vs worktree (unstaged).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FileStatus {
    pub path: String,
    pub old_path: Option<String>,
    pub index: Option<ChangeKind>,
    pub worktree: Option<ChangeKind>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GitSummary {
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub staged: u32,
    pub unstaged: u32,
    pub untracked: u32,
    pub conflicted: u32,
    /// Capped at [`GitSummary::MAX_FILES`]; `truncated` set past that.
    pub files: Vec<FileStatus>,
    pub truncated: bool,
}

impl GitSummary {
    pub const MAX_FILES: usize = 2000;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    #[default]
    Ctx,
    Add,
    Del,
}

impl LineKind {
    fn marker(self) -> char {
        match self {
            LineKind::Ctx => ' ',
            LineKind::Add => '+',
            LineKind::Del => '-',
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
    pub text: String,
}

/// Stable hunk id: 64-bit FNV-1a over path, header and line content,
/// rendered as 16 lowercase hex chars.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HunkId(pub String);

impl HunkId {
    pub fn compute(path: &str, header: &str, lines: &[DiffLine]) -> Self {
        const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut h = OFFSET;
        let mut feed = |bytes: &[u8]| {
            for b in bytes {
                h ^= u64::from(*b);
                h = h.wrapping_mul(PRIME);
            }
        };
        feed(path.as_bytes());
        feed(&[0]);
        feed(header.as_bytes());
        feed(&[0]);
        for l in lines {
            let mut m = [0u8; 4];
            feed(l.kind.marker().encode_utf8(&mut m).as_bytes());
            feed(l.text.as_bytes());
            feed(b"\n");
        }
        HunkId(format!("{h:016x}"))
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Hunk {
    pub id: HunkId,
    /// `@@ -a,b +c,d @@ ctx`
    pub header: String,
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub status: ChangeKind,
    pub binary: bool,
    pub hunks: Vec<Hunk>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffScope {
    #[default]
    Unstaged,
    Staged,
    /// Worktree vs a ref (`git.diff{base}`).
    Ref,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Commit {
    pub oid: String,
    pub summary: String,
    pub author: String,
    /// unix ms
    pub time: u64,
    pub parents: Vec<String>,
}

// ---------------------------------------------------------- resources (§11)

/// `diff | page | file | log | url | pr | plugin:<view>` (wire: that string).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum ResourceKind {
    #[default]
    Diff,
    Page,
    File,
    Log,
    Url,
    Pr,
    Plugin(String),
    /// Unknown kind from a newer peer.
    Other(String),
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResourceKind::Diff => f.write_str("diff"),
            ResourceKind::Page => f.write_str("page"),
            ResourceKind::File => f.write_str("file"),
            ResourceKind::Log => f.write_str("log"),
            ResourceKind::Url => f.write_str("url"),
            ResourceKind::Pr => f.write_str("pr"),
            ResourceKind::Plugin(v) => write!(f, "plugin:{v}"),
            ResourceKind::Other(s) => f.write_str(s),
        }
    }
}

impl FromStr for ResourceKind {
    type Err = std::convert::Infallible;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "diff" => ResourceKind::Diff,
            "page" => ResourceKind::Page,
            "file" => ResourceKind::File,
            "log" => ResourceKind::Log,
            "url" => ResourceKind::Url,
            "pr" => ResourceKind::Pr,
            s => match s.strip_prefix("plugin:") {
                Some(v) => ResourceKind::Plugin(v.to_owned()),
                None => ResourceKind::Other(s.to_owned()),
            },
        })
    }
}

impl Serialize for ResourceKind {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ResourceKind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(s.parse().unwrap())
    }
}

/// `{ host_id, kind, uri }`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Resource {
    pub host_id: HostId,
    pub kind: ResourceKind,
    pub uri: String,
}

// ------------------------------------------------------------ plugins (§10)

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginCommandDecl {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewKind {
    #[default]
    Tree,
    List,
    Table,
    Markdown,
    Form,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginViewDecl {
    pub id: String,
    pub title: String,
    /// e.g. `sidebar.worktree`
    pub location: String,
    pub kind: ViewKind,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginInfo {
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub running: bool,
    pub activation: Vec<String>,
    pub permissions: Vec<String>,
    pub commands: Vec<PluginCommandDecl>,
    pub views: Vec<PluginViewDecl>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyLevel {
    #[default]
    Info,
    Warn,
    Error,
}

/// Rendered declared-UI view (schema owned by the plugin API; carried raw).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginViewContent {
    pub plugin: String,
    pub view: String,
    #[serde(default)]
    pub kind: ViewKind,
    #[serde(default = "crate::value::nil")]
    pub content: Value,
}
