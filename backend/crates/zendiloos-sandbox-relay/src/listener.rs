//! Where the relay's services take their connections from: vsock on the
//! NAS, anything else in tests and wherever vsock is missing (a CI
//! container). The services are generic over the stream.

use std::future::Future;
use std::io;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

/// A connection and the CID it came from.
#[derive(Debug)]
pub struct Incoming<S> {
    pub stream: S,
    pub cid: u32,
}

pub trait Listener: Send + 'static {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    /// The next connection; `None` once no more can come. An error is
    /// passing (no descriptors left, a peer gone before it was taken).
    fn accept(&mut self) -> impl Future<Output = io::Result<Option<Incoming<Self::Stream>>>> + Send;
}

/// Connections handed in through a channel, each with the CID it is to
/// count as: tests and stand-ins for vsock.
#[derive(Debug)]
pub struct ChannelListener<S> {
    receiver: mpsc::Receiver<Incoming<S>>,
}

/// A listener and where to hand it connections; dropping every sender
/// ends it.
pub fn channel<S>() -> (mpsc::Sender<Incoming<S>>, ChannelListener<S>) {
    let (sender, receiver) = mpsc::channel(64);
    (sender, ChannelListener { receiver })
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Listener for ChannelListener<S> {
    type Stream = S;

    async fn accept(&mut self) -> io::Result<Option<Incoming<S>>> {
        Ok(self.receiver.recv().await)
    }
}
