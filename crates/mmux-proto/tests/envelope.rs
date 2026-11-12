//! P2: CTRL envelope + typed methods/events.

use std::collections::{BTreeMap, BTreeSet};

use mmux_proto::{
    envelope::{Envelope, Event, Request, Response},
    events::{self, t, Topic, TOPICS},
    frame::Frame,
    handshake::{Hello, Welcome},
    ids::*,
    methods::{self, m, Call, Empty, Method, METHODS},
    model::*,
    value::{to_msgpack, Value},
    ChannelId, ErrorCode, RpcError, PROTO_VERSION,
};

fn id<T: Default>() -> T { T::default() }

fn through_frame(env: &Envelope) -> Envelope {
    let f = Frame::ctrl(env).unwrap();
    let wire = f.to_bytes().unwrap();
    use tokio_util::codec::Decoder;
    let back = mmux_proto::FrameCodec.decode(&mut bytes::BytesMut::from(&wire[..])).unwrap().unwrap();
    back.envelope().unwrap()
}

/// Round-trip one method's params (Request -> Call) and result (Response -> M::Result).
fn rt<M: Method>(seen: &mut BTreeSet<&'static str>, params: M::Params, result: M::Result) {
    let req = Request::typed::<M>(7, &params).unwrap();
    let Envelope::Request(back) = through_frame(&Envelope::Request(req.clone())) else { panic!() };
    assert_eq!(back, req);
    assert_eq!(back.method, M::NAME);
    let call = back.call().unwrap();
    assert_eq!(call.method(), M::NAME);
    assert!(!matches!(call, Call::Unknown { .. }), "{} decoded as Unknown", M::NAME);
    // Call -> Request reproduces the same params
    assert_eq!(Request::from_call(7, &call).unwrap(), req);

    let resp = Response::ok::<M>(7, &result).unwrap();
    let Envelope::Response(back) = through_frame(&Envelope::Response(resp)) else { panic!() };
    assert_eq!(back.decode::<M>().unwrap().unwrap(), result, "{} result", M::NAME);
    assert!(seen.insert(M::NAME), "{} tested twice", M::NAME);
}

fn ev<T: Topic>(seen: &mut BTreeSet<&'static str>, data: T::Data) {
    let e = Event::typed::<T>(&data).unwrap();
    let Envelope::Event(back) = through_frame(&Envelope::Event(e.clone())) else { panic!() };
    assert_eq!(back, e);
    assert_eq!(back.decode::<T>().unwrap(), data);
    let typed = back.data().unwrap();
    assert_eq!(typed.topic(), T::NAME);
    assert!(!matches!(typed, events::EventData::Unknown { .. }));
    assert_eq!(Event::from_data(&typed).unwrap(), e);
    assert!(seen.insert(T::NAME), "{} tested twice", T::NAME);
}

fn sample_pane() -> Pane {
    Pane {
        id: PaneId::new(),
        session_id: SessionId::new(),
        kind: PaneKind::Nvim,
        argv: vec!["nvim".into(), "--listen".into(), "/run/mmux/nvim.sock".into()],
        cwd: "/src/mmux".into(),
        env_overrides: BTreeMap::from([("MMUX_PANE".into(), "1".into())]),
        size: Size { cols: 120, rows: 40 },
        title: "nvim".into(),
        osc7_cwd: Some("/src/mmux".into()),
        pid: Some(4242),
        exit_status: Some(ExitStatus { code: Some(0), signal: None }),
        last_activity: 1_700_000_000_000,
        program: Some("nvim".into()),
        state: PaneState::Running,
        private: false,
        last_command: Some("cargo test".into()),
        command_running: true,
        worktree: Some(WorktreeId::new()),
        badges: BTreeMap::from([("pr-status".into(), "#42 ✓".into())]),
    }
}

fn sample_session() -> Session {
    Session {
        id: SessionId::new(),
        name: "feat-x".into(),
        worktree_id: Some(WorktreeId::new()),
        cwd: "/src/mmux.worktrees/feat-x".into(),
        panes: vec![PaneId::new(), PaneId::new()],
        layout_blob: Some(vec![1, 2, 3]),
        created_at: 1_700_000_000_000,
        state: SessionState::Dead,
    }
}

