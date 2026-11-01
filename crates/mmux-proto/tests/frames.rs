//! P1: frame layer + codec.

use bytes::{BufMut, BytesMut};
use mmux_proto::{
    envelope::{Envelope, Request},
    frame::{Frame, FrameCodec, FrameError, FrameKind, MAX_FRAME_LEN, MAX_PAYLOAD_LEN},
    handshake::Hello,
    ids::ClientId,
    methods::m,
    stream::{CloseReason, FetchMsg},
    ChannelAllocator, ChannelId, ErrorCode,
};
use proptest::prelude::*;
use tokio_util::codec::{Decoder, Encoder};

fn arb_frame() -> impl Strategy<Value = Frame> {
    (0usize..7, 1u32..=u32::MAX, any::<u64>(), proptest::collection::vec(any::<u8>(), 0..2048)).prop_map(
        |(k, ch, n, bytes)| {
            let kind = FrameKind::ALL[k];
            let ch = ChannelId(ch);
            match kind {
                FrameKind::Ctrl => Frame::new(kind, ChannelId::CTRL, bytes),
                FrameKind::Data => Frame::data(ch, n, &bytes),
                FrameKind::Credit => Frame::credit(ch, n as u32),
                _ => Frame::new(kind, ch, bytes),
            }
        },
    )
}

fn encode_all(frames: &[Frame]) -> Vec<u8> {
    let mut buf = BytesMut::new();
    for f in frames {
        FrameCodec.encode(f, &mut buf).unwrap();
    }
    buf.to_vec()
}

/// Feed `wire` to the decoder in chunks cut at `cuts`, collecting frames.
fn decode_chunked(wire: &[u8], cuts: &[usize]) -> Vec<Frame> {
    let mut points: Vec<usize> = cuts.iter().map(|c| c % (wire.len() + 1)).collect();
    points.push(0);
    points.push(wire.len());
    points.sort_unstable();
    points.dedup();
    let mut codec = FrameCodec;
    let mut buf = BytesMut::new();
    let mut out = Vec::new();
    for w in points.windows(2) {
        buf.extend_from_slice(&wire[w[0]..w[1]]);
        while let Some(f) = codec.decode(&mut buf).unwrap() {
            out.push(f);
        }
    }
    assert!(codec.decode_eof(&mut buf).unwrap().is_none());
    assert!(buf.is_empty());
    out
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn prop_frames_roundtrip_split_reads(
        frames in proptest::collection::vec(arb_frame(), 1..16),
        cuts in proptest::collection::vec(any::<usize>(), 0..32),
    ) {
        let wire = encode_all(&frames);
        let got = decode_chunked(&wire, &cuts);
        prop_assert_eq!(got, frames);
    }

    #[test]
    fn prop_frames_roundtrip_byte_at_a_time(frame in arb_frame()) {
        let wire = encode_all(std::slice::from_ref(&frame));
        let cuts: Vec<usize> = (0..wire.len()).collect();
        prop_assert_eq!(decode_chunked(&wire, &cuts), vec![frame]);
    }

    #[test]
    fn prop_data_accessor(ch in 1u32.., seq in any::<u64>(), bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        let f = Frame::data(ChannelId(ch), seq, &bytes);
        let (s, b) = f.as_data().unwrap();
        prop_assert_eq!(s, seq);
        prop_assert_eq!(&b[..], &bytes[..]);
    }

    #[test]
    fn prop_decoder_never_panics(junk in proptest::collection::vec(any::<u8>(), 0..4096)) {
        let mut buf = BytesMut::from(&junk[..]);
        let mut codec = FrameCodec;
        // Errors are fine, panics are not.
        while let Ok(Some(_)) = codec.decode(&mut buf) {}
    }
}

#[test]
fn credit_accessor() {
    assert_eq!(Frame::credit(ChannelId(3), 512 * 1024).as_credit(), Some(512 * 1024));
}

#[test]
fn oversize_frame_rejected_on_decode_from_header_alone() {
    let mut buf = BytesMut::new();
    buf.put_u32((MAX_FRAME_LEN + 1) as u32);
    let err = FrameCodec.decode(&mut buf).unwrap_err();
    assert!(matches!(err, FrameError::Oversize { len } if len == MAX_FRAME_LEN + 1), "{err}");
    let mut buf = BytesMut::new();
    buf.put_u32(u32::MAX);
    assert!(matches!(FrameCodec.decode(&mut buf), Err(FrameError::Oversize { .. })));
}

#[test]
fn oversize_frame_rejected_on_encode() {
    let f = Frame::input(ChannelId(1), vec![0u8; MAX_PAYLOAD_LEN + 1]);
    let mut buf = BytesMut::new();
    assert!(matches!(FrameCodec.encode(f, &mut buf), Err(FrameError::Oversize { .. })));
    assert!(buf.is_empty());
}

#[test]
fn max_size_frame_accepted() {
    let f = Frame::input(ChannelId(1), vec![7u8; MAX_PAYLOAD_LEN]);
    let wire = encode_all(std::slice::from_ref(&f));
    assert_eq!(wire.len(), 4 + MAX_FRAME_LEN);
    assert_eq!(decode_chunked(&wire, &[1, 9, 1000, 500_000]), vec![f]);
}

