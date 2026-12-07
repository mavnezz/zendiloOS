//! Stream sockets tokio has no type for, vsock above all, on tokio's
//! reactor. A socket made with socket2 is read and written through tokio's
//! pipe ends (`from_owned_fd_unchecked`, which take any descriptor that
//! can be waited for, as zendiloosd holds a terminal's master); shutting
//! down and accepting go to the socket itself.

use std::io;
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::pin::Pin;
use std::task::{Context, Poll};

use socket2::{Domain, SockAddr, SockRef, Socket, Type};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::unix::pipe;

use crate::listener::{Incoming, Listener};

/// `VMADDR_CID_ANY`: listen for every guest.
const ANY_CID: u32 = u32::MAX;

/// A connected stream socket of any family.
#[derive(Debug)]
pub struct SocketStream {
    read: pipe::Receiver,
    write: pipe::Sender,
}

impl SocketStream {
    pub fn new(socket: Socket) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        let socket = OwnedFd::from(socket);
        let read = pipe::Receiver::from_owned_fd_unchecked(socket.try_clone()?)?;
        let write = pipe::Sender::from_owned_fd_unchecked(socket)?;
        Ok(Self { read, write })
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

    /// The end of what is written: the peer reads end of file, and may
    /// still answer.
    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(SockRef::from(&self.write).shutdown(Shutdown::Write))
    }
}

/// A listening vsock socket: every guest may connect, and says who it is
/// by its CID, which the guest cannot forge. A process on the host arrives
/// as CID 1 (or 2).
#[derive(Debug)]
pub struct VsockListener {
    socket: pipe::Receiver,
}

impl VsockListener {
    pub fn bind(port: u32) -> io::Result<Self> {
        let socket = Socket::new(Domain::VSOCK, Type::STREAM, None)?;
        socket.bind(&SockAddr::vsock(ANY_CID, port))?;
        socket.listen(1024)?;
        Self::from_socket(socket)
    }

    fn from_socket(socket: Socket) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        Ok(Self { socket: pipe::Receiver::from_owned_fd_unchecked(OwnedFd::from(socket))? })
    }

    async fn accept_socket(&self) -> io::Result<(Socket, SockAddr)> {
        loop {
            self.socket.readable().await?;
            match self.socket.try_io(|| SockRef::from(&self.socket).accept()) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                result => return result,
            }
        }
    }
}

impl Listener for VsockListener {
    type Stream = SocketStream;

    async fn accept(&mut self) -> io::Result<Option<Incoming<SocketStream>>> {
        let (socket, peer) = self.accept_socket().await?;
        let (cid, _port) = peer
            .as_vsock_address()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "a peer that is no vsock address"))?;
        Ok(Some(Incoming { stream: SocketStream::new(socket)?, cid }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn streams_carry_bytes_and_half_close() {
        let (a, b) = Socket::pair(Domain::UNIX, Type::STREAM, None).unwrap();
        let (mut a, mut b) = (SocketStream::new(a).unwrap(), SocketStream::new(b).unwrap());
        // More than a socket buffer holds, so writing waits for reading.
        let big = vec![7u8; 4 * 1024 * 1024];
        let writer = tokio::spawn(async move {
            a.write_all(&big).await.unwrap();
            a.flush().await.unwrap();
            a.shutdown().await.unwrap();
            a
        });
        let mut got = Vec::new();
        b.read_to_end(&mut got).await.unwrap();
        assert_eq!(got.len(), 4 * 1024 * 1024);
        let mut a = writer.await.unwrap();
        b.write_all(b"back").await.unwrap();
        drop(b);
        let mut back = Vec::new();
        a.read_to_end(&mut back).await.unwrap();
        assert_eq!(back, b"back");
    }

    #[tokio::test]
    async fn a_listener_takes_only_vsock_peers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listener");
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
        socket.bind(&SockAddr::unix(&path).unwrap()).unwrap();
        socket.listen(4).unwrap();
        let mut listener = VsockListener::from_socket(socket).unwrap();
        let client = tokio::net::UnixStream::connect(&path).await.unwrap();
        let error = listener.accept().await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        drop(client);
    }

    /// Over the local vsock loopback, where the kernel has it
    /// (`vsock_loopback`); skipped elsewhere, as in most containers.
    #[tokio::test]
    async fn a_local_vsock_peer_arrives_as_cid_1() {
        let Ok(mut listener) = VsockListener::bind(0x5a5a_1234) else { return };
        let client = Socket::new(Domain::VSOCK, Type::STREAM, None).unwrap();
        let connecting =
            tokio::task::spawn_blocking(move || client.connect(&SockAddr::vsock(1, 0x5a5a_1234)));
        let accepted = tokio::time::timeout(std::time::Duration::from_secs(2), listener.accept()).await;
        if connecting.await.unwrap().is_err() {
            return;
        }
        let incoming = accepted.unwrap().unwrap().unwrap();
        assert_eq!(incoming.cid, 1);
    }
}
