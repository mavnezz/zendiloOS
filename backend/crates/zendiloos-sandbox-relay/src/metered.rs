//! A guest's stream as the relay carries it: counted both ways, and its
//! first bytes looked at for the name the connection is for.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::sniff::Sniffer;

#[derive(Debug)]
pub struct Metered<S> {
    inner: S,
    /// Bytes read from the guest.
    pub up: u64,
    /// Bytes written to the guest.
    pub down: u64,
    pub sniffer: Sniffer,
}

impl<S> Metered<S> {
    pub fn new(inner: S) -> Self {
        Self { inner, up: 0, down: 0, sniffer: Sniffer::default() }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Metered<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.inner).poll_read(cx, buf))?;
        let read = &buf.filled()[before..];
        self.up += read.len() as u64;
        if self.sniffer.wants_more() {
            self.sniffer.feed(read);
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Metered<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let written = ready!(Pin::new(&mut self.inner).poll_write(cx, buf))?;
        self.down += written as u64;
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn counts_both_ways_and_sees_the_host() {
        let (guest, relay) = tokio::io::duplex(64);
        let mut metered = Metered::new(relay);
        let mut guest = guest;
        let request = b"GET / HTTP/1.1\r\nHost: example.org\r\n\r\n";
        guest.write_all(request).await.unwrap();
        let mut buffer = [0u8; 64];
        let mut read = 0;
        while read < request.len() {
            read += metered.read(&mut buffer[read..]).await.unwrap();
        }
        metered.write_all(b"HTTP/1.1 200 OK\r\n").await.unwrap();
        metered.flush().await.unwrap();
        metered.shutdown().await.unwrap();
        assert_eq!((metered.up, metered.down), (request.len() as u64, 17));
        assert_eq!(metered.sniffer.name().as_deref(), Some("example.org"));
    }
}
