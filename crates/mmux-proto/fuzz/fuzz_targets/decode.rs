//! Feed arbitrary bytes to the frame decoder, then try to decode every CTRL
//! payload as an envelope and typed call/event. Must never panic.
#![no_main]

use bytes::BytesMut;
use libfuzzer_sys::fuzz_target;
use mmux_proto::{frame::FrameKind, Envelope, FrameCodec};
use tokio_util::codec::Decoder;

fuzz_target!(|data: &[u8]| {
    let mut buf = BytesMut::from(data);
    let mut codec = FrameCodec;
    while let Ok(Some(frame)) = codec.decode(&mut buf) {
        match frame.kind {
            FrameKind::Ctrl => {
                if let Ok(env) = frame.envelope() {
                    match env {
                        Envelope::Request(r) => { let _ = r.call(); }
                        Envelope::Event(e) => { let _ = e.data(); }
                        Envelope::Response(_) => {}
                    }
                }
            }
            FrameKind::Close => { let _ = frame.close_reason(); }
            FrameKind::Fetch => { let _ = frame.fetch_msg(); }
            FrameKind::Data => { let _ = frame.as_data(); }
            FrameKind::Credit => { let _ = frame.as_credit(); }
            _ => {}
        }
    }
    // Also treat the whole input as a bare CTRL payload.
    let _ = Envelope::from_msgpack(data);
});
