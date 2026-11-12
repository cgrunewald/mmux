//! I1 + I2 (FETCH part): resource.list / open / close / changed, FETCH
//! serving with safe path resolution.
mod common;
use std::time::Duration;

use common::*;
use mmux_git::{resource::FetchServer, ResourceStream};
use mmux_proto::{
    channel::ChannelId,
    events::EventData,
    methods::*,
    model::{DiffScope, ResourceKind},
    stream::FetchMsg,
    ErrorCode,
};

fn ch() -> ChannelId {
    ChannelId(7)
}

/// Until resource `id`'s file watcher is armed (it arms after `resource.open`
/// replies; FSEvents registration is slow under load).
async fn armed(svc: &mmux_git::GitService, id: mmux_proto::ids::ResourceId) {
    let end = std::time::Instant::now() + Duration::from_secs(300);
    while !svc.resource_watching(id) {
        assert!(std::time::Instant::now() < end, "resource watcher never armed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_finds_files_worktrees_pages_logs_and_ports() {
    let fx = Fixture::new();
    fx.write("docs/report.html", "<html></html>");
    fx.write("logs/server.log", "hello\n");
    fx.write("src/needle_module.rs", "fn main(){}");
    fx.write("ignored/needle_hidden.rs", "");
    let (svc, _rx) = service(false);
    add(&svc, &fx.repo).await;

    let r = svc
        .resource_list(ResourceListParams {
            root: None,
            kind: None,
            query: "needle".into(),
        })
        .await
        .unwrap();
    let uris: Vec<_> = r.resources.iter().map(|e| e.resource.uri.clone()).collect();
    assert!(
        uris.iter().any(|u| u.ends_with("src/needle_module.rs")),
        "{uris:?}"
    );
    assert!(
        !uris.iter().any(|u| u.contains("needle_hidden")),
        "gitignored file listed"
    );
    let f = r
        .resources
        .iter()
        .find(|e| e.resource.uri.ends_with("needle_module.rs"))
        .unwrap();
    assert_eq!(f.resource.kind, ResourceKind::File);
    assert_eq!(f.title, "needle_module.rs");

    let pages = svc
        .resource_list(ResourceListParams {
            root: None,
            kind: Some(ResourceKind::Page),
            query: "".into(),
        })
        .await
        .unwrap();
    assert_eq!(pages.resources.len(), 1);
    assert!(pages.resources[0]
        .resource
        .uri
        .ends_with("docs/report.html"));
    let logs = svc
        .resource_list(ResourceListParams {
            root: None,
            kind: Some(ResourceKind::Log),
            query: "serv".into(),
        })
        .await
        .unwrap();
    assert!(logs
        .resources
        .iter()
        .any(|e| e.resource.uri.ends_with("server.log")));

    let wts = svc
        .resource_list(ResourceListParams {
            root: None,
            kind: Some(ResourceKind::Diff),
            query: "main".into(),
        })
        .await
        .unwrap();
    assert_eq!(wts.resources.len(), 1);
    assert_eq!(
        wts.resources[0].resource.uri,
        svc.worktree_by_path(&fx.repo).unwrap().to_string()
    );

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let urls = svc
        .resource_list(ResourceListParams {
            root: None,
            kind: Some(ResourceKind::Url),
            query: port.to_string(),
        })
        .await
        .unwrap();
    assert!(
        urls.resources
            .iter()
            .any(|e| e.resource.uri == format!("http://127.0.0.1:{port}/")),
        "port {port} not in {urls:?}"
    );
    drop(listener);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_file_inline_and_changed_event() {
    let fx = Fixture::new();
    let (svc, mut rx) = service(false);
    let path = fx.repo.join("a.txt");
    let o = svc
        .resource_open(
            ResourceOpenParams {
                kind: ResourceKind::File,
                uri: path.to_string_lossy().into(),
            },
            ch,
        )
        .await
        .unwrap();
    assert!(o.stream.is_none());
    let ResourceContent::Inline { mime, bytes } = &o.result.content else {
        panic!("{:?}", o.result.content)
    };
    assert_eq!(mime, "text/plain");
    assert_eq!(bytes, lines(1..=10).as_bytes());
    armed(&svc, o.result.id).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    std::fs::write(&path, "new content\n").unwrap();
    let c = wait_event(&mut rx, Duration::from_secs(3), |e| match e {
        EventData::ResourceChanged(r) if r.id == o.result.id => Some(r.content.clone()),
        _ => None,
    })
    .await
    .expect("resource.changed");
    assert!(matches!(c, Some(ResourceContent::Inline { bytes, .. }) if bytes == b"new content\n"));
    assert_eq!(svc.resource_count(), 1);
    svc.resource_close(ResourceRef { id: o.result.id }).unwrap();
    assert_eq!(svc.resource_count(), 0);
    assert_eq!(
        svc.resource_close(ResourceRef { id: o.result.id })
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_log_follows_appends() {
    let fx = Fixture::new();
    let path = fx.repo.join("app.log");
    std::fs::write(&path, "first\n").unwrap();
    let (svc, _rx) = service(false);
    let o = svc
        .resource_open(
            ResourceOpenParams {
                kind: ResourceKind::Log,
                uri: path.to_string_lossy().into(),
            },
            ch,
        )
        .await
        .unwrap();
    assert!(
        matches!(o.result.content, ResourceContent::Stream { kind: StreamKind::Data, channel } if channel == ch())
    );
    let Some(ResourceStream::Data(mut data)) = o.stream else {
        panic!()
    };
    let first = tokio::time::timeout(Duration::from_secs(2), data.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, b"first\n");
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"second\n")
        .unwrap();
    let next = tokio::time::timeout(Duration::from_secs(3), data.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next, b"second\n");
    svc.resource_close(ResourceRef { id: o.result.id }).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_diff_resource_and_refetch_on_change() {
    let fx = Fixture::new();
    let (svc, mut rx) = service(true);
    add(&svc, &fx.repo).await;
    let wt = svc.worktree_by_path(&fx.repo).unwrap();
    // the watcher may still be arming (WATCH_ARM_WAIT; FSEvents under load)
    assert!(svc.wait_watching(wt, Duration::from_secs(300)).await, "watcher never armed");
    fx.write("a.txt", "x\n");
    let o = svc
        .resource_open(
            ResourceOpenParams {
                kind: ResourceKind::Diff,
                uri: format!("{wt}?scope=unstaged"),
            },
            ch,
        )
        .await
        .unwrap();
    let ResourceContent::Diff(d) = &o.result.content else {
        panic!()
    };
    assert_eq!(d.files.len(), 1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    drain(&mut rx);
    fx.write("a.txt", "y\n");
    let c = wait_event(&mut rx, Duration::from_secs(3), |e| match e {
        EventData::ResourceChanged(r) if r.id == o.result.id => Some(r.content.clone()),
        _ => None,
    })
    .await
    .expect("diff resource.changed");
    assert!(c.is_none(), "diff changes ask for a refetch");
    // uri parsing
    let p =
        mmux_git::resource::parse_diff_uri(&format!("{wt}?scope=ref&base=origin%2Fmain")).unwrap();
    assert_eq!(
        (p.scope, p.base.as_deref()),
        (DiffScope::Ref, Some("origin/main"))
    );
    assert!(mmux_git::resource::parse_diff_uri("nope").is_err());
}

#[tokio::test]
async fn open_url_and_unsupported() {
    let (svc, _rx) = service(false);
    let o = svc
        .resource_open(
            ResourceOpenParams {
                kind: ResourceKind::Url,
                uri: ":3000".into(),
            },
            ch,
        )
        .await
        .unwrap();
    assert!(
        matches!(&o.result.content, ResourceContent::Inline { bytes, .. } if bytes == b"http://127.0.0.1:3000/")
    );
    let e = svc
        .resource_open(
            ResourceOpenParams {
                kind: ResourceKind::Pr,
                uri: "1".into(),
            },
            ch,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    let e = svc
        .resource_open(
            ResourceOpenParams {
                kind: ResourceKind::File,
                uri: "relative.txt".into(),
            },
            ch,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    let e = svc
        .resource_open(
            ResourceOpenParams {
                kind: ResourceKind::File,
                uri: "/no/such/file".into(),
            },
            ch,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn large_file_opens_as_stream() {
    let fx = Fixture::new();
    let big = vec![b'x'; 300 * 1024];
    std::fs::write(fx.repo.join("big.txt"), &big).unwrap();
    let (svc, _rx) = service(false);
    let o = svc
        .resource_open(
            ResourceOpenParams {
                kind: ResourceKind::File,
                uri: fx.repo.join("big.txt").to_string_lossy().into(),
            },
            ch,
        )
        .await
        .unwrap();
    let Some(ResourceStream::Data(mut rx)) = o.stream else {
        panic!("expected stream")
    };
    let mut got = Vec::new();
    while got.len() < big.len() {
        got.extend(
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap(),
        );
    }
    assert_eq!(got, big);
}

fn page_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let site = base.join("site");
    std::fs::create_dir_all(site.join("css")).unwrap();
    std::fs::write(site.join("index.html"), "<link href=css/app.css>").unwrap();
    std::fs::write(site.join("css/app.css"), "body{}").unwrap();
    std::fs::write(site.join("my page.html"), "spaces").unwrap();
    std::fs::write(base.join("secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(base.join("secret.txt"), site.join("escape.txt")).unwrap();
    std::os::unix::fs::symlink(base.clone(), site.join("updir")).unwrap();
    std::os::unix::fs::symlink(site.join("css/app.css"), site.join("inside.css")).unwrap();
    (tmp, site)
}

fn one(server: &FetchServer, path: &str) -> (u16, Vec<u8>, Option<String>) {
    let resp = server.handle(&FetchMsg::Request {
        req: 1,
        path: path.into(),
    });
    let mut body = Vec::new();
    let mut status = 0;
    let mut mime = None;
    for r in resp {
        let FetchMsg::Response {
            req,
            status: s,
            mime: m,
            body: b,
            ..
        } = r
        else {
            panic!()
        };
        assert_eq!(req, 1);
        status = s;
        mime = mime.or(m);
        body.extend(b);
    }
    (status, body, mime)
}

#[test]
fn fetch_serves_page_directory() {
    let (_t, site) = page_fixture();
    let s = FetchServer::new(&site).unwrap();
    assert_eq!(
        one(&s, "index.html"),
        (
            200,
            b"<link href=css/app.css>".to_vec(),
            Some("text/html".into())
        )
    );
    assert_eq!(one(&s, "/css/app.css").0, 200);
    assert_eq!(one(&s, "css/app.css?v=1#x").1, b"body{}");
    assert_eq!(one(&s, "my%20page.html").1, b"spaces");
    assert_eq!(
        one(&s, "").1,
        b"<link href=css/app.css>",
        "dir -> index.html"
    );
    assert_eq!(one(&s, "inside.css").0, 200, "symlink inside root is fine");
    assert_eq!(one(&s, "missing.js").0, 404);
}

#[test]
fn fetch_rejects_path_traversal() {
    let (_t, site) = page_fixture();
    let s = FetchServer::new(&site).unwrap();
    for bad in [
        "../secret.txt",
        "css/../../secret.txt",
        "%2e%2e/secret.txt",
        "%2E%2E%2Fsecret.txt",
        "..%2fsecret.txt",
        "escape.txt",
        "updir/secret.txt",
        "a\\..\\..\\secret.txt",
        "x%00.html",
        "%zz",
    ] {
        let (status, body, _) = one(&s, bad);
        assert_eq!(status, 403, "{bad} -> {status}");
        assert!(body.is_empty());
    }
    // Absolute paths are rooted at the page dir, never the filesystem root.
    assert_eq!(one(&s, "/etc/passwd").0, 404);
    assert_eq!(
        one(
            &s,
            &format!("{}", site.parent().unwrap().join("secret.txt").display())
        )
        .0,
        404
    );
}

#[test]
fn fetch_chunks_large_bodies() {
    let (_t, site) = page_fixture();
    let big: Vec<u8> = (0..(600 * 1024)).map(|i| (i % 251) as u8).collect();
    std::fs::write(site.join("big.bin"), &big).unwrap();
    let s = FetchServer::new(&site).unwrap();
    let resp = s.handle(&FetchMsg::Request {
        req: 9,
        path: "big.bin".into(),
    });
    assert_eq!(resp.len(), 3);
    let mut body: Vec<u8> = Vec::new();
    for (i, r) in resp.iter().enumerate() {
        let FetchMsg::Response {
            more, body: b, req, ..
        } = r
        else {
            panic!()
        };
        assert_eq!(*req, 9);
        assert_eq!(*more, i < 2);
        assert!(b.len() <= mmux_git::resource::FETCH_CHUNK);
        // Each response fits in one frame.
        let frame = mmux_proto::Frame::fetch(ChannelId(1), r).unwrap();
        assert!(frame.payload.len() < mmux_proto::MAX_FRAME_LEN);
        body.extend(b);
    }
    assert_eq!(body, big);
}

#[tokio::test]
async fn open_page_returns_fetch_stream() {
    let (_t, site) = page_fixture();
    let (svc, _rx) = service(false);
    let mut allocated = false;
    let o = svc
        .resource_open(
            ResourceOpenParams {
                kind: ResourceKind::Page,
                uri: site.join("index.html").to_string_lossy().into(),
            },
            || {
                allocated = true;
                ch()
            },
        )
        .await
        .unwrap();
    assert!(allocated);
    assert!(matches!(
        o.result.content,
        ResourceContent::Stream {
            kind: StreamKind::Fetch,
            ..
        }
    ));
    let Some(ResourceStream::Fetch(server)) = o.stream else {
        panic!()
    };
    assert_eq!(server.root(), site.as_path());
    assert_eq!(one(&server, "css/app.css").0, 200);
    assert_eq!(one(&server, "../secret.txt").0, 403);
}

/// Review-2 "missing" §11: `pr` resources go through `gh pr view` in the
/// worktree; without `gh` the error says so.
#[tokio::test]
async fn open_pr_via_gh_or_clear_error() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let bin = tempfile::tempdir().unwrap();
    let gh = bin.path().join("gh");
    let log = bin.path().join("args");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$PWD $@\" > '{}'\necho '{{\"number\":42,\"title\":\"Add thing\",\"state\":\"OPEN\"}}'\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (svc, _rx) = mmux_git::GitService::new(mmux_git::Config {
        watch: false,
        gh_program: gh.clone(),
        ..Default::default()
    });
    add(&svc, &fx.repo).await;
    let wt = svc.worktree_by_path(&fx.repo).unwrap();
    let o = svc
        .resource_open(ResourceOpenParams { kind: ResourceKind::Pr, uri: format!("{wt}#42") }, ch)
        .await
        .unwrap();
    match &o.result.content {
        ResourceContent::Inline { mime, bytes } => {
            assert_eq!(mime, "application/json");
            let t = String::from_utf8_lossy(bytes);
            assert!(t.contains("\"number\":42") && t.contains("Add thing"), "{t}");
        }
        other => panic!("{other:?}"),
    }
    let args = std::fs::read_to_string(&log).unwrap();
    let repo = fx.repo.canonicalize().unwrap();
    assert!(args.starts_with(&format!("{} pr view 42 --json ", repo.display())) || args.contains(" pr view 42 --json "), "{args}");

    // No gh on this host: a clear NotFound naming gh.
    let (svc2, _rx2) = mmux_git::GitService::new(mmux_git::Config {
        watch: false,
        gh_program: bin.path().join("no-such-gh"),
        ..Default::default()
    });
    add(&svc2, &fx.repo).await;
    let wt2 = svc2.worktree_by_path(&fx.repo).unwrap();
    let e = svc2
        .resource_open(ResourceOpenParams { kind: ResourceKind::Pr, uri: wt2.to_string() }, ch)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(e.message.contains("GitHub CLI"), "{}", e.message);
    // Bad uri.
    let e = svc
        .resource_open(ResourceOpenParams { kind: ResourceKind::Pr, uri: format!("{wt}#abc") }, ch)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
}

/// R-OPEN live reload: a page resource watches its file and emits
/// `resource.changed{content: None}` (the client reloads over FETCH),
/// including when the file is replaced by rename (generators / editors).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_resource_changed_on_write_and_rename() {
    let fx = Fixture::new();
    let (svc, mut rx) = service(false);
    let path = fx.repo.join("report.html");
    std::fs::write(&path, "<h1>v1</h1>").unwrap();
    let o = svc
        .resource_open(ResourceOpenParams { kind: ResourceKind::Page, uri: path.to_string_lossy().into() }, ch)
        .await
        .unwrap();
    assert!(matches!(o.result.content, ResourceContent::Stream { kind: mmux_proto::methods::StreamKind::Fetch, .. }));
    let id = o.result.id;
    let pick = move |e: &EventData| match e {
        EventData::ResourceChanged(r) if r.id == id => Some(r.content.clone()),
        _ => None,
    };
    armed(&svc, id).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    std::fs::write(&path, "<h1>v2</h1>").unwrap();
    assert_eq!(wait_event(&mut rx, Duration::from_secs(3), pick).await.expect("changed on write"), None, "pages refetch: no inline content");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let tmp = fx.repo.join(".report.html.tmp");
    std::fs::write(&tmp, "<h1>v3</h1>").unwrap();
    std::fs::rename(&tmp, &path).unwrap();
    assert_eq!(wait_event(&mut rx, Duration::from_secs(3), pick).await.expect("changed on rename"), None);
    svc.resource_close(ResourceRef { id: o.result.id }).unwrap();
}

/// A file resource's watcher registers with the OS (FSEvents: fseventsd,
/// 10 s to minutes under build load) and unregisters on close. `resource.open`
/// timed out at 20 s in the mmuxd wire tests while it waited for that, and a
/// close froze the runtime. Neither may block: open replies at once, the edit
/// made while the watcher arms is still reported, close doesn't stall.
#[tokio::test(flavor = "current_thread")]
async fn file_resource_open_and_close_do_not_wait_for_the_os_watcher() {
    let fx = Fixture::new();
    fx.write("notes.txt", "one\n");
    let cfg = mmux_git::Config {
        watch: false,
        watch_arm_delay: Duration::from_secs(3),
        watch_drop_delay: Duration::from_secs(3),
        ..Default::default()
    };
    let (svc, mut rx) = mmux_git::GitService::new(cfg);
    let t0 = std::time::Instant::now();
    let o = svc
        .resource_open(
            ResourceOpenParams { kind: ResourceKind::File, uri: fx.repo.join("notes.txt").to_string_lossy().into() },
            ch,
        )
        .await
        .unwrap();
    assert!(t0.elapsed() < Duration::from_secs(1), "resource.open waited {:?} for the watcher", t0.elapsed());
    fx.write("notes.txt", "two\n");
    let c = wait_event(&mut rx, Duration::from_secs(300), |e| match e {
        EventData::ResourceChanged(r) if r.id == o.result.id => Some(r.content.clone()),
        _ => None,
    })
    .await
    .expect("the edit made while the watcher armed was never reported");
    assert!(matches!(c, Some(ResourceContent::Inline { ref bytes, .. }) if bytes == b"two\n"), "{c:?}");
    svc.resource_close(ResourceRef { id: o.result.id }).unwrap();
    let mut worst = Duration::ZERO;
    for _ in 0..20 {
        let t = std::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(50)).await;
        worst = worst.max(t.elapsed());
    }
    let closed = t0.elapsed();
    assert!(worst < Duration::from_secs(1), "the runtime stalled {worst:?} after resource.close ({closed:?} in)");
}

#[tokio::test]
async fn picker_walks_nonrepo_root_respects_ignores_and_keeps_late_hits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join(".gitignore"), "skip/\n").unwrap();
    std::fs::create_dir(root.join("skip")).unwrap();
    std::fs::write(root.join("skip/needle"), "").unwrap();
    std::fs::write(root.join(".needle"), "").unwrap();
    for n in 0..250 {
        std::fs::write(root.join(format!("x{n}needle")), "").unwrap();
    }
    std::fs::write(root.join("needle"), "").unwrap();
    let (svc, _rx) = service(false);
    let search = |query: &str| svc.resource_list(ResourceListParams {
        root: Some(root.display().to_string()),
        kind: None,
        query: query.into(),
    });
    let list = search("ndle").await.unwrap().resources;
    assert_eq!(list.len(), mmux_git::resource::LIST_MAX);
    assert_eq!(list[0].title, "needle");
    assert!(search("skip").await.unwrap().resources.is_empty());
    assert!(search(".needle").await.unwrap().resources.is_empty());
}
