//! Clipboard shim (CONTRACTS §12): this binary under the names `xclip` and
//! `wl-paste`, first on `PATH` in mmux panes (`$MMUX_SHIM_DIR`), so programs
//! that read the clipboard image by shelling out get the Mac's.
//!
//! ```text
//! xclip -selection clipboard -t TARGETS -o     ─┐
//! xclip -selection clipboard -t image/png -o   ─┤ clip.get{pane: $MMUX_PANE} on $MMUXD_SOCKET
//! wl-paste --list-types | --type image/png     ─┘   ─▶ types (one per line) / PNG bytes on stdout
//!      refused (bridge off, no Ctrl+V, rate     ─┐
//!      limit, no image), timeout, busy          │
//!      daemon unreachable / "no app attached"  ─┤
//! anything else, or no $MMUX_PANE              ─┴▶ exec the next real xclip / wl-paste on PATH
//!                                                  (skipping $MMUX_SHIM_DIR and this binary),
//!                                                  else exit 1, nothing on stdout
//! ```
//!
//! Never sets `DISPLAY` / `WAYLAND_DISPLAY` (§13.6): a forwarded call runs with the
//! pane's env as is. Clipboard bytes are never logged.
//!
//! What Claude Code runs is not spelled out in its public docs (only that Linux
//! image paste reads the clipboard with `xclip`, falling back to `wl-paste`:
//! <https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md> 2.0.52,
//! 2.1.332), so the parser takes every spelling of the handled requests: option
//! prefixes (`-sel c`, `-target`, `-out`), any order, `--type=…`.

use std::{
    io::Write,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    time::Duration,
};

use mmux_proto::{
    error::ErrorCode,
    files::{m as fm, ClipGetParams, CLIP_TIMEOUT_MS},
    ids::PaneId,
};

const PNG: &str = "image/png";
/// Beyond the daemon's own `CLIP_TIMEOUT_MS`: connect + handshake + reading the reply.
const SLACK: Duration = Duration::from_secs(2);

/// What the arguments ask for.
#[derive(Debug, PartialEq, Eq)]
pub enum Ask {
    /// The clipboard's types (`-t TARGETS` / `--list-types`).
    List,
    /// The clipboard as `image/png`.
    Png,
    /// Anything else: the real tool's job.
    Forward,
}

/// `name` = `xclip` | `wl-paste` (argv\[0\]'s file name); `args` after argv\[0\]. Exit code.
pub fn run(name: &str, args: &[String]) -> i32 {
    let ask = parse(name, args);
    let pane = std::env::var("MMUX_PANE").ok().and_then(|p| p.trim().parse::<PaneId>().ok());
    let (ask, pane) = match (ask, pane) {
        (Ask::Forward, _) | (_, None) => return forward(name, args),
        (a, Some(p)) => (a, p),
    };
    // The Mac's clipboard only when the bridge says yes. Any "no" (bridge off, no Ctrl+V, rate
    // limited, no image, timeout) or no answer at all falls through to the real tool, so a Linux
    // desktop's own clipboard (DISPLAY / WAYLAND_DISPLAY) keeps working; it gives nothing of the Mac's.
    match get(pane, &ask) {
        Ok(Got::Types(t)) if !t.is_empty() => emit(name, t.iter().map(|t| format!("{t}\n")).collect::<String>().as_bytes()),
        Ok(Got::File(path)) => match std::fs::read(&path) {
            Ok(b) if !b.is_empty() => emit(name, &b),
            _ => forward_or_no_data(name, args, &ask),
        },
        Ok(Got::Types(_) | Got::Nothing) | Err(Fail::Refused | Fail::Unreachable) => forward_or_no_data(name, args, &ask),
    }
}

/// The real tool when there is one, else exit 1 with its "nothing copied" message.
fn forward_or_no_data(name: &str, args: &[String], ask: &Ask) -> i32 {
    match real_tool(name) {
        Some(real) => exec_real(name, &real, args),
        None => no_data(name, ask),
    }
}

/// Classify a call; only the four handled requests are not [`Ask::Forward`].
pub fn parse(name: &str, args: &[String]) -> Ask {
    match name {
        "xclip" => parse_xclip(args),
        "wl-paste" => parse_wl_paste(args),
        _ => Ask::Forward,
    }
}