fn sample_worktree() -> Worktree {
    Worktree {
        id: WorktreeId::new(),
        repo_id: RepoId::new(),
        path: "/src/mmux".into(),
        branch: Some("main".into()),
        head_oid: "deadbeef".into(),
        is_main: true,
        dirty: true,
        ahead: 2,
        behind: 1,
    }
}

fn sample_diff() -> FileDiff {
    let lines = vec![
        DiffLine { kind: LineKind::Ctx, old_no: Some(1), new_no: Some(1), text: "fn main() {".into() },
        DiffLine { kind: LineKind::Del, old_no: Some(2), new_no: None, text: "    old();".into() },
        DiffLine { kind: LineKind::Add, old_no: None, new_no: Some(2), text: "    new();".into() },
    ];
    let header = "@@ -1,2 +1,2 @@".to_string();
    FileDiff {
        path: "src/main.rs".into(),
        old_path: None,
        status: ChangeKind::Modified,
        binary: false,
        hunks: vec![Hunk {
            id: HunkId::compute("src/main.rs", &header, &lines),
            header,
            old_start: 1,
            old_lines: 2,
            new_start: 1,
            new_lines: 2,
            lines,
        }],
    }
}

fn sample_summary() -> GitSummary {
    GitSummary {
        branch: Some("feat-x".into()),
        upstream: Some("origin/feat-x".into()),
        ahead: 1,
        behind: 0,
        staged: 1,
        unstaged: 2,
        untracked: 3,
        conflicted: 0,
        files: vec![FileStatus {
            path: "a.rs".into(),
            old_path: None,
            index: Some(ChangeKind::Added),
            worktree: Some(ChangeKind::Modified),
        }],
        truncated: false,
    }
}

fn map(kv: &[(&str, Value)]) -> Value {
    Value::Map(kv.iter().map(|(k, v)| (Value::from(*k), v.clone())).collect())
}

