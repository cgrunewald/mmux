//! Durable job run history and output, for debugging a job after the fact (docs/apps.md §15).
//!
//! ```text
//!  <state>/apps/<app>/jobs/<role>.runs.jsonl      one JobRun per line (runs and skips), oldest first
//!                                                 rotated: newest `history_runs` lines / `history_bytes`
//!  <state>/apps/<app>/jobs/<role>/runs/<id>.log   one run's stdout + stderr + scheduler lines:
//!                                                 `<t_ms> out|err|sup <text>`, secrets → `***`;
//!                                                 capped per run: head + `… N bytes dropped …` + tail;
//!                                                 newest `logs_runs` files / `logs_bytes` per job
//! ```
//!
//! Files 0600, dirs 0700 (`ensure_private_dir`). History survives restarts, upgrades and
//! rollbacks; `apps rm` (bundle.remove of the whole app) deletes `<app>/jobs/`.

use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use mmux_proto::fleet::{JobRun, LogLine, LogStream};

/// How much run history and output a job keeps on its machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// History lines kept (newest).
    pub history_runs: usize,
    /// History file size kept (newest lines that fit).
    pub history_bytes: u64,
    /// Run output files kept (newest).
    pub logs_runs: usize,
    /// Run output kept per job, all files together.
    pub logs_bytes: u64,
    /// One run's stored output: the first half and the last half are kept.
    pub run_log_bytes: u64,
}

impl Default for Retention {
    fn default() -> Self { Retention { history_runs: 500, history_bytes: 1 << 20, logs_runs: 50, logs_bytes: 20 << 20, run_log_bytes: 1 << 20 } }
}

/// `<apps_state>/<app>/jobs`.
pub fn jobs_dir(apps_state: &Path, app: &str) -> PathBuf { apps_state.join(app).join("jobs") }
/// `<apps_state>/<app>/jobs/<role>.runs.jsonl`.
pub fn history_path(apps_state: &Path, app: &str, role: &str) -> PathBuf { jobs_dir(apps_state, app).join(format!("{role}.runs.jsonl")) }
/// `<apps_state>/<app>/jobs/<role>/runs`.
pub fn runs_dir(apps_state: &Path, app: &str, role: &str) -> PathBuf { jobs_dir(apps_state, app).join(role).join("runs") }

fn private_file(path: &Path, append: bool) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        crate::paths::ensure_private_dir(dir)?;
    }
    let mut o = OpenOptions::new();
    o.create(true).mode(0o600);
    if append { o.append(true) } else { o.write(true).truncate(true) };
    o.open(path)
}

/// Append one record, then rotate to the newest `history_runs` lines within `history_bytes`
/// (rewritten through a temp file + rename).
pub fn append(path: &Path, rec: &JobRun, ret: &Retention) -> std::io::Result<()> {
    let mut line = serde_json::to_string(rec).map_err(std::io::Error::other)?;
    line.push('\n');
    private_file(path, true)?.write_all(line.as_bytes())?;
    let size = std::fs::metadata(path)?.len();
    // cheap check first: rotate only when over the size, or (rarely) count lines
    let lines = if size > ret.history_bytes || size > (ret.history_runs as u64) * 64 { read_lines(path) } else { return Ok(()) };
    if lines.len() <= ret.history_runs && size <= ret.history_bytes {
        return Ok(());
    }
    let mut keep: VecDeque<&String> = VecDeque::new();
    let mut bytes = 0u64;
    for l in lines.iter().rev() {
        if keep.len() >= ret.history_runs || bytes + l.len() as u64 + 1 > ret.history_bytes {
            break;
        }
        bytes += l.len() as u64 + 1;
        keep.push_front(l);
    }
    let tmp = path.with_extension("jsonl.tmp");
    {
        let mut f = private_file(&tmp, false)?;
        for l in keep {
            f.write_all(l.as_bytes())?;
            f.write_all(b"\n")?;
        }
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

fn read_lines(path: &Path) -> Vec<String> {
    let Ok(f) = File::open(path) else { return Vec::new() };
    BufReader::new(f).lines().map_while(Result::ok).filter(|l| !l.trim().is_empty()).collect()
}

/// The newest `limit` records (0 = all), oldest first. Unreadable lines are skipped.
pub fn read(path: &Path, limit: usize) -> Vec<JobRun> {
    let mut v: Vec<JobRun> = read_lines(path).iter().filter_map(|l| serde_json::from_str(l).ok()).collect();
    if limit > 0 && v.len() > limit {
        v.drain(..v.len() - limit);
    }
    v
}

/// Replace every exact occurrence of a secret value with `***` (values under 4 bytes are left:
/// they would mangle ordinary output and are not worth hiding).
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for s in secrets.iter().filter(|s| s.len() >= 4) {
        if out.contains(s.as_str()) {
            out = out.replace(s.as_str(), "***");
        }
    }
    out
}

fn tag(s: LogStream) -> &'static str {
    match s {
        LogStream::Out => "out",
        LogStream::Err => "err",
        _ => "sup",
    }
}

