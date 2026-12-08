//! The relay's control socket: zendiloosd tells the relay which sandboxes
//! run (by CID) with their keys, and the relay tells every client its
//! connection log. JSON, one object per line, each with the protocol's
//! version `"v"` and its `"type"`:
//!
//! ```text
//! relay  → {"v":1,"type":"hello","relay":"0.5.3"}
//! client → {"v":1,"type":"set_sandboxes","sandboxes":[{"cid":42,"id":"0123456789ab",
//!           "keys":{"anthropic":{"kind":"api_key","secret":"sk-ant-…"}},
//!           "open":["192.168.1.20","192.168.1.5:5432"]}],"host_services":[22,443]}
//! relay  → {"v":1,"type":"ok"}
//! relay  → {"v":1,"type":"connection","sandbox":"0123456789ab","cid":42,"service":"tcp",…}
//! relay  → {"v":1,"type":"dropped","sandbox":"0123456789ab","cid":42,"entries":5000}
//! ```
//!
//! `set_sandboxes` replaces the whole set: a CID not named is no running
//! sandbox any more. Each sandbox comes with the destinations opened to it
//! ([`Opening`]), and the set with the ports of the host's own services,
//! which no opening opens on the host's addresses. Keys live in the relay's memory only; nothing here
//! shows a secret in `Debug`, and the relay never sends one back.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

pub use crate::connect::Reason;

use crate::address::{MAX_OPENINGS, Opening};

/// This protocol's version.
pub const VERSION: u64 = 1;
/// The longest line either way.
pub const MAX_LINE: usize = 1024 * 1024;
/// The most sandboxes in one `set_sandboxes`.
pub const MAX_SANDBOXES: usize = 1024;
/// The longest secret.
pub const MAX_SECRET: usize = 4096;
/// The most ports of the host's own services.
pub const MAX_HOST_SERVICES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    SetSandboxes {
        sandboxes: Vec<Sandbox>,
        /// The ports of the host's own services (its web interface, SSH,
        /// the file services, being found, NUT's server): closed at the
        /// host's addresses whatever a sandbox has opened.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        host_services: Vec<u16>,
    },
}

/// A running sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sandbox {
    /// Its vsock address, fixed in its domain.
    pub cid: u32,
    /// Its id: twelve lowercase hex digits.
    pub id: String,
    #[serde(default)]
    pub keys: Keys,
    /// The destinations opened to it although the rules close them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open: Vec<Opening>,
}

/// The keys the gateway adds for a sandbox, one per provider at most.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Keys {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic: Option<Key>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openai: Option<Key>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub kind: KeyKind,
    pub secret: Secret,
}

/// What a key is, which decides the header it goes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyKind {
    /// An API key: Anthropic's as `x-api-key`, OpenAI's as
    /// `Authorization: Bearer`.
    ApiKey,
    /// A Claude subscription token (`claude setup-token`), as
    /// `Authorization: Bearer`; Anthropic only.
    Token,
}

/// A key's secret: visible ASCII only (so never a line break in a header),
/// 1 to [`MAX_SECRET`] bytes. Its `Debug` shows nothing of it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(secret: String) -> Result<Self, ControlError> {
        let fits = (1..=MAX_SECRET).contains(&secret.len()) && secret.bytes().all(|b| b.is_ascii_graphic());
        if fits { Ok(Self(secret)) } else { Err(ControlError::BadSecret) }
    }

    /// The secret itself, for the one header it goes into.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The error names no part of what was sent.
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// What the relay sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Message {
    /// First on every connection: the relay's version.
    Hello { relay: String },
    /// A request was carried out.
    Ok,
    /// A request was refused, and why (never with a secret).
    Error { message: String },
    /// One connection of a sandbox, when it ended or was refused.
    Connection(Connection),
    /// Log entries this client missed because it read too slowly.
    Lost { entries: u64 },
    /// Log entries of one peer the relay left out since it last said so:
    /// the peer made them faster than the log takes them (a burst, then a
    /// steady rate per CID), so they were counted rather than sent.
    Dropped {
        /// The sandbox's id; `None` for a peer that is no running sandbox.
        sandbox: Option<String>,
        cid: u32,
        entries: u64,
    },
}

