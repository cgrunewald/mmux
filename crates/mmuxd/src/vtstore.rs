//! Pane screen files `panes/<id>.vt` (§15, task Y5): screen + scrollback,
//! zstd-compressed, mode 0600, written atomically (tmp + rename).
//!
//! Layout: `MMXV` magic, kind byte, zstd(payload).
//! - kind `B`: `mmux_vt::Terminal::snapshot_encode` (complete binary state,
//!   used when `[restore] max_lines` ≥ the emulator's scrollback);
//! - kind `V`: VT byte stream with at most `max_lines` scrollback lines.

use std::{io, os::unix::fs::OpenOptionsExt, path::Path};

use mmux_vt::Terminal;

const MAGIC: &[u8; 4] = b"MMXV";

/// Encode (uncompressed) for [`write`].
pub fn encode(t: &Terminal, max_lines: usize) -> (u8, Vec<u8>) {
    if max_lines >= t.scrollback_limit() {
        if let Ok(b) = t.snapshot_encode() {
            return (b'B', b);
        }
    }
    (b'V', t.snapshot_vt_capped(max_lines))
}

pub fn write(path: &Path, data: &(u8, Vec<u8>)) -> io::Result<()> {
    if let Some(d) = path.parent() {
        crate::paths::ensure_private_dir(d)?;
    }
    let z = zstd::bulk::compress(&data.1, 3)?;
    let tmp = path.with_extension("vt.tmp");
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(MAGIC)?;
        f.write_all(&[data.0])?;
        f.write_all(&(data.1.len() as u64).to_le_bytes())?;
        f.write_all(&z)?;
        f.sync_data()?;
    }
    std::fs::rename(&tmp, path)
}

/// Load a screen file into a fresh emulator of `cols`×`rows`.
pub fn load(path: &Path, cols: u16, rows: u16, scrollback: usize) -> Option<Terminal> {
    let b = std::fs::read(path).ok()?;
    if b.len() < 13 || &b[..4] != MAGIC {
        return None;
    }
    let kind = b[4];
    let len = u64::from_le_bytes(b[5..13].try_into().ok()?) as usize;
    let raw = zstd::bulk::decompress(&b[13..], len.max(1)).ok()?;
    let mut t = match kind {
        b'B' => Terminal::snapshot_decode(&raw).ok()?,
        b'V' => {
            let mut t = Terminal::new(cols.max(1), rows.max(1), scrollback).ok()?;
            t.feed(&raw);
            t.take_replies();
            t
        }
        _ => return None,
    };
    if t.cols() != cols || t.rows() != rows {
        let _ = t.resize(cols.max(1), rows.max(1));
    }
    t.take_replies();
    let _ = t.take_title_changed();
    let _ = t.take_pwd_changed();
    let _ = t.take_bells();
    Some(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmux_vt::TextRange;

    #[test]
    fn roundtrip_both_kinds() {
        let dir = std::env::temp_dir().join(format!("mmuxd-vt-{}", ulid::Ulid::new()));
        let mut t = Terminal::new(40, 5, 100).unwrap();
        for i in 0..30 {
            t.feed(format!("line {i}\r\n").as_bytes());
        }
        t.feed(b"\x1b[31mred\x1b[0m");
        for (max, kind) in [(100, b'B'), (10, b'V')] {
            let p = dir.join(format!("{max}.vt"));
            let data = encode(&t, max);
            assert_eq!(data.0, kind);
            write(&p, &data).unwrap();
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
            let r = load(&p, 40, 5, 100).unwrap();
            let all = r.text(TextRange::Scrollback { last_n: 10_000 });
            assert!(all.contains("red") && all.contains("line 29"), "{all}");
            assert_eq!(all.contains("line 5\n"), max == 100, "max_lines caps scrollback: {all}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