/// One run's stored output, written as it comes: the first half of the cap straight to the
/// file, then a rolling tail in memory; [`RunLog::finish`] writes the drop marker and the tail.
pub struct RunLog {
    file: Option<File>,
    name: String,
    head_left: u64,
    tail: VecDeque<String>,
    tail_bytes: u64,
    tail_cap: u64,
    dropped: u64,
    /// Every byte of output the run wrote (lines + newlines), before the cap.
    pub total: u64,
}

impl RunLog {
    /// `<runs_dir>/<id>.log` (0600). A file that cannot be created: the run still runs (logged).
    pub fn create(runs_dir: &Path, id: &str, cap: u64) -> RunLog {
        let name = format!("{id}.log");
        let file = private_file(&runs_dir.join(&name), false).inspect_err(|e| tracing::warn!(dir = %runs_dir.display(), run = id, err = %e, "jobs: run log create failed")).ok();
        RunLog { file, name, head_left: cap / 2, tail: VecDeque::new(), tail_bytes: 0, tail_cap: cap - cap / 2, dropped: 0, total: 0 }
    }

    /// One line (already redacted), stamped `t_ms`.
    pub fn line(&mut self, t_ms: u64, stream: LogStream, text: &str) {
        let l = format!("{t_ms} {} {text}\n", tag(stream));
        let n = l.len() as u64;
        self.total += n;
        if self.file.is_none() {
            return;
        }
        if self.head_left >= n && self.tail.is_empty() && self.dropped == 0 {
            self.head_left -= n;
            if let Some(f) = self.file.as_mut() {
                let _ = f.write_all(l.as_bytes());
            }
            return;
        }
        self.head_left = 0;
        self.tail_bytes += n;
        self.tail.push_back(l);
        while self.tail_bytes > self.tail_cap {
            let Some(old) = self.tail.pop_front() else { break };
            self.tail_bytes -= old.len() as u64;
            self.dropped += old.len() as u64;
        }
    }

    /// Write the marker + tail and close; `(file name, bytes written by the run, truncated)`.
    /// Lines after this are dropped.
    pub fn finish(&mut self, t_ms: u64) -> (Option<String>, u64, bool) {
        let Some(mut f) = self.file.take() else { return (None, self.total, self.dropped > 0) };
        if self.dropped > 0 {
            let _ = f.write_all(format!("{t_ms} sup … {} bytes dropped …\n", self.dropped).as_bytes());
        }
        for l in &self.tail {
            let _ = f.write_all(l.as_bytes());
        }
        if let Err(e) = f.sync_all() {
            tracing::debug!(file = %self.name, err = %e, "jobs: run log sync failed");
        }
        self.tail.clear();
        (Some(self.name.clone()), self.total, self.dropped > 0)
    }
}

/// A stored run log as lines (`seq` from 1). `None` = no such file.
pub fn read_log(runs_dir: &Path, file: &str) -> Option<Vec<LogLine>> {
    if file.contains('/') || file.starts_with('.') {
        return None;
    }
    let f = File::open(runs_dir.join(file)).ok()?;
    let mut out = Vec::new();
    for (i, l) in BufReader::new(f).lines().map_while(Result::ok).enumerate() {
        let mut it = l.splitn(3, ' ');
        let (t, s, text) = (it.next().unwrap_or_default(), it.next().unwrap_or_default(), it.next().unwrap_or_default());
        let stream = match s {
            "out" => LogStream::Out,
            "err" => LogStream::Err,
            _ => LogStream::Sup,
        };
        out.push(LogLine { seq: i as u64 + 1, t_ms: t.parse().unwrap_or(0), stream, text: text.to_owned() });
    }
    Some(out)
}