#[test]
fn every_method_roundtrips() {
    let mut s = BTreeSet::new();
    let s = &mut s;
    let wt = sample_worktree;
    let host = HostId::new();

    rt::<m::Hello>(
        s,
        Hello::new("mmux-app", ClientId::new(), &["git"]),
        Welcome {
            proto: PROTO_VERSION,
            daemon_version: "0.1.0".into(),
            host_id: host,
            os: "linux".into(),
            arch: "x86_64".into(),
            caps: vec!["git".into(), "resume".into()],
            ghostty_rev: "abc123".into(),
        },
    );
    rt::<m::HostInfo>(
        s,
        Empty {},
        HostInfo {
            host_id: host,
            name: "forge".into(),
            os: "linux".into(),
            arch: "aarch64".into(),
            daemon_version: "0.1.0".into(),
            ghostty_rev: "abc".into(),
            caps: vec!["nvim".into()],
            started_at: 5,
        },
    );
    rt::<m::HostSubscribe>(s, methods::HostSubscribeParams { topics: vec!["pane.*".into(), "git.changed".into()] }, Empty {});

    let repo = Repo {
        id: RepoId::new(),
        path: "/src/mmux".into(),
        name: "mmux".into(),
        remotes: vec![Remote { name: "origin".into(), url: "git@example.com:mmux".into() }],
    };
    rt::<m::RepoList>(s, Empty {}, methods::RepoListResult { repos: vec![repo.clone()] });
    rt::<m::RepoAdd>(s, methods::RepoAddParams { path: "/src/mmux".into() }, repo.clone());
    rt::<m::RepoRemove>(s, methods::RepoRemoveParams { id: repo.id }, Empty {});
    rt::<m::WorktreeList>(s, methods::WorktreeListParams { repo: repo.id }, methods::WorktreeListResult { worktrees: vec![wt()] });
    rt::<m::WorktreeCreate>(
        s,
        methods::WorktreeCreateParams {
            repo: repo.id,
            branch: "feat-x".into(),
            base: Some("main".into()),
            path: None,
            create_session: true,
        },
        methods::WorktreeCreateResult { worktree: wt(), session: Some(sample_session()) },
    );
    rt::<m::WorktreeRemove>(s, methods::WorktreeRemoveParams { id: WorktreeId::new(), force: true }, Empty {});

    let sid = SessionId::new();
    rt::<m::SessionList>(s, Empty {}, methods::SessionListResult { sessions: vec![sample_session()] });
    rt::<m::ClientList>(s, Empty {}, methods::ClientListResult { clients: vec![mmux_proto::model::Client::default()] });
    rt::<m::SessionCreate>(
        s,
        methods::SessionCreateParams { name: "x".into(), worktree: Some(WorktreeId::new()), cwd: Some("/tmp".into()) },
        sample_session(),
    );
    rt::<m::SessionRename>(s, methods::SessionRenameParams { session: sid, name: "y".into() }, Empty {});
    rt::<m::SessionKill>(s, methods::SessionRef { session: sid }, Empty {});
    rt::<m::SessionRespawn>(s, methods::SessionRef { session: sid }, sample_session());
    rt::<m::LayoutGet>(s, methods::SessionRef { session: sid }, methods::LayoutGetResult { blob: Some(b"{\"split\":1}".to_vec()) });
    rt::<m::LayoutPut>(s, methods::LayoutPutParams { session: sid, blob: vec![0, 255, 7] }, Empty {});

    let pid = PaneId::new();
    rt::<m::PaneSpawn>(
        s,
        methods::PaneSpawnParams {
            session: sid,
            kind: PaneKind::Command,
            argv: Some(vec!["cargo".into(), "test".into()]),
            cwd: None,
            env: Some(BTreeMap::from([("RUST_LOG".into(), "debug".into())])),
            size: Size { cols: 80, rows: 24 },
            private: false,
        },
        methods::PaneSpawnResult { pane: sample_pane(), channel: ChannelId(3) },
    );
    rt::<m::PaneAttach>(
        s,
        methods::PaneAttachParams { pane: pid, resume_seq: None },
        methods::PaneAttachResult {
            channel: ChannelId(4),
            start: methods::AttachStart::Snapshot(methods::Snapshot {
                seq: 1 << 40,
                size: Size { cols: 80, rows: 24 },
                bytes: b"\x1b[2J\x1b[Hhello".to_vec(),
                total_len: Some(2 << 20),
                chunk_id: Some(9),
            }),
        },
    );
    rt::<m::PaneDetach>(s, methods::PaneRef { pane: pid }, Empty {});
    rt::<m::PaneResize>(s, methods::PaneResizeParams { pane: pid, cols: 200, rows: 50 }, Empty {});
    rt::<m::PaneFocus>(s, methods::PaneRef { pane: pid }, Empty {});
    rt::<m::PaneKill>(s, methods::PaneKillParams { pane: pid, signal: Some(15) }, Empty {});
    rt::<m::PaneSnapshot>(
        s,
        methods::PaneRef { pane: pid },
        methods::Snapshot { seq: 99, size: Size { cols: 1, rows: 1 }, bytes: vec![b'x'] , ..Default::default() },
    );
    rt::<m::PaneWrite>(s, methods::PaneWriteParams { pane: pid, bytes: b"ls\r".to_vec() }, Empty {});
    rt::<m::PaneDecorate>(s, methods::PaneDecorateParams { pane: pid, source: "pr-status".into(), badge: Some("PR #14".into()) }, Empty {});
    rt::<m::PaneRerun>(s, methods::PaneRerunParams { pane: pid }, Empty {});
    rt::<m::PaneSetPrivate>(s, methods::PaneSetPrivateParams { pane: pid, private: true }, Empty {});
    rt::<m::SessionSetRestore>(s, methods::SessionSetRestoreParams { session: sid_for_restore(), scrollback: false }, Empty {});
    rt::<m::SessionForget>(s, methods::SessionRef { session: sid_for_restore() }, Empty {});

    let w = WorktreeId::new();
    rt::<m::GitStatus>(s, methods::WorktreeRef { worktree: w }, sample_summary());
    rt::<m::GitDiff>(
        s,
        methods::GitDiffParams {
            worktree: w,
            scope: DiffScope::Ref,
            base: Some("origin/main".into()),
            paths: Some(vec!["src".into()]),
            context: Some(5),
            cursor: Some("p2".into()),
        },
        methods::GitDiffResult { files: vec![sample_diff()], next_cursor: Some("p3".into()) },
    );
    rt::<m::GitLog>(
        s,
        methods::GitLogParams { worktree: w, limit: 50 },
        methods::GitLogResult {
            commits: vec![Commit {
                oid: "abc".into(),
                summary: "init".into(),
                author: "a".into(),
                time: 1,
                parents: vec!["000".into()],
            }],
        },
    );
    let hunk = sample_diff().hunks[0].id.clone();
    rt::<m::GitStage>(s, methods::GitStageParams { worktree: w, paths: vec![], hunks: vec![hunk.clone()] }, Empty {});
    rt::<m::GitUnstage>(s, methods::GitStageParams { worktree: w, paths: vec!["a.rs".into()], hunks: vec![hunk.clone()] }, Empty {});
    rt::<m::GitDiscard>(s, methods::GitStageParams { worktree: w, paths: vec!["b.rs".into()], hunks: vec![hunk] }, Empty {});
    rt::<m::GitCommit>(
        s,
        methods::GitCommitParams { worktree: w, message: "msg".into(), amend: false },
        methods::GitCommitResult { oid: "f00".into() },
    );
    rt::<m::GitCheckout>(s, methods::GitCheckoutParams { worktree: w, target: "dev".into(), create: true }, Empty {});
    rt::<m::GitFetch>(s, methods::GitFetchParams { worktree: w, remote: Some("origin".into()) }, Empty {});

    rt::<m::NvimOpen>(
        s,
        methods::NvimOpenParams { worktree: w, path: "src/lib.rs".into(), line: Some(10), col: None },
        methods::NvimOpenResult { pane: pid, spawned: true },
    );
    rt::<m::NvimExec>(
        s,
        methods::NvimExecParams { pane: pid, cmd: "echo 1".into() },
        methods::NvimExecResult { output: "1".into() },
    );
    rt::<m::NvimList>(
        s,
        Empty {},
        methods::NvimListResult {
            instances: vec![methods::NvimInstance {
                pane: pid,
                session: sid,
                worktree: Some(w),
                socket: "/run/x.sock".into(),
                attached: true,
            }],
        },
    );

    let plugin = PluginInfo {
        name: "pr-status".into(),
        version: "0.1.0".into(),
        enabled: true,
        running: false,
        activation: vec!["worktree:*".into()],
        permissions: vec!["git.read".into(), "net".into()],
        commands: vec![PluginCommandDecl { id: "pr-status.open".into(), title: "Open PR".into() }],
        views: vec![PluginViewDecl {
            id: "pr-status.panel".into(),
            title: "Pull request".into(),
            location: "sidebar.worktree".into(),
            kind: ViewKind::Tree,
        }],
    };
    rt::<m::PluginList>(s, Empty {}, methods::PluginListResult { plugins: vec![plugin.clone()] });
    rt::<m::PluginInstall>(s, methods::PluginInstallParams { source: "/tmp/pr-status".into() }, plugin);
    rt::<m::PluginEnable>(s, methods::PluginRef { plugin: "pr-status".into() }, Empty {});
    rt::<m::PluginDisable>(s, methods::PluginRef { plugin: "pr-status".into() }, Empty {});
    rt::<m::PluginCommand>(
        s,
        methods::PluginCommandParams {
            plugin: "pr-status".into(),
            command: "pr-status.open".into(),
            args: Value::Array(vec![Value::from(1), Value::from("x")]),
            context: Value::from("wt"),
        },
        methods::PluginCommandResult { result: map(&[("url", Value::from("https://example.com/pr/1"))]) },
    );
    rt::<m::PluginView>(
        s,
        methods::PluginViewParams { plugin: "pr-status".into(), view: "pr-status.panel".into(), context: Value::Nil },
        PluginViewContent {
            plugin: "pr-status".into(),
            view: "pr-status.panel".into(),
            kind: ViewKind::Markdown,
            content: Value::from("# PR 1"),
        },
    );

    let res = Resource { host_id: host, kind: ResourceKind::Plugin("pr-status.panel".into()), uri: "pr/1".into() };
    rt::<m::ResourceList>(
        s,
        methods::ResourceListParams { root: None, kind: Some(ResourceKind::Page), query: "design".into() },
        methods::ResourceListResult {
            resources: vec![methods::ResourceEntry { resource: res, title: "PR 1".into(), detail: None }],
        },
    );
    rt::<m::ResourceOpen>(
        s,
        methods::ResourceOpenParams { kind: ResourceKind::Url, uri: "http://127.0.0.1:5173/".into() },
        methods::ResourceOpenResult {
            id: ResourceId::new(),
            content: methods::ResourceContent::Stream { channel: ChannelId(9), kind: methods::StreamKind::Portfwd },
        },
    );
    rt::<m::ResourceClose>(s, methods::ResourceRef { id: ResourceId::new() }, Empty {});
    rt::<m::ResourcePortfwdOpen>(
        s,
        methods::PortFwdOpenParams::resource(ResourceId::new()),
        methods::PortFwdOpenResult { channel: ChannelId(11) },
    );
    rt::<m::PaneOpen>(
        s,
        methods::PaneOpenParams { pane: PaneId::new(), target: "out/report.html".into(), cwd: Some("/home/dev/w".into()), source: "cli".into() },
        methods::PaneOpenResult { pane: PaneId::new(), kind: ResourceKind::Page, uri: "/home/dev/w/out/report.html".into(), source: "cli".into() },
    );

    // bus + relay (docs/relay.html): full per-type coverage lives in tests/relay.rs
    {
        use mmux_proto::relay::*;
        let msg = BusMsg { id: "01J".into(), topic: "deploy.done".into(), from: "atlas".into(), to: Some("forge".into()), data: Value::from(1), ..Default::default() };
        rt::<m::BusPublish>(s, BusPublishParams { topic: "deploy.done".into(), data: Value::from("x"), ..Default::default() }, BusPublishResult { id: "01J".into(), queued: true, reply: None });
        rt::<m::BusDeliver>(s, BusDeliverParams { msg }, BusDeliverResult { handlers: 2, duplicate: false, reply: Some(Value::from(true)) });
        rt::<m::BusReply>(s, BusReplyParams { id: "01J".into(), ok: None, err: Some(RpcError::new(ErrorCode::Timeout, "slow")) }, Empty {});
        rt::<m::BusAck>(s, BusAckParams { ids: vec!["01J".into()] }, Empty {});
        rt::<m::BusListen>(s, BusListenParams { patterns: vec!["deploy.**".into()] }, Empty {});
        rt::<m::RelayAttach>(s, RelayAttachParams { relay: "mac".into(), node: "atlas".into(), ..Default::default() }, RelayAttachResult { queued: 3 });
        rt::<m::RelayListen>(s, RelayListenParams { id: "pg".into(), port: 5432 }, RelayListenResult { port: 5432 });
        rt::<m::RelayUnlisten>(s, RelayUnlistenParams { id: "pg".into() }, Empty {});
        rt::<m::HookList>(s, Empty {}, HookListResult { hooks: vec![HookInfo { name: "notify".into(), on: vec!["deploy.**".into()], ..Default::default() }] });
        rt::<m::HookInstall>(
            s,
            HookInstallParams { name: "notify".into(), kind: BundleKind::Hook, sha256: "ab".into(), files: vec![BundleFile { path: "hook.toml".into(), mode: 0o644, bytes: b"x".to_vec() }] },
            HookInfo { name: "notify".into(), sha256: "ab".into(), ..Default::default() },
        );
        rt::<m::HookRemove>(s, HookRemoveParams { name: "notify".into() }, Empty {});
    }

    let expected: BTreeSet<&str> = METHODS.iter().copied().collect();
    assert_eq!(*s, expected, "every method in METHODS needs a round-trip case");
}

