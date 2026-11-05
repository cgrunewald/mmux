//! p01: paste wire types (CONTRACTS §10). Every method round-trips through a
//! real CTRL frame and decodes as `Call::Unknown` (old peers never break);
//! chunk bytes travel as msgpack `bin`, not an array of integers.

use mmux_proto::{
    envelope::{Envelope, Event, Request, Response},
    events::{EventData, Topic},
    files::{self, m, t, *},
    frame::Frame,
    handshake::caps,
    ids::PaneId,
    methods::{Call, Empty, Method},
    value::{from_msgpack, to_msgpack, to_value, Value},
};

fn through_frame(env: &Envelope) -> Envelope {
    let f = Frame::ctrl(env).unwrap();
    let wire = f.to_bytes().unwrap();
    use tokio_util::codec::Decoder;
    let back = mmux_proto::FrameCodec.decode(&mut bytes::BytesMut::from(&wire[..])).unwrap().unwrap();
    back.envelope().unwrap()
}

fn rt<M: Method>(params: M::Params, result: M::Result, want: PasteCall)
where
    M::Params: PartialEq,
    M::Result: PartialEq,
{
    let req = Request::typed::<M>(9, &params).unwrap();
    let Envelope::Request(back) = through_frame(&Envelope::Request(req.clone())) else { panic!() };
    assert_eq!(back, req);
    let call = back.call().unwrap();
    assert!(matches!(call, Call::Unknown { .. }), "{} must decode as Unknown for old peers", M::NAME);
    assert_eq!(call.method(), M::NAME);
    assert_eq!(files::decode(&call).unwrap().unwrap(), want);

    let resp = Response::ok::<M>(9, &result).unwrap();
    let Envelope::Response(back) = through_frame(&Envelope::Response(resp)) else { panic!() };
    assert_eq!(back.decode::<M>().unwrap().unwrap(), result, "{} result", M::NAME);
}

fn begin() -> FilePutBeginParams {
    FilePutBeginParams {
        name: "Screenshot 2026-12-04.png".into(),
        size: 300_000,
        sha256: "ab".repeat(32),
        mime: "image/png".into(),
        purpose: Purpose::Paste,
    }
}

/// A full-size chunk with every byte value in it.
fn big_chunk() -> FilePutChunkParams {
    let data: Vec<u8> = (0..CHUNK as usize).map(|i| (i % 251) as u8).collect();
    FilePutChunkParams { upload: "u1".into(), offset: CHUNK as u64, data }
}

#[test]
fn methods_round_trip_as_unknown() {
    let b = begin();
    rt::<m::FilePutBegin>(
        b.clone(),
        FilePutBeginResult { upload: "u1".into(), have: None, chunk: CHUNK },
        PasteCall::File(FileCall::Begin(b)),
    );
    let have = FilePutBeginParams { purpose: Purpose::Clip, ..begin() };
    rt::<m::FilePutBegin>(
        have.clone(),
        FilePutBeginResult { upload: "u2".into(), have: Some("/c/mmux/paste/abababab-shot.png".into()), chunk: CHUNK },
        PasteCall::File(FileCall::Begin(have)),
    );
    let c = big_chunk();
    rt::<m::FilePutChunk>(c.clone(), Empty {}, PasteCall::File(FileCall::Chunk(c)));
    let small = FilePutChunkParams { upload: "u1".into(), offset: 0, data: vec![0, 1, 2, 255] };
    rt::<m::FilePutChunk>(small.clone(), Empty {}, PasteCall::File(FileCall::Chunk(small)));
    let commit = FilePutCommitParams { upload: "u1".into() };
    rt::<m::FilePutCommit>(
        commit.clone(),
        FilePutResult { path: "/home/me/.cache/mmux/paste/abababab-shot.png".into(), size: 300_000, sha256: "ab".repeat(32) },
        PasteCall::File(FileCall::Commit(commit)),
    );
    let abort = FilePutAbortParams { upload: "u1".into() };
    rt::<m::FilePutAbort>(abort.clone(), Empty {}, PasteCall::File(FileCall::Abort(abort)));
    let get = ClipGetParams { pane: PaneId::from_u128(7), mime: Some("image/png".into()), list: false };
    rt::<m::ClipGet>(
        get.clone(),
        ClipGetResult { types: vec!["image/png".into()], path: Some("/tmp/x.png".into()) },
        PasteCall::Clip(ClipCall::Get(get)),
    );
    let list = ClipGetParams { pane: PaneId::from_u128(7), mime: None, list: true };
    rt::<m::ClipGet>(list.clone(), ClipGetResult::default(), PasteCall::Clip(ClipCall::Get(list)));
    let reply = ClipReplyParams { id: 3, ok: false, types: vec![], path: None, error: Some("no image".into()) };
    rt::<m::ClipReply>(reply.clone(), Empty {}, PasteCall::Clip(ClipCall::Reply(reply)));
}

