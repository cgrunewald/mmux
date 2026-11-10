//! Size-rotated append-only log files: `<name>`, `<name>.1` (newest rotated) … `<name>.<keep-1>`.
//!
//! ```text
//!  write_line ─► size + len > max ─► flock(current) ─► path still our inode?
//!                                     yes: <name>.{k-2}→.{k-1} … <name>→.1, reopen <name>
//!                                     no (another process rotated): reopen <name>
//! ```
//!
//! Several processes may append to one file (two CLI runs): each line is one
//! `write(2)` on an `O_APPEND` fd, and rotation is serialised by `flock` and
//! re-checked against the path's inode. Directory `0700`, files `0600`.

use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

/// Default size of one file before it rotates.
pub const DEFAULT_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// Default files per component (the live one + 4 rotated).
pub const DEFAULT_KEEP: usize = 5;

/// One rotated log file set.
#[derive(Debug)]
pub struct Rotator {
    path: PathBuf,
    max: u64,
    keep: usize,
    file: Option<File>,
    ino: u64,
    size: u64,
    /// When the path was last checked against our inode (another process may have rotated).
    checked: std::time::Instant,
}

/// `<path>.<n>`.
pub fn numbered(path: &Path, n: usize) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(format!(".{n}"));
    PathBuf::from(s)
}

/// The files of a set that exist, oldest first (`.<keep-1>` … `.1`, then the live one).
/// Rotated files beyond `keep` (an older, larger setting) are included too.
pub fn files(path: &Path) -> Vec<PathBuf> {
    let mut n = 1;
    while numbered(path, n).exists() {
        n += 1;
    }
    let mut v: Vec<PathBuf> = (1..n).rev().map(|i| numbered(path, i)).collect();
    if path.exists() {
        v.push(path.to_owned());
    }
    v
}

/// Create `dir` (and parents) `0700`.
pub fn ensure_dir(dir: &Path) -> io::Result<()> {
    if !dir.is_dir() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let m = std::fs::metadata(dir)?;
    if m.permissions().mode() & 0o077 != 0 && m.uid() == unsafe { libc::getuid() } {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

impl Rotator {
    /// Nothing is opened (or created) until the first line.
    pub fn new(path: PathBuf, max_bytes: u64, keep: usize) -> Rotator { Rotator { path, max: max_bytes.max(1024), keep: keep.max(1), file: None, ino: 0, size: 0, checked: std::time::Instant::now() } }

    pub fn path(&self) -> &Path { &self.path }

    fn open(&mut self) -> io::Result<()> {
        if let Some(d) = self.path.parent() {
            ensure_dir(d)?;
        }
        let f = OpenOptions::new().create(true).append(true).mode(0o600).open(&self.path)?;
        let m = f.metadata()?;
        if m.permissions().mode() & 0o077 != 0 {
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        self.ino = m.ino();
        self.size = m.len();
        self.file = Some(f);
        Ok(())
    }

    /// Append one line (`line` ends with `\n`), rotating first when it would pass the limit.
    pub fn write_line(&mut self, line: &[u8]) -> io::Result<()> {
        if self.file.is_none() {
            self.open()?;
        } else if self.checked.elapsed() >= std::time::Duration::from_secs(1) {
            self.checked = std::time::Instant::now();
            if std::fs::metadata(&self.path).map_or(true, |m| m.ino() != self.ino) {
                self.file = None; // rotated (or removed) by someone else: follow the path
                self.open()?;
            }
        }
        if self.size > 0 && self.size + line.len() as u64 > self.max {
            self.rotate()?;
        }
        let f = self.file.as_mut().expect("opened");
        f.write_all(line)?;
        self.size += line.len() as u64;
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        let Some(f) = self.file.take() else { return self.open() };
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
        let current = std::fs::metadata(&self.path).ok();
        // someone else rotated (the path is a new file) or it is still small: just reopen
        let ours = current.as_ref().is_some_and(|m| m.ino() == self.ino);
        if ours && current.as_ref().is_some_and(|m| m.len() + 1 > self.max / 2) {
            if self.keep == 1 {
                let _ = std::fs::remove_file(&self.path);
            } else {
                let _ = std::fs::remove_file(numbered(&self.path, self.keep - 1));
                for n in (1..self.keep - 1).rev() {
                    let _ = std::fs::rename(numbered(&self.path, n), numbered(&self.path, n + 1));
                }
                std::fs::rename(&self.path, numbered(&self.path, 1))?;
            }
        }
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
        drop(f);
        self.open()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(p: &Path) -> String { std::fs::read_to_string(p).unwrap_or_default() }

    #[test]
    fn rotates_by_size_and_keeps_n_files() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("logs/x.jsonl");
        let mut r = Rotator::new(p.clone(), 1024, 3);
        assert!(!p.exists(), "nothing is created before the first line");
        let line = |i: usize| format!("{i:04}{}\n", "x".repeat(95)); // 100 bytes
        for i in 0..45 {
            r.write_line(line(i).as_bytes()).unwrap();
        }
        let fs = files(&p);
        assert_eq!(fs, vec![numbered(&p, 2), numbered(&p, 1), p.clone()], "live + 2 rotated");
        for f in &fs {
            assert!(std::fs::metadata(f).unwrap().len() <= 1024, "{}", f.display());
        }
        // oldest first, in order, nothing lost inside the kept window
        let all: Vec<String> = fs.iter().flat_map(|f| read(f).lines().map(str::to_owned).collect::<Vec<_>>()).collect();
        let nums: Vec<usize> = all.iter().map(|l| l[..4].parse().unwrap()).collect();
        assert_eq!(*nums.last().unwrap(), 44);
        assert!(nums.windows(2).all(|w| w[1] == w[0] + 1), "{nums:?}");
        assert!(!numbered(&p, 3).exists());
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&p), 0o600);
        assert_eq!(mode(p.parent().unwrap()), 0o700);
    }

    #[test]
    fn two_writers_rotate_once() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.jsonl");
        let (mut a, mut b) = (Rotator::new(p.clone(), 1024, 4), Rotator::new(p.clone(), 1024, 4));
        for i in 0..30 {
            let w = if i % 2 == 0 { &mut a } else { &mut b };
            w.write_line(format!("{i:04}{}\n", "y".repeat(95)).as_bytes()).unwrap();
        }
        let all: Vec<usize> = files(&p).iter().flat_map(|f| read(f).lines().map(|l| l[..4].parse::<usize>().unwrap()).collect::<Vec<_>>()).collect();
        let mut sorted = all.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), all.len(), "no line written twice: {all:?}");
        assert_eq!(*sorted.last().unwrap(), 29);
        assert!(files(&p).len() <= 4);
    }
}