/// The service a connection used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    /// A TCP connection of the guest's.
    Tcp,
    /// A DNS query.
    Dns,
    /// A request through the gateway.
    Gateway,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Carried through (bytes may still have been few).
    Ok,
    /// Refused by the relay's rules.
    Refused,
    /// Allowed, but it could not be carried out.
    Failed,
}

/// One entry of the connection log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    /// The sandbox's id; `None` for a peer that is no running sandbox.
    pub sandbox: Option<String>,
    pub cid: u32,
    pub service: Service,
    /// When it began, in milliseconds since 1970 (UTC).
    pub started_ms: u64,
    pub duration_ms: u64,
    /// Where to: `address:port` for TCP, the provider's host and port for
    /// the gateway; none for DNS.
    pub destination: Option<String>,
    /// The TLS server name or HTTP `Host` seen (TCP), the question and its
    /// type (DNS), the method and path (gateway).
    pub name: Option<String>,
    /// The provider's HTTP status (gateway).
    pub status: Option<u16>,
    /// Bytes from the sandbox, and to it.
    pub up: u64,
    pub down: u64,
    pub outcome: Outcome,
    pub reason: Option<Reason>,
    /// Refusals like this one (the same peer, service and reason) left out
    /// of the log since the last one shown: a peer that is no running
    /// sandbox is logged once a minute per service, with this count.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub suppressed: u64,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ControlError {
    #[error("a line longer than {MAX_LINE} bytes")]
    TooLong,
    #[error("not a message of this protocol: {0}")]
    Malformed(String),
    #[error("protocol version {0}, not {VERSION}")]
    Version(String),
    #[error("a secret must be 1 to {MAX_SECRET} visible ASCII characters")]
    BadSecret,
    #[error("CID {0} cannot be a sandbox's")]
    BadCid(u32),
    #[error("CID {0} is given twice")]
    DuplicateCid(u32),
    #[error("a sandbox's id is twelve lowercase hex digits")]
    BadId,
    #[error("more than {MAX_SANDBOXES} sandboxes")]
    TooMany,
    #[error("a subscription token is for Anthropic only")]
    TokenForOpenai,
    #[error("more than {MAX_OPENINGS} openings for one sandbox")]
    TooManyOpenings,
    #[error("more than {MAX_HOST_SERVICES} ports of the host's services, or port 0")]
    BadHostServices,
}

impl Request {
    pub fn line(&self) -> String {
        line(self)
    }

    /// Reads a request and checks what it says: CIDs a guest can have,
    /// each once, ids, tokens only where they go, and how many openings
    /// and ports.
    pub fn parse(line: &[u8]) -> Result<Self, ControlError> {
        let request: Self = parse(line)?;
        let Self::SetSandboxes { sandboxes, host_services } = &request;
        if sandboxes.len() > MAX_SANDBOXES {
            return Err(ControlError::TooMany);
        }
        if host_services.len() > MAX_HOST_SERVICES || host_services.contains(&0) {
            return Err(ControlError::BadHostServices);
        }
        let mut seen = BTreeSet::new();
        for sandbox in sandboxes {
            if sandbox.cid < crate::FIRST_GUEST_CID || sandbox.cid == u32::MAX {
                return Err(ControlError::BadCid(sandbox.cid));
            }
            if !seen.insert(sandbox.cid) {
                return Err(ControlError::DuplicateCid(sandbox.cid));
            }
            if !sandbox_id(&sandbox.id) {
                return Err(ControlError::BadId);
            }
            if sandbox.keys.openai.as_ref().is_some_and(|key| key.kind == KeyKind::Token) {
                return Err(ControlError::TokenForOpenai);
            }
            if sandbox.open.len() > MAX_OPENINGS {
                return Err(ControlError::TooManyOpenings);
            }
        }
        Ok(request)
    }
}

impl Message {
    pub fn line(&self) -> String {
        line(self)
    }

    pub fn parse(line: &[u8]) -> Result<Self, ControlError> {
        parse(line)
    }
}

