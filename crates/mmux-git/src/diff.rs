//! Structured diffs (§8): `FileDiff`/`Hunk`/`DiffLine` with stable FNV-1a hunk
//! ids (from mmux-proto), 256 KiB paging, and patch generation for hunk
//! staging via `git apply --cached`.

use std::{collections::BTreeMap, path::Path};

use gix::bstr::ByteSlice;
use gix::diff::blob::{
    unified_diff::{ConsumeHunk, ContextSize, DiffLineKind, HunkHeader},
    Algorithm, InternedInput, UnifiedDiff,
};
use mmux_proto::{
    methods::GitDiffResult,
    model::{ChangeKind, DiffLine, DiffScope, FileDiff, FileStatus, Hunk, HunkId, LineKind},
};

use crate::{
    err::{invalid, Ctx, Result},
    status::{collect, open},
};

/// Max serialized size of one `git.diff` page (leaves slack under 256 KiB for
/// the CTRL envelope).
pub const PAGE_BUDGET: usize = 256 * 1024 - 8 * 1024;
/// Bytes scanned for NUL to classify a blob as binary (same as git).
const BINARY_SNIFF: usize = 8000;

/// A file diff plus what is needed to turn its hunks back into a patch.
#[derive(Debug, Clone)]
pub struct DiffFile {
    pub diff: FileDiff,
    /// Git modes (`0o100644` ...); `None` = side missing.
    pub old_mode: Option<u32>,
    pub new_mode: Option<u32>,
    /// Per hunk, per line: the line has no trailing newline (end of file).
    pub no_eol: Vec<Vec<bool>>,
}

#[derive(Debug, Clone)]
enum Side {
    Missing,
    Blob { id: gix::ObjectId, mode: u32 },
    Worktree,
}

/// Diff options mirroring `git.diff` params.
#[derive(Debug, Clone, Default)]
pub struct DiffRequest {
    pub scope: DiffScope,
    pub base: Option<String>,
    pub paths: Option<Vec<String>>,
    pub context: Option<u32>,
}

fn path_selected(paths: &Option<Vec<String>>, p: &str) -> bool {
    match paths {
        None => true,
        Some(sel) if sel.is_empty() => true,
        Some(sel) => sel.iter().any(|s| {
            let s = s.trim_end_matches('/');
            p == s
                || (p.starts_with(s) && p.as_bytes().get(s.len()) == Some(&b'/'))
                || s.is_empty()
                || s == "."
        }),
    }
}

