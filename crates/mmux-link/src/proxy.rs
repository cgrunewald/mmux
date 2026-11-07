//! HTTP CONNECT proxies for dialing out (CONTRACTS §5.3.2; bead f14).
//!
//! ```text
//!  resolve(proxy, host): None → direct │ "http://[u:p@]h:p" → it │ "env" → HTTPS_PROXY / https_proxy
//!                        unless NO_PROXY / no_proxy matches host (*, suffix, exact host, IP, CIDR)
//!  connect: TCP → "CONNECT host:port" (+ Proxy-Authorization: Basic) → 200 → raw tunnel
//! ```

use std::{net::IpAddr, time::Duration};

use base64::Engine;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use crate::driver::LinkError;

/// CONNECT deadline.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Max bytes of a proxy's response head.
const MAX_HEAD: usize = 16 * 1024;

/// Resolve `proxy` (`"env"` = `HTTPS_PROXY`/`https_proxy` honouring
/// `NO_PROXY`, or `http://[user:pass@]host:port`) for `host`. `None` = direct.
pub fn resolve(proxy: Option<&str>, host: &str) -> Option<String> { resolve_with(proxy, host, |k| std::env::var(k).ok()) }

/// [`resolve`] with an explicit environment lookup (tests).
pub fn resolve_with(proxy: Option<&str>, host: &str, env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let proxy = proxy.map(str::trim).filter(|p| !p.is_empty())?;
    if proxy != "env" {
        return Some(proxy.to_string());
    }
    let first = |keys: &[&str]| keys.iter().find_map(|k| env(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()));
    let p = first(&["HTTPS_PROXY", "https_proxy"])?;
    let no = first(&["NO_PROXY", "no_proxy"]).unwrap_or_default();
    (!no_proxy_matches(&no, host)).then_some(p)
}

/// `NO_PROXY` rules: `*`; `example.com` / `.example.com` (host or any
/// subdomain); exact IPs; CIDR blocks (`10.0.0.0/8`); `host:port` entries
/// match on the host.
pub fn no_proxy_matches(no_proxy: &str, host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    let host_ip: Option<IpAddr> = host.parse().ok();
    no_proxy.split(',').map(str::trim).filter(|e| !e.is_empty()).any(|entry| {
        if entry == "*" {
            return true;
        }
        let entry = entry.to_ascii_lowercase();
        if let Some((net, bits)) = entry.split_once('/') {
            return match (host_ip, net.parse::<IpAddr>(), bits.parse::<u8>()) {
                (Some(h), Ok(n), Ok(b)) => cidr_contains(n, b, h),
                _ => false,
            };
        }
        let e = strip_port(&entry);
        let e = e.trim_start_matches('[').trim_end_matches(']');
        if let (Some(h), Ok(ip)) = (host_ip, e.parse::<IpAddr>()) {
            return h == ip;
        }
        let e = e.trim_start_matches("*.").trim_start_matches('.').trim_end_matches('.');
        !e.is_empty() && (host == e || host.ends_with(&format!(".{e}")))
    })
}

fn strip_port(entry: &str) -> &str {
    if entry.starts_with('[') {
        return entry.split_once(']').map(|(h, _)| &entry[..h.len() + 1]).unwrap_or(entry);
    }
    match entry.rsplit_once(':') {
        // one colon = host:port; several = a bare IPv6 address
        Some((h, p)) if !h.contains(':') && p.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => entry,
    }
}

fn cidr_contains(net: IpAddr, bits: u8, ip: IpAddr) -> bool {
    match (net, ip) {
        (IpAddr::V4(n), IpAddr::V4(i)) if bits <= 32 => {
            let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
            u32::from(n) & mask == u32::from(i) & mask
        }
        (IpAddr::V6(n), IpAddr::V6(i)) if bits <= 128 => {
            let mask = if bits == 0 { 0 } else { u128::MAX << (128 - bits) };
            u128::from(n) & mask == u128::from(i) & mask
        }
        _ => false,
    }
}

