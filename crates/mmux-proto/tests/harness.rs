//! Client/server over the in-crate duplex harness.

use mmux_proto::{
    events::{self, t},
    frame::{Frame, FrameKind},
    handshake::{Hello, Welcome},
    harness::pair,
    ids::*,
    methods::{self, m, Call, Empty},
    ChannelAllocator, ErrorCode, RpcError, PROTO_VERSION,
};

#[tokio::test]
async fn handshake_attach_stream_and_events() {
    let (mut client, mut server) = pair();

    let srv = tokio::spawn(async move {
        let mut chans = ChannelAllocator::new();
        // hello
        let req = server.next_request().await.unwrap();
        let Call::Hello(h) = req.call().unwrap() else { panic!("expected hello") };
        h.check_compatible().unwrap();
        let welcome = Welcome {
            proto: PROTO_VERSION,
            daemon_version: "0.1.0".into(),
            host_id: HostId::from_u128(7),
            os: "linux".into(),
            arch: "x86_64".into(),
            caps: vec!["resume".into()],
            ghostty_rev: "rev".into(),
        };
        server.respond::<m::Hello>(req.id, Ok(&welcome)).await.unwrap();

        // pane.attach -> resumed, then DATA, then an event
        let req = server.next_request().await.unwrap();
        let Call::PaneAttach(p) = req.call().unwrap() else { panic!() };
        let ch = chans.allocate().unwrap();
        let res = methods::PaneAttachResult { channel: ch, start: methods::AttachStart::Resumed { seq: p.resume_seq.unwrap() } };
        server.respond::<m::PaneAttach>(req.id, Ok(&res)).await.unwrap();
        server.send(Frame::data(ch, 100, b"hello")).await.unwrap();
        server.emit::<t::PaneTitle>(&events::PaneTitle { pane: p.pane, title: "zsh".into() }).await.unwrap();

        // unknown method -> unknown_method error
        let req = server.next_request().await.unwrap();
        assert!(matches!(req.call().unwrap(), Call::Unknown { .. }));
        server
            .respond::<m::HostInfo>(req.id, Err(RpcError::new(ErrorCode::UnknownMethod, req.method.clone())))
            .await
            .unwrap();

        // client keystrokes arrive on the pane channel
        let f = server.recv().await.unwrap();
        assert_eq!((f.kind, f.channel, &f.payload[..]), (FrameKind::Input, ch, &b"ls\r"[..]));
    });

    let w = client.call::<m::Hello>(&Hello::new("test", ClientId::new(), &["resume"])).await.unwrap().unwrap();
    assert_eq!(w.host_id, HostId::from_u128(7));

    let pane = PaneId::new();
    let a = client
        .call::<m::PaneAttach>(&methods::PaneAttachParams { pane, resume_seq: Some(100) })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.start, methods::AttachStart::Resumed { seq: 100 });

    let f = client.recv().await.unwrap();
    let (seq, bytes) = f.as_data().unwrap();
    assert_eq!((f.channel, seq, &bytes[..]), (a.channel, 100, &b"hello"[..]));

    let e = client.next_event().await.unwrap();
    assert_eq!(e.decode::<t::PaneTitle>().unwrap().title, "zsh");

    // unknown method through the raw Call API
    let call = Call::Unknown { method: "future.method".into(), params: mmux_proto::Value::Nil };
    let req = mmux_proto::Request::from_call(99, &call).unwrap();
    client.send_env(&mmux_proto::Envelope::Request(req)).await.unwrap();
    let f = client.recv().await.unwrap();
    let mmux_proto::Envelope::Response(r) = f.envelope().unwrap() else { panic!() };
    assert_eq!(r.decode::<m::HostInfo>().unwrap().unwrap_err().code, ErrorCode::UnknownMethod);

    client.send(Frame::input(a.channel, &b"ls\r"[..])).await.unwrap();
    srv.await.unwrap();
    let _ = Empty {};
}
