//! The unprivileged side: how `zendiloosd` reaches the agent.

use std::io;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use tokio::net::UnixStream;

use crate::descriptor::{MessageReader, write_message_with_file};
use crate::framing::FrameError;
use crate::{Envelope, MAX_RESPONSE_BYTES, Request, RequestId, Response};

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("cannot connect to the agent at {}", path.display())]
    Connect {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the agent did not answer within {0:?}; what was asked may still be going on")]
    Timeout(Duration),
    #[error("talking to the agent failed")]
    Frame(#[from] FrameError),
    #[error("talking to the agent failed")]
    Io(#[from] io::Error),
}

/// Where the steps the agent reports on the way go.
pub trait Report: Send + Sync {
    fn step(&self, step: &str, percent: Option<u8>);

    /// A line a program the agent runs wrote ([`Response::Output`]);
    /// dropped unless asked for.
    fn line(&self, line: &str) {
        let _ = line;
    }
}

impl<F: Fn(&str, Option<u8>) + Send + Sync> Report for F {
    fn step(&self, step: &str, percent: Option<u8>) {
        self(step, percent);
    }
}

/// Hears nothing.
struct Silent;

impl Report for Silent {
    fn step(&self, _: &str, _: Option<u8>) {}
}

/// A way to send requests to the agent: the real socket, or a simulation.
#[async_trait]
pub trait AgentTransport: Send + Sync {
    async fn call(&self, request: Request, request_id: Option<RequestId>)
    -> Result<Response, TransportError>;

    /// Like [`AgentTransport::call`], for requests whose answer carries an
    /// open file.
    async fn call_with_file(
        &self,
        request: Request,
        request_id: Option<RequestId>,
    ) -> Result<(Response, Option<OwnedFd>), TransportError> {
        Ok((self.call(request, request_id).await?, None))
    }

    /// Like [`AgentTransport::call`], telling `report` each step the agent
    /// reports on the way ([`Response::Progress`]).
    async fn call_reporting(
        &self,
        request: Request,
        request_id: Option<RequestId>,
        report: &dyn Report,
    ) -> Result<Response, TransportError> {
        let _ = report;
        self.call(request, request_id).await
    }
}

/// The agent's Unix socket.
#[derive(Debug, Clone)]
pub struct UnixTransport {
    socket: PathBuf,
    timeout: Duration,
    /// For requests that may take long ([`Request::is_long`]).
    long: Long,
}

/// How long a request that may take long ([`Request::is_long`]) is waited
/// for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Long {
    /// As long as any other.
    AsOthers,
    For(Duration),
    /// Until it is answered, or the connection ends.
    Unlimited,
}

impl UnixTransport {
    /// Waits `timeout` for an answer. A request still waiting for its turn
    /// when that runs out is dropped by the agent, never carried out later;
    /// one that started is finished.
    pub fn new(socket: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self { socket: socket.into(), timeout, long: Long::AsOthers }
    }

    /// Waits `long` for requests that may take long.
    pub fn with_long(self, long: Duration) -> Self {
        Self { long: Long::For(long), ..self }
    }

    /// Waits for requests that may take long until they are answered: the
    /// agent is told no time, and waits for their turn as long as it takes.
    /// Only the connection's end (zendiloosd stops) gives them up.
    pub fn without_long_limit(self) -> Self {
        Self { long: Long::Unlimited, ..self }
    }

    /// How long `request` is waited for; none: until it is answered.
    pub fn limit(&self, request: &Request) -> Option<Duration> {
        match self.long {
            Long::For(long) if request.is_long() => Some(long),
            Long::Unlimited if request.is_long() => None,
            _ => Some(self.timeout),
        }
    }

    /// Sends `envelope` and reads the answer; progress reports before it go
    /// to `report`.
    async fn exchange(
        &self,
        envelope: &Envelope,
        report: &dyn Report,
    ) -> Result<(Response, Option<OwnedFd>), TransportError> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|source| TransportError::Connect { path: self.socket.clone(), source })?;
        write_message_with_file(&stream, envelope, None).await?;
        let mut reader = MessageReader::new(&stream);
        let mut file = None;
        loop {
            let (response, received) = reader.next(MAX_RESPONSE_BYTES).await?;
            file = file.or(received);
            match response {
                Response::Progress { step, percent } => report.step(&step, percent),
                Response::Output { line } => report.line(&line),
                answer => return Ok((answer, file)),
            }
        }
    }

    async fn timed(
        &self,
        request: Request,
        request_id: Option<RequestId>,
        report: &dyn Report,
    ) -> Result<(Response, Option<OwnedFd>), TransportError> {
        let Some(limit) = self.limit(&request) else {
            return self.exchange(&Envelope::new(request, request_id), report).await;
        };
        let envelope = Envelope::new(request, request_id).waiting(limit);
        tokio::time::timeout(limit, self.exchange(&envelope, report))
            .await
            .map_err(|_| TransportError::Timeout(limit))?
    }
}