/// A parsed proxy URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyUrl {
    /// `host:port` to dial.
    pub addr: String,
    /// `user:pass`, percent-decoded.
    pub auth: Option<String>,
}

impl ProxyUrl {
    /// `http://[user:pass@]host[:port]` (scheme optional, port default 80).
    pub fn parse(s: &str) -> Result<ProxyUrl, LinkError> {
        let rest = s.trim();
        let rest = match rest.split_once("://") {
            Some(("http" | "HTTP", r)) => r,
            Some((scheme, _)) => return Err(LinkError::Proxy(format!("unsupported proxy scheme {scheme:?} (want http://)"))),
            None => rest,
        };
        let rest = rest.split('/').next().unwrap_or_default();
        let (auth, hostport) = match rest.rsplit_once('@') {
            Some((a, h)) => (Some(percent_decode(a)), h),
            None => (None, rest),
        };
        if hostport.is_empty() {
            return Err(LinkError::Proxy("proxy URL has no host".into()));
        }
        let has_port = if hostport.starts_with('[') { hostport.contains("]:") } else { hostport.contains(':') };
        let addr = if has_port { hostport.to_string() } else { format!("{hostport}:80") };
        Ok(ProxyUrl { addr, auth })
    }
}

/// `host:port` of a proxy URL with any credentials removed (for `describe`).
pub fn display(proxy: &str) -> String { ProxyUrl::parse(proxy).map(|p| p.addr).unwrap_or_else(|_| "proxy".into()) }

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// TCP through `proxy` to `host:port` (CONNECT, Basic auth from the URL);
/// non-200 → `LinkError::Proxy("<status line>")`.
pub async fn connect(proxy: &str, host: &str, port: u16, timeout: Duration) -> Result<TcpStream, LinkError> {
    let p = ProxyUrl::parse(proxy)?;
    match tokio::time::timeout(timeout, tunnel(&p, host, port)).await {
        Ok(r) => r,
        Err(_) => Err(LinkError::Proxy(format!("CONNECT via {} timed out after {} ms", p.addr, timeout.as_millis()))),
    }
}

async fn tunnel(p: &ProxyUrl, host: &str, port: u16) -> Result<TcpStream, LinkError> {
    let mut s = TcpStream::connect(&p.addr).await.map_err(|e| LinkError::Proxy(format!("connect {}: {e}", p.addr)))?;
    let _ = s.set_nodelay(true);
    let target = if host.contains(':') && !host.starts_with('[') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some(a) = &p.auth {
        req.push_str(&format!("Proxy-Authorization: Basic {}\r\n", base64::engine::general_purpose::STANDARD.encode(a)));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).await.map_err(|e| LinkError::Proxy(format!("write CONNECT: {e}")))?;
    // Byte at a time: nothing past the head may be consumed (the tunnel starts right after).
    let mut head = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        let n = s.read(&mut byte).await.map_err(|e| LinkError::Proxy(format!("read CONNECT reply: {e}")))?;
        if n == 0 {
            return Err(LinkError::Proxy("proxy closed during CONNECT".into()));
        }
        head.push(byte[0]);
        if head.len() > MAX_HEAD {
            return Err(LinkError::Proxy("CONNECT reply head too large".into()));
        }
    }
    let text = String::from_utf8_lossy(&head);
    let status_line = text.lines().next().unwrap_or_default().trim().to_string();
    let code = status_line.split_whitespace().nth(1).unwrap_or_default();
    if !status_line.starts_with("HTTP/1.") || code != "200" {
        return Err(LinkError::Proxy(status_line));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_urls_parse() {
        assert_eq!(ProxyUrl::parse("http://u%40x:p%3Aw@127.0.0.1:3128").unwrap(), ProxyUrl { addr: "127.0.0.1:3128".into(), auth: Some("u@x:p:w".into()) });
        assert_eq!(ProxyUrl::parse("proxy.corp").unwrap().addr, "proxy.corp:80");
        assert!(ProxyUrl::parse("socks5://h:1").is_err());
        assert_eq!(display("http://user:secret@h:3128/"), "h:3128");
    }
}