/// Twelve lowercase hex digits, as zendiloOS names VMs and sandboxes.
pub fn sandbox_id(id: &str) -> bool {
    id.len() == 12 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `value` as one line, the version first, `\n` at the end. Requests and
/// messages are objects of strings, numbers and lists, which always
/// encode; the fallback is never sent.
fn line<T: Serialize>(value: &T) -> String {
    let body = serde_json::to_string(value).unwrap_or_default();
    match body.strip_prefix('{') {
        Some("}") => format!("{{\"v\":{VERSION}}}\n"),
        Some(rest) => format!("{{\"v\":{VERSION},{rest}\n"),
        None => format!("{{\"v\":{VERSION},\"type\":\"error\",\"message\":\"cannot encode\"}}\n"),
    }
}

fn parse<T: for<'de> Deserialize<'de>>(line: &[u8]) -> Result<T, ControlError> {
    if line.len() > MAX_LINE {
        return Err(ControlError::TooLong);
    }
    // Where, and what kind of mistake, but never serde's own words: they
    // quote what was sent, which may be part of a key.
    let malformed = |error: serde_json::Error| {
        let kind = error.classify();
        ControlError::Malformed(match error.line() {
            0 => format!("{kind:?} error"),
            line => format!("{kind:?} error at line {line}, column {}", error.column()),
        })
    };
    let mut object: Map<String, Value> = serde_json::from_slice(line).map_err(malformed)?;
    match object.remove("v") {
        Some(Value::Number(version)) if version.as_u64() == Some(VERSION) => {}
        Some(other) => return Err(ControlError::Version(crate::log_name(other.to_string().as_bytes()))),
        None => return Err(ControlError::Version("none".to_owned())),
    }
    serde_json::from_value(Value::Object(object)).map_err(malformed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fuzz::{ROUNDS, Rng};

    fn key(kind: KeyKind, secret: &str) -> Key {
        Key { kind, secret: Secret::new(secret.to_owned()).unwrap() }
    }

    fn request() -> Request {
        Request::SetSandboxes {
            sandboxes: vec![
                Sandbox {
                    cid: 42,
                    id: "0123456789ab".to_owned(),
                    keys: Keys {
                        anthropic: Some(key(KeyKind::Token, "sk-ant-oat01-SECRET")),
                        openai: Some(key(KeyKind::ApiKey, "sk-proj-SECRET")),
                    },
                    open: vec![
                        Opening::parse("192.168.1.20").unwrap(),
                        Opening::parse("10.20.30.0/24:5432").unwrap(),
                    ],
                },
                Sandbox { cid: 43, id: "abcdefabcdef".to_owned(), keys: Keys::default(), open: Vec::new() },
            ],
            host_services: vec![22, 80, 443],
        }
    }

    fn connection() -> Connection {
        Connection {
            sandbox: Some("0123456789ab".to_owned()),
            cid: 42,
            service: Service::Tcp,
            started_ms: 1_765_000_000_000,
            duration_ms: 1200,
            destination: Some("140.82.121.4:443".to_owned()),
            name: Some("github.com".to_owned()),
            status: None,
            up: 812,
            down: 40_211,
            outcome: Outcome::Ok,
            reason: None,
            suppressed: 0,
        }
    }

    #[test]
    fn requests_go_both_ways() {
        let line = request().line();
        assert!(line.starts_with(r#"{"v":1,"type":"set_sandboxes""#), "{line}");
        assert!(line.ends_with('\n') && !line[..line.len() - 1].contains('\n'));
        assert_eq!(Request::parse(line.as_bytes()), Ok(request()));
        assert!(line.contains(r#""open":["192.168.1.20","10.20.30.0/24:5432"]"#), "{line}");
        assert!(line.contains(r#""host_services":[22,80,443]"#), "{line}");
        let empty = br#"{"v":1,"type":"set_sandboxes","sandboxes":[{"cid":3,"id":"000000000000"}]}"#;
        let Request::SetSandboxes { sandboxes, host_services } = Request::parse(empty).unwrap();
        assert_eq!(sandboxes[0].keys, Keys::default());
        assert!(sandboxes[0].open.is_empty() && host_services.is_empty());
    }

    #[test]
    fn messages_go_both_ways() {
        for message in [
            Message::Hello { relay: "0.5.3".to_owned() },
            Message::Ok,
            Message::Error { message: "CID 2 cannot be a sandbox's".to_owned() },
            Message::Connection(connection()),
            Message::Connection(Connection {
                sandbox: None,
                cid: 1,
                outcome: Outcome::Refused,
                reason: Some(Reason::UnknownPeer),
                suppressed: 41,
                ..connection()
            }),
            Message::Lost { entries: 12 },
            Message::Dropped { sandbox: Some("0123456789ab".to_owned()), cid: 42, entries: 5000 },
            Message::Dropped { sandbox: None, cid: 9, entries: 1 },
        ] {
            let line = message.line();
            assert_eq!(Message::parse(line.trim_end().as_bytes()), Ok(message), "{line}");
        }
        let line = Message::Connection(connection()).line();
        assert!(line.contains(r#""service":"tcp""#) && line.contains(r#""outcome":"ok""#), "{line}");
        assert!(!line.contains("suppressed"), "only said when some were: {line}");
        assert_eq!(Message::Ok.line(), "{\"v\":1,\"type\":\"ok\"}\n");
    }

    #[test]
    fn secrets_never_show() {
        let shown = format!("{:?}", request());
        assert!(!shown.contains("SECRET"), "{shown}");
        assert!(shown.contains("Secret(…)"));
        let bad = r#"{"v":1,"type":"set_sandboxes","sandboxes":[{"cid":42,"id":"0123456789ab",
            "keys":{"openai":{"kind":"api_key","secret":"sk-SECRET with space"}}}]}"#;
        let error = Request::parse(bad.as_bytes()).unwrap_err();
        assert!(!error.to_string().contains("SECRET"), "{error}");
        // A key where another field belongs is not quoted either.
        let misplaced = r#"{"v":1,"type":"set_sandboxes","sandboxes":[{"cid":42,"id":"0123456789ab",
            "keys":{"openai":{"kind":"sk-SECRET","secret":"x"}}}]}"#;
        let error = Request::parse(misplaced.as_bytes()).unwrap_err();
        assert!(!error.to_string().contains("SECRET"), "{error}");
        assert!(error.to_string().ends_with("Data error"), "{error}");
        let cut = Request::parse(b"{\"v\":1,\"type\":").unwrap_err();
        assert!(cut.to_string().ends_with("Eof error at line 1, column 14"), "{cut}");
        assert_eq!(key(KeyKind::ApiKey, "k").secret.expose(), "k");
    }

    #[test]
    fn secrets_are_visible_ascii() {
        assert_eq!(Secret::new(String::new()), Err(ControlError::BadSecret));
        assert_eq!(Secret::new("a\r\nX-Evil: 1".to_owned()), Err(ControlError::BadSecret));
        assert_eq!(Secret::new("ä".to_owned()), Err(ControlError::BadSecret));
        assert_eq!(Secret::new("k".repeat(MAX_SECRET + 1)), Err(ControlError::BadSecret));
        assert!(Secret::new("k".repeat(MAX_SECRET)).is_ok());
    }

    #[test]
    fn requests_are_checked() {
        let with = |sandboxes: &str| {
            Request::parse(format!(r#"{{"v":1,"type":"set_sandboxes","sandboxes":{sandboxes}}}"#).as_bytes())
        };
        for cid in [0, 1, 2, u32::MAX] {
            let result = with(&format!(r#"[{{"cid":{cid},"id":"0123456789ab"}}]"#));
            assert_eq!(result, Err(ControlError::BadCid(cid)));
        }
        let twice = r#"[{"cid":5,"id":"0123456789ab"},{"cid":5,"id":"0123456789ac"}]"#;
        assert_eq!(with(twice), Err(ControlError::DuplicateCid(5)));
        for id in ["0123456789AB", "0123456789a", "0123456789abc", "0123456789ag"] {
            assert_eq!(with(&format!(r#"[{{"cid":5,"id":"{id}"}}]"#)), Err(ControlError::BadId), "{id}");
        }
        let token = r#"[{"cid":5,"id":"0123456789ab","keys":{"openai":{"kind":"token","secret":"t"}}}]"#;
        assert_eq!(with(token), Err(ControlError::TokenForOpenai));
        let many: Vec<String> =
            (0..=MAX_SANDBOXES).map(|i| format!(r#"{{"cid":{},"id":"0123456789ab"}}"#, i + 3)).collect();
        assert_eq!(with(&format!("[{}]", many.join(","))), Err(ControlError::TooMany));
        let unknown = r#"[{"cid":5,"id":"0123456789ab","policy":"open"}]"#;
        assert!(matches!(with(unknown), Err(ControlError::Malformed(_))));
        let never = r#"[{"cid":5,"id":"0123456789ab","open":["127.0.0.1:22"]}]"#;
        assert!(matches!(with(never), Err(ControlError::Malformed(_))));
        let openings: Vec<String> = (0..=MAX_OPENINGS).map(|i| format!(r#""10.0.{i}.1""#)).collect();
        let many = format!(r#"[{{"cid":5,"id":"0123456789ab","open":[{}]}}]"#, openings.join(","));
        assert_eq!(with(&many), Err(ControlError::TooManyOpenings));
        let ports = |ports: &str| {
            Request::parse(
                format!(r#"{{"v":1,"type":"set_sandboxes","sandboxes":[],"host_services":{ports}}}"#)
                    .as_bytes(),
            )
        };
        assert!(ports("[22,443]").is_ok());
        assert_eq!(ports("[22,0]"), Err(ControlError::BadHostServices));
        let all: Vec<String> = (1..=MAX_HOST_SERVICES + 1).map(|port| port.to_string()).collect();
        assert_eq!(ports(&format!("[{}]", all.join(","))), Err(ControlError::BadHostServices));
        assert!(matches!(ports("[65536]"), Err(ControlError::Malformed(_))));
    }

    #[test]
    fn lines_put_the_version_first() {
        #[derive(Serialize)]
        struct Empty {}
        assert_eq!(line(&Empty {}), "{\"v\":1}\n");
        assert_eq!(line(&5), "{\"v\":1,\"type\":\"error\",\"message\":\"cannot encode\"}\n");
    }

    #[test]
    fn other_versions_and_shapes_are_refused() {
        assert_eq!(Message::parse(br#"{"type":"ok"}"#), Err(ControlError::Version("none".to_owned())));
        assert_eq!(Message::parse(br#"{"v":2,"type":"ok"}"#), Err(ControlError::Version("2".to_owned())));
        assert_eq!(
            Message::parse(br#"{"v":"1","type":"ok"}"#),
            Err(ControlError::Version("\"1\"".to_owned()))
        );
        assert!(matches!(Message::parse(br#"{"v":1,"type":"bye"}"#), Err(ControlError::Malformed(_))));
        assert!(matches!(Message::parse(b"[1]"), Err(ControlError::Malformed(_))));
        assert!(matches!(Message::parse(b""), Err(ControlError::Malformed(_))));
        assert!(matches!(Request::parse(br#"{"v":1,"type":"ok"}"#), Err(ControlError::Malformed(_))));
        assert_eq!(Message::parse(&vec![b' '; MAX_LINE + 1]), Err(ControlError::TooLong));
    }

    #[test]
    fn no_input_makes_the_readers_panic() {
        let valid =
            vec![request().line().into_bytes(), Message::Connection(connection()).line().into_bytes()];
        let mut rng = Rng::new(0xc7a1);
        for _ in 0..ROUNDS / 4 {
            let input = rng.input(&valid, 200);
            if let Ok(request) = Request::parse(&input) {
                assert_eq!(Request::parse(request.line().as_bytes()), Ok(request));
            }
            if let Ok(message) = Message::parse(&input) {
                assert_eq!(Message::parse(message.line().as_bytes()), Ok(message));
            }
        }
    }
}
