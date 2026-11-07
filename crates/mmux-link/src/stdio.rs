//! Custom link drivers: sha256-pinned programs speaking newline JSON on stdio
//! (CONTRACTS §5.4; bead f15).

use std::{collections::BTreeMap, path::PathBuf};

use async_trait::async_trait;

use crate::driver::{DialTarget, LinkConn, LinkDriver, LinkError};

/// Driver protocol version (`hello.proto`).
pub const DRIVER_PROTO: u32 = 1;
/// Max line.
pub const MAX_LINE: usize = 2 << 20;
/// Max conns per driver.
pub const MAX_CONNS: usize = 64;
/// `ready` deadline after `hello`.
pub const READY_MS: u64 = 5_000;

/// How to start a driver.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DriverSpec {
    pub name: String,
    pub exec: Vec<String>,
    /// Working directory (the bundle dir).
    pub dir: PathBuf,
    pub env: BTreeMap<String, String>,
    /// 64 hex of `exec[0]`'s resolved file, checked before every start (`driver_sha`).
    pub sha256: String,
}

/// A running driver program.
pub struct StdioDriver {
    // stub: f15
    spec: DriverSpec,
}

impl StdioDriver {
    pub async fn spawn(spec: DriverSpec) -> Result<StdioDriver, LinkError> {
        // stub: f15
        let _ = spec;
        Err(LinkError::not_implemented("f15"))
    }

    pub fn spec(&self) -> &DriverSpec { &self.spec }
}

#[async_trait]
impl LinkDriver for StdioDriver {
    fn name(&self) -> &str { &self.spec.name }

    async fn dial(&self, t: &DialTarget) -> Result<LinkConn, LinkError> {
        // stub: f15
        let _ = t;
        Err(LinkError::not_implemented("f15"))
    }
}
