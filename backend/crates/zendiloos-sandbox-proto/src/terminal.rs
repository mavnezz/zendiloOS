//! The terminal's channel: a virtio-serial port in the guest
//! ([`crate::TERMINAL_CHANNEL`]), a Unix socket on the host that only root
//! opens and hands to zendiloosd. QEMU's channel takes one client at a time,
//! so one host connection carries every window, each a session of its own.
//!
//! A frame is a kind (one byte), a session (four bytes) and the length of
//! the payload (four bytes), both big-endian, then the payload:
//!
//! | Kind | Way | Session | Payload |
//! |---|---|---|---|
//! | 1 `Ready` | guest → host, first on every connection | 0 | protocol version (u16), the guest tools' version (text) |
//! | 2 `Open` | host → guest | new | columns (u16), rows (u16), the tmux session's name |
//! | 3 `Data` | both | open | what was typed, or what the program wrote |
//! | 4 `Resize` | host → guest | open | columns (u16), rows (u16) |
//! | 5 `Close` | both | open | why, as text (may be empty) |
//! | 6 `Agent` | guest → host, after `Ready` and whenever it changes | 0 | the agent's state (one byte: 1 installing, 2 updating, 3 installed, 4 failed), then its version or why it failed (text) |
//! | 7 `Install` | host → guest | 0 | none: run the agent's installer again (a repair where it is there) |
//!
//! The host closes a window with `Close`; the guest says `Close` when the
//! window's program ended or could not start. Closing the window ends the
//! tmux client only: the session and what runs in it go on.

/// This protocol's version, in [`Frame::Ready`].
pub const VERSION: u16 = 1;
/// A frame's kind, session and length.
pub const HEADER: usize = 9;
/// The longest payload: more is an error, never a frame.
pub const MAX_PAYLOAD: usize = 64 * 1024;
/// The longest reason in a `Close` and version in a `Ready`.
pub const MAX_TEXT: usize = 256;
/// The longest tmux session name.
pub const MAX_NAME: usize = 32;
/// The largest window, in columns or rows.
pub const MAX_SIZE: u16 = 4096;

const READY: u8 = 1;
const OPEN: u8 = 2;
const DATA: u8 = 3;
const RESIZE: u8 = 4;
const CLOSE: u8 = 5;
const AGENT: u8 = 6;
const INSTALL: u8 = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Ready {
        version: u16,
        tools: String,
    },
    Open {
        session: u32,
        size: Size,
        name: String,
    },
    Data {
        session: u32,
        bytes: Vec<u8>,
    },
    Resize {
        session: u32,
        size: Size,
    },
    Close {
        session: u32,
        reason: String,
    },
    /// Where the sandbox's agent stands: said after `Ready` and whenever it
    /// changes; never for a sandbox of a shell only.
    Agent {
        state: AgentState,
        detail: String,
    },
    /// The host asks for the agent's installation again (after a failure),
    /// or for an update.
    Install,
}

/// Where a sandbox's agent stands, as the guest tools say it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    /// Its installer runs (the first start, or again after a failure).
    Installing,
    /// It is there and brought up to date.
    Updating,
    /// It is there; the detail is its version as it says it.
    Installed,
    /// Its installer failed; the detail says why.
    Failed,
}

impl AgentState {
    fn byte(self) -> u8 {
        match self {
            Self::Installing => 1,
            Self::Updating => 2,
            Self::Installed => 3,
            Self::Failed => 4,
        }
    }

    fn of(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Installing),
            2 => Some(Self::Updating),
            3 => Some(Self::Installed),
            4 => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Whether frames of `kind` are the sandbox's rather than a window's: they
/// have session 0, the others never.
fn sandbox_wide(kind: u8) -> bool {
    matches!(kind, READY | AGENT | INSTALL)
}

/// A window's size in characters, each 1 to [`MAX_SIZE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    columns: u16,
    rows: u16,
}

impl Size {
    pub fn new(columns: u16, rows: u16) -> Result<Self, FrameError> {
        let fits = |n: u16| (1..=MAX_SIZE).contains(&n);
        if fits(columns) && fits(rows) { Ok(Self { columns, rows }) } else { Err(FrameError::BadSize) }
    }

