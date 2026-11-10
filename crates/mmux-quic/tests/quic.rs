//! mmux-quic over loopback: framed round trip, pinning both ways, plaintext,
//! ALPN, live pairing, and connection migration (client socket rebind).

use std::{collections::BTreeSet, net::SocketAddr, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use mmux_proto::{
    frame::{Frame, FrameCodec, FrameKind},
    ChannelId,
};
use mmux_quic::{connect, quinn, AuthorizedClients, ClientAuth, ClientOpts, Fingerprint, Identity, Listener, QuicError};
use tokio::sync::mpsc;
use tokio_util::codec::Framed;

/// Cap on a handshake / reply: only a broken endpoint reaches it (a loaded machine can take seconds).
const T: Duration = Duration::from_secs(30);

struct Server {
    addr: SocketAddr,
    /// (peer fingerprint, remote addr) per accepted connection; Err text per refused one.
    accepted: mpsc::UnboundedReceiver<Result<(Fingerprint, SocketAddr, quinn::Connection), String>>,
    id: Identity,
    _l: Arc<Listener>,
}

/// Echo server: every accepted stream is copied back to itself.
fn echo_server(auth: ClientAuth) -> Server {
    let id = Identity::generate("mmuxd").unwrap();
    let l = Arc::new(Listener::bind("127.0.0.1:0".parse().unwrap(), &id, auth).unwrap());
    let addr = l.local_addr().unwrap();
    let (tx, accepted) = mpsc::unbounded_channel();
    let lc = l.clone();
    tokio::spawn(async move {
        while let Some(inc) = lc.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                match Listener::handshake(inc, T).await {
                    Ok(a) => {
                        let _ = tx.send(Ok((a.peer, a.remote, a.stream.connection().clone())));
                        let (mut r, mut w) = tokio::io::split(a.stream);
                        let _ = tokio::io::copy(&mut r, &mut w).await;
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                    }
                }
            });
        }
    });
    Server { addr, accepted, id, _l: l }
}

/// Whether this process has a TCP listener on `port` (lsof; false when lsof is missing).
fn own_tcp_listener(port: u16) -> bool {
    let o = std::process::Command::new("lsof").args(["-nP", "-a", "-p", &std::process::id().to_string(), &format!("-iTCP:{port}"), "-sTCP:LISTEN"]).output();
    o.is_ok_and(|o| !o.stdout.is_empty())
}

fn set(fps: &[Fingerprint]) -> ClientAuth { ClientAuth::Set(fps.iter().copied().collect::<BTreeSet<_>>()) }

async fn roundtrip(io: &mut Framed<mmux_quic::QuicStream, FrameCodec>, n: u32) -> anyhow::Result<()> {
    let f = Frame::new(FrameKind::Input, ChannelId(7), Bytes::from(format!("ping {n}")));
    io.send(f.clone()).await?;
    let back = tokio::time::timeout(T, io.next()).await?.ok_or_else(|| anyhow::anyhow!("eof"))??;
    anyhow::ensure!(back == f, "echo mismatch");
    Ok(())
}

#[tokio::test]
async fn framed_protocol_round_trips_over_one_stream() {
    let client = Identity::generate("c").unwrap();
    let mut s = echo_server(set(&[client.fingerprint()]));
    let st = connect(&s.addr.to_string(), &ClientOpts::new(client.clone(), s.id.fingerprint())).await.unwrap();
    let mut io = Framed::new(st, FrameCodec);
    for n in 0..50 {
        roundtrip(&mut io, n).await.unwrap();
    }
    // a large frame (several QUIC packets)
    let big = Frame::data(ChannelId(3), 42, &[0xabu8; 200_000]);
    io.send(big.clone()).await.unwrap();
    assert_eq!(io.next().await.unwrap().unwrap(), big);
    let (peer, _, _) = s.accepted.recv().await.unwrap().unwrap();
    assert_eq!(peer, client.fingerprint(), "daemon sees the client's pinned fingerprint");
}

