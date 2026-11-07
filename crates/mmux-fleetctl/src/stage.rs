//! Stage a source: a local dir or a sha-pinned git URL, copied into the
//! controller cache, manifest loaded, chunks + tree computed (CONTRACTS §0.8,
//! §9.7.2; bead f28).

use mmux_proto::fleet::BundleEntry;

use crate::api::{Controller, CtlError, Result, Staged};

/// Tree sha: sha256 over sorted `path\0mode\0size\0chunk,chunk…\n` (CONTRACTS §9.7.2).
pub fn tree_sha(files: &[BundleEntry]) -> String {
    // stub: f28
    let _ = files;
    String::new()
}

impl Controller {
    /// `./dir` or `git+https://…#<40-hex sha>` / `git+ssh://…#<sha>`.
    pub async fn stage(&self, source: &str) -> Result<Staged> {
        // stub: f28
        let _ = (source, &self.install);
        Err(CtlError::NotImplemented("f28"))
    }
}