#[test]
fn malformed_frames_rejected() {
    let dec = |b: &[u8]| FrameCodec.decode(&mut BytesMut::from(b));
    // len < 5
    assert!(matches!(dec(&[0, 0, 0, 4, 1, 0, 0, 0]), Err(FrameError::Undersize { len: 4 })));
    // unknown kind: skipped (F23), not an error
    assert!(matches!(dec(&[0, 0, 0, 5, 9, 0, 0, 0, 1]), Ok(None)));
    // CTRL off channel 0
    assert!(matches!(dec(&[0, 0, 0, 5, 1, 0, 0, 0, 1]), Err(FrameError::BadChannel { .. })));
    // DATA on channel 0
    assert!(matches!(dec(&[0, 0, 0, 13, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), Err(FrameError::BadChannel { .. })));
    // DATA without seq
    assert!(matches!(dec(&[0, 0, 0, 6, 2, 0, 0, 0, 1, 0]), Err(FrameError::BadPayload { .. })));
    // CREDIT wrong size
    assert!(matches!(dec(&[0, 0, 0, 6, 4, 0, 0, 0, 1, 0]), Err(FrameError::BadPayload { .. })));
}

#[test]
fn close_and_fetch_payloads_roundtrip() {
    let r = CloseReason { code: Some(ErrorCode::Incompatible), message: "proto 2".into() };
    let f = Frame::close(ChannelId(4), &r).unwrap();
    assert_eq!(f.close_reason().unwrap(), r);
    assert_eq!(Frame::new(FrameKind::Close, ChannelId(4), vec![]).close_reason().unwrap(), CloseReason::default());

    for msg in [
        FetchMsg::Request { req: 1, path: "css/site.css".into() },
        FetchMsg::Response { req: 1, status: 200, mime: Some("text/css".into()), body: b"a{}".to_vec(), more: false },
    ] {
        let f = Frame::fetch(ChannelId(5), &msg).unwrap();
        let wire = encode_all(std::slice::from_ref(&f));
        let back = decode_chunked(&wire, &[3]);
        assert_eq!(back[0].fetch_msg().unwrap(), msg);
    }
    let pf = Frame::portfwd(ChannelId(6), &b"GET / HTTP/1.1\r\n"[..]);
    assert_eq!(decode_chunked(&encode_all(std::slice::from_ref(&pf)), &[]), vec![pf]);
}

#[test]
fn channel_allocator_skips_ctrl_and_never_reuses() {
    let mut a = ChannelAllocator::new();
    let ids: Vec<_> = (0..5).map(|_| a.allocate().unwrap()).collect();
    assert_eq!(ids, (1..=5).map(ChannelId).collect::<Vec<_>>());
    assert!(ids.iter().all(|c| !c.is_ctrl()));
}

fn golden_hello_frame() -> Frame {
    let hello = Hello::new("mmux-app", ClientId::from_u128(0x0192_3456_789a_bcde_f012_3456_789a_bcde), &["git", "resume"]);
    let req = Request::typed::<m::Hello>(1, &hello).unwrap();
    Frame::ctrl(&Envelope::Request(req)).unwrap()
}

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

#[test]
fn golden_hello_request_frame() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/hello_request.hex");
    let wire = golden_hello_frame().to_bytes().unwrap();
    if std::env::var_os("MMUX_BLESS").is_some() {
        std::fs::write(path, hex(&wire) + "\n").unwrap();
    }
    let fixture = std::fs::read_to_string(path).expect("fixture missing; run with MMUX_BLESS=1");
    assert_eq!(hex(&wire), fixture.trim(), "Hello request frame bytes changed: wire-format break");

    // and it decodes back to the same typed hello
    let f = decode_chunked(&wire, &[]).remove(0);
    let Envelope::Request(r) = f.envelope().unwrap() else { panic!("not a request") };
    assert_eq!(r.method, "hello");
    let mmux_proto::Call::Hello(h) = r.call().unwrap() else { panic!("not hello") };
    assert_eq!(h.proto, mmux_proto::PROTO_VERSION);
    assert_eq!(h.client_name, "mmux-app");
}

/// F23: an unknown frame kind from a newer peer is skipped; the frames around
/// it decode and the stream stays in sync.
#[test]
fn unknown_kind_is_skipped_not_fatal() {
    use std::sync::atomic::Ordering;
    let a = Frame::credit(ChannelId(3), 7);
    let b = Frame::credit(ChannelId(4), 9);
    let mut wire = BytesMut::new();
    wire.extend_from_slice(&a.to_bytes().unwrap());
    wire.extend_from_slice(&[0, 0, 0, 8, 42, 0, 0, 0, 5, 1, 2, 3]); // kind 42, 3-byte payload
    wire.extend_from_slice(&b.to_bytes().unwrap());
    let before = mmux_proto::frame::UNKNOWN_KINDS_SKIPPED.load(Ordering::Relaxed);
    let mut c = FrameCodec;
    assert_eq!(c.decode(&mut wire).unwrap(), Some(a.clone()));
    assert_eq!(c.decode(&mut wire).unwrap(), Some(b));
    assert_eq!(c.decode(&mut wire).unwrap(), None);
    assert!(mmux_proto::frame::UNKNOWN_KINDS_SKIPPED.load(Ordering::Relaxed) > before);
    // byte-at-a-time too
    let mut wire2 = BytesMut::new();
    wire2.extend_from_slice(&[0, 0, 0, 6, 99, 0, 0, 0, 1, 0]);
    wire2.extend_from_slice(&a.to_bytes().unwrap());
    let all = wire2.to_vec();
    let mut buf = BytesMut::new();
    let mut got = vec![];
    for x in all {
        buf.extend_from_slice(&[x]);
        if let Some(f) = c.decode(&mut buf).unwrap() {
            got.push(f);
        }
    }
    assert_eq!(got, vec![a]);
}
