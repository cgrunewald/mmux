//! HTTP CONNECT proxies for dialing out (CONTRACTS §5.3.2; bead f14).

use std::time::Duration;

use tokio::net::TcpStream;

use crate::driver::LinkError;

/// CONNECT deadline.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Resolve `proxy` (`"env"` = `HTTPS_PROXY`/`https_proxy` honouring
/// `NO_PROXY`, or `http://[user:pass@]host:port`) for `host`. `None` = direct.
pub fn resolve(proxy: Option<&str>, host: &str) -> Option<String> {
    // stub: f14
    let _ = (proxy, host);
    None
}

/// TCP through `proxy` to `host:port` (CONNECT, Basic auth from the URL);
/// non-200 → `LinkError::Proxy("<status line>")`.
pub async fn connect(proxy: &str, host: &str, port: u16, timeout: Duration) -> Result<TcpStream, LinkError> {
    // stub: f14
    let _ = (proxy, host, port, timeout);
    Err(LinkError::not_implemented("f14"))
}
