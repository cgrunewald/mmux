//! `RpcError` helpers: every request function returns `Result<T, RpcError>`
//! so the daemon can forward errors to the wire unchanged.

use mmux_proto::{ErrorCode, RpcError};

pub type Result<T, E = RpcError> = std::result::Result<T, E>;

pub fn not_found(m: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::NotFound, m)
}
pub fn invalid(m: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::InvalidParams, m)
}
pub fn denied(m: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::PermissionDenied, m)
}
pub fn busy(m: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::Busy, m)
}
pub fn internal(m: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::Internal, m)
}

/// `.ctx("what")` on any displayable error -> `Internal` RpcError.
pub trait Ctx<T> {
    fn ctx(self, what: &str) -> Result<T>;
}

impl<T, E: std::fmt::Display> Ctx<T> for std::result::Result<T, E> {
    fn ctx(self, what: &str) -> Result<T> {
        self.map_err(|e| internal(format!("{what}: {e}")))
    }
}

/// Run blocking work (gix, fs walks) off the async runtime.
pub async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| internal(format!("task: {e}")))?
}