#[test]
fn every_event_roundtrips() {
    let mut s = BTreeSet::new();
    let s = &mut s;
    let pid = PaneId::new();
    ev::<t::SessionChanged>(s, events::SessionChanged { id: SessionId::new(), session: Some(sample_session()) });
    ev::<t::PaneSpawned>(s, events::PaneSpawned { pane: sample_pane() });
    ev::<t::PaneExited>(s, events::PaneExited { pane: pid, status: ExitStatus { code: None, signal: Some(9) } });
    ev::<t::PaneTitle>(s, events::PaneTitle { pane: pid, title: "vim".into() });
    ev::<t::PaneCwd>(s, events::PaneCwd { pane: pid, cwd: "/x".into() });
    ev::<t::PaneBell>(s, events::PaneOnly { pane: pid });
    ev::<t::PaneCommandStarted>(s, events::PaneCommandStarted { pane: pid, command: Some("make".into()) });
    ev::<t::PaneCommandFinished>(s, events::PaneCommandFinished { pane: pid, exit: Some(1), command: None });
    ev::<t::PaneResync>(s, events::PaneResync { pane: pid, seq: 123_456, channel: mmux_proto::ChannelId(7), snapshot: None });
    ev::<t::PaneProgram>(s, events::PaneProgram { pane: pid, program: Some("herdr".into()) });
    ev::<t::PaneFocusRequest>(s, events::PaneOnly { pane: pid });
    ev::<t::SnapshotChunk>(s, events::SnapshotChunk { chunk_id: 9, offset: 524288, bytes: vec![7; 3], last: true });
    ev::<t::HostEventsLagged>(s, events::EventsLagged { dropped: 12 });
    ev::<t::PaneInputDropped>(s, events::InputDropped { pane: pid, channel: mmux_proto::ChannelId(4), bytes: 99 });
    ev::<t::PaneDecorated>(s, methods::PaneDecorateParams { pane: pid, source: "x".into(), badge: None });
    ev::<t::WorktreeChanged>(
        s,
        events::WorktreeChanged { repo: RepoId::new(), id: WorktreeId::new(), worktree: Some(sample_worktree()) },
    );
    ev::<t::GitChanged>(s, events::GitChanged { worktree: WorktreeId::new(), summary: sample_summary() });
    ev::<t::NvimAttached>(s, events::NvimAttached { pane: pid, socket: "/run/n.sock".into() });
    ev::<t::NvimBuffer>(s, events::NvimBuffer { pane: pid, event: "write".into(), buf: 3, path: Some("/w/a.rs".into()), modified: false, filetype: "rust".into() });
    ev::<t::NvimCursor>(s, events::NvimCursor { pane: pid, buf: 3, path: None, line: 12, col: 4 });
    ev::<t::NvimDiagnostics>(
        s,
        events::NvimDiagnostics {
            pane: pid,
            buf: 3,
            path: Some("/w/a.rs".into()),
            counts: events::NvimDiagCounts { error: 1, warn: 0, info: 0, hint: 2 },
            items: vec![events::NvimDiagnostic { line: 1, col: 5, severity: "error".into(), message: "boom".into(), source: Some("rustc".into()) }],
        },
    );
    ev::<t::PluginViewUpdated>(s, events::PluginViewUpdated { plugin: "p".into(), view: "v".into() });
    ev::<t::PluginNotify>(s, events::PluginNotify { plugin: "p".into(), level: NotifyLevel::Warn, text: "hi".into() });
    ev::<t::ResourceChanged>(
        s,
        events::ResourceChanged {
            id: ResourceId::new(),
            content: Some(methods::ResourceContent::Inline { mime: "text/plain".into(), bytes: b"log line\n".to_vec() }),
        },
    );
    ev::<t::PaneOpen>(s, methods::PaneOpenResult { pane: pid, kind: ResourceKind::Url, uri: "http://localhost:5173/".into(), source: "osc".into() });
    {
        use mmux_proto::relay::*;
        let msg = BusMsg { id: "01J".into(), topic: "deploy.done".into(), from: "atlas".into(), data: Value::from("d"), durable: true, ..Default::default() };
        ev::<t::BusOutbound>(s, msg.clone());
        ev::<t::BusInbound>(s, msg);
        ev::<t::RelayAccepted>(s, RelayAccepted { listener: "pg".into(), channel: mmux_proto::ChannelId(5), port: 5432 });
        ev::<t::RelayDetached>(s, RelayDetached { by: "mac".into() });
    }
    let expected: BTreeSet<&str> = TOPICS.iter().copied().collect();
    assert_eq!(*s, expected, "every topic in TOPICS needs a round-trip case");
}

