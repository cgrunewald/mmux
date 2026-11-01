//! `mmux://<host>/<path>` for the inspector's WKWebView (§11 Pages). The daemon serves
//! files over a FETCH channel (`resource.open{page}`; one channel per page directory,
//! reused for its assets): see [`crate::services::scheme_fetch`]. Unknown or
//! disconnected host: 502; missing file: 404; escape attempts: 403 (daemon).

use std::sync::Arc;

use crate::core::Inner;
use crate::types::SchemeResponse;

/// Parsed `mmux://host/path`.
pub fn parse(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("mmux://")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if host.is_empty() {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or("");
    Some((host.to_string(), format!("/{path}")))
}

pub fn mime_for(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "txt" | "md" | "log" => "text/plain",
        _ => "application/octet-stream",
    }
}

pub fn fetch(i: &Arc<Inner>, url: &str) -> SchemeResponse {
    let not = |status: i32, msg: &str| SchemeResponse {
        status,
        mime: "text/plain".into(),
        body: msg.as_bytes().to_vec(),
    };
    let Some((host, path)) = parse(url) else {
        return not(400, "bad mmux:// url");
    };
    if let Some(r) = crate::fixture::scheme_body(i, url) {
        return r;
    }
    let connected = {
        let s = i.st.lock().unwrap();
        s.app
            .host_by_name(&host)
            .and_then(|h| s.app.hosts.get(&h))
            .map(|h| h.state == mmux_model::store::ConnState::Connected)
    };
    match connected {
        None | Some(false) => not(502, &format!("host {host} is not connected")),
        Some(true) => crate::services::scheme_fetch(i, &host, &path),
    }
}
