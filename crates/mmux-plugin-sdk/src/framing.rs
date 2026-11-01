//! LSP-style framing: `Content-Length: N\r\n` headers, a blank line, then N bytes of
//! UTF-8 JSON. Other headers (e.g. `Content-Type`) are accepted and ignored.

use std::io::{self, BufRead, Write};

/// Largest accepted body (64 MiB). Anything bigger is a protocol error.
pub const MAX_BODY: usize = 64 * 1024 * 1024;
/// Largest accepted header line.
const MAX_HEADER_LINE: usize = 8 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FramingError {
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error("missing Content-Length header")]
    MissingLength,
    #[error("bad header: {0}")]
    BadHeader(String),
    #[error("body too large: {0} bytes")]
    TooLarge(usize),
    #[error("stream ended mid-message")]
    Truncated,
}

/// Encode one message body into a framed byte vector.
pub fn encode(body: &[u8]) -> Vec<u8> {
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

/// Parse one header line (without the trailing CRLF). Returns `Some(len)` for a
/// Content-Length header, `None` for any other well-formed header.
fn parse_header(line: &str) -> Result<Option<usize>, FramingError> {
    let (k, v) = line.split_once(':').ok_or_else(|| FramingError::BadHeader(line.to_owned()))?;
    if k.trim().eq_ignore_ascii_case("content-length") {
        let n: usize = v.trim().parse().map_err(|_| FramingError::BadHeader(line.to_owned()))?;
        if n > MAX_BODY {
            return Err(FramingError::TooLarge(n));
        }
        Ok(Some(n))
    } else {
        Ok(None)
    }
}

fn trim_eol(buf: &[u8]) -> Result<String, FramingError> {
    let s = std::str::from_utf8(buf).map_err(|_| FramingError::BadHeader("non-utf8 header".into()))?;
    Ok(s.trim_end_matches(['\r', '\n']).to_owned())
}

/// Blocking read of one message body. `Ok(None)` on clean EOF between messages.
pub fn read_message<R: BufRead>(r: &mut R) -> Result<Option<Vec<u8>>, FramingError> {
    let mut len = None;
    let mut first = true;
    loop {
        let mut line = Vec::new();
        let n = io::Read::take(&mut *r, MAX_HEADER_LINE as u64).read_until(b'\n', &mut line)?;
        if n == 0 {
            return if first { Ok(None) } else { Err(FramingError::Truncated) };
        }
        first = false;
        if !line.ends_with(b"\n") {
            return Err(FramingError::BadHeader("header line too long or unterminated".into()));
        }
        let line = trim_eol(&line)?;
        if line.is_empty() {
            break;
        }
        if let Some(n) = parse_header(&line)? {
            len = Some(n);
        }
    }
    let len = len.ok_or(FramingError::MissingLength)?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => FramingError::Truncated,
        _ => FramingError::Io(e),
    })?;
    Ok(Some(body))
}

/// Blocking write of one framed message (flushes).
pub fn write_message<W: Write>(w: &mut W, body: &[u8]) -> io::Result<()> {
    w.write_all(&encode(body))?;
    w.flush()
}

#[cfg(feature = "tokio")]
pub mod nonblocking {
    //! Async (tokio) versions of [`super::read_message`] / [`super::write_message`].
    use super::*;
    use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