    pub fn columns(&self) -> u16 {
        self.columns
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    fn bytes(&self) -> [u8; 4] {
        let [c1, c2] = self.columns.to_be_bytes();
        let [r1, r2] = self.rows.to_be_bytes();
        [c1, c2, r1, r2]
    }

    fn read(payload: &[u8]) -> Result<Self, FrameError> {
        let &[c1, c2, r1, r2, ..] = payload else { return Err(FrameError::BadPayload) };
        Self::new(u16::from_be_bytes([c1, c2]), u16::from_be_bytes([r1, r2]))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("an unknown kind of frame")]
    UnknownKind,
    #[error("a payload longer than {MAX_PAYLOAD} bytes")]
    TooLong,
    #[error("a payload that does not fit its kind")]
    BadPayload,
    #[error("session 0 for a window, or another for Ready, Agent or Install")]
    BadSession,
    #[error("a window size of 0 or more than {MAX_SIZE}")]
    BadSize,
    #[error("a tmux session name other than 1 to {MAX_NAME} letters, digits, '-' or '_'")]
    BadName,
}

/// Whether `name` may name a tmux session: it goes into the command line
/// of `runuser -c`, so letters, digits, `-` and `_` only.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

impl Frame {
    /// The frame on the wire; an error for one that could not be read back.
    pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
        let (kind, session, payload): (u8, u32, Vec<u8>) = match self {
            Self::Ready { version, tools } => {
                if tools.len() > MAX_TEXT {
                    return Err(FrameError::BadPayload);
                }
                let mut payload = version.to_be_bytes().to_vec();
                payload.extend_from_slice(tools.as_bytes());
                (READY, 0, payload)
            }
            Self::Open { session, size, name } => {
                if !valid_name(name) {
                    return Err(FrameError::BadName);
                }
                let mut payload = size.bytes().to_vec();
                payload.extend_from_slice(name.as_bytes());
                (OPEN, *session, payload)
            }
            Self::Data { session, bytes } => (DATA, *session, bytes.clone()),
            Self::Resize { session, size } => (RESIZE, *session, size.bytes().to_vec()),
            Self::Close { session, reason } => {
                if reason.len() > MAX_TEXT {
                    return Err(FrameError::BadPayload);
                }
                (CLOSE, *session, reason.as_bytes().to_vec())
            }
            Self::Agent { state, detail } => {
                if detail.len() > MAX_TEXT {
                    return Err(FrameError::BadPayload);
                }
                let mut payload = vec![state.byte()];
                payload.extend_from_slice(detail.as_bytes());
                (AGENT, 0, payload)
            }
            Self::Install => (INSTALL, 0, Vec::new()),
        };
        if payload.len() > MAX_PAYLOAD {
            return Err(FrameError::TooLong);
        }
        if sandbox_wide(kind) != (session == 0) {
            return Err(FrameError::BadSession);
        }
        let length = u32::try_from(payload.len()).map_err(|_| FrameError::TooLong)?;
        let mut out = Vec::with_capacity(HEADER + payload.len());
        out.push(kind);
        out.extend_from_slice(&session.to_be_bytes());
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }

    fn decode(kind: u8, session: u32, payload: &[u8]) -> Result<Self, FrameError> {
        if sandbox_wide(kind) != (session == 0) && (READY..=INSTALL).contains(&kind) {
            return Err(FrameError::BadSession);
        }
        let text = |bytes: &[u8]| {
            if bytes.len() > MAX_TEXT {
                return Err(FrameError::BadPayload);
            }
            String::from_utf8(bytes.to_vec()).map_err(|_| FrameError::BadPayload)
        };
        match kind {
            READY => {
                let version = payload.get(..2).ok_or(FrameError::BadPayload)?;
                Ok(Self::Ready {
                    version: u16::from_be_bytes([version[0], version[1]]),
                    tools: text(&payload[2..])?,
                })
            }
            OPEN => {
                let size = Size::read(payload)?;
                let name = String::from_utf8(payload[4..].to_vec()).map_err(|_| FrameError::BadName)?;
                if !valid_name(&name) {
                    return Err(FrameError::BadName);
                }
                Ok(Self::Open { session, size, name })
            }
            DATA => Ok(Self::Data { session, bytes: payload.to_vec() }),
            RESIZE if payload.len() == 4 => Ok(Self::Resize { session, size: Size::read(payload)? }),
            RESIZE => Err(FrameError::BadPayload),
            CLOSE => Ok(Self::Close { session, reason: text(payload)? }),
            AGENT => {
                let (&state, detail) = payload.split_first().ok_or(FrameError::BadPayload)?;
                let state = AgentState::of(state).ok_or(FrameError::BadPayload)?;
                Ok(Self::Agent { state, detail: text(detail)? })
            }
            INSTALL if payload.is_empty() => Ok(Self::Install),
            INSTALL => Err(FrameError::BadPayload),
            _ => Err(FrameError::UnknownKind),
        }
    }
}