/// Compute the full (unpaged) diff for a worktree, sorted by path (blocking).
pub fn compute(worktree: &Path, req: &DiffRequest) -> Result<Vec<DiffFile>> {
    let repo = open(worktree)?;
    let ctx = req.context.unwrap_or(3);
    let index = repo.index_or_empty().ctx("index")?;
    let head_tree = match repo.head_tree_id() {
        Ok(id) => Some(id.detach()),
        Err(_) => None,
    };
    let (files, old_tree): (BTreeMap<String, FileStatus>, Option<gix::ObjectId>) = match req.scope {
        DiffScope::Unstaged | DiffScope::Staged => (collect(&repo, None)?, head_tree),
        DiffScope::Ref => {
            let base = req
                .base
                .as_deref()
                .ok_or_else(|| invalid("git.diff scope=ref needs base"))?;
            let tree = repo
                .rev_parse_single(base)
                .map_err(|e| invalid(format!("bad base {base:?}: {e}")))?
                .object()
                .ctx("base object")?
                .peel_to_tree()
                .ctx("base tree")?
                .id;
            (collect(&repo, Some(tree))?, Some(tree))
        }
    };
    let tree_entry = |path: &str| -> Result<Side> {
        let Some(t) = old_tree else {
            return Ok(Side::Missing);
        };
        let tree = repo.find_tree(t).ctx("tree")?;
        Ok(match tree.lookup_entry_by_path(path).ctx("tree lookup")? {
            Some(e) => Side::Blob {
                id: e.object_id(),
                mode: e.mode().value() as u32,
            },
            None => Side::Missing,
        })
    };
    let index_entry = |path: &str, stage_fallback: bool| -> Side {
        let p = path.as_bytes().as_bstr();
        let e = index
            .entry_by_path_and_stage(p, gix::index::entry::Stage::Unconflicted)
            .or_else(|| {
                stage_fallback
                    .then(|| index.entry_by_path_and_stage(p, gix::index::entry::Stage::Ours))
                    .flatten()
            });
        match e {
            Some(e) => Side::Blob {
                id: e.id,
                mode: e.mode.bits(),
            },
            None => Side::Missing,
        }
    };
    let workdir = repo
        .workdir()
        .ok_or_else(|| invalid("bare repository has no worktree"))?
        .to_owned();
    let mut out = Vec::new();
    for (path, f) in &files {
        if !path_selected(&req.paths, path) {
            continue;
        }
        let (old, new, status) = match req.scope {
            DiffScope::Unstaged => {
                let Some(k) = f.worktree else { continue };
                let old = if k == ChangeKind::Untracked {
                    Side::Missing
                } else {
                    index_entry(path, true)
                };
                let new = if k == ChangeKind::Deleted {
                    Side::Missing
                } else {
                    Side::Worktree
                };
                (old, new, k)
            }
            DiffScope::Staged => {
                let Some(k) = f.index else { continue };
                if k == ChangeKind::Conflicted {
                    continue;
                }
                let old = tree_entry(f.old_path.as_deref().unwrap_or(path))?;
                (old, index_entry(path, false), k)
            }
            DiffScope::Ref => {
                if f.worktree == Some(ChangeKind::Untracked) {
                    continue;
                }
                let old = tree_entry(path)?;
                let on_disk = workdir.join(path).symlink_metadata().is_ok();
                let new = if on_disk {
                    Side::Worktree
                } else {
                    Side::Missing
                };
                let k = match (&old, &new) {
                    (Side::Missing, Side::Missing) => continue,
                    (Side::Missing, _) => ChangeKind::Added,
                    (_, Side::Missing) => ChangeKind::Deleted,
                    _ => ChangeKind::Modified,
                };
                (old, new, k)
            }
        };
        let (old_bytes, old_mode) = read_side(&repo, &workdir, path, &old)?;
        let (new_bytes, new_mode) = read_side(&repo, &workdir, path, &new)?;
        if old_bytes == new_bytes && old_mode == new_mode {
            continue;
        }
        out.push(file_diff(
            path, None, status, &old_bytes, &new_bytes, old_mode, new_mode, ctx,
        ));
    }
    Ok(out)
}

fn read_side(
    repo: &gix::Repository,
    workdir: &Path,
    path: &str,
    side: &Side,
) -> Result<(Vec<u8>, Option<u32>)> {
    Ok(match side {
        Side::Missing => (Vec::new(), None),
        Side::Blob { id, mode } => {
            if *mode == 0o160000 {
                // Submodule: show the commit id like git does.
                (
                    format!("Subproject commit {id}\n").into_bytes(),
                    Some(*mode),
                )
            } else {
                (
                    repo.find_object(*id).ctx("blob")?.detach().data,
                    Some(*mode),
                )
            }
        }
        Side::Worktree => {
            let full = workdir.join(path);
            let md = full.symlink_metadata().ctx("stat")?;
            if md.file_type().is_symlink() {
                let target = std::fs::read_link(&full).ctx("readlink")?;
                (
                    target.to_string_lossy().into_owned().into_bytes(),
                    Some(0o120000),
                )
            } else if md.is_dir() {
                (Vec::new(), Some(0o160000))
            } else {
                use std::os::unix::fs::PermissionsExt;
                let mode = if md.permissions().mode() & 0o111 != 0 {
                    0o100755
                } else {
                    0o100644
                };
                (std::fs::read(&full).ctx("read")?, Some(mode))
            }
        }
    })
}

fn is_binary(b: &[u8]) -> bool {
    b[..b.len().min(BINARY_SNIFF)].contains(&0)
}

fn range(start: u32, len: u32) -> String {
    if len == 1 {
        format!("{start}")
    } else {
        format!("{start},{len}")
    }
}

struct Collect {
    path: String,
    hunks: Vec<Hunk>,
    no_eol: Vec<Vec<bool>>,
}

impl ConsumeHunk for Collect {
    type Out = (Vec<Hunk>, Vec<Vec<bool>>);

