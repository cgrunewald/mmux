//! Bundle push to one node: `bundle.have` → `put` missing chunks (≤ 4 in
//! flight) → `commit` (CONTRACTS §9.7; bead f28).
//!
//! ```text
//!  have{every chunk of the tree} ─► missing ─► 4 workers: read chunk from the cache ─► put{sha, bytes}
//!                                           └► commit{app, version, files, tree} ─► BundleInfo
//! ```
//!
//! Resumable: an interrupted push leaves the chunks it sent on the node, so
//! the next `have` lists only the rest. Nothing is activated here.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{Seek, SeekFrom},
    path::PathBuf,
    sync::Mutex,
};

use mmux_proto::fleet::{BundleCommitParams, BundleHaveParams, BundleHaveResult, BundleInfo, BundlePutParams, CHUNK};
use serde::{de::DeserializeOwned, Serialize};

use crate::api::{CtlError, FleetLink, Result, Staged};

/// Chunk puts in flight per node.
pub const PUTS_IN_FLIGHT: usize = 4;
/// Nodes pushed in parallel.
pub const NODES_IN_FLIGHT: usize = 4;
/// Chunk shas per `bundle.have` call.
pub const HAVE_BATCH: usize = 1024;

/// Typed call over a [`FleetLink`].
pub(crate) async fn call<P: Serialize, R: DeserializeOwned>(link: &dyn FleetLink, node: &str, method: &str, params: &P) -> Result<R> {
    let p = serde_json::to_value(params).map_err(|e| CtlError::Other(format!("{method}: encode: {e}")))?;
    let v = link.call(node, method, p).await?;
    serde_json::from_value(v).map_err(|e| CtlError::Other(format!("{node}: {method} result: {e}")))
}

/// Where each chunk of `staged` lives: sha → (file, offset, len).
fn locations(staged: &Staged) -> BTreeMap<String, (PathBuf, u64, usize)> {
    let mut out = BTreeMap::new();
    for f in &staged.files {
        for (i, sha) in f.chunks.iter().enumerate() {
            let off = (i * CHUNK) as u64;
            let len = (f.size - off).min(CHUNK as u64) as usize;
            out.entry(sha.clone()).or_insert_with(|| (staged.dir.join(&f.path), off, len));
        }
    }
    out
}

fn read_chunk(path: &PathBuf, off: u64, len: usize) -> Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(off))?;
    let mut buf = vec![0u8; len];
    let n = crate::stage::read_full(&mut f, &mut buf)?;
    if n != len {
        return Err(CtlError::Other(format!("{}: changed in the staging cache", path.display())));
    }
    Ok(buf)
}

/// The chunks of `staged` that `node` does not have.
pub async fn missing(link: &dyn FleetLink, node: &str, staged: &Staged) -> Result<Vec<String>> {
    let all: Vec<String> = staged.files.iter().flat_map(|f| f.chunks.iter().cloned()).collect::<BTreeSet<_>>().into_iter().collect();
    let mut missing = Vec::new();
    for batch in all.chunks(HAVE_BATCH) {
        let r: BundleHaveResult = call(link, node, "bundle.have", &BundleHaveParams { chunks: batch.to_vec() }).await?;
        missing.extend(r.missing);
    }
    Ok(missing)
}

/// Push `staged` to `node` and commit it; → the committed bundle and the number of chunks sent.
pub async fn push_bundle(link: &dyn FleetLink, node: &str, staged: &Staged) -> Result<(BundleInfo, u64)> {
    let missing = missing(link, node, staged).await?;
    let sent = missing.len() as u64;
    if !missing.is_empty() {
        let locs = locations(staged);
        let queue = Mutex::new(missing.into_iter().collect::<VecDeque<_>>());
        let failed: Mutex<Option<CtlError>> = Mutex::new(None);
        let worker = || async {
            loop {
                if failed.lock().unwrap().is_some() {
                    return;
                }
                let Some(sha) = queue.lock().unwrap().pop_front() else { return };
                let r = async {
                    let (path, off, len) = locs.get(&sha).cloned().ok_or_else(|| CtlError::Other(format!("chunk {sha:.12} is not in the staged tree")))?;
                    let bytes = read_chunk(&path, off, len)?;
                    call::<_, serde_json::Value>(link, node, "bundle.put", &BundlePutParams { sha, bytes }).await.map(|_| ())
                }
                .await;
                if let Err(e) = r {
                    failed.lock().unwrap().get_or_insert(e);
                    return;
                }
            }
        };
        tokio::join!(worker(), worker(), worker(), worker());
        const _: () = assert!(PUTS_IN_FLIGHT == 4, "one join! arm per put in flight");
        let err = failed.lock().unwrap().take();
        if let Some(e) = err {
            return Err(e);
        }
    }
    let info: BundleInfo = call(link, node, "bundle.commit", &BundleCommitParams { app: staged.manifest.name.clone(), version: staged.manifest.version.clone(), files: staged.files.clone(), tree: staged.tree.clone() }).await?;
    tracing::info!(%node, app = %staged.manifest.name, tree = %&staged.tree[..8.min(staged.tree.len())], sent, "fleetctl: bundle committed");
    Ok((info, sent))
}