/// Keep the newest `logs_runs` run logs within `logs_bytes` (the newest always stays); the rest
/// are deleted, oldest first (run ids are ULIDs: name order = time order).
pub fn prune_logs(runs_dir: &Path, ret: &Retention) {
    let Ok(rd) = std::fs::read_dir(runs_dir) else { return };
    let mut files: Vec<(String, u64)> = rd.filter_map(Result::ok).filter_map(|e| Some((e.file_name().into_string().ok()?, e.metadata().ok()?.len()))).filter(|(n, _)| n.ends_with(".log")).collect();
    files.sort();
    let mut bytes = 0u64;
    let mut kept = 0usize;
    for (n, len) in files.iter().rev() {
        if kept == 0 || (kept < ret.logs_runs && bytes + len <= ret.logs_bytes) {
            kept += 1;
            bytes += len;
        } else {
            if let Err(e) = std::fs::remove_file(runs_dir.join(n)) {
                tracing::debug!(file = %n, err = %e, "jobs: prune run log failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir { tempfile::Builder::new().prefix("mmjr").tempdir_in("/tmp").unwrap() }
    fn rec(i: u64) -> JobRun { JobRun { id: format!("01RUN{i:05}"), slot_ms: i, started_ms: i, result: "ok".into(), trigger: "scheduled".into(), ..Default::default() } }
    fn mode(p: &Path) -> u32 { use std::os::unix::fs::PermissionsExt; std::fs::metadata(p).unwrap().permissions().mode() & 0o777 }

    #[test]
    fn history_rotates_by_count_and_by_size_and_is_private() {
        let d = tmp();
        let p = d.path().join("backup/jobs/nightly.runs.jsonl");
        let ret = Retention { history_runs: 5, history_bytes: 1 << 20, ..Default::default() };
        for i in 0..12 {
            append(&p, &rec(i), &ret).unwrap();
        }
        let ids: Vec<u64> = read(&p, 0).iter().map(|r| r.slot_ms).collect();
        assert_eq!(ids, [7, 8, 9, 10, 11], "newest 5, oldest first");
        assert_eq!(read(&p, 2).iter().map(|r| r.slot_ms).collect::<Vec<_>>(), [10, 11]);
        assert_eq!((mode(&p), mode(p.parent().unwrap())), (0o600, 0o700));
        // by size: each line is ~90 bytes; 300 bytes keeps the newest 3
        let line = serde_json::to_string(&rec(99)).unwrap().len() as u64 + 1;
        let ret = Retention { history_runs: 500, history_bytes: line * 3 + 10, ..Default::default() };
        for i in 20..30 {
            append(&p, &rec(i), &ret).unwrap();
        }
        assert_eq!(read(&p, 0).iter().map(|r| r.slot_ms).collect::<Vec<_>>(), [27, 28, 29]);
        assert!(std::fs::metadata(&p).unwrap().len() <= ret.history_bytes);
        assert!(!p.with_extension("jsonl.tmp").exists());
    }

    #[test]
    fn run_log_keeps_head_and_tail_with_a_marker() {
        let d = tmp();
        let mut l = RunLog::create(d.path(), "01RUN", 400);
        for i in 0..100 {
            l.line(1000 + i, if i % 2 == 0 { LogStream::Out } else { LogStream::Err }, &format!("line {i:03}"));
        }
        let (name, total, cut) = l.finish(9999);
        assert_eq!(name.as_deref(), Some("01RUN.log"));
        assert!(cut && total > 400);
        let lines = read_log(d.path(), "01RUN.log").unwrap();
        let text: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(&text[..2], ["line 000", "line 001"], "the head");
        assert_eq!(text.last(), Some(&"line 099"), "the tail");
        let marker = lines.iter().find(|l| l.text.contains("bytes dropped")).expect("marker");
        assert_eq!(marker.stream, LogStream::Sup);
        assert!(std::fs::metadata(d.path().join("01RUN.log")).unwrap().len() <= 400 + 40);
        assert_eq!((lines[1].stream, lines[1].t_ms), (LogStream::Err, 1001));
        assert_eq!(mode(&d.path().join("01RUN.log")), 0o600);
        // under the cap: everything, no marker
        let mut l = RunLog::create(d.path(), "01RUO", 1 << 20);
        l.line(1, LogStream::Out, "hello");
        assert_eq!(l.finish(2), (Some("01RUO.log".into()), "1 out hello\n".len() as u64, false), "bytes as stored (stamp + stream + text)");
        assert_eq!(read_log(d.path(), "01RUO.log").unwrap().len(), 1);
        assert!(read_log(d.path(), "../x").is_none());
    }

    #[test]
    fn logs_pruned_by_count_and_bytes() {
        let d = tmp();
        for i in 0..8 {
            std::fs::write(d.path().join(format!("01RUN{i}.log")), vec![b'x'; 100]).unwrap();
        }
        prune_logs(d.path(), &Retention { logs_runs: 5, logs_bytes: 1 << 20, ..Default::default() });
        let mut left: Vec<String> = std::fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["01RUN3.log", "01RUN4.log", "01RUN5.log", "01RUN6.log", "01RUN7.log"]);
        prune_logs(d.path(), &Retention { logs_runs: 50, logs_bytes: 250, ..Default::default() });
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 2, "250 bytes: the newest two");
        prune_logs(d.path(), &Retention { logs_runs: 50, logs_bytes: 1, ..Default::default() });
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1, "the newest always stays");
    }

    #[test]
    fn redact_replaces_exact_values() {
        let s = vec!["hunter22".to_owned(), "ab".to_owned()];
        assert_eq!(redact("token=hunter22; again hunter22 ab", &s), "token=***; again *** ab");
    }
}