#[tokio::test]
async fn wrong_server_fingerprint_is_rejected() {
    let client = Identity::generate("c").unwrap();
    let s = echo_server(set(&[client.fingerprint()]));
    let other = Identity::generate("impostor").unwrap().fingerprint();
    let e = match connect(&s.addr.to_string(), &ClientOpts::new(client, other)).await {
        Err(e) => e,
        Ok(_) => panic!("connected with a wrong pin"),
    };
    match &e {
        QuicError::PinMismatch { pinned, got } => {
            assert_eq!(*pinned, other);
            assert_eq!(*got, s.id.fingerprint());
        }
        other => panic!("want PinMismatch, got {other:?}"),
    }
    assert!(e.is_auth());
    println!("wrong fingerprint -> {e}");
}

/// The client may finish its side of the handshake before the server has
/// checked its certificate; the refusal then arrives on the first read.
async fn expect_refused(addr: SocketAddr, opts: &ClientOpts) -> String {
    match connect(&addr.to_string(), opts).await {
        Err(e) => {
            assert!(e.is_auth(), "{e}");
            e.to_string()
        }
        Ok(st) => {
            let mut io = Framed::new(st, FrameCodec);
            let _ = io.send(Frame::new(FrameKind::Input, ChannelId(1), Bytes::from_static(b"hello?"))).await;
            match tokio::time::timeout(T, io.next()).await.expect("refusal within T") {
                Some(Err(e)) => {
                    assert!(mmux_quic::net::is_auth_message(&e.to_string()), "{e}");
                    e.to_string()
                }
                other => panic!("unpaired client got {other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn unpaired_client_certificate_is_rejected() {
    let paired = Identity::generate("paired").unwrap();
    let mut s = echo_server(set(&[paired.fingerprint()]));
    let stranger = Identity::generate("stranger").unwrap();
    let msg = expect_refused(s.addr, &ClientOpts::new(stranger, s.id.fingerprint())).await;
    println!("unpaired client -> {msg}");
    let refused = tokio::time::timeout(T, s.accepted.recv()).await.unwrap().unwrap();
    assert!(refused.is_err(), "daemon must not accept the stranger: {refused:?}");
    // the paired one still works
    let st = connect(&s.addr.to_string(), &ClientOpts::new(paired, s.id.fingerprint())).await.unwrap();
    roundtrip(&mut Framed::new(st, FrameCodec), 1).await.unwrap();
}

#[tokio::test]
async fn client_without_certificate_is_rejected() {
    let mut s = echo_server(set(&[Identity::generate("x").unwrap().fingerprint()]));
    let v = mmux_quic::verify::PinnedServer::new(s.id.fingerprint());
    let mut tls = rustls::ClientConfig::builder_with_provider(mmux_quic::provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(v)
        .with_no_client_auth();
    tls.alpn_protocols = vec![mmux_quic::ALPN.to_vec()];
    let cfg = quinn::ClientConfig::new(Arc::new(quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap()));
    let ep = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    let r = async {
        let c = ep.connect_with(cfg, s.addr, "mmuxd")?.await?;
        let (mut tx, mut rx) = c.open_bi().await?;
        tx.write_all(b"hello").await?;
        let mut b = [0u8; 5];
        rx.read_exact(&mut b).await?;
        anyhow::Ok(())
    };
    let e = tokio::time::timeout(T, r).await.unwrap().expect_err("no client cert must fail");
    println!("no client cert -> {e}");
    assert!(tokio::time::timeout(T, s.accepted.recv()).await.unwrap().unwrap().is_err());
}

#[tokio::test]
async fn wrong_alpn_is_rejected() {
    let client = Identity::generate("c").unwrap();
    let s = echo_server(set(&[client.fingerprint()]));
    let v = mmux_quic::verify::PinnedServer::new(s.id.fingerprint());
    let mut tls = rustls::ClientConfig::builder_with_provider(mmux_quic::provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(v)
        .with_client_auth_cert(vec![client.cert.clone()], client.key_der())
        .unwrap();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let cfg = quinn::ClientConfig::new(Arc::new(quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap()));
    let ep = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    let e = tokio::time::timeout(T, async { ep.connect_with(cfg, s.addr, "mmuxd").unwrap().await }).await.unwrap().expect_err("ALPN h3 must fail");
    println!("wrong ALPN -> {e}");
}

#[tokio::test]
async fn plaintext_is_rejected() {
    let client = Identity::generate("c").unwrap();
    let mut s = echo_server(set(&[client.fingerprint()]));
    // 1. a plaintext mmux frame (what the ssh bridge would carry) as a raw datagram
    let hello = Frame::new(FrameKind::Ctrl, ChannelId(0), Bytes::from_static(b"\x84\xa1t\x00\xa2id\x01\xa1m\xa5hello\xa1p\x80"));
    let mut buf = bytes::BytesMut::new();
    tokio_util::codec::Encoder::encode(&mut FrameCodec, hello, &mut buf).unwrap();
    let u = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for _ in 0..5 {
        u.send_to(&buf, s.addr).await.unwrap();
        u.send_to(b"GET / HTTP/1.0\r\n\r\n", s.addr).await.unwrap();
    }
    let mut r = [0u8; 2048];
    let got = tokio::time::timeout(Duration::from_millis(800), u.recv_from(&mut r)).await;
    assert!(got.is_err(), "endpoint answered plaintext: {got:?}");
    // 2. nothing listens on TCP at that port. Checked by binding it: a `connect` could reach some other
    //    program's TCP listener that happens to have the same port number (only the UDP port is ours).
    if let Err(e) = std::net::TcpListener::bind(s.addr) {
        assert!(!own_tcp_listener(s.addr.port()), "the endpoint listens on TCP {}: {e}", s.addr);
    }
    // 3. no connection was accepted from any of it; the endpoint still works
    assert!(s.accepted.try_recv().is_err());
    let st = connect(&s.addr.to_string(), &ClientOpts::new(client, s.id.fingerprint())).await.unwrap();
    roundtrip(&mut Framed::new(st, FrameCodec), 9).await.unwrap();
}

#[tokio::test]
async fn pairing_file_is_reread_without_restart() {
    let d = tempfile::tempdir().unwrap();
    let path = AuthorizedClients::path(d.path());
    let mut s = echo_server(ClientAuth::File(path.clone()));
    let client = Identity::generate("c").unwrap();
    let opts = ClientOpts::new(client.clone(), s.id.fingerprint());
    expect_refused(s.addr, &opts).await;
    assert!(s.accepted.recv().await.unwrap().is_err());
    AuthorizedClients::authorize(&path, client.fingerprint(), "test").unwrap();
    let st = connect(&s.addr.to_string(), &opts).await.unwrap();
    roundtrip(&mut Framed::new(st, FrameCodec), 2).await.unwrap();
    AuthorizedClients::revoke(&path, &client.fingerprint()).unwrap();
    expect_refused(s.addr, &opts).await;
}

#[tokio::test]
async fn connection_migrates_to_a_new_client_socket() {
    let client = Identity::generate("c").unwrap();
    let mut s = echo_server(set(&[client.fingerprint()]));
    let st = connect(&s.addr.to_string(), &ClientOpts::new(client, s.id.fingerprint())).await.unwrap();
    let conn = st.connection().clone();
    let ep = st.endpoint().unwrap().clone();
    let before = ep.local_addr().unwrap();
    let mut io = Framed::new(st, FrameCodec);
    for n in 0..10 {
        roundtrip(&mut io, n).await.unwrap();
    }
    let (_, server_saw, server_conn) = s.accepted.recv().await.unwrap().unwrap();
    assert_eq!(server_saw.port(), before.port());
    for hop in 0..3 {
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let new = sock.local_addr().unwrap();
        ep.rebind(sock).unwrap();
        for n in 0..20 {
            roundtrip(&mut io, 100 * (hop + 1) + n).await.unwrap();
        }
        assert_eq!(ep.local_addr().unwrap(), new);
        assert_eq!(server_conn.remote_address().port(), new.port(), "daemon follows the migrated path");
        println!("hop {hop}: client {before} -> {new}, stream continued (rtt {:?})", conn.rtt());
    }
    assert!(conn.close_reason().is_none(), "same QUIC connection throughout");
    assert!(s.accepted.try_recv().is_err(), "no second connection was made");
}