#[test]
fn chunk_data_encodes_as_bin() {
    let c = big_chunk();
    // as a Value (what Request::typed carries): Binary, not an Array
    let v = to_value(&c).unwrap();
    let Value::Map(fields) = &v else { panic!("chunk params must be a map, got {v:?}") };
    let data = fields.iter().find(|(k, _)| k.as_str() == Some("data")).map(|(_, v)| v).expect("data field");
    assert!(matches!(data, Value::Binary(b) if b.len() == CHUNK as usize), "data must be msgpack bin");
    // on the wire: bin32 marker + length, and about the size of the bytes
    let wire = to_msgpack(&c).unwrap();
    let mut marker = vec![0xc6];
    marker.extend_from_slice(&CHUNK.to_be_bytes());
    assert!(wire.windows(marker.len()).any(|w| w == marker), "no bin32 header for the chunk");
    assert!(wire.len() < CHUNK as usize + 64, "chunk encoded as {} bytes (array of ints?)", wire.len());
    // a whole request with one chunk fits one frame
    let req = Request::typed::<m::FilePutChunk>(1, &c).unwrap();
    assert!(Frame::ctrl(&Envelope::Request(req)).unwrap().to_bytes().unwrap().len() < mmux_proto::MAX_FRAME_LEN);
}

#[test]
fn clip_request_round_trips_as_unknown() {
    for ev in [
        ClipRequest { id: 1, pane: PaneId::from_u128(7), mime: Some("image/png".into()), list: false },
        ClipRequest { id: 2, pane: PaneId::from_u128(7), mime: None, list: true },
    ] {
        let e = Event::typed::<t::ClipRequest>(&ev).unwrap();
        let Envelope::Event(back) = through_frame(&Envelope::Event(e.clone())) else { panic!() };
        assert_eq!(back, e);
        assert_eq!(back.topic, "clip.request");
        assert!(matches!(back.data().unwrap(), EventData::Unknown { .. }));
        assert_eq!(back.decode::<t::ClipRequest>().unwrap(), ev);
    }
}

#[test]
fn names_and_limits_are_frozen() {
    assert_eq!(m::FilePutBegin::NAME, "file.put.begin");
    assert_eq!(m::FilePutChunk::NAME, "file.put.chunk");
    assert_eq!(m::FilePutCommit::NAME, "file.put.commit");
    assert_eq!(m::FilePutAbort::NAME, "file.put.abort");
    assert_eq!(m::ClipGet::NAME, "clip.get");
    assert_eq!(m::ClipReply::NAME, "clip.reply");
    assert_eq!(files::METHODS, &["file.put.begin", "file.put.chunk", "file.put.commit", "file.put.abort", "clip.get", "clip.reply"]);
    assert_eq!(t::ClipRequest::NAME, "clip.request");
    assert_eq!(files::TOPICS, &["clip.request"]);
    assert_eq!((caps::FILES, caps::CLIP), ("files", "clip"));
    for name in files::METHODS {
        assert!(!mmux_proto::methods::METHODS.contains(name), "{name} must not be a typed Call");
    }
    assert_eq!(MAX_FILE, 64 << 20);
    assert_eq!(CHUNK, 256 << 10);
    assert_eq!((MAX_IN_FLIGHT, UPLOAD_IDLE_MS, MAX_UPLOADS, CLIP_TIMEOUT_MS), (4, 60_000, 8, 5_000));
}

#[test]
fn unknown_and_bad_params() {
    let other = Call::Unknown { method: "file.put.begn".into(), params: to_value(&Empty {}).unwrap() };
    assert!(files::decode(&other).is_none());
    let bad = Call::Unknown { method: "file.put.chunk".into(), params: Value::from("nope") };
    assert!(files::decode(&bad).unwrap().is_err());
    // agents/labels decoders don't claim paste methods, and the other way round
    let get = Call::Unknown { method: "clip.get".into(), params: to_value(&Empty {}).unwrap() };
    assert!(mmux_proto::agents::decode(&get).is_none());
    assert!(mmux_proto::labels::decode(&get).is_none());
    let list = Call::Unknown { method: "agent.list".into(), params: to_value(&Empty {}).unwrap() };
    assert!(files::decode(&list).is_none());
    // an empty map decodes with defaults (old/new peers)
    let begin: FilePutBeginParams = from_msgpack(&to_msgpack(&Value::Map(vec![])).unwrap()).unwrap();
    assert_eq!((begin.purpose, begin.size), (Purpose::Paste, 0));
}

#[test]
fn missing_and_unknown_fields() {
    let map = Value::Map(vec![
        (Value::from("upload"), Value::from("u9")),
        (Value::from("from_the_future"), Value::from(1)),
    ]);
    let r: FilePutBeginResult = from_msgpack(&to_msgpack(&map).unwrap()).unwrap();
    assert_eq!(r, FilePutBeginResult { upload: "u9".into(), have: None, chunk: 0 });
    for p in [Purpose::Paste, Purpose::Clip] {
        assert_eq!(from_msgpack::<Purpose>(&to_msgpack(&p).unwrap()).unwrap(), p);
    }
    assert_eq!(from_msgpack::<String>(&to_msgpack(&Purpose::Clip).unwrap()).unwrap(), "clip");
}