/// Reads frames from a stream of bytes as they come. After an error the
/// stream cannot be followed any more (where the next frame starts is
/// unknown): every later call fails too, and the connection should end.
///
/// A frame read only moves an offset; what was read is dropped once per
/// [`Decoder::push`], so reading takes time in step with what comes, also
/// for many small frames in one large piece.
#[derive(Debug, Default)]
pub struct Decoder {
    buffer: Vec<u8>,
    /// Where the next frame starts in `buffer`: what is before it was read.
    start: usize,
    failed: Option<FrameError>,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds what was read, after dropping the frames read since the last
    /// push. Call [`Decoder::next_frame`] until it gives `None` before
    /// adding more, so that besides `bytes` at most one frame's bytes are
    /// kept.
    pub fn push(&mut self, bytes: &[u8]) {
        if self.failed.is_none() {
            self.buffer.drain(..self.start);
            self.start = 0;
            self.buffer.extend_from_slice(bytes);
        }
    }

    /// The bytes not read yet.
    fn pending(&self) -> &[u8] {
        &self.buffer[self.start..]
    }

    /// The next whole frame, `None` if more bytes are needed.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, FrameError> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let Some(header) = self.pending().get(..HEADER) else { return Ok(None) };
        let kind = header[0];
        let session = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
        let length = u32::from_be_bytes([header[5], header[6], header[7], header[8]]) as usize;
        let checked = if !(READY..=INSTALL).contains(&kind) {
            Err(FrameError::UnknownKind)
        } else if length > MAX_PAYLOAD {
            Err(FrameError::TooLong)
        } else {
            Ok(())
        };
        if let Err(error) = checked {
            return Err(self.fail(error));
        }
        let Some(payload) = self.pending().get(HEADER..HEADER + length) else { return Ok(None) };
        match Frame::decode(kind, session, payload) {
            Ok(frame) => {
                self.start += HEADER + length;
                Ok(Some(frame))
            }
            Err(error) => Err(self.fail(error)),
        }
    }

    fn fail(&mut self, error: FrameError) -> FrameError {
        self.failed = Some(error);
        self.buffer = Vec::new();
        self.start = 0;
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fuzz::{ROUNDS, Rng};

    fn size(columns: u16, rows: u16) -> Size {
        Size::new(columns, rows).unwrap()
    }

    fn examples() -> Vec<Frame> {
        vec![
            Frame::Ready { version: VERSION, tools: "0.5.3".to_owned() },
            Frame::Open { session: 1, size: size(120, 40), name: "main".to_owned() },
            Frame::Data { session: 1, bytes: b"ls -l\r".to_vec() },
            Frame::Data { session: 7, bytes: Vec::new() },
            Frame::Data { session: u32::MAX, bytes: vec![0xff; MAX_PAYLOAD] },
            Frame::Resize { session: 1, size: size(MAX_SIZE, 1) },
            Frame::Close { session: 1, reason: String::new() },
            Frame::Close { session: 2, reason: "the program ended".to_owned() },
            Frame::Agent { state: AgentState::Installing, detail: String::new() },
            Frame::Agent { state: AgentState::Installed, detail: "2.1.337 (Claude Code)".to_owned() },
            Frame::Agent { state: AgentState::Failed, detail: "curl: (6) Could not resolve host".to_owned() },
            Frame::Agent { state: AgentState::Updating, detail: String::new() },
            Frame::Install,
        ]
    }

    #[test]
    fn frames_go_both_ways() {
        let mut decoder = Decoder::new();
        for frame in examples() {
            decoder.push(&frame.encode().unwrap());
            assert_eq!(decoder.next_frame(), Ok(Some(frame)));
            assert_eq!(decoder.next_frame(), Ok(None));
        }
    }

    #[test]
    fn frames_arrive_in_pieces_and_together() {
        let stream: Vec<u8> = examples().iter().flat_map(|frame| frame.encode().unwrap()).collect();
        for piece in [1, 2, 7, 9, 1000, stream.len()] {
            let mut decoder = Decoder::new();
            let mut got = Vec::new();
            for chunk in stream.chunks(piece) {
                decoder.push(chunk);
                while let Some(frame) = decoder.next_frame().unwrap() {
                    got.push(frame);
                }
            }
            assert_eq!(got, examples(), "in pieces of {piece}");
        }
    }

    #[test]
    fn the_layout_is_as_documented() {
        let frame = Frame::Open { session: 0x0102_0304, size: size(80, 24), name: "a".to_owned() };
        assert_eq!(frame.encode().unwrap(), [2, 1, 2, 3, 4, 0, 0, 0, 5, 0, 80, 0, 24, b'a']);
    }

    #[test]
    fn what_cannot_be_read_back_is_not_written() {
        let long = "x".repeat(MAX_TEXT + 1);
        assert_eq!(Frame::Ready { version: 1, tools: long.clone() }.encode(), Err(FrameError::BadPayload));
        assert_eq!(Frame::Close { session: 1, reason: long }.encode(), Err(FrameError::BadPayload));
        assert_eq!(
            Frame::Data { session: 1, bytes: vec![0; MAX_PAYLOAD + 1] }.encode(),
            Err(FrameError::TooLong)
        );
        assert_eq!(Frame::Data { session: 0, bytes: vec![] }.encode(), Err(FrameError::BadSession));
        let long = "x".repeat(MAX_TEXT + 1);
        assert_eq!(
            Frame::Agent { state: AgentState::Failed, detail: long }.encode(),
            Err(FrameError::BadPayload)
        );
        assert_eq!(Frame::Install.encode().unwrap(), [7, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            Frame::Agent { state: AgentState::Installed, detail: "1".to_owned() }.encode().unwrap(),
            [6, 0, 0, 0, 0, 0, 0, 0, 2, 3, b'1']
        );
        for name in ["", "a b", "x;reboot", "ä", &"n".repeat(MAX_NAME + 1)] {
            let open = Frame::Open { session: 1, size: size(1, 1), name: name.to_owned() };
            assert_eq!(open.encode(), Err(FrameError::BadName), "{name:?}");
        }
        assert_eq!(Size::new(0, 10), Err(FrameError::BadSize));
        assert_eq!(Size::new(10, MAX_SIZE + 1), Err(FrameError::BadSize));
        assert_eq!(size(3, 4).columns(), 3);
        assert_eq!(size(3, 4).rows(), 4);
    }

    fn decode(bytes: &[u8]) -> Result<Option<Frame>, FrameError> {
        let mut decoder = Decoder::new();
        decoder.push(bytes);
        decoder.next_frame()
    }

    #[test]
    fn bad_frames_are_refused_and_end_the_stream() {
        let cases: [(&[u8], FrameError); 15] = [
            (&[0, 0, 0, 0, 1, 0, 0, 0, 0], FrameError::UnknownKind),
            (&[9, 0, 0, 0, 1, 0, 0, 0, 0], FrameError::UnknownKind),
            (&[8, 0, 0, 0, 0, 0, 0, 0, 0], FrameError::UnknownKind),
            (&[6, 0, 0, 0, 1, 0, 0, 0, 1, 3], FrameError::BadSession),
            (&[6, 0, 0, 0, 0, 0, 0, 0, 1, 9], FrameError::BadPayload),
            (&[6, 0, 0, 0, 0, 0, 0, 0, 0], FrameError::BadPayload),
            (&[7, 0, 0, 0, 0, 0, 0, 0, 1, 0], FrameError::BadPayload),
            (&[3, 0, 0, 0, 1, 0, 1, 0, 1], FrameError::TooLong),
            (&[3, 0, 0, 0, 1, 0xff, 0xff, 0xff, 0xff], FrameError::TooLong),
            (&[1, 0, 0, 0, 1, 0, 0, 0, 2, 0, 1], FrameError::BadSession),
            (&[2, 0, 0, 0, 0, 0, 0, 0, 5, 0, 1, 0, 1, b'a'], FrameError::BadSession),
            (&[1, 0, 0, 0, 0, 0, 0, 0, 1, 0], FrameError::BadPayload),
            (&[4, 0, 0, 0, 1, 0, 0, 0, 3, 0, 1, 0], FrameError::BadPayload),
            (&[4, 0, 0, 0, 1, 0, 0, 0, 4, 0, 0, 0, 1], FrameError::BadSize),
            (&[2, 0, 0, 0, 1, 0, 0, 0, 5, 0, 1, 0, 1, 0xff], FrameError::BadName),
        ];
        for (bytes, expected) in cases {
            let mut decoder = Decoder::new();
            decoder.push(bytes);
            assert_eq!(decoder.next_frame(), Err(expected), "{bytes:?}");
            // The stream is lost: nothing more is read from it.
            decoder.push(&Frame::Close { session: 1, reason: String::new() }.encode().unwrap());
            assert_eq!(decoder.next_frame(), Err(expected));
        }
        assert_eq!(decode(&[5, 0, 0, 0, 1, 0, 0, 0, 1, 0xff]), Err(FrameError::BadPayload));
        assert_eq!(decode(&[2, 0, 0, 0, 1, 0, 0, 0, 3, 0, 1, 0]), Err(FrameError::BadPayload));
        let mut long_close = vec![5, 0, 0, 0, 1, 0, 0, 1, 1];
        long_close.extend_from_slice(&[b'x'; 257]);
        assert_eq!(decode(&long_close), Err(FrameError::BadPayload));
        // A header alone, or part of one, waits for more.
        assert_eq!(decode(&[3, 0, 0, 0, 1, 0, 0, 0, 4]), Ok(None));
        assert_eq!(decode(&[3, 0, 0]), Ok(None));
    }

    /// Reading takes time in step with what comes: 8 MiB of the smallest
    /// frames, in pieces of 1 MiB as a host reading with a large buffer
    /// gets them, take a fraction of a second here; when each frame moved
    /// the rest of its piece, it took nine seconds. The bound is generous
    /// for a slow CI machine.
    #[test]
    fn many_small_frames_are_read_in_linear_time() {
        let frame = Frame::Data { session: 1, bytes: vec![b'x'] }.encode().unwrap();
        let count = 8 * 1024 * 1024 / frame.len();
        let stream: Vec<u8> = frame.iter().copied().cycle().take(count * frame.len()).collect();
        let started = std::time::Instant::now();
        let mut decoder = Decoder::new();
        let mut frames = 0;
        for piece in stream.chunks(1024 * 1024) {
            decoder.push(piece);
            while decoder.next_frame().unwrap().is_some() {
                frames += 1;
            }
        }
        let elapsed = started.elapsed();
        assert_eq!(frames, count);
        assert!(elapsed < std::time::Duration::from_secs(2), "{elapsed:?}");
    }

    #[test]
    fn no_input_makes_the_decoder_panic() {
        let valid: Vec<Vec<u8>> = examples()
            .iter()
            .filter(|frame| !matches!(frame, Frame::Data { bytes, .. } if bytes.len() > 100))
            .map(|frame| frame.encode().unwrap())
            .collect();
        let mut rng = Rng::new(0x7e4);
        for _ in 0..ROUNDS {
            let input = rng.input(&valid, 64);
            let mut decoder = Decoder::new();
            for chunk in input.chunks(1 + rng.below(16)) {
                decoder.push(chunk);
                while let Ok(Some(frame)) = decoder.next_frame() {
                    // What is read is written as it came.
                    let again = frame.encode().unwrap();
                    let mut check = Decoder::new();
                    check.push(&again);
                    assert_eq!(check.next_frame(), Ok(Some(frame)));
                }
            }
            // Never more than one frame's bytes are kept unread.
            assert!(decoder.pending().len() <= HEADER + MAX_PAYLOAD + 16);
        }
    }
}
