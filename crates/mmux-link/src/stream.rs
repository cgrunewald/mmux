//! The byte stream a session yields (CONTRACTS §5.2.5; bead f13):
//! `AsyncRead + AsyncWrite + Unpin + Send`, so `mmuxd::server::handle_conn`
//! and `mmux_core` clients run on it unchanged. `poll_shutdown` sends `close`.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// One resumable byte stream over a link session.
#[derive(Debug)]
pub struct SessionStream {
    // stub: f13
    _private: (),
}

impl SessionStream {
    /// The session id this stream belongs to.
    pub fn session(&self) -> &str {
        // stub: f13
        ""
    }
}

fn stub() -> io::Error { io::Error::other("link session stream not implemented (f13)") }

impl AsyncRead for SessionStream {
    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        // stub: f13
        Poll::Ready(Err(stub()))
    }
}

impl AsyncWrite for SessionStream {
    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buf: &[u8]) -> Poll<io::Result<usize>> {
        // stub: f13
        Poll::Ready(Err(stub()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // stub: f13
        Poll::Ready(Err(stub()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // stub: f13
        Poll::Ready(Ok(()))
    }
}
