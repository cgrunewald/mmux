//! `mmux search <words>… [--kind app|skin|plugin] [--limit N] [--json]`: GitHub repos carrying the
//! `mmux-app` / `mmux-skin` / `mmux-plugin` topic.
//!
//! ```text
//!  per kind: GET search/repositories?q=<words> topic:mmux-<kind>&sort=stars ─► per repo GET tags ─► newest v*
//!  through `gh api` (the person's login: higher limits, private repos) when gh runs, else unauthenticated
//!  REST with curl ($MMUX_GITHUB_API overrides https://api.github.com)
//! ```

use std::process::{Command, Stdio};

use anyhow::{bail, Context as _, Result};
use serde_json::{json, Value};

use super::{detect::Kind, git, publish::gh, Opts, OK};

/// One search hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub repo: String,
    pub description: String,
    pub stars: u64,
    pub kind: &'static str,
    pub latest_tag: Option<String>,
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn api_base() -> String { std::env::var("MMUX_GITHUB_API").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "https://api.github.com".into()).trim_end_matches('/').to_owned() }

/// `GET <path>` (path + query, no leading slash) as JSON.
fn get(path: &str, via_gh: bool) -> Result<Value> {
    let out = if via_gh {
        Command::new(gh().unwrap_or_else(|| "gh".into())).args(["api", "-H", "Accept: application/vnd.github+json", path]).stdin(Stdio::null()).output().context("running gh")?
    } else {
        Command::new("curl").args(["-fsSL", "--max-time", "20", "-H", "Accept: application/vnd.github+json", "-H", "User-Agent: mmux-cli", "--", &format!("{}/{path}", api_base())]).stdin(Stdio::null()).output().context("running curl")?
    };
    if !out.status.success() {
        bail!("{}: {}", path.split('?').next().unwrap_or(path), String::from_utf8_lossy(&out.stderr).trim());
    }
    serde_json::from_slice(&out.stdout).context("GitHub's answer is not JSON")
}

/// The hits of one search answer (`kind` = the topic searched).
pub fn parse_hits(v: &Value, kind: &'static str) -> Vec<Hit> {
    v["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|it| {
                    Some(Hit {
                        repo: it["full_name"].as_str()?.to_owned(),
                        description: it["description"].as_str().unwrap_or_default().to_owned(),
                        stars: it["stargazers_count"].as_u64().unwrap_or(0),
                        kind,
                        latest_tag: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The newest `v*` tag of a tags answer.
pub fn newest_of_tags(v: &Value) -> Option<String> { git::newest_tag(v.as_array()?.iter().filter_map(|t| t["name"].as_str())) }

pub fn format_hits(hits: &[Hit]) -> String {
    let w = hits.iter().map(|h| h.repo.chars().count()).max().unwrap_or(0);
    let mut out = String::new();
    for h in hits {
        let tag = h.latest_tag.as_deref().unwrap_or("no tag");
        out.push_str(&format!("{:<w$}  {:<6}  ★{:<5}  {:<9}  {}\n", h.repo, h.kind, h.stars, tag, h.description));
    }
    if let Some(h) = hits.first() {
        out.push_str(&format!("install: mmux install {}\n", h.repo));
    }
    out
}

pub fn run(o: &Opts) -> Result<i32> {
    let words = o.pos.join(" ");
    let kinds: Vec<Kind> = match o.kind {
        Some(k) => vec![k],
        None => vec![Kind::App, Kind::Skin, Kind::Plugin],
    };
    let limit = o.limit.unwrap_or(10).clamp(1, 50);
    let via_gh = gh().is_some();
    let mut hits: Vec<Hit> = Vec::new();
    for k in kinds {
        let q = format!("{words} topic:mmux-{}", k.as_str());
        let v = get(&format!("search/repositories?q={}&sort=stars&order=desc&per_page={limit}", enc(&q)), via_gh)?;
        for h in parse_hits(&v, k.as_str()) {
            if !hits.iter().any(|x| x.repo == h.repo) {
                hits.push(h);
            }
        }
    }
    hits.sort_by(|a, b| b.stars.cmp(&a.stars).then_with(|| a.repo.cmp(&b.repo)));
    hits.truncate(limit as usize);
    for h in &mut hits {
        h.latest_tag = get(&format!("repos/{}/tags?per_page=100", h.repo), via_gh).ok().as_ref().and_then(newest_of_tags);
    }
    if o.json {
        let v: Vec<Value> = hits.iter().map(|h| json!({"repo": h.repo, "description": h.description, "stars": h.stars, "kind": h.kind, "latest_tag": h.latest_tag})).collect();
        println!("{}", Value::Array(v));
    } else if hits.is_empty() {
        println!("no repos with the mmux-{} topic match {words:?}", o.kind.map_or("app / mmux-skin / mmux-plugin", Kind::as_str));
    } else {
        print!("{}", format_hits(&hits));
    }
    Ok(OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hits_tags_and_table() {
        let v = json!({"items": [
            {"full_name": "acme/gh-prs", "description": "PRs in a panel", "stargazers_count": 42},
            {"full_name": "bob/dark", "description": null, "stargazers_count": 3},
            {"description": "no name"}
        ]});
        let mut hits = parse_hits(&v, "app");
        assert_eq!(hits.len(), 2);
        assert_eq!((hits[0].repo.as_str(), hits[0].stars, hits[1].description.as_str()), ("acme/gh-prs", 42, ""));
        hits[0].latest_tag = newest_of_tags(&json!([{"name": "v1.9.0"}, {"name": "v1.10.0"}, {"name": "nightly"}]));
        assert_eq!(hits[0].latest_tag.as_deref(), Some("v1.10.0"));
        let t = format_hits(&hits);
        assert!(t.contains("acme/gh-prs  app     ★42     v1.10.0    PRs in a panel"), "{t}");
        assert!(t.contains("no tag") && t.ends_with("install: mmux install acme/gh-prs\n"), "{t}");
        assert_eq!(enc("dark topic:mmux-skin"), "dark%20topic%3Ammux-skin");
    }
}
