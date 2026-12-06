//! The name a connection is for, for the log: the server name of a TLS
//! ClientHello, or the `Host` of an HTTP request, read from the first bytes
//! the guest sends. Nothing is held back for it: the bytes go on as they
//! come, a copy of the first 16 KiB is looked at.

use zendiloos_sandbox_proto::log_name;

/// How much of the start is looked at; a ClientHello with a post-quantum
/// key share is about 1.8 KiB, an HTTP head rarely more than a few.
const LOOKED_AT: usize = 16 * 1024;

#[derive(Debug, Default)]
pub struct Sniffer {
    start: Vec<u8>,
    decided: Option<Option<String>>,
}

enum Look {
    /// Not enough bytes yet.
    More,
    Found(String),
    Nothing,
}

impl Sniffer {
    /// Takes the next bytes the guest sent.
    pub fn feed(&mut self, bytes: &[u8]) {
        if self.decided.is_some() {
            return;
        }
        let room = LOOKED_AT - self.start.len();
        self.start.extend_from_slice(&bytes[..bytes.len().min(room)]);
        match look(&self.start) {
            Look::Found(name) => self.decide(Some(name)),
            Look::Nothing => self.decide(None),
            Look::More if self.start.len() >= LOOKED_AT => self.decide(None),
            Look::More => {}
        }
    }

    /// Whether more bytes could still tell a name.
    pub fn wants_more(&self) -> bool {
        self.decided.is_none()
    }

    /// The name, if one was seen.
    pub fn name(&self) -> Option<String> {
        self.decided.clone().flatten()
    }

    fn decide(&mut self, name: Option<String>) {
        self.decided = Some(name);
        self.start = Vec::new();
    }
}

fn look(start: &[u8]) -> Look {
    match start.first() {
        None => Look::More,
        Some(0x16) => tls(start),
        Some(byte) if byte.is_ascii_uppercase() => http(start),
        Some(_) => Look::Nothing,
    }
}

/// A TLS record of a ClientHello and its `server_name` extension.
fn tls(start: &[u8]) -> Look {
    let Some(header) = start.get(..5) else { return Look::More };
    if header[1] != 3 {
        return Look::Nothing;
    }
    let length = usize::from(u16::from_be_bytes([header[3], header[4]]));
    let Some(record) = start.get(5..5 + length) else { return Look::More };
    // Handshake type 1, a ClientHello, then its three-byte length. A hello
    // longer than its record is read as far as the record goes.
    if record.first() != Some(&1) {
        return Look::Nothing;
    }
    server_name(record).map_or(Look::Nothing, Look::Found)
}

fn server_name(hello: &[u8]) -> Option<String> {
    let mut reader = Reader { bytes: hello, at: 4 };
    reader.skip(2 + 32)?; // version, random
    let session = reader.u8()?;
    reader.skip(usize::from(session))?;
    let suites = reader.u16()?;
    reader.skip(usize::from(suites))?;
    let compression = reader.u8()?;
    reader.skip(usize::from(compression))?;
    let extensions = usize::from(reader.u16()?);
    let end = reader.at + extensions;
    while reader.at + 4 <= end {
        let kind = reader.u16()?;
        let length = usize::from(reader.u16()?);
        if kind != 0 {
            reader.skip(length)?;
            continue;
        }
        // server_name_list: its length, then (type, length, name).
        let _list = reader.u16()?;
        let name_type = reader.u8()?;
        let name_length = usize::from(reader.u16()?);
        let name = reader.take(name_length)?;
        return (name_type == 0 && !name.is_empty()).then(|| log_name(name));
    }
    None
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let taken = self.bytes.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(taken)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.take(n).map(|_| ())
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]))
    }
}