#[test]
fn unknown_method_passthrough() {
    let params = map(&[("x", Value::from(1)), ("nested", Value::Array(vec![Value::Binary(vec![0, 1, 2])]))]);
    let req = Request { id: 42, method: "future.thing".into(), params: params.clone() };
    let Envelope::Request(back) = through_frame(&Envelope::Request(req.clone())) else { panic!() };
    let call = back.call().unwrap();
    assert_eq!(call, Call::Unknown { method: "future.thing".into(), params: params.clone() });
    assert_eq!(Request::from_call(42, &call).unwrap(), req);

    // unknown event topic too
    let e = Event { topic: "future.event".into(), data: params.clone() };
    let Envelope::Event(back) = through_frame(&Envelope::Event(e.clone())) else { panic!() };
    assert!(matches!(back.data().unwrap(), events::EventData::Unknown { topic, data } if topic == "future.event" && data == params));
    assert_eq!(Event::from_data(&back.data().unwrap()).unwrap(), e);
}

#[test]
fn error_response_roundtrip_and_codes() {
    for code in [
        ErrorCode::Incompatible,
        ErrorCode::NotFound,
        ErrorCode::InvalidParams,
        ErrorCode::PermissionDenied,
        ErrorCode::Internal,
        ErrorCode::Busy,
        ErrorCode::UnknownMethod,
        ErrorCode::RelayDown,
        ErrorCode::Timeout,
    ] {
        let err = RpcError { code, message: "nope".into(), data: Some(map(&[("path", Value::from("/x"))])) };
        let resp = Response::err(3, err.clone());
        let Envelope::Response(back) = through_frame(&Envelope::Response(resp)) else { panic!() };
        assert_eq!(back.decode::<m::SessionKill>().unwrap(), Err(err));
    }
    // codes are snake_case strings on the wire
    let v = to_msgpack(&ErrorCode::PermissionDenied).unwrap();
    assert_eq!(&v[1..], b"permission_denied");
    // unknown codes from a newer peer decode as Unknown
    let raw = to_msgpack(&"rate_limited").unwrap();
    assert_eq!(mmux_proto::value::from_msgpack::<ErrorCode>(&raw).unwrap(), ErrorCode::Unknown);
}

