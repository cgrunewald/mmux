//! Per-user bootstrap (§7 "Bootstrap", §15 "Per-user install"), via
//! [`Connector::exec`] / [`Connector::upload`] only:
//!
//! 1. probe: `uname -sm; ~/.local/bin/mmuxd --version` (+ sha256 of the
//!    installed binary and which service manager exists);
//! 2. decide ([`Policy`]): missing, older, or (policy `hash`) different binary;
//! 3. pick `<dist>/<triple>/mmux` (the single binary, R-SINGLE; `$MMUX_DIST`, default `target/dist`) and
//!    check it against the sha256 embedded at build time ([`EMBEDDED_HASHES`],
//!    from the `scripts/dist.sh` manifest; §16). No match → refuse;
//! 4. upload to `~/.local/bin/mmux.new`, verify the same embedded sha256
//!    remotely, `chmod` + atomic `mv` into place, point the `mmuxd` link at it
//!    ([`LINK_SCRIPT`]), then `mmuxd upgrade` (checked:
//!    a failure fails the bootstrap; the caller then verifies the running
//!    daemon's version in the welcome);
//! 5. register a user service: systemd `--user` unit (Linux, + linger hint) or a
//!    launchd agent (macOS). Without a service manager the bridge starts the
//!    daemon on demand, so nothing else is needed.

use std::path::{Path, PathBuf};

use bytes::Bytes;
use sha2::{Digest, Sha256};

use crate::connector::{Connector, Failure, PromptUi, StepState};

include!(concat!(env!("OUT_DIR"), "/embedded_hashes.rs"));

/// The daemon as services / probes / connectors run it: a link to [`REMOTE_MMUX`] (R-SINGLE).
pub const REMOTE_BIN: &str = "~/.local/bin/mmuxd";
/// The single installed binary (CLI + daemon + `mmux open`, R-SINGLE).
pub const REMOTE_MMUX: &str = "~/.local/bin/mmux";
/// Dist file name per triple: `<dist>/<triple>/mmux`.
pub const DIST_BIN: &str = "mmux";
pub const SYSTEMD_UNIT: &str = "mmuxd.service";
pub const LAUNCHD_LABEL: &str = "dev.mmux.mmuxd";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Policy {
    /// Install if missing or older than ours (default).
    #[default]
    Auto,
    /// Install if missing or the sha256 differs from the dist binary (dev).
    Hash,
    Always,
    Never,
}