#[async_trait]
impl AgentTransport for UnixTransport {
    async fn call(
        &self,
        request: Request,
        request_id: Option<RequestId>,
    ) -> Result<Response, TransportError> {
        // A descriptor nobody asked for is closed here.
        Ok(self.call_with_file(request, request_id).await?.0)
    }

    async fn call_with_file(
        &self,
        request: Request,
        request_id: Option<RequestId>,
    ) -> Result<(Response, Option<OwnedFd>), TransportError> {
        self.timed(request, request_id, &Silent).await
    }

    async fn call_reporting(
        &self,
        request: Request,
        request_id: Option<RequestId>,
        report: &dyn Report,
    ) -> Result<Response, TransportError> {
        // A descriptor nobody asked for is closed here.
        Ok(self.timed(request, request_id, report).await?.0)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::BufReader;
    use tokio::net::UnixListener;

    use super::*;
    use crate::framing::{read_message, write_message};
    use crate::{ShareName, VolumeNumber};

    fn walk() -> Request {
        Request::MigrateShare {
            volume: VolumeNumber::new(1).unwrap(),
            name: ShareName::parse("photos").unwrap(),
        }
    }

    #[test]
    fn long_requests_are_waited_for_as_the_transport_says() {
        let (quick, long) = (Request::Hello {}, walk());
        let plain = UnixTransport::new("/run/agent.sock", Duration::from_secs(10));
        assert_eq!(plain.limit(&long), Some(Duration::from_secs(10)));
        let patient = plain.clone().with_long(Duration::from_secs(3600));
        assert_eq!(patient.limit(&long), Some(Duration::from_secs(3600)));
        assert_eq!(patient.limit(&quick), Some(Duration::from_secs(10)));
        let unlimited = plain.without_long_limit();
        assert_eq!(unlimited.limit(&long), None);
        assert_eq!(unlimited.limit(&quick), Some(Duration::from_secs(10)));
    }

    /// What an agent was told of its clients' patience, one by one.
    type Told = std::sync::Arc<std::sync::Mutex<Vec<Option<u64>>>>;

    /// An agent that answers `Done` after `after`.
    fn slow_agent(socket: &std::path::Path, after: Duration) -> Told {
        let listener = UnixListener::bind(socket).unwrap();
        let told = Told::default();
        let heard = told.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (reader, mut writer) = stream.into_split();
                let envelope: Envelope = read_message(&mut BufReader::new(reader), 1 << 16).await.unwrap();
                heard.lock().unwrap().push(envelope.wait_ms);
                tokio::time::sleep(after).await;
                let _ = write_message(&mut writer, &Response::Done).await;
            }
        });
        told
    }

    /// A walk through a large share takes as long as it takes: without a
    /// limit for long requests, the client waits for it and tells the agent
    /// no time.
    #[tokio::test]
    async fn without_a_long_limit_a_long_request_is_waited_for_until_it_is_answered() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("agent.sock");
        let told = slow_agent(&socket, Duration::from_millis(400));
        let short = Duration::from_millis(100);

        let limited = UnixTransport::new(&socket, short).with_long(short);
        assert!(matches!(limited.call(walk(), None).await, Err(TransportError::Timeout(_))));

        let unlimited = UnixTransport::new(&socket, short).without_long_limit();
        assert_eq!(unlimited.call(walk(), None).await.unwrap(), Response::Done);
        assert_eq!(*told.lock().unwrap(), [Some(100), None]);
    }
}