/// An HTTP/1 request head and its `Host`.
fn http(start: &[u8]) -> Look {
    let method_end = start.iter().position(|&byte| byte == b' ');
    let Some(method_end) = method_end else {
        // A method is a short word of capitals.
        return if start.len() < 16 && start.iter().all(u8::is_ascii_uppercase) {
            Look::More
        } else {
            Look::Nothing
        };
    };
    if method_end == 0 || method_end > 16 || !start[..method_end].iter().all(u8::is_ascii_uppercase) {
        return Look::Nothing;
    }
    let head_end = start.windows(4).position(|window| window == b"\r\n\r\n");
    // Whole lines only: a `Host` still arriving is not yet its value.
    let whole = head_end.or_else(|| start.iter().rposition(|&byte| byte == b'\n')).unwrap_or(0);
    let head = &start[..whole];
    for line in head.split(|&byte| byte == b'\n').skip(1) {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|&byte| byte == b':') else { continue };
        if line[..colon].eq_ignore_ascii_case(b"host") {
            let value = line[colon + 1..].trim_ascii();
            return if value.is_empty() { Look::Nothing } else { Look::Found(log_name(value)) };
        }
    }
    if head_end.is_some() { Look::Nothing } else { Look::More }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A ClientHello as a TLS client sends it, for `name` (no SNI if empty),
    /// with a padding extension of `padding` bytes before it.
    pub(crate) fn client_hello(name: &str, padding: usize) -> Vec<u8> {
        let mut extensions = Vec::new();
        extensions.extend_from_slice(&21u16.to_be_bytes());
        extensions.extend_from_slice(&(padding as u16).to_be_bytes());
        extensions.extend(std::iter::repeat_n(0, padding));
        if !name.is_empty() {
            let entry_length = 3 + name.len();
            extensions.extend_from_slice(&0u16.to_be_bytes());
            extensions.extend_from_slice(&((entry_length + 2) as u16).to_be_bytes());
            extensions.extend_from_slice(&(entry_length as u16).to_be_bytes());
            extensions.push(0);
            extensions.extend_from_slice(&(name.len() as u16).to_be_bytes());
            extensions.extend_from_slice(name.as_bytes());
        }
        let mut body = vec![3, 3];
        body.extend_from_slice(&[0xaa; 32]);
        body.push(32);
        body.extend_from_slice(&[0xbb; 32]);
        body.extend_from_slice(&4u16.to_be_bytes());
        body.extend_from_slice(&[0x13, 0x01, 0x13, 0x02]);
        body.extend_from_slice(&[1, 0]);
        body.extend_from_slice(&(extensions.len() as u16).to_be_bytes());
        body.extend_from_slice(&extensions);
        let mut handshake = vec![1];
        handshake.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        handshake.extend_from_slice(&body);
        let mut record = vec![0x16, 3, 1];
        record.extend_from_slice(&(handshake.len() as u16).to_be_bytes());
        record.extend_from_slice(&handshake);
        record
    }

    fn sniff(pieces: &[&[u8]]) -> (Option<String>, bool) {
        let mut sniffer = Sniffer::default();
        for piece in pieces {
            sniffer.feed(piece);
        }
        (sniffer.name(), sniffer.wants_more())
    }

    #[test]
    fn tls_server_names() {
        let hello = client_hello("api.anthropic.com", 0);
        assert_eq!(sniff(&[&hello]), (Some("api.anthropic.com".to_owned()), false));
        // A large hello, in pieces.
        let big = client_hello("registry.npmjs.org", 1500);
        let (first, rest) = big.split_at(700);
        assert_eq!(sniff(&[first, rest]), (Some("registry.npmjs.org".to_owned()), false));
        assert_eq!(sniff(&[first]), (None, true));
        assert_eq!(sniff(&[&client_hello("", 10)]), (None, false));
        // Not a hello, not TLS 1.x, cut off.
        let mut not_hello = hello.clone();
        not_hello[5] = 2;
        assert_eq!(sniff(&[&not_hello]), (None, false));
        let mut old = hello.clone();
        old[1] = 2;
        assert_eq!(sniff(&[&old]), (None, false));
        assert_eq!(sniff(&[&hello[..3]]), (None, true));
        let mut short_record = hello.clone();
        short_record[3..5].copy_from_slice(&60u16.to_be_bytes());
        assert_eq!(sniff(&[&short_record]), (None, false));
    }

    #[test]
    fn http_hosts() {
        let get = b"GET / HTTP/1.1\r\nUser-Agent: curl\r\nHOST:  deb.debian.org \r\n\r\n";
        assert_eq!(sniff(&[get]), (Some("deb.debian.org".to_owned()), false));
        assert_eq!(sniff(&[b"GE", b"T /x HTTP/1.1\r\n", b"Host: a.b\r\n"]), (Some("a.b".to_owned()), false));
        assert_eq!(sniff(&[b"GET /x HTTP/1.1\r\nHost: a."]), (None, true));
        assert_eq!(
            sniff(&[b"GET /x HTTP/1.1\r\nHost: a.", b"example\r\n"]),
            (Some("a.example".to_owned()), false)
        );
        assert_eq!(sniff(&[b"POST /x HTTP/1.1\r\nAccept: */*\r\n"]), (None, true));
        assert_eq!(sniff(&[b"GET / HTTP/1.0\r\n\r\n"]), (None, false));
        assert_eq!(sniff(&[b"GET / HTTP/1.1\r\nHost:\r\n\r\n"]), (None, false));
        assert_eq!(sniff(&[b"get / HTTP/1.1\r\n"]), (None, false));
        assert_eq!(sniff(&[b"GETTINGLONGERTHANAMETHOD / HTTP/1.1\r\n"]), (None, false));
        assert_eq!(sniff(&[b" / HTTP/1.1\r\n"]), (None, false));
        assert_eq!(sniff(&[b"Host"]), (None, false));
        assert_eq!(sniff(&[b"HOST"]), (None, true));
        assert_eq!(sniff(&[b"X-HTTP\x01"]), (None, false));
        let evil = b"GET / HTTP/1.1\r\nHost: a\x1b[31mb\r\n\r\n";
        assert_eq!(sniff(&[evil]), (Some("a?[31mb".to_owned()), false));
    }

    #[test]
    fn other_protocols_and_endless_heads() {
        assert_eq!(sniff(&[b"SSH-2.0-OpenSSH_9.2\r\n"]), (None, false));
        assert_eq!(sniff(&[b"\x00\x01"]), (None, false));
        assert_eq!(sniff(&[]), (None, true));
        let mut endless = b"GET / HTTP/1.1\r\n".to_vec();
        endless.extend(std::iter::repeat_n(b'a', LOOKED_AT));
        assert_eq!(sniff(&[&endless]), (None, false));
        // Once decided, more changes nothing.
        let mut sniffer = Sniffer::default();
        sniffer.feed(b"GET / HTTP/1.1\r\nHost: one\r\n");
        sniffer.feed(b"Host: two\r\n");
        assert_eq!(sniffer.name().as_deref(), Some("one"));
    }

    #[test]
    fn no_bytes_make_it_panic() {
        let hello = client_hello("example.com", 40);
        let mut state = 0x9e37_79b9_u64;
        for round in 0..20_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let mut input = hello.clone();
            for change in 0..1 + round % 3 {
                let at = ((state >> (8 * change)) as usize) % input.len();
                input[at] = (state >> 40) as u8;
            }
            input.truncate(input.len() - (round % 7));
            let mut sniffer = Sniffer::default();
            let (a, b) = input.split_at(input.len() / 2);
            sniffer.feed(a);
            sniffer.feed(b);
            let _ = sniffer.name();
        }
    }
}
