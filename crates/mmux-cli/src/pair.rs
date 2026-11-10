//! `mmux pair`: pair a phone with one or more hosts (docs/mobile.md).
//!
//! ```text
//! mmux pair --qr [--host H]… [--all-hosts] [--label iPhone] [--ttl 10m] [--json] [--addr A]…
//! ```
//!
//! Scan and done:
//! 1. Each host's daemon issues a one-time pairing token (10 minutes).
//! 2. The QR (`mmux://pair?p=…`) carries, per host: name, tailnet addresses
//!    (MagicDNS name, Tailscale IPs), daemon certificate fingerprint, token,
//!    expiry. No private key, no long-lived secret.
//! 3. The phone makes its key on the device, dials each host over the
//!    tailnet (Tailscale app), pins the daemon, presents its certificate and
//!    claims the token (`pair.claim`): it is authorized from then on.
//! 4. Revoke: `mmux quic revoke <fp|label> --host H`.
//!
//! The app's "Pair a phone…" sheet shows the same QR
//! (`mmux_core::connector::pair::pair_qr`).

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use mmux_core::connector::{pair, Registry, Ui};

pub struct PairArgs {
    pub qr: bool,
    pub hosts: Vec<String>,
    pub all_hosts: bool,
    pub addrs: Vec<String>,
    pub json: bool,
    pub label: Option<String>,
    pub ttl: Option<String>,
}

pub async fn run(reg: &Registry, ui: &Ui, a: PairArgs) -> Result<i32> {
    if !a.qr {
        bail!("usage: mmux pair --qr [--host H]… [--all-hosts] [--label <phone>] [--ttl 10m] [--json]");
    }
    let hosts = if a.all_hosts {
        let mut v: Vec<String> = reg.hosts().into_iter().map(|h| h.name).collect();
        v.sort();
        v.dedup();
        v
    } else if a.hosts.is_empty() {
        vec!["local".to_owned()]
    } else {
        a.hosts.clone()
    };
    let ttl = match a.ttl.as_deref() {
        Some(t) => parse_ttl(t)?,
        None => pair::TTL,
    };
    let label = a.label.clone().unwrap_or_else(|| "phone".into());
    let q = pair::pair_qr(reg, &hosts, &label, ttl, &a.addrs, ui).await.map_err(|e| anyhow!("no pairing token: {e}"))?;
    if a.json {
        println!("{}", q.payload.to_json());
    } else {
        print!("{}", render_qr(&q.uri)?);
        println!("Scan with the mmux app (Tailscale on the phone) to pair \"{label}\" with:");
        for h in &q.payload.hosts {
            println!("  {:<16} {}", h.endpoint.name, h.endpoint.addr.join(", "));
        }
        let left = q.expires_ms.saturating_sub(now_ms()) / 1000;
        println!("One-time codes, valid {}m{:02}s. Or paste: {}", left / 60, left % 60, q.uri);
    }
    for (h, e) in &q.failed {
        eprintln!("{h}: not included: {e}");
    }
    Ok(if q.failed.is_empty() { 0 } else { 3 })
}

fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }

/// `90s`, `10m`, `1h`, or seconds; at most 24 h.
fn parse_ttl(s: &str) -> Result<Duration> {
    let s = s.trim();
    let (n, mul) = match s.chars().last() {
        Some('s') => (&s[..s.len() - 1], 1),
        Some('m') => (&s[..s.len() - 1], 60),
        Some('h') => (&s[..s.len() - 1], 3600),
        _ => (s, 1),
    };
    let secs = n.parse::<u64>().map_err(|_| anyhow!("--ttl {s}: want e.g. 90s, 10m, 1h"))? * mul;
    if secs == 0 || secs > 24 * 3600 {
        bail!("--ttl {s}: between 1s and 24h");
    }
    Ok(Duration::from_secs(secs))
}

/// QR in the terminal: two modules per character cell (upper/lower half
/// blocks), light modules drawn, 2-module quiet zone (like `qrencode -t UTF8`).
pub fn render_qr(text: &str) -> Result<String> {
    use qrcodegen::{QrCode, QrCodeEcc};
    let q = QrCode::encode_text(text, QrCodeEcc::Medium).map_err(|e| anyhow!("QR: {e:?}"))?;
    let n = q.size();
    let quiet = 2;
    let light = |x: i32, y: i32| !(0..n).contains(&x) || !(0..n).contains(&y) || !q.get_module(x, y);
    let mut out = String::new();
    let mut y = -quiet;
    while y < n + quiet {
        for x in -quiet..n + quiet {
            out.push(match (light(x, y), light(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        out.push('\n');
        y += 2;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttls() {
        assert_eq!(parse_ttl("10m").unwrap(), Duration::from_secs(600));
        assert_eq!(parse_ttl("90").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_ttl("1h").unwrap(), Duration::from_secs(3600));
        assert!(parse_ttl("25h").is_err() && parse_ttl("0s").is_err() && parse_ttl("soon").is_err());
    }

    #[test]
    fn qr_renders_a_square() {
        let s = render_qr("mmux://pair?p=eyJ2IjoxfQ").unwrap();
        let lines: Vec<&str> = s.lines().collect();
        let w = lines[0].chars().count();
        assert!(w >= 21 + 4, "{w}");
        assert!(lines.iter().all(|l| l.chars().count() == w));
        assert_eq!(lines.len(), w.div_ceil(2));
        assert!(lines[0].chars().all(|c| c == '█'), "quiet zone is light");
    }
}
