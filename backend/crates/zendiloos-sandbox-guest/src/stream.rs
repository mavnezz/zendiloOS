//! The guest's way to the host: a vsock stream to the relay. tokio has no
//! vsock type, so a socket made with socket2 is read and written through
//! tokio's pipe ends (`from_owned_fd_unchecked`, which take any descriptor
//! that can be waited for); connecting and shutting down go to the socket.
//! The forwarders are generic over the [`Connector`], so the tests connect
//! them to Unix sockets instead.

use std::future::Future;
use std::io;
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::pin::Pin;
use std::task::{Context, Poll};

use socket2::{Domain, SockAddr, SockRef, Socket, Type};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::unix::pipe;
use zendiloos_sandbox_proto::HOST_CID;

/// A connected stream socket of any family.
#[derive(Debug)]
pub struct SocketStream {
    read: pipe::Receiver,
    write: pipe::Sender,
}

impl SocketStream {
    fn from_fd(socket: OwnedFd) -> io::Result<Self> {
        let read = pipe::Receiver::from_owned_fd_unchecked(socket.try_clone()?)?;
        let write = pipe::Sender::from_owned_fd_unchecked(socket)?;
        Ok(Self { read, write })
    }

    /// Connects to `address` without blocking a thread.
    pub async fn connect(domain: Domain, address: &SockAddr) -> io::Result<Self> {
        let socket = Socket::new(domain, Type::STREAM, None)?;
        socket.set_nonblocking(true)?;
        match socket.connect(address) {
            Ok(()) => Self::from_fd(OwnedFd::from(socket)),
            Err(error) if error.raw_os_error() == Some(rustix::io::Errno::INPROGRESS.raw_os_error()) => {
                let socket = OwnedFd::from(socket);
                let waiting = pipe::Sender::from_owned_fd_unchecked(socket.try_clone()?)?;
                waiting.writable().await?;
                if let Some(error) = SockRef::from(&waiting).take_error()? {
                    return Err(error);
                }
                drop(waiting);
                Self::from_fd(socket)
            }
            Err(error) => Err(error),
        }
    }
}

impl AsyncRead for SocketStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.read).poll_read(cx, buf)
    }
}

impl AsyncWrite for SocketStream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.write).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.write).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(SockRef::from(&self.write).shutdown(Shutdown::Write))
    }
}

/// Opens streams to the relay's ports.
pub trait Connector: Send + Sync + 'static {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    fn connect(&self, port: u32) -> impl Future<Output = io::Result<Self::Stream>> + Send;
}

/// The relay on the host, over vsock.
#[derive(Debug, Clone, Copy, Default)]
pub struct Vsock;

impl Connector for Vsock {
    type Stream = SocketStream;

    async fn connect(&self, port: u32) -> io::Result<SocketStream> {
        SocketStream::connect(Domain::VSOCK, &SockAddr::vsock(HOST_CID, port)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn connects_carries_and_half_closes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = SockAddr::from(listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            stream.read_to_end(&mut got).await.unwrap();
            stream.write_all(&got).await.unwrap();
        });
        let mut stream = SocketStream::connect(Domain::IPV4, &address).await.unwrap();
        stream.write_all(b"hello").await.unwrap();
        stream.flush().await.unwrap();
        stream.shutdown().await.unwrap();
        let mut back = Vec::new();
        stream.read_to_end(&mut back).await.unwrap();
        assert_eq!(back, b"hello");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_refused_connection_is_an_error() {
        // A port bound but never listened on: refused. Kept bound, so no
        // other test takes it meanwhile, nor the connection's own source
        // port (a TCP connection to a free loopback port can meet itself).
        let bound = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
        bound.bind(&SockAddr::from(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))).unwrap();
        let address = bound.local_addr().unwrap();
        assert!(SocketStream::connect(Domain::IPV4, &address).await.is_err());
        drop(bound);
        let dir = tempfile::tempdir().unwrap();
        let missing = SockAddr::unix(dir.path().join("none")).unwrap();
        assert!(SocketStream::connect(Domain::UNIX, &missing).await.is_err());
    }

    #[tokio::test]
    async fn unix_sockets_connect_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("socket");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let address = SockAddr::unix(&path).unwrap();
        let connecting = SocketStream::connect(Domain::UNIX, &address);
        let (stream, accepted) = tokio::join!(connecting, listener.accept());
        let (mut stream, (mut server, _)) = (stream.unwrap(), accepted.unwrap());
        server.write_all(b"x").await.unwrap();
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte).await.unwrap();
        assert_eq!(&byte, b"x");
    }

    /// Outside a sandbox there is no host to reach over vsock: an error,
    /// never a hang.
    #[tokio::test]
    async fn vsock_without_a_relay_fails() {
        let result =
            tokio::time::timeout(std::time::Duration::from_secs(10), Vsock.connect(0x5a5a_4321)).await;
        assert!(result.expect("an answer in time").is_err());
    }
}