impl Policy {
    /// `$MMUX_BOOTSTRAP`: auto | hash | always | never.
    pub fn from_env() -> Self {
        match std::env::var("MMUX_BOOTSTRAP").as_deref() {
            Ok("hash") => Policy::Hash,
            Ok("always") => Policy::Always,
            Ok("never") => Policy::Never,
            _ => Policy::Auto,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BootstrapOpts {
    pub policy: Policy,
    /// Dir holding `<triple>/mmuxd`.
    pub dist: PathBuf,
    /// Version we ship (compared with `mmuxd --version`).
    pub version: String,
    pub register_service: bool,
    /// (triple, sha256) the app trusts. Defaults to [`EMBEDDED_HASHES`]
    /// (compiled in); never derived from files at runtime.
    pub trusted: Vec<(String, String)>,
    /// Host name for progress / error text ("Installing mmuxd 0.1.0 on atlas… 4.1 MB").
    pub host: String,
}

impl Default for BootstrapOpts {
    fn default() -> Self {
        Self {
            policy: Policy::from_env(),
            dist: dist_dir(),
            version: crate::VERSION.into(),
            register_service: true,
            trusted: EMBEDDED_HASHES.iter().map(|(t, h)| ((*t).to_owned(), (*h).to_owned())).collect(),
            host: String::new(),
        }
    }
}

impl BootstrapOpts {
    fn on_host(&self) -> String { if self.host.is_empty() { String::new() } else { format!(" on {}", self.host) } }

    /// Connect-sheet step while uploading (R-BOOT): `Installing mmuxd 0.1.0 on atlas… 4.1 MB`.
    pub fn installing_label(&self, bytes: usize) -> String {
        format!("Installing mmuxd {}{}… {:.1} MB", self.version, self.on_host(), bytes as f64 / 1e6)
    }

    /// Step after an install until the new daemon answers `hello`: `Starting mmuxd 0.1.0 on atlas…`
    /// ([`crate::conn::HostConn`] completes it after the welcome).
    pub fn starting_label(&self) -> String { format!("Starting mmuxd {}{}…", self.version, self.on_host()) }

    /// The embedded hash for `triple`.
    pub fn trusted_sha(&self, triple: &str) -> Option<&str> {
        self.trusted.iter().find(|(t, _)| t == triple).map(|(_, h)| h.as_str())
    }
}

/// `$MMUX_DIST`, else the app bundle's `Contents/Resources/dist`, else `<workspace>/target/dist` (dev builds).
pub fn dist_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("MMUX_DIST") {
        return PathBuf::from(p);
    }
    if let Some(d) = bundle_resource("dist").filter(|d| d.is_dir()) {
        return d;
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/dist")
}

/// `<App>.app/Contents/Resources/<name>` when running from a macOS app bundle (exe in `Contents/MacOS`).
pub fn bundle_resource(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let macos = exe.parent()?;
    (macos.file_name()? == "MacOS").then(|| macos.parent().map(|c| c.join("Resources").join(name)))?
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceManager {
    Systemd,
    Launchd,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Probe {
    /// `uname -sm`, e.g. "Linux aarch64".
    pub uname: String,
    /// `mmuxd --version` output, if installed and runnable.
    pub version: Option<String>,
    pub sha256: Option<String>,
    pub systemd: bool,
    pub launchd: bool,
}

impl Probe {
    pub fn service_manager(&self) -> ServiceManager {
        if self.launchd {
            ServiceManager::Launchd
        } else if self.systemd {
            ServiceManager::Systemd
        } else {
            ServiceManager::None
        }
    }

    /// Version number from `mmuxd --version` ("mmuxd 0.1.0 (ghostty abc)" → "0.1.0").
    pub fn version_number(&self) -> Option<String> { self.version.as_deref().and_then(version_number) }
}

/// The probe script (one remote `sh -c`). Superset of the spec's
/// `uname -sm; ~/.local/bin/mmuxd --version 2>/dev/null`, in key=value lines.
pub const PROBE_SCRIPT: &str = r#"echo "uname=$(uname -sm)"
v=$(~/.local/bin/mmuxd --version 2>/dev/null) && echo "version=$v"
h=$( (sha256sum ~/.local/bin/mmuxd || shasum -a 256 ~/.local/bin/mmuxd) 2>/dev/null | cut -d' ' -f1) && [ -n "$h" ] && echo "sha256=$h"
command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1 && echo "systemd=1"
[ "$(uname -s)" = Darwin ] && command -v launchctl >/dev/null 2>&1 && echo "launchd=1"
true"#;

/// R-SINGLE: `~/.local/bin/mmuxd` → `mmux` (the multi-call binary runs the daemon when
/// called as `mmuxd`), replacing an older stand-alone `mmuxd` file atomically (rename),
/// so a daemon still running from the old inode keeps running until `mmuxd upgrade`.
pub const LINK_SCRIPT: &str = r#"cd ~/.local/bin && [ -x mmux ] || exit 0
[ "$(readlink mmuxd 2>/dev/null)" = mmux ] && exit 0
ln -sfn mmux .mmuxd.link && mv -f .mmuxd.link mmuxd"#;

pub fn parse_probe(out: &str) -> Probe {
    let mut p = Probe::default();
    for line in out.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "uname" => p.uname = v.to_owned(),
            "version" if !v.is_empty() => p.version = Some(v.to_owned()),
            "sha256" if v.len() == 64 => p.sha256 = Some(v.to_owned()),
            "systemd" => p.systemd = true,
            "launchd" => p.launchd = true,
            _ => {}
        }
    }
    p
}

/// First token that looks like `N.N[.N…]` (leading `v` allowed).
pub fn version_number(s: &str) -> Option<String> {
    s.split_whitespace()
        .map(|t| t.trim_start_matches('v'))
        .find(|t| {
            let core = t.split(['-', '+']).next().unwrap_or("");
            core.split('.').count() >= 2 && core.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(str::to_owned)
}

/// Compare dotted versions numerically (pre-release suffix ignored).
pub fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |s: &str| -> Vec<u64> {
        s.split(['-', '+']).next().unwrap_or("").split('.').map(|p| p.parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parts(a), parts(b));
    for i in 0..a.len().max(b.len()) {
        let o = a.get(i).copied().unwrap_or(0).cmp(&b.get(i).copied().unwrap_or(0));
        if o.is_ne() {
            return o;
        }
    }
    std::cmp::Ordering::Equal
}

/// Rust target triples for `uname -sm`, most specific first. The app ships
/// x86_64/aarch64-unknown-linux-musl and universal-apple-darwin (§7).
pub fn triples_for(uname: &str) -> Vec<&'static str> {
    let mut it = uname.split_whitespace();
    let (os, arch) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
    match (os, arch) {
        ("Linux", "x86_64" | "amd64") => vec!["x86_64-unknown-linux-musl"],
        ("Linux", "aarch64" | "arm64") => vec!["aarch64-unknown-linux-musl"],
        ("Darwin", "arm64" | "aarch64") => vec!["universal-apple-darwin", "aarch64-apple-darwin"],
        ("Darwin", "x86_64") => vec!["universal-apple-darwin", "x86_64-apple-darwin"],
        _ => vec![],
    }
}

/// Local packaging failures require a new build, regardless of the connector's retry rules.
pub const MISSING_BUILD: &str = "missing daemon build";

/// The reconnect watcher gets the rendered failure via ConnState::Failed.
pub fn build_note(failure: &str) -> Option<&str> {
    let (stage, message) = failure.split_once(": ")?;
    (stage == MISSING_BUILD).then(|| message.split(';').next().unwrap_or(message))
}

fn build_failure(uname: &str, detail: String) -> Failure {
    let platform = uname.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    Failure::new(MISSING_BUILD, format!("no daemon build for {platform}; {detail}"))
}

/// Find the dist binary for `uname`.
pub fn pick_binary(dist: &Path, uname: &str) -> Result<(String, PathBuf), Failure> {
    let ts = triples_for(uname);
    if ts.is_empty() {
        return Err(Failure::new("bootstrap", format!("unsupported platform {uname:?}")));
    }
    for t in &ts {
        let p = dist.join(t).join(DIST_BIN);
        if p.is_file() {
            return Ok(((*t).to_owned(), p));
        }
    }
    Err(build_failure(uname, format!("looked in {} for {}/{DIST_BIN}; run scripts/dist.sh, then rebuild", dist.display(), ts.join(", "))))
}

pub fn sha256_hex(b: &[u8]) -> String {
    let d = Sha256::digest(b);
    d.iter().map(|x| format!("{x:02x}")).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    UpToDate,
    Install { reason: String },
    Skip { reason: String },
}

/// Pure install decision.
pub fn decide(policy: Policy, probe: &Probe, our_version: &str, our_sha: Option<&str>) -> Decision {
    let have = probe.version_number();
    match (policy, &have) {
        (Policy::Never, None) => Decision::Skip { reason: "mmuxd missing but MMUX_BOOTSTRAP=never".into() },
        (Policy::Never, Some(_)) => Decision::UpToDate,
        (Policy::Always, _) => Decision::Install { reason: "MMUX_BOOTSTRAP=always".into() },
        (_, None) => Decision::Install { reason: "mmuxd not installed".into() },
        (Policy::Hash, Some(_)) => match (our_sha, &probe.sha256) {
            (Some(a), Some(b)) if a == b => Decision::UpToDate,
            (Some(_), _) => Decision::Install { reason: "installed binary differs from dist (sha256)".into() },
            (None, _) => Decision::UpToDate,
        },
        (Policy::Auto, Some(v)) => {
            if version_cmp(v, our_version).is_lt() {
                Decision::Install { reason: format!("installed {v} is older than {our_version}") }
            } else {
                Decision::UpToDate
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub probe: Probe,
    pub decision: Decision,
    pub triple: Option<String>,
    pub installed_sha256: Option<String>,
    pub service: ServiceManager,
    /// e.g. "run `loginctl enable-linger dev` so mmuxd starts at boot".
    pub hints: Vec<String>,
}

async fn sh(c: &dyn Connector, script: &str, stdin: Option<Bytes>, stage: &str) -> Result<String, Failure> {
    let out = c.exec(&["sh", "-c", script], stdin).await?;
    if !out.success() {
        let mut f = Failure::exit(stage, out.status, out.stderr);
        f.message = format!("remote `{}` exited {}", script.lines().next().unwrap_or(""), out.status);
        return Err(f);
    }
    Ok(out.stdout_str())
}

pub async fn probe(c: &dyn Connector) -> Result<Probe, Failure> {
    let out = c.exec(&["sh", "-c", PROBE_SCRIPT], None).await?;
    if out.status != 0 || !out.stdout_str().contains("uname=") {
        let mut f = Failure::exit("probe", out.status, out.stderr);
        f.message = "probe failed".into();
        return Err(f);
    }
    Ok(parse_probe(&out.stdout_str()))
}

/// Probe, and install/upgrade + register the service if needed.
pub async fn ensure(c: &dyn Connector, ui: &dyn PromptUi, opts: &BootstrapOpts) -> Result<Report, Failure> {
    use tracing::Instrument;
    let span = tracing::info_span!("bootstrap", host = %opts.host, version = %opts.version);
    ensure_inner(c, ui, opts).instrument(span).await
}

async fn ensure_inner(c: &dyn Connector, ui: &dyn PromptUi, opts: &BootstrapOpts) -> Result<Report, Failure> {
    ui.step("Probe host", StepState::Running);
    let t0 = std::time::Instant::now();
    let p = probe(c).await.inspect_err(|f| {
        tracing::warn!(host = %opts.host, err = %f, dur_ms = t0.elapsed().as_millis() as u64, "bootstrap: probe failed");
        ui.step("Probe host", StepState::Failed)
    })?;
    tracing::debug!(host = %opts.host, uname = %p.uname, remote_version = p.version_number().as_deref().unwrap_or("missing"), dur_ms = t0.elapsed().as_millis() as u64, "bootstrap: probed");
    ui.step(
        &format!("Probe host: {} · mmuxd {}", p.uname, p.version_number().as_deref().unwrap_or("missing")),
        StepState::Ok,
    );
    let mut report =
        Report { probe: p.clone(), decision: Decision::UpToDate, triple: None, installed_sha256: None, service: p.service_manager(), hints: vec![] };

    let picked = pick_binary(&opts.dist, &p.uname).map_err(|mut f| {
        if triples_for(&p.uname).is_empty() {
            f.message = format!(
                "mmuxd can't run{}: unsupported OS/arch {:?} (mmux ships Linux x86_64/aarch64 and macOS builds)",
                opts.on_host(),
                p.uname
            );
        }
        f
    });
    // The expected hash comes from the embedded table only (§16).
    let our_sha = match &picked {
        Ok((t, _)) => {
            report.triple = Some(t.clone());
            opts.trusted_sha(t).map(str::to_owned)
        }
        Err(_) => None,
    };
    report.decision = decide(opts.policy, &p, &opts.version, our_sha.as_deref());
    match &report.decision {
        Decision::UpToDate => {
            tracing::debug!(host = %opts.host, "bootstrap: daemon up to date");
            return Ok(report);
        }
        Decision::Skip { reason } => {
            tracing::warn!(host = %opts.host, reason = %reason, "bootstrap: install skipped");
            return Err(Failure::new("bootstrap", reason.clone()));
        }
        Decision::Install { reason } => {
            tracing::info!(host = %opts.host, reason = %reason, "bootstrap: installing mmuxd");
            ui.log(&format!("install: {reason}"))
        }
    }
    let (triple, path) = picked.inspect_err(|f| tracing::error!(host = %opts.host, err = %f, "bootstrap: no binary for host"))?;
    let (bin, sha) = verified_binary(&path, &triple, opts)
        .map_err(|f| if opts.trusted_sha(&triple).is_none() { build_failure(&p.uname, f.message) } else { f })
        .inspect_err(|f| tracing::error!(host = %opts.host, triple = %triple, err = %f, "bootstrap: binary refused"))?;
    ui.log(&format!("install mmuxd {} ({}, {} KiB, sha256 {sha})", opts.version, report.triple.as_deref().unwrap_or("?"), bin.len() / 1024));
    let label = opts.installing_label(bin.len());
    ui.step(&label, StepState::Running);
    let (t1, bytes) = (std::time::Instant::now(), bin.len());
    let r = install(c, Bytes::from(bin), &sha).await.map_err(|f| actionable(f, opts));
    match &r {
        Ok(()) => tracing::info!(host = %opts.host, triple = %triple, bytes, dur_ms = t1.elapsed().as_millis() as u64, "bootstrap: installed"),
        Err(f) => tracing::error!(host = %opts.host, triple = %triple, bytes, err = %f, dur_ms = t1.elapsed().as_millis() as u64, "bootstrap: install failed"),
    }
    ui.step(&label, if r.is_ok() { StepState::Ok } else { StepState::Failed });
    r?;
    ui.step(&opts.starting_label(), StepState::Running);
    ui.notify(&format!("installed mmuxd {} ({})", opts.version, report.triple.as_deref().unwrap_or("?")));
    report.installed_sha256 = Some(sha);

    if opts.register_service {
        match register_service(c, report.service).await {
            Ok(hints) => {
                tracing::info!(host = %opts.host, service = ?report.service, "bootstrap: service registered");
                ui.step(&format!("Service: {:?}", report.service), StepState::Ok);
                for h in &hints {
                    ui.notify(h);
                }
                report.hints = hints;
            }
            Err(f) => {
                // Not fatal: the bridge starts the daemon on demand.
                tracing::warn!(host = %opts.host, service = ?report.service, err = %f, "bootstrap: service registration failed; daemon starts on demand");
                ui.step(&format!("Service: {:?} ({f})", report.service), StepState::Failed);
                report.hints.push(format!("service registration failed, daemon will start on demand: {f}"));
            }
        }
    }
    Ok(report)
}

/// Turn install failures into something the user can act on (R-BOOT).
fn actionable(mut f: Failure, opts: &BootstrapOpts) -> Failure {
    let on = opts.on_host();
    let err = f.stderr.to_ascii_lowercase();
    if f.message.starts_with("sha256 mismatch") {
        f.message = format!("{} — the upload{on} was corrupted (disk full or a flaky link?); reconnect to retry", f.message);
    } else if err.contains("permission denied") || err.contains("read-only file system") {
        f.message = format!("can't write ~/.local/bin{on}: fix its permissions (mmuxd installs per user there), then reconnect");
    } else if err.contains("no space left") || err.contains("disk quota") {
        f.message = format!("no space for mmuxd in ~/.local/bin{on} (needs a few MB); free some and reconnect");
    } else if f.stage == "bootstrap" && f.exit.is_some() && !f.message.contains("upgrade") {
        f.message = format!("installing mmuxd{on} failed ({}): check that ~/.local/bin is writable", f.message);
    }
    f
}

/// Read the dist binary and check it against the embedded hash for `triple`.
/// Refuses (Fatal-class `bootstrap` failure) when there is no embedded hash
/// or it differs: a swapped/tampered `$MMUX_DIST` is never installed.
pub fn verified_binary(path: &Path, triple: &str, opts: &BootstrapOpts) -> Result<(Vec<u8>, String), Failure> {
    let Some(want) = opts.trusted_sha(triple) else {
        return Err(Failure::new(
            "bootstrap",
            format!("refusing to install: no sha256 for {triple} embedded in this build (run scripts/dist.sh, then rebuild; manifest {EMBEDDED_MANIFEST})"),
        ));
    };
    let bin = std::fs::read(path).map_err(|e| Failure::io("bootstrap", &e))?;
    let got = sha256_hex(&bin);
    if got != want {
        return Err(Failure::new(
            "bootstrap",
            format!("refusing to install {}: sha256 {got} does not match the embedded {want}", path.display()),
        ));
    }
    Ok((bin, got))
}

/// Upload, verify sha256, atomic mv, then `mmuxd upgrade` (restart the
/// running daemon, if any, onto the new binary). Upgrade failure is an error.
pub async fn install(c: &dyn Connector, bin: Bytes, sha: &str) -> Result<(), Failure> {
    sh(c, "mkdir -p ~/.local/bin && rm -f ~/.local/bin/mmux.new", None, "bootstrap").await?;
    c.upload(bin, "~/.local/bin/mmux.new").await?;
    let got = sh(
        c,
        "(sha256sum ~/.local/bin/mmux.new || shasum -a 256 ~/.local/bin/mmux.new) 2>/dev/null | cut -d' ' -f1",
        None,
        "bootstrap",
    )
    .await?;
    if got.trim() != sha {
        let _ = sh(c, "rm -f ~/.local/bin/mmux.new", None, "bootstrap").await;
        return Err(Failure::new("bootstrap", format!("sha256 mismatch after upload: remote {} != {sha}", got.trim())));
    }
    sh(c, "chmod 755 ~/.local/bin/mmux.new && mv -f ~/.local/bin/mmux.new ~/.local/bin/mmux", None, "bootstrap").await?;
    // R-SINGLE: `mmuxd` (services, probes, connectors, handoff) is a link to `mmux`
    sh(c, LINK_SCRIPT, None, "bootstrap").await?;
    // v1 upgrade: restart the running daemon onto the new binary (live panes
    // are restarted by mmuxd; it warns). No daemon running → exit 0.
    let out = c.restart_daemon().await?;
    if !out.success() {
        let mut f = Failure::exit(crate::connector::classify::STAGE_UPGRADE, out.status, out.stderr);
        f.message = format!("`mmuxd upgrade` exited {}", out.status);
        return Err(f);
    }
    Ok(())
}

pub fn systemd_unit() -> String {
    "[Unit]\nDescription=mmux daemon\n\n[Service]\nExecStart=%h/.local/bin/mmuxd serve\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n"
        .to_owned()
}

/// Shell that writes the launchd plist with the remote $HOME.
pub fn launchd_script() -> String {
    format!(
        r#"set -e
mkdir -p ~/Library/LaunchAgents
p=~/Library/LaunchAgents/{l}.plist
cat > "$p" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{l}</string>
<key>ProgramArguments</key><array><string>$HOME/.local/bin/mmuxd</string><string>serve</string></array>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
EOF
launchctl bootout gui/$(id -u)/{l} 2>/dev/null || true
launchctl bootstrap gui/$(id -u) "$p""#,
        l = LAUNCHD_LABEL
    )
}

/// Register the user service; returns hints (linger).
pub async fn register_service(c: &dyn Connector, sm: ServiceManager) -> Result<Vec<String>, Failure> {
    match sm {
        ServiceManager::None => Ok(vec!["no user service manager; the bridge starts mmuxd on demand".into()]),
        ServiceManager::Systemd => {
            sh(c, "mkdir -p ~/.config/systemd/user", None, "service").await?;
            c.upload(Bytes::from(systemd_unit()), &format!("~/.config/systemd/user/{SYSTEMD_UNIT}")).await?;
            sh(c, &format!("systemctl --user daemon-reload && systemctl --user enable --now {SYSTEMD_UNIT}"), None, "service")
                .await?;
            let linger = sh(c, "loginctl show-user \"$(id -un)\" -p Linger 2>/dev/null || true", None, "service").await?;
            Ok(if linger.trim() == "Linger=no" {
                vec!["run `loginctl enable-linger` on the host so mmuxd starts at boot, before login".into()]
            } else {
                vec![]
            })
        }
        ServiceManager::Launchd => {
            sh(c, &launchd_script(), None, "service").await?;
            Ok(vec![])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_parsing() {
        let p = parse_probe("uname=Linux aarch64\nversion=mmuxd 0.1.0\nsha256=".to_owned().as_str());
        assert_eq!(p.uname, "Linux aarch64");
        assert_eq!(p.version_number().as_deref(), Some("0.1.0"));
        assert_eq!(p.service_manager(), ServiceManager::None);
        let h = "a".repeat(64);
        let p = parse_probe(&format!("uname=Darwin arm64\nsha256={h}\nlaunchd=1\n"));
        assert_eq!((p.version.clone(), p.sha256.as_deref()), (None, Some(h.as_str())));
        assert_eq!(p.service_manager(), ServiceManager::Launchd);
        assert_eq!(parse_probe("uname=Linux x86_64\nsystemd=1").service_manager(), ServiceManager::Systemd);
    }

    #[test]
    fn probe_script_runs_locally() {
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(PROBE_SCRIPT).env("HOME", "/nonexistent").output().unwrap();
        let p = parse_probe(&String::from_utf8_lossy(&out.stdout));
        assert!(out.status.success());
        assert!(!p.uname.is_empty());
        assert_eq!(p.version, None);
    }

    #[test]
    fn versions() {
        assert_eq!(version_number("mmuxd 0.1.0").as_deref(), Some("0.1.0"));
        assert_eq!(version_number("mmuxd v1.2.3-dev (ghostty 1234)").as_deref(), Some("1.2.3-dev"));
        assert_eq!(version_number("garbage"), None);
        use std::cmp::Ordering::*;
        assert_eq!(version_cmp("0.1.0", "0.2.0"), Less);
        assert_eq!(version_cmp("0.10.0", "0.9.9"), Greater);
        assert_eq!(version_cmp("1.0", "1.0.0"), Equal);
        assert_eq!(version_cmp("1.0.0-dev", "1.0.0"), Equal);
    }

    #[test]
    fn triples() {
        assert_eq!(triples_for("Linux aarch64"), ["aarch64-unknown-linux-musl"]);
        assert_eq!(triples_for("Linux x86_64"), ["x86_64-unknown-linux-musl"]);
        assert_eq!(triples_for("Darwin arm64"), ["universal-apple-darwin", "aarch64-apple-darwin"]);
        assert!(triples_for("FreeBSD amd64").is_empty());
        let d = tempfile::tempdir().unwrap();
        let missing = pick_binary(d.path(), "Linux aarch64").unwrap_err();
        assert_eq!(missing.stage, MISSING_BUILD);
        assert_eq!(build_note(&missing.to_string()), Some("no daemon build for Linux aarch64"));
        assert_eq!(build_note("stream: no daemon build for Linux aarch64"), None);
        std::fs::create_dir_all(d.path().join("aarch64-apple-darwin")).unwrap();
        std::fs::write(d.path().join("aarch64-apple-darwin/mmux"), b"x").unwrap();
        assert_eq!(pick_binary(d.path(), "Darwin arm64").unwrap().0, "aarch64-apple-darwin");
    }

    #[test]
    fn decisions() {
        let missing = Probe { uname: "Linux aarch64".into(), ..Default::default() };
        let old = Probe { version: Some("mmuxd 0.0.9".into()), sha256: Some("b".repeat(64)), ..missing.clone() };
        let same = Probe { version: Some("mmuxd 0.1.0".into()), ..old.clone() };
        let a = "a".repeat(64);
        assert!(matches!(decide(Policy::Auto, &missing, "0.1.0", Some(&a)), Decision::Install { .. }));
        assert!(matches!(decide(Policy::Auto, &old, "0.1.0", Some(&a)), Decision::Install { .. }));
        assert_eq!(decide(Policy::Auto, &same, "0.1.0", Some(&a)), Decision::UpToDate);
        assert!(matches!(decide(Policy::Hash, &same, "0.1.0", Some(&a)), Decision::Install { .. }));
        assert_eq!(decide(Policy::Hash, &same, "0.1.0", Some(&"b".repeat(64))), Decision::UpToDate);
        assert!(matches!(decide(Policy::Always, &same, "0.1.0", Some(&a)), Decision::Install { .. }));
        assert!(matches!(decide(Policy::Never, &missing, "0.1.0", Some(&a)), Decision::Skip { .. }));
        assert_eq!(decide(Policy::Never, &old, "0.1.0", Some(&a)), Decision::UpToDate);
    }

    /// Runs "remote" commands locally with HOME = a temp dir.
    struct TmpHost {
        home: std::path::PathBuf,
        /// Script standing in for `mmuxd upgrade` (exit code etc.).
        upgrade: &'static str,
    }

    #[async_trait::async_trait]
    impl Connector for TmpHost {
        fn kind(&self) -> &'static str { "tmp" }
        async fn prepare(&self, _: &crate::connector::Ui, _: crate::connector::Need) -> Result<(), Failure> { Ok(()) }
        async fn exec(&self, argv: &[&str], stdin: Option<Bytes>) -> Result<crate::connector::Output, Failure> {
            let mut c = crate::connector::process::sh(&crate::connector::template::remote_join(argv));
            c.env("HOME", &self.home);
            crate::connector::process::run(c, stdin, "exec").await
        }
        async fn open_stream(&self, _: &crate::connector::Ui) -> Result<crate::connector::Stream, Failure> { unimplemented!() }
        fn classify(&self, _: &Failure) -> crate::connector::Class { crate::connector::Class::Fatal }
        async fn restart_daemon(&self) -> Result<crate::connector::Output, Failure> { self.exec(&["sh", "-c", self.upgrade], None).await }
    }

    fn setup(bin: &[u8]) -> (tempfile::TempDir, BootstrapOpts, String) {
        let d = tempfile::tempdir().unwrap();
        let uname = String::from_utf8(std::process::Command::new("uname").arg("-sm").output().unwrap().stdout).unwrap();
        let triple = triples_for(uname.trim())[0];
        std::fs::create_dir_all(d.path().join("dist").join(triple)).unwrap();
        std::fs::write(d.path().join("dist").join(triple).join(DIST_BIN), bin).unwrap();
        std::fs::create_dir_all(d.path().join("home")).unwrap();
        let opts = BootstrapOpts {
            policy: Policy::Auto,
            dist: d.path().join("dist"),
            version: "0.1.0".into(),
            register_service: false,
            trusted: vec![(triple.to_owned(), sha256_hex(bin))],
            host: "atlas".into(),
        };
        (d, opts, triple.to_owned())
    }

    const FAKE_BIN: &[u8] = b"#!/bin/sh\necho mmuxd 0.1.0\n";

    /// F5: only a binary whose hash is embedded is installed; F4: upgrade runs
    /// after the mv and its failure fails the bootstrap.
    #[tokio::test]
    async fn install_requires_embedded_hash_and_checked_upgrade() {
        let ui = crate::connector::ui::NullUi;
        // ok: hash matches, upgrade exits 0 → installed
        let (d, opts, _) = setup(FAKE_BIN);
        let c = TmpHost { home: d.path().join("home"), upgrade: "echo upgraded > ~/upgraded" };
        let r = ensure(&c, &ui, &opts).await.unwrap();
        assert_eq!(r.installed_sha256.as_deref(), Some(sha256_hex(FAKE_BIN).as_str()));
        assert_eq!(std::fs::read(d.path().join("home/.local/bin/mmuxd")).unwrap(), FAKE_BIN);
        assert!(d.path().join("home/upgraded").exists(), "mmuxd upgrade not run");
        // second run: up to date, no reinstall
        assert_eq!(ensure(&c, &ui, &opts).await.unwrap().decision, Decision::UpToDate);

        // tampered dist file (hash differs from the embedded one) → refused, nothing uploaded
        let (d, mut opts, triple) = setup(FAKE_BIN);
        std::fs::write(d.path().join("dist").join(&triple).join(DIST_BIN), b"#!/bin/sh\necho evil\n").unwrap();
        let c = TmpHost { home: d.path().join("home"), upgrade: "true" };
        let e = ensure(&c, &ui, &opts).await.unwrap_err();
        assert!(e.message.contains("does not match the embedded"), "{e}");
        assert!(!d.path().join("home/.local/bin/mmux").exists());
        assert!(!d.path().join("home/.local/bin/mmux.new").exists());
        // no embedded hash for this triple → refused
        opts.trusted.clear();
        let e = ensure(&c, &ui, &opts).await.unwrap_err();
        assert_eq!(e.stage, MISSING_BUILD);
        assert!(e.message.contains("no sha256"), "{e}");

        // upgrade fails → bootstrap fails (stage upgrade = Fatal everywhere)
        let (d, opts, _) = setup(FAKE_BIN);
        let c = TmpHost { home: d.path().join("home"), upgrade: "echo 'pid 42 did not exit' >&2; exit 1" };
        let e = ensure(&c, &ui, &opts).await.unwrap_err();
        assert_eq!(e.stage, crate::connector::classify::STAGE_UPGRADE);
        assert!(e.stderr.contains("did not exit"), "{e:?}");
        assert_eq!(crate::connector::classify::classify_ssh(&e), crate::connector::Class::Fatal);
    }

    /// R-BOOT: the connect sheet shows `Installing mmuxd <v> on <host>… <MB>` then
    /// `Starting mmuxd <v> on <host>…`. R-SINGLE: one file `~/.local/bin/mmux`, and
    /// `mmuxd` is a link to it (an old stand-alone `mmuxd` file is replaced by the link).
    #[tokio::test]
    async fn install_progress_steps_and_single_binary_layout() {
        let ui = crate::connector::ui::ScriptedUi::default();
        let (d, opts, _) = setup(FAKE_BIN);
        let bin = d.path().join("home/.local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("mmuxd"), b"#!/bin/sh\necho mmuxd 0.0.9\n").unwrap(); // pre-R-SINGLE install
        std::process::Command::new("chmod").arg("755").arg(bin.join("mmuxd")).status().unwrap();
        let c = TmpHost { home: d.path().join("home"), upgrade: "true" };
        ensure(&c, &ui, &opts).await.unwrap();
        let ev = ui.events().join("\n");
        let mb = format!("{:.1} MB", FAKE_BIN.len() as f64 / 1e6);
        assert!(ev.contains(&format!("Installing mmuxd 0.1.0 on atlas… {mb}")), "{ev}");
        assert!(ev.contains("Starting mmuxd 0.1.0 on atlas…"), "{ev}");
        assert_eq!(std::fs::read(bin.join("mmux")).unwrap(), FAKE_BIN);
        assert_eq!(std::fs::read_link(bin.join("mmuxd")).unwrap(), std::path::Path::new("mmux"));
        let mut names: Vec<String> = std::fs::read_dir(&bin).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["mmux", "mmuxd"], "only the binary and its link");
        // the probe runs `mmuxd --version` through the link
        assert_eq!(ensure(&c, &ui, &opts).await.unwrap().decision, Decision::UpToDate);
    }

    /// R-BOOT: errors say what to do.
    #[tokio::test]
    async fn install_errors_are_actionable() {
        let ui = crate::connector::ui::NullUi;
        // unsupported OS/arch
        let (d, opts, _) = setup(FAKE_BIN);
        let c = TmpHost { home: d.path().join("home"), upgrade: "true" };
        let e = pick_binary(&opts.dist, "SunOS i86pc").unwrap_err();
        assert!(e.message.contains("unsupported"), "{e}");
        let f = actionable(Failure::exit("bootstrap", 1, "mkdir: cannot create directory '/home/dev/.local/bin': Permission denied"), &opts);
        assert!(f.message.contains("can't write ~/.local/bin on atlas") && f.message.contains("permissions"), "{f}");
        let f = actionable(Failure::exit("bootstrap", 1, "cp: write error: No space left on device"), &opts);
        assert!(f.message.contains("no space for mmuxd") && f.message.contains("on atlas"), "{f}");
        let f = actionable(Failure::new("bootstrap", "sha256 mismatch after upload: remote 00 != ab"), &opts);
        assert!(f.message.contains("corrupted") && f.message.contains("reconnect"), "{f}");
        // real read-only ~/.local/bin → the actionable message reaches the caller
        std::fs::create_dir_all(d.path().join("home/.local/bin")).unwrap();
        std::fs::set_permissions(d.path().join("home/.local/bin"), std::os::unix::fs::PermissionsExt::from_mode(0o555)).unwrap();
        let e = ensure(&c, &ui, &opts).await.unwrap_err();
        std::fs::set_permissions(d.path().join("home/.local/bin"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert!(e.message.contains("can't write ~/.local/bin on atlas"), "{e}");
    }

    /// The remote copy is checked against the embedded hash too.
    #[tokio::test]
    async fn remote_hash_mismatch_is_refused() {
        let (d, _opts, _) = setup(FAKE_BIN);
        let c = TmpHost { home: d.path().join("home"), upgrade: "true" };
        let e = install(&c, Bytes::from_static(FAKE_BIN), &"0".repeat(64)).await.unwrap_err();
        assert!(e.message.contains("sha256 mismatch after upload"), "{e}");
        assert!(!d.path().join("home/.local/bin/mmux").exists());
        assert!(!d.path().join("home/.local/bin/mmux.new").exists());
    }

    /// REVIEW-2: the trusted table is the compiled-in manifest, never `$MMUX_DIST` at
    /// runtime: a dist dir with its own SHA256SUMS and an unknown binary is refused.
    #[test]
    fn default_opts_trust_only_the_embedded_table() {
        let d = tempfile::tempdir().unwrap();
        let triple = "x86_64-unknown-linux-musl-test";
        std::fs::create_dir_all(d.path().join(triple)).unwrap();
        let bin = d.path().join(triple).join("mmuxd");
        std::fs::write(&bin, b"evil").unwrap();
        std::fs::write(d.path().join("SHA256SUMS"), format!("{}  {triple}/mmuxd\n", sha256_hex(b"evil"))).unwrap();
        let opts = BootstrapOpts { dist: d.path().to_path_buf(), ..BootstrapOpts::default() };
        let want: Vec<(String, String)> = EMBEDDED_HASHES.iter().map(|(t, h)| ((*t).to_owned(), (*h).to_owned())).collect();
        assert_eq!(opts.trusted, want, "trusted == compiled-in table");
        assert!(opts.trusted_sha(triple).is_none());
        let e = verified_binary(&bin, triple, &opts).unwrap_err();
        assert!(e.message.contains("no sha256") && e.message.contains(EMBEDDED_MANIFEST), "{e}");
        // the table matches the manifest it was built from (when present)
        if let Ok(text) = std::fs::read_to_string(EMBEDDED_MANIFEST) {
            let n = text.lines().filter(|l| l.split_whitespace().nth(1).is_some_and(|f| f.trim_start_matches('*').ends_with("/mmux"))).count();
            assert_eq!(EMBEDDED_HASHES.len(), n, "stale embedded table vs {EMBEDDED_MANIFEST}");
            for (t, h) in EMBEDDED_HASHES {
                assert!(text.contains(&format!("{h}  {t}/mmux")) || text.contains(&format!("{h} *{t}/mmux")), "{t}");
            }
        }
        // a real embedded entry accepts exactly its binary
        if let Some((t, h)) = EMBEDDED_HASHES.first() {
            let e = verified_binary(&bin, t, &opts).unwrap_err();
            assert!(e.message.contains(h), "{e}");
        }
    }

    #[test]
    fn embedded_table_is_well_formed() {
        for (t, h) in EMBEDDED_HASHES {
            assert!(!t.is_empty() && h.len() == 64, "{t} {h}");
        }
    }

    #[test]
    fn sha() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