/// xclip takes single-dash long options and any unambiguous prefix of them.
fn parse_xclip(args: &[String]) -> Ask {
    // `-<prefix of full>`, at least `min` letters
    let opt = |a: &str, full: &str, min: usize| a.starts_with('-') && a.len() > min && full.starts_with(&a[1..]);
    let (mut out, mut sel, mut target) = (false, None::<String>, None::<String>);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let a = a.as_str();
        if opt(a, "selection", 2) {
            sel = Some(it.next().cloned().unwrap_or_default());
        } else if opt(a, "target", 1) {
            target = Some(it.next().cloned().unwrap_or_default());
        } else if opt(a, "out", 1) {
            out = true;
        } else if opt(a, "quiet", 1) || opt(a, "silent", 2) || opt(a, "noutf8", 1) || opt(a, "rmlastnl", 1) {
            // no effect on a read we answer ourselves
        } else {
            return Ask::Forward; // -i, -d, -loops, -version, file names, …
        }
    }
    // xclip's default selection is PRIMARY; the value matches on its first letter
    let clipboard = sel.is_some_and(|s| s.starts_with('c'));
    match (out, clipboard, target.as_deref()) {
        (true, true, Some("TARGETS")) => Ask::List,
        (true, true, Some(PNG)) => Ask::Png,
        _ => Ask::Forward,
    }
}

fn parse_wl_paste(args: &[String]) -> Ask {
    let (mut list, mut ty) = (false, None::<String>);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-l" | "--list-types" => list = true,
            "-t" | "--type" => ty = Some(it.next().cloned().unwrap_or_default()),
            "-n" | "--no-newline" => {}
            s if s.starts_with("--type=") => ty = Some(s["--type=".len()..].to_owned()),
            s if s.starts_with("-t") && s.len() > 2 => ty = Some(s[2..].to_owned()),
            _ => return Ask::Forward, // --primary, --seat, --watch, --version, …
        }
    }
    match (list, ty.as_deref()) {
        (true, None) => Ask::List,
        (false, Some(PNG)) => Ask::Png,
        _ => Ask::Forward,
    }
}

enum Got {
    Types(Vec<String>),
    File(PathBuf),
    Nothing,
}

enum Fail {
    /// No daemon, or no app attached: the bridge can't answer at all.
    Unreachable,
    /// The bridge answered no (gate refused, no image, timeout, busy).
    Refused,
}

fn get(pane: PaneId, ask: &Ask) -> Result<Got, Fail> {
    let list = *ask == Ask::List;
    let p = ClipGetParams { pane, mime: (!list).then(|| PNG.to_owned()), list };
    let sock = mmuxd::open::cli_socket();
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return Err(Fail::Unreachable) };
    let budget = Duration::from_millis(CLIP_TIMEOUT_MS) + SLACK;
    rt.block_on(async {
        let mut c = mmuxd::testclient::TestClient::connect(&sock).await.map_err(|_| Fail::Unreachable)?;
        tokio::time::timeout(budget, async {
            c.hello().await.map_err(|_| Fail::Unreachable)?;
            match c.call::<fm::ClipGet>(&p).await {
                Err(_) => Err(Fail::Refused),
                Ok(Err(e)) if e.code == ErrorCode::NotFound && e.message.contains("no app attached") => Err(Fail::Unreachable),
                // an old daemon without the bridge
                Ok(Err(e)) if e.code == ErrorCode::UnknownMethod => Err(Fail::Unreachable),
                Ok(Err(_)) => Err(Fail::Refused),
                Ok(Ok(r)) if list => Ok(Got::Types(r.types)),
                Ok(Ok(r)) => Ok(r.path.map_or(Got::Nothing, |p| Got::File(PathBuf::from(p)))),
            }
        })
        .await
        .map_err(|_| Fail::Refused)?
    })
}

fn emit(name: &str, bytes: &[u8]) -> i32 {
    let mut o = std::io::stdout().lock();
    match o.write_all(bytes).and_then(|()| o.flush()) {
        Ok(()) => 0,
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => 0,
        Err(e) => {
            eprintln!("{name}: {e}");
            1
        }
    }
}