#[test]
fn hello_version_check() {
    let mut h = Hello::new("t", ClientId::new(), &[]);
    assert!(h.check_compatible().is_ok());
    h.proto = 2;
    assert_eq!(h.check_compatible().unwrap_err().code, ErrorCode::Incompatible);
}

#[test]
fn invalid_params_detected() {
    // pane.kill requires `pane`
    let req = Request { id: 1, method: "pane.kill".into(), params: map(&[("signal", Value::from(9))]) };
    let err = req.call().unwrap_err();
    assert_eq!(err.to_rpc().code, ErrorCode::InvalidParams);
}

#[test]
fn nil_params_accepted_for_empty_methods() {
    let req = Request { id: 1, method: "session.list".into(), params: Value::Nil };
    assert_eq!(req.call().unwrap(), Call::SessionList(Empty {}));
}

#[test]
fn forward_compatible_fields() {
    // Unknown extra fields are ignored; missing optional fields default.
    let v = map(&[
        ("pane", Value::from(PaneId::from_u128(1).to_string())),
        ("resume_seq", Value::from(5u64)),
        ("from_the_future", Value::from(true)),
    ]);
    let Call::PaneAttach(p) = Call::decode("pane.attach", &v).unwrap() else { panic!() };
    assert_eq!(p.resume_seq, Some(5));
    let v = map(&[("pane", Value::from(PaneId::from_u128(1).to_string()))]);
    let Call::PaneAttach(p) = Call::decode("pane.attach", &v).unwrap() else { panic!() };
    assert_eq!(p.resume_seq, None);
}

