//! TLS configs for the ws driver (CONTRACTS §5.3.1; bead f14). rustls with the
//! explicit ring provider (`builder_with_provider(ring::default_provider())`),
//! never the process default.

use std::sync::Arc;

use crate::{
    driver::LinkError,
    ws::{Roots, ServerTls},
};

/// `"sha256:<hex>"` of a certificate's DER (the hub pin).
pub fn fingerprint(der: &[u8]) -> String {
    // stub: f14
    let _ = der;
    String::new()
}

/// Client config for `roots`, checking `pin` when set.
pub fn client_config(roots: &Roots, pin: Option<&str>) -> Result<Arc<rustls::ClientConfig>, LinkError> {
    // stub: f14
    let _ = (roots, pin);
    Err(LinkError::not_implemented("f14"))
}

/// Server config + the cert fingerprint; `Plain` → `(None, None)`.
pub fn server_config(tls: &ServerTls) -> Result<(Option<Arc<rustls::ServerConfig>>, Option<String>), LinkError> {
    // stub: f14
    let _ = tls;
    Err(LinkError::not_implemented("f14"))
}
