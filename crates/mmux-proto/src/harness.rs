//! In-process test harness: [`framed`] wraps any duplex byte stream in the
//! frame codec; [`Peer`] adds typed request/response/event helpers.
//!
//! ```ignore
//! let (client, server) = mmux_proto::harness::pair();
//! ```

use std::collections::VecDeque;

use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream};
use tokio_util::codec::Framed;

use crate::{
    envelope::{Envelope, Event, Request, Response},
    error::{ProtoError, RpcError},
    events::Topic,
    frame::{Frame, FrameCodec},
    methods::Method,
};

pub type FramedIo<T> = Framed<T, FrameCodec>;

/// Wrap a byte stream in the frame codec.
pub fn framed<T: AsyncRead + AsyncWrite>(io: T) -> FramedIo<T> { Framed::new(io, FrameCodec) }

/// Two framed ends of an in-memory duplex pipe.
pub fn framed_pair(buf: usize) -> (FramedIo<DuplexStream>, FramedIo<DuplexStream>) {
    let (a, b) = tokio::io::duplex(buf);
    (framed(a), framed(b))
}

/// `(client, server)` peers over a 64 KiB duplex.
pub fn pair() -> (Peer<DuplexStream>, Peer<DuplexStream>) {
    let (a, b) = framed_pair(64 * 1024);
    (Peer::new(a), Peer::new(b))
}

/// One end of a connection with request-id bookkeeping. Frames that arrive
/// while waiting for a response are queued in `events` / `frames`.
pub struct Peer<T> {
    pub io: FramedIo<T>,
    next_id: u64,
    pub events: VecDeque<Event>,
    pub frames: VecDeque<Frame>,
    requests: VecDeque<Request>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Peer<T> {
    pub fn new(io: FramedIo<T>) -> Self {
        Self { io, next_id: 1, events: VecDeque::new(), frames: VecDeque::new(), requests: VecDeque::new() }
    }

    pub async fn send(&mut self, frame: Frame) -> Result<(), ProtoError> {
        self.io.send(frame).await?;
        Ok(())
    }

    pub async fn send_env(&mut self, env: &Envelope) -> Result<(), ProtoError> {
        self.send(Frame::ctrl(env)?).await
    }

    pub async fn recv(&mut self) -> Result<Frame, ProtoError> {
        match self.io.next().await {
            Some(f) => Ok(f?),
            None => Err(ProtoError::Closed),
        }
    }

    /// Send a typed request and wait for its response.
    pub async fn call<M: Method>(&mut self, params: &M::Params) -> Result<Result<M::Result, RpcError>, ProtoError> {
        let id = self.next_id;
        self.next_id += 1;
        self.send_env(&Envelope::Request(Request::typed::<M>(id, params)?)).await?;
        loop {
            let f = self.recv().await?;
            if !f.channel.is_ctrl() {
                self.frames.push_back(f);
                continue;
            }
            match f.envelope()? {
                Envelope::Response(r) if r.id == id => return r.decode::<M>(),
                Envelope::Response(r) => return Err(ProtoError::Unexpected(format!("response id {} != {id}", r.id))),
                Envelope::Event(e) => self.events.push_back(e),
                Envelope::Request(r) => self.requests.push_back(r),
            }
        }
    }

    /// Next incoming request (server side).
    pub async fn next_request(&mut self) -> Result<Request, ProtoError> {
        if let Some(r) = self.requests.pop_front() {
            return Ok(r);
        }
        loop {
            let f = self.recv().await?;
            if !f.channel.is_ctrl() {
                self.frames.push_back(f);
                continue;
            }
            match f.envelope()? {
                Envelope::Request(r) => return Ok(r),
                Envelope::Event(e) => self.events.push_back(e),
                Envelope::Response(r) => return Err(ProtoError::Unexpected(format!("stray response {}", r.id))),
            }
        }
    }

    pub async fn respond<M: Method>(&mut self, id: u64, result: Result<&M::Result, RpcError>) -> Result<(), ProtoError> {
        let resp = match result {
            Ok(v) => Response::ok::<M>(id, v)?,
            Err(e) => Response::err(id, e),
        };
        self.send_env(&Envelope::Response(resp)).await
    }

    pub async fn emit<E: Topic>(&mut self, data: &E::Data) -> Result<(), ProtoError> {
        self.send_env(&Envelope::Event(Event::typed::<E>(data)?)).await
    }

    /// Next event (queued first, else read until one arrives).
    pub async fn next_event(&mut self) -> Result<Event, ProtoError> {
        if let Some(e) = self.events.pop_front() {
            return Ok(e);
        }
        loop {
            let f = self.recv().await?;
            if !f.channel.is_ctrl() {
                self.frames.push_back(f);
                continue;
            }
            match f.envelope()? {
                Envelope::Event(e) => return Ok(e),
                Envelope::Request(r) => self.requests.push_back(r),
                Envelope::Response(r) => return Err(ProtoError::Unexpected(format!("stray response {}", r.id))),
            }
        }
    }
}
