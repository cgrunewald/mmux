//! Secrets for services (CONTRACTS §8.3; bead f26): `secret.get{name}` →
//! grant check → sealed `mmux.secret.get` to the control node → opened in
//! memory, never written (unless `persist`), never logged.

use mmux_proto::error::{ErrorCode, RpcError};

use super::appsock::AppIdent;

/// The daemon side of secret delivery.
#[derive(Debug, Default)]
pub struct Secrets {
    // stub: f26 (persisted secrets, in-flight requests)
}

impl Secrets {
    pub fn new() -> Secrets { Secrets::default() }

    /// `secret.get{name}` from an instance.
    pub async fn get(&self, ident: &AppIdent, name: &str) -> Result<String, RpcError> {
        // stub: f26
        let _ = (ident, name);
        Err(RpcError::new(ErrorCode::UnknownMethod, "secret.get is not implemented yet (f26)"))
    }
}