    fn consume_hunk(
        &mut self,
        h: HunkHeader,
        lines: &[(DiffLineKind, &[u8])],
    ) -> std::io::Result<()> {
        // git prints the line *before* an empty range (`-0,0` for a new file).
        let old_start = if h.before_hunk_len == 0 {
            h.before_hunk_start - 1
        } else {
            h.before_hunk_start
        };
        let new_start = if h.after_hunk_len == 0 {
            h.after_hunk_start - 1
        } else {
            h.after_hunk_start
        };
        let header = format!(
            "@@ -{} +{} @@",
            range(old_start, h.before_hunk_len),
            range(new_start, h.after_hunk_len)
        );
        let (mut o, mut n) = (h.before_hunk_start, h.after_hunk_start);
        let mut out = Vec::with_capacity(lines.len());
        let mut eol = Vec::with_capacity(lines.len());
        for (kind, raw) in lines {
            let has_nl = raw.last() == Some(&b'\n');
            let body = if has_nl { &raw[..raw.len() - 1] } else { raw };
            let text = body.to_str_lossy().into_owned();
            let (kind, old_no, new_no) = match kind {
                DiffLineKind::Context => {
                    let r = (LineKind::Ctx, Some(o), Some(n));
                    o += 1;
                    n += 1;
                    r
                }
                DiffLineKind::Remove => {
                    o += 1;
                    (LineKind::Del, Some(o - 1), None)
                }
                DiffLineKind::Add => {
                    n += 1;
                    (LineKind::Add, None, Some(n - 1))
                }
            };
            out.push(DiffLine {
                kind,
                old_no,
                new_no,
                text,
            });
            eol.push(!has_nl);
        }
        let id = HunkId::compute(&self.path, &header, &out);
        self.hunks.push(Hunk {
            id,
            header,
            old_start,
            old_lines: h.before_hunk_len,
            new_start,
            new_lines: h.after_hunk_len,
            lines: out,
        });
        self.no_eol.push(eol);
        Ok(())
    }

    fn finish(self) -> Self::Out {
        (self.hunks, self.no_eol)
    }
}

/// Line diff of two blobs into a [`DiffFile`].
#[allow(clippy::too_many_arguments)]
pub fn file_diff(
    path: &str,
    old_path: Option<String>,
    status: ChangeKind,
    old: &[u8],
    new: &[u8],
    old_mode: Option<u32>,
    new_mode: Option<u32>,
    context: u32,
) -> DiffFile {
    let mut diff = FileDiff {
        path: path.to_owned(),
        old_path,
        status,
        binary: false,
        hunks: Vec::new(),
    };
    if is_binary(old) || is_binary(new) {
        diff.binary = true;
        return DiffFile {
            diff,
            old_mode,
            new_mode,
            no_eol: Vec::new(),
        };
    }
    let input = InternedInput::new(old, new);
    let d = gix::diff::blob::diff_with_slider_heuristics(Algorithm::Histogram, &input);
    let sink = Collect {
        path: path.to_owned(),
        hunks: Vec::new(),
        no_eol: Vec::new(),
    };
    let (hunks, no_eol) = UnifiedDiff::new(&d, &input, sink, ContextSize::symmetrical(context))
        .consume()
        .expect("collect sink never fails");
    diff.hunks = hunks;
    DiffFile {
        diff,
        old_mode,
        new_mode,
        no_eol,
    }
}

// ------------------------------------------------------------------ paging

fn encoded_len<T: serde::Serialize>(v: &T) -> usize {
    rmp_serde::to_vec_named(v)
        .map(|b| b.len())
        .unwrap_or(usize::MAX)
}

fn parse_cursor(c: &str) -> Result<(usize, &str)> {
    let (h, p) = c
        .split_once(':')
        .ok_or_else(|| invalid("bad diff cursor"))?;
    Ok((h.parse().map_err(|_| invalid("bad diff cursor"))?, p))
}

