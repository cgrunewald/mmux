//! Preflight (orchestrator-owned, harness/apps/CONTRACTS.md §11): the WebSocket
//! stack the link layer builds on works here. tokio-tungstenite does framing only;
//! TCP and TLS (tokio-rustls, ring provider, rcgen self-signed cert) are ours.
//!
//! cargo test -p mmux-link --test preflight_ws

use std::sync::Arc;

use futures::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{
    rustls::{
        self,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    },
    TlsAcceptor, TlsConnector,
};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

fn provider() -> Arc<rustls::crypto::CryptoProvider> { Arc::new(rustls::crypto::ring::default_provider()) }

/// Echo every binary message back, then close.
async fn echo<S>(ws: tokio_tungstenite::WebSocketStream<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (mut tx, mut rx) = ws.split();
    while let Some(Ok(m)) = rx.next().await {
        match m {
            Message::Binary(b) => tx.send(Message::Binary(b)).await.unwrap(),
            Message::Close(_) => break,
            _ => {}
        }
    }
}

#[tokio::test]
async fn plain_ws_round_trip_over_loopback() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        echo(tokio_tungstenite::accept_async(s).await.unwrap()).await;
    });
    let tcp = TcpStream::connect(addr).await.unwrap();
    let req = format!("ws://{addr}/bus").into_client_request().unwrap();
    let (mut ws, resp) = tokio_tungstenite::client_async(req, tcp).await.unwrap();
    assert_eq!(resp.status().as_u16(), 101);
    for n in [0usize, 1, 1000, 256 * 1024] {
        let payload: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
        ws.send(Message::Binary(payload.clone().into())).await.unwrap();
        match ws.next().await.unwrap().unwrap() {
            Message::Binary(b) => assert_eq!(b.as_ref(), payload.as_slice(), "{n} bytes"),
            m => panic!("unexpected {m:?}"),
        }
    }
    ws.close(None).await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn wss_round_trip_with_self_signed_cert_and_ring() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let der: CertificateDer<'static> = cert.cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()));

    let server_cfg = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![der.clone()], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let tls = acceptor.accept(s).await.unwrap();
        echo(tokio_tungstenite::accept_async(tls).await.unwrap()).await;
    });

    let mut roots = rustls::RootCertStore::empty();
    roots.add(der).unwrap();
    let client_cfg = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = TcpStream::connect(addr).await.unwrap();
    let tls = TlsConnector::from(Arc::new(client_cfg)).connect(ServerName::try_from("localhost").unwrap(), tcp).await.unwrap();
    let req = format!("wss://localhost:{}/bus", addr.port()).into_client_request().unwrap();
    let (mut ws, _) = tokio_tungstenite::client_async(req, tls).await.unwrap();
    ws.send(Message::Binary(b"frame-412".to_vec().into())).await.unwrap();
    match ws.next().await.unwrap().unwrap() {
        Message::Binary(b) => assert_eq!(b.as_ref(), b"frame-412"),
        m => panic!("unexpected {m:?}"),
    }
    ws.close(None).await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn wss_rejects_an_unknown_cert() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let der: CertificateDer<'static> = cert.cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()));
    let server_cfg =
        rustls::ServerConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![der], key).unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let _ = acceptor.accept(s).await;
    });
    // Empty root store: the self-signed hub cert must not verify.
    let client_cfg = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    let tcp = TcpStream::connect(addr).await.unwrap();
    let r = TlsConnector::from(Arc::new(client_cfg)).connect(ServerName::try_from("localhost").unwrap(), tcp).await;
    assert!(r.is_err(), "unknown cert accepted");
}

#[test]
fn native_roots_load() {
    let r = rustls_native_certs::load_native_certs();
    eprintln!("native roots: {} certs, {} errors", r.certs.len(), r.errors.len());
    assert!(!r.certs.is_empty(), "no native root certificates: {:?}", r.errors);
}