    pub async fn read_message<R: AsyncBufRead + Unpin>(r: &mut R) -> Result<Option<Vec<u8>>, FramingError> {
        let mut len = None;
        let mut first = true;
        loop {
            let mut line = Vec::new();
            let n = (&mut *r).take(MAX_HEADER_LINE as u64).read_until(b'\n', &mut line).await?;
            if n == 0 {
                return if first { Ok(None) } else { Err(FramingError::Truncated) };
            }
            first = false;
            if !line.ends_with(b"\n") {
                return Err(FramingError::BadHeader("header line too long or unterminated".into()));
            }
            let line = trim_eol(&line)?;
            if line.is_empty() {
                break;
            }
            if let Some(n) = parse_header(&line)? {
                len = Some(n);
            }
        }
        let len = len.ok_or(FramingError::MissingLength)?;
        let mut body = vec![0u8; len];
        r.read_exact(&mut body).await.map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => FramingError::Truncated,
            _ => FramingError::Io(e),
        })?;
        Ok(Some(body))
    }

    pub async fn write_message<W: AsyncWrite + Unpin>(w: &mut W, body: &[u8]) -> io::Result<()> {
        w.write_all(&encode(body)).await?;
        w.flush().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn roundtrip_many() {
        let mut buf = Vec::new();
        for b in [&b"{}"[..], b"{\"a\":1}", b"", "{\"u\":\"\u{e9}\u{1f600}\"}".as_bytes()] {
            write_message(&mut buf, b).unwrap();
        }
        let mut r = Cursor::new(buf);
        assert_eq!(read_message(&mut r).unwrap().unwrap(), b"{}");
        assert_eq!(read_message(&mut r).unwrap().unwrap(), b"{\"a\":1}");
        assert_eq!(read_message(&mut r).unwrap().unwrap(), b"");
        assert_eq!(read_message(&mut r).unwrap().unwrap(), "{\"u\":\"\u{e9}\u{1f600}\"}".as_bytes());
        assert!(read_message(&mut r).unwrap().is_none());
    }

    #[test]
    fn length_is_bytes_not_chars() {
        let body = "\"\u{1f600}\"".as_bytes();
        assert!(String::from_utf8(encode(body)).unwrap().starts_with("Content-Length: 6\r\n\r\n"));
    }

    #[test]
    fn extra_headers_and_case() {
        let raw = b"content-type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-LENGTH:  2\r\n\r\n{}";
        assert_eq!(read_message(&mut Cursor::new(&raw[..])).unwrap().unwrap(), b"{}");
    }

    #[test]
    fn missing_length() {
        let raw = b"Content-Type: x\r\n\r\n{}";
        assert!(matches!(read_message(&mut Cursor::new(&raw[..])), Err(FramingError::MissingLength)));
    }

    #[test]
    fn bad_and_oversize_headers() {
        assert!(matches!(read_message(&mut Cursor::new(&b"garbage\r\n\r\n"[..])), Err(FramingError::BadHeader(_))));
        assert!(matches!(
            read_message(&mut Cursor::new(&b"Content-Length: x\r\n\r\n"[..])),
            Err(FramingError::BadHeader(_))
        ));
        let big = format!("Content-Length: {}\r\n\r\n", MAX_BODY + 1);
        assert!(matches!(read_message(&mut Cursor::new(big.as_bytes())), Err(FramingError::TooLarge(_))));
    }

    #[test]
    fn truncated_body_and_header() {
        assert!(matches!(
            read_message(&mut Cursor::new(&b"Content-Length: 10\r\n\r\n{}"[..])),
            Err(FramingError::Truncated)
        ));
        assert!(matches!(read_message(&mut Cursor::new(&b"Content-Length: 2\r\n"[..])), Err(FramingError::Truncated)));
    }

    /// A reader that hands out one byte at a time (worst-case pipe chunking).
    struct Trickle(Cursor<Vec<u8>>);
    impl io::Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(1);
            self.0.read(&mut buf[..n])
        }
    }

    #[test]
    fn byte_at_a_time() {
        let mut buf = Vec::new();
        write_message(&mut buf, b"{\"x\":[1,2,3]}").unwrap();
        write_message(&mut buf, b"{}").unwrap();
        let mut r = io::BufReader::with_capacity(1, Trickle(Cursor::new(buf)));
        assert_eq!(read_message(&mut r).unwrap().unwrap(), b"{\"x\":[1,2,3]}");
        assert_eq!(read_message(&mut r).unwrap().unwrap(), b"{}");
        assert!(read_message(&mut r).unwrap().is_none());
    }

    #[cfg(feature = "tokio")]
    #[tokio::test]
    async fn async_roundtrip_over_duplex() {
        let (a, b) = tokio::io::duplex(7);
        let writer = tokio::spawn(async move {
            let mut a = a;
            for i in 0..50 {
                nonblocking::write_message(&mut a, format!("{{\"i\":{i}}}").as_bytes()).await.unwrap();
            }
        });
        let mut r = tokio::io::BufReader::new(b);
        for i in 0..50 {
            let m = nonblocking::read_message(&mut r).await.unwrap().unwrap();
            assert_eq!(m, format!("{{\"i\":{i}}}").as_bytes());
        }
        writer.await.unwrap();
        assert!(nonblocking::read_message(&mut r).await.unwrap().is_none());
    }
}