/// Exit 1 with the message the real tool prints when the clipboard has nothing to give.
fn no_data(name: &str, ask: &Ask) -> i32 {
    match (name, ask) {
        ("xclip", Ask::List) => eprintln!("Error: target TARGETS not available"),
        ("xclip", _) => eprintln!("Error: target {PNG} not available"),
        (_, Ask::List) => eprintln!("Nothing is copied"),
        _ => eprintln!("No suitable type of content copied"),
    }
    1
}

/// Exec the next real `name` on PATH with the same arguments; none → exit 1.
fn forward(name: &str, args: &[String]) -> i32 {
    let Some(real) = real_tool(name) else {
        eprintln!("{name}: no clipboard (no real {name} on PATH after the mmux shim)");
        return 1;
    };
    exec_real(name, &real, args)
}

/// The next real `name` on this process's PATH (skipping the shim).
fn real_tool(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let shim = std::env::var_os("MMUX_SHIM_DIR").filter(|s| !s.is_empty()).map(PathBuf::from);
    let me = std::env::current_exe().ok().and_then(|e| std::fs::metadata(e).ok()).map(|m| (m.dev(), m.ino()));
    next_real(name, &path, shim.as_deref(), me)
}

fn exec_real(name: &str, real: &Path, args: &[String]) -> i32 {
    let e = std::process::Command::new(real).arg0(name).args(args).exec();
    eprintln!("{name}: {}: {e}", real.display());
    126
}

/// The first executable `name` in `path` that is not the shim: not in `shim_dir`
/// and not this very binary (`me` = its (dev, inode), which a link anywhere else resolves to).
pub fn next_real(name: &str, path: &std::ffi::OsStr, shim_dir: Option<&Path>, me: Option<(u64, u64)>) -> Option<PathBuf> {
    let shim = shim_dir.map(canon);
    std::env::split_paths(path).filter(|d| !d.as_os_str().is_empty()).find_map(|d| {
        if is_shim(&d, shim.as_deref()) {
            return None;
        }
        let f = d.join(name);
        let m = std::fs::metadata(&f).ok()?;
        let exec = m.is_file() && m.mode() & 0o111 != 0;
        (exec && Some((m.dev(), m.ino())) != me).then_some(f)
    })
}

fn is_shim(dir: &Path, shim: Option<&Path>) -> bool { shim.is_some_and(|s| canon(dir) == s) }

fn canon(p: &Path) -> PathBuf { std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()) }

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Vec<String> { s.split_whitespace().map(String::from).collect() }

    #[test]
    fn xclip_spellings() {
        for s in ["-selection clipboard -t TARGETS -o", "-sel c -target TARGETS -out", "-o -t TARGETS -selection clipboard", "-selection clipboard -t TARGETS -o -quiet"] {
            assert_eq!(parse("xclip", &a(s)), Ask::List, "{s}");
        }
        for s in ["-selection clipboard -t image/png -o", "-sel clip -t image/png -o", "-se c -t image/png -o -noutf8"] {
            assert_eq!(parse("xclip", &a(s)), Ask::Png, "{s}");
        }
        for s in [
            "-selection clipboard -i",
            "-selection clipboard -t image/png -i",
            "-t image/png -o",                        // PRIMARY (the default)
            "-selection primary -t image/png -o",
            "-selection clipboard -t text/plain -o",
            "-selection clipboard -o",                // text
            "-selection clipboard -t image/png -o -display :0",
            "-s c -t image/png -o",                    // ambiguous prefix: the real tool decides
            "",
        ] {
            assert_eq!(parse("xclip", &a(s)), Ask::Forward, "{s}");
        }
    }

    #[test]
    fn wl_paste_spellings() {
        assert_eq!(parse("wl-paste", &a("--list-types")), Ask::List);
        assert_eq!(parse("wl-paste", &a("-l")), Ask::List);
        for s in ["--type image/png", "-t image/png", "--type=image/png", "-timage/png", "-n --type image/png"] {
            assert_eq!(parse("wl-paste", &a(s)), Ask::Png, "{s}");
        }
        for s in ["", "-n", "--primary --type image/png", "-p -l", "--type text/plain", "--watch cat", "-l -t image/png", "--seat s0 -l"] {
            assert_eq!(parse("wl-paste", &a(s)), Ask::Forward, "{s}");
        }
        assert_eq!(parse("xsel", &a("-o")), Ask::Forward);
    }
}