/// One page (≤ `budget` bytes msgpack) of `files`, starting at `cursor`.
/// Cursor = `"<hunk index>:<path>"` of the first hunk not yet returned.
/// A single hunk larger than the budget cannot be paged; its file is
/// returned with `binary: true` and no hunks ("too large to display").
pub fn page(files: Vec<DiffFile>, cursor: Option<&str>, budget: usize) -> Result<GitDiffResult> {
    let (mut skip_hunks, start_path) = match cursor {
        Some(c) => parse_cursor(c)?,
        None => (0, ""),
    };
    let mut out = GitDiffResult::default();
    let mut used = 16usize;
    for f in files.into_iter().map(|f| f.diff) {
        if f.path.as_str() < start_path {
            continue;
        }
        if f.path.as_str() != start_path {
            skip_hunks = 0;
        }
        let mut head = FileDiff {
            hunks: Vec::new(),
            ..f.clone()
        };
        let head_len = encoded_len(&head);
        if used + head_len > budget && !out.files.is_empty() {
            out.next_cursor = Some(format!("{skip_hunks}:{}", f.path));
            return Ok(out);
        }
        used += head_len;
        let mut too_big = false;
        for (i, h) in f.hunks.into_iter().enumerate().skip(skip_hunks) {
            let len = encoded_len(&h);
            if head_len + len > budget {
                too_big = true;
                break;
            }
            if used + len > budget {
                let cursor = format!("{i}:{}", head.path);
                out.files.push(head);
                out.next_cursor = Some(cursor);
                return Ok(out);
            }
            used += len;
            head.hunks.push(h);
        }
        if too_big {
            head.hunks.clear();
            head.binary = true;
        }
        out.files.push(head);
        skip_hunks = 0;
    }
    Ok(out)
}

// ------------------------------------------------------------------ patches

fn write_mode_header(p: &mut String, f: &DiffFile) {
    match (f.old_mode, f.new_mode) {
        (None, Some(m)) => p.push_str(&format!("new file mode {m:o}\n")),
        (Some(m), None) => p.push_str(&format!("deleted file mode {m:o}\n")),
        (Some(a), Some(b)) if a != b => p.push_str(&format!("old mode {a:o}\nnew mode {b:o}\n")),
        _ => {}
    }
}

/// A `git apply`-able patch containing only the hunks of `f` at `which`.
pub fn patch_for(f: &DiffFile, which: &[usize]) -> String {
    let path = &f.diff.path;
    let old_path = f.diff.old_path.as_deref().unwrap_or(path);
    let mut p = format!("diff --git a/{old_path} b/{path}\n");
    write_mode_header(&mut p, f);
    p.push_str(&if f.old_mode.is_none() {
        "--- /dev/null\n".to_owned()
    } else {
        format!("--- a/{old_path}\n")
    });
    p.push_str(&if f.new_mode.is_none() {
        "+++ /dev/null\n".to_owned()
    } else {
        format!("+++ b/{path}\n")
    });
    for &i in which {
        let h = &f.diff.hunks[i];
        p.push_str(&h.header);
        p.push('\n');
        for (j, l) in h.lines.iter().enumerate() {
            p.push(match l.kind {
                LineKind::Ctx => ' ',
                LineKind::Add => '+',
                LineKind::Del => '-',
            });
            p.push_str(&l.text);
            p.push('\n');
            if f.no_eol
                .get(i)
                .and_then(|v| v.get(j))
                .copied()
                .unwrap_or(false)
            {
                p.push_str("\\ No newline at end of file\n");
            }
        }
    }
    p
}

/// Find `ids` among `files`; returns the combined patch. Unknown id -> NotFound.
pub fn patch_for_ids(files: &[DiffFile], ids: &[HunkId]) -> Result<String> {
    let mut want: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for id in ids {
        let found = files.iter().enumerate().find_map(|(fi, f)| {
            f.diff
                .hunks
                .iter()
                .position(|h| &h.id == id)
                .map(|hi| (fi, hi))
        });
        let (fi, hi) = found.ok_or_else(|| {
            crate::err::not_found(format!("hunk {} not found (stale diff?)", id.0))
        })?;
        let v = want.entry(fi).or_default();
        if !v.contains(&hi) {
            v.push(hi);
        }
    }
    let mut patch = String::new();
    for (fi, mut his) in want {
        his.sort_unstable();
        patch.push_str(&patch_for(&files[fi], &his));
    }
    Ok(patch)
}