#[test]
fn wire_shapes_are_named_and_stringy() {
    // enums as snake_case strings, ids as ULID strings, attach result tagged
    let v = mmux_proto::value::to_value(&methods::PaneAttachResult {
        channel: ChannelId(2),
        start: methods::AttachStart::Resumed { seq: 10 },
    })
    .unwrap();
    let want = map(&[("channel", Value::from(2)), ("start", map(&[("resumed", map(&[("seq", Value::from(10))]))]))]);
    assert_eq!(v, want);
    let v = mmux_proto::value::to_value(&PaneKind::Nvim).unwrap();
    assert_eq!(v, Value::from("nvim"));
    let v = mmux_proto::value::to_value(&ResourceKind::Plugin("pr.panel".into())).unwrap();
    assert_eq!(v, Value::from("plugin:pr.panel"));
    let p: PaneId = id();
    assert_eq!(mmux_proto::value::to_value(&p).unwrap(), Value::from("00000000000000000000000000"));
}

#[test]
fn hunk_ids_are_stable() {
    let a = sample_diff();
    let b = sample_diff();
    assert_eq!(a.hunks[0].id, b.hunks[0].id);
    assert_eq!(a.hunks[0].id.0.len(), 16);
    // pinned value: changing the hash breaks staged-hunk references across versions
    // (independently computed: FNV-1a 64 of "src/main.rs\0@@ -1,2 +1,2 @@\0 fn main() {\n-    old();\n+    new();\n")
    assert_eq!(a.hunks[0].id, HunkId("c6a7c631c66d6158".into()));
    let mut lines = a.hunks[0].lines.clone();
    lines[2].text.push('!');
    assert_ne!(a.hunks[0].id, HunkId::compute("src/main.rs", "@@ -1,2 +1,2 @@", &lines));
    assert_ne!(a.hunks[0].id, HunkId::compute("src/other.rs", "@@ -1,2 +1,2 @@", &a.hunks[0].lines));
}

#[test]
fn portfwd_open_targets() {
    use methods::{PortFwdOpenParams, PortFwdTarget};
    let rid = ResourceId::new();
    // port form round-trips too, and only the set key is on the wire
    let p = PortFwdOpenParams::port(5173);
    let req = Request::typed::<m::ResourcePortfwdOpen>(1, &p).unwrap();
    assert_eq!(req.params, map(&[("port", Value::from(5173))]));
    let Call::ResourcePortfwdOpen(back) = req.call().unwrap() else { panic!() };
    assert_eq!(back.target().unwrap(), PortFwdTarget::Port(5173));
    assert_eq!(PortFwdOpenParams::resource(rid).target().unwrap(), PortFwdTarget::Resource(rid));
    for bad in [PortFwdOpenParams::default(), PortFwdOpenParams { resource: Some(rid), port: Some(1) }] {
        assert_eq!(bad.target().unwrap_err().code, ErrorCode::InvalidParams);
    }
}

#[test]
fn subscribe_topic_patterns() {
    let sub = methods::HostSubscribeParams { topics: vec!["pane.*".into(), "git.changed".into()] };
    assert!(sub.matches("pane.title") && sub.matches("pane.focus_request") && sub.matches("git.changed"));
    assert!(!sub.matches("git.changedx") && !sub.matches("session.changed") && !sub.matches("panex.title"));
    let all = methods::HostSubscribeParams { topics: vec!["*".into()] };
    assert!(TOPICS.iter().all(|t| all.matches(t)));
    assert!(!methods::HostSubscribeParams::default().matches("pane.title"));
}

fn sid_for_restore() -> mmux_proto::ids::SessionId {
    mmux_proto::ids::SessionId::new()
}

/// `git.discard` is a proper `Call::GitDiscard`, wire-identical to the raw
/// `{worktree, paths, hunks}` map older clients send.
#[test]
fn git_discard_typed_roundtrip() {
    use methods::m::GitDiscard;
    let p = methods::GitStageParams {
        worktree: mmux_proto::ids::WorktreeId::new(),
        paths: vec!["a.rs".into()],
        hunks: vec![mmux_proto::model::HunkId("h1".into())],
    };
    let req = Request::typed::<GitDiscard>(9, &p).unwrap();
    assert_eq!(req.method, "git.discard");
    let Envelope::Request(back) = through_frame(&Envelope::Request(req.clone())) else { panic!() };
    assert_eq!(back.call().unwrap(), Call::GitDiscard(p.clone()));
    // the raw value a client builds by hand decodes the same
    let rawv = mmux_proto::value::to_value(&p).unwrap();
    assert_eq!(Call::decode("git.discard", &rawv).unwrap(), Call::GitDiscard(p.clone()));
    assert!(Call::decode("git.discard", &mmux_proto::Value::from(3)).is_err());
    assert!(METHODS.contains(&"git.discard") && !methods::raw::METHODS.contains(&"git.discard"));
    // raw methods stay out of the typed table (they decode as Call::Unknown)
    assert_eq!(methods::raw::METHODS, &["pane.list"]);
    for name in methods::raw::METHODS {
        assert!(!METHODS.contains(name), "{name} must not be a typed Call");
        assert!(matches!(Call::decode(name, &mmux_proto::Value::Map(vec![])).unwrap(), Call::Unknown { .. }));
    }
    let resp = Response::ok::<GitDiscard>(9, &Empty {}).unwrap();
    let Envelope::Response(_) = through_frame(&Envelope::Response(resp)) else { panic!() };
}
