//! DNS between the guest tools and the relay, on vsock port
//! [`crate::DNS_PORT`]: each message preceded by its length in two bytes,
//! big-endian, as DNS over TCP frames them (RFC 1035, 4.2.2), so the guest's
//! DNS over TCP passes through unchanged. One stream may carry several
//! queries, each answered in turn.
//!
//! The answers the guest tools and the relay make themselves: an empty one
//! for AAAA (the sandboxes have no IPv6 path, so clients use IPv4 at once),
//! REFUSED for a class other than IN, SERVFAIL when the host's resolver
//! gives none, and a truncated one when an answer is too long for the UDP
//! client that asked (it then asks again over TCP). What the relay asks the
//! host's resolver is made anew from the question ([`Query::upstream`]):
//! nothing else the guest put in its message reaches the resolver but its
//! flags RD, CD and DO, which a client that validates DNSSEC needs.

/// A message's header: id, flags and the four counts.
pub const HEADER: usize = 12;
/// The longest message a frame can carry.
pub const MAX_MESSAGE: usize = 65535;
/// What a UDP client takes without EDNS (RFC 1035, 4.2.1).
pub const UDP_MIN: usize = 512;
/// The UDP size the relay offers the host's resolver in its EDNS record:
/// what fits a packet without fragments on every usual path (DNS Flag Day
/// 2020).
pub const UPSTREAM_UDP: u16 = 1232;
/// DNS streams one sandbox may have open at the relay at once: the relay
/// refuses more (`too_many`), and the guest tools never open more, so a
/// query beyond waits or is dropped there and its client asks again.
pub const MAX_STREAMS: usize = 128;

/// Query types the guest tools and the relay look at.
pub const TYPE_A: u16 = 1;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_OPT: u16 = 41;
/// The class of the internet, the only one the relay asks for.
pub const CLASS_IN: u16 = 1;

/// Response codes.
pub const NOERROR: u8 = 0;
pub const FORMERR: u8 = 1;
pub const SERVFAIL: u8 = 2;
pub const NOTIMP: u8 = 4;
pub const REFUSED: u8 = 5;

/// The longest name on the wire (RFC 1035, 3.1).
const MAX_NAME: usize = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DnsError {
    #[error("shorter than a DNS header")]
    TooShort,
    #[error("longer than a DNS message can be")]
    TooLong,
    #[error("not a query")]
    NotAQuery,
    #[error("not a standard query")]
    NotStandard,
    #[error("not exactly one question")]
    QuestionCount,
    #[error("a query with answers")]
    Answers,
    #[error("a malformed name")]
    BadName,
    #[error("the message ends early")]
    Truncated,
    #[error("bytes after the message")]
    TrailingBytes,
}

/// `message` with its length in front.
pub fn frame(message: &[u8]) -> Result<Vec<u8>, DnsError> {
    if message.len() < HEADER {
        return Err(DnsError::TooShort);
    }
    let length = u16::try_from(message.len()).map_err(|_| DnsError::TooLong)?;
    let mut out = Vec::with_capacity(2 + message.len());
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(message);
    Ok(out)
}

/// The length a frame's first two bytes announce; shorter than a header is
/// no message.
pub fn frame_length(prefix: [u8; 2]) -> Result<usize, DnsError> {
    let length = usize::from(u16::from_be_bytes(prefix));
    if length < HEADER { Err(DnsError::TooShort) } else { Ok(length) }
}

/// A standard query with one question, as the guest sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query<'a> {
    pub id: u16,
    /// The name asked for, as text: dots between labels, bytes that are not
    /// printable (or are a dot or backslash inside a label) as `\DDD`.
    pub name: String,
    pub qtype: u16,
    pub qclass: u16,
    /// The longest answer the client takes over UDP: 512 bytes, or what
    /// its EDNS record says (at least 512).
    pub udp_limit: usize,
    /// Whether it asks for recursion (RD).
    recursion: bool,
    /// Whether it asks the resolver not to validate DNSSEC (CD): a client
    /// that validates itself.
    checking_disabled: bool,
    /// Whether its EDNS record asks for DNSSEC's records (DO).
    dnssec_ok: bool,
    /// The question section as sent.
    question: &'a [u8],
}

/// Reads a standard query (opcode QUERY) with one question and, at most,
/// additional records such as EDNS's.
pub fn parse_query(message: &[u8]) -> Result<Query<'_>, DnsError> {
    let header = Header::read(message)?;
    if header.flags & 0x8000 != 0 {
        return Err(DnsError::NotAQuery);
    }
    if header.opcode() != 0 {
        return Err(DnsError::NotStandard);
    }
    if header.questions != 1 {
        return Err(DnsError::QuestionCount);
    }
    if header.answers != 0 || header.authorities != 0 {
        return Err(DnsError::Answers);
    }
    let (name, after_name) = read_name(message, HEADER)?;
    let end = after_name + 4;
    let fixed = message.get(after_name..end).ok_or(DnsError::Truncated)?;
    let qtype = u16::from_be_bytes([fixed[0], fixed[1]]);
    let qclass = u16::from_be_bytes([fixed[2], fixed[3]]);
    let mut udp_limit = UDP_MIN;
    let mut dnssec_ok = false;
    let mut at = end;
    for _ in 0..header.additional {
        let record = read_record(message, at)?;
        if record.rtype == TYPE_OPT {
            udp_limit = usize::from(record.class).max(UDP_MIN);
            // The TTL is the extended code, the version and the flags, DO
            // their first bit.
            dnssec_ok = record.ttl & 0x8000 != 0;
        }
        at = record.end;
    }
    if at != message.len() {
        return Err(DnsError::TrailingBytes);
    }
    Ok(Query {
        id: header.id,
        name,
        qtype,
        qclass,
        udp_limit,
        recursion: header.flags & 0x0100 != 0,
        checking_disabled: header.flags & 0x0010 != 0,
        dnssec_ok,
        question: &message[HEADER..end],
    })
}

impl Query<'_> {
    /// An answer of no records, NOERROR: for AAAA, as there is no IPv6.
    pub fn empty_answer(&self) -> Vec<u8> {
        self.answer(NOERROR, false)
    }

    /// SERVFAIL: the host's resolver gave no answer.
    pub fn servfail(&self) -> Vec<u8> {
        self.answer(SERVFAIL, false)
    }

    /// REFUSED: a query the relay does not ask (a class other than IN).
    pub fn refused(&self) -> Vec<u8> {
        self.answer(REFUSED, false)
    }

    /// The query as the relay asks it of the host's resolver, made anew
    /// from the question alone: the id, RD and CD as asked, the name as
    /// sent, the type, class IN, and an EDNS record of its own (UDP size
    /// [`UPSTREAM_UDP`], the DO flag as asked, no options), so a client that
    /// validates DNSSEC itself gets the records it needs. The guest's other
    /// records and EDNS options (a client subnet, cookies, padding, a
    /// signature) stay behind. The answer to it answers this query
    /// ([`Query::answered_by`]) as long as the class is IN, which the relay
    /// checks first.
    pub fn upstream(&self) -> Vec<u8> {
        let mut flags: u16 = 0;
        if self.recursion {
            flags |= 0x0100;
        }
        if self.checking_disabled {
            flags |= 0x0010;
        }
        let name_and_type = &self.question[..self.question.len() - 2];
        let mut out = Vec::with_capacity(HEADER + self.question.len() + 11);
        out.extend_from_slice(&self.id.to_be_bytes());
        out.extend_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 1]);
        out.extend_from_slice(name_and_type);
        out.extend_from_slice(&CLASS_IN.to_be_bytes());
        // OPT: the root as owner, the UDP size as class, as TTL no extended
        // code, version 0 and DO as asked, and no data.
        out.push(0);
        out.extend_from_slice(&TYPE_OPT.to_be_bytes());
        out.extend_from_slice(&UPSTREAM_UDP.to_be_bytes());
        out.extend_from_slice(&[0, 0, if self.dnssec_ok { 0x80 } else { 0 }, 0, 0, 0]);
        out
    }

    /// An empty answer marked truncated (TC), for a UDP client whose limit
    /// the real answer exceeds: it asks again over TCP.
    pub fn truncated(&self) -> Vec<u8> {
        self.answer(NOERROR, true)
    }

    /// Whether `answer` answers this query: a response with its id and its
    /// question, the name's case aside (a resolver may answer `ExAmPlE`),
    /// type and class exactly.
    pub fn answered_by(&self, answer: &[u8]) -> bool {
        let Ok(header) = Header::read(answer) else { return false };
        let Some(question) = answer.get(HEADER..HEADER + self.question.len()) else { return false };
        let (name, type_and_class) = question.split_at(question.len() - 4);
        let (own_name, own_type_and_class) = self.question.split_at(self.question.len() - 4);
        header.id == self.id
            && header.flags & 0x8000 != 0
            && header.questions == 1
            && name.eq_ignore_ascii_case(own_name)
            && type_and_class == own_type_and_class
    }

    fn answer(&self, rcode: u8, truncated: bool) -> Vec<u8> {
        // QR, opcode QUERY, RD and CD as asked, RA; TC if truncated.
        let mut flags: u16 = 0x8000 | 0x0080 | u16::from(rcode & 0x0f);
        if self.recursion {
            flags |= 0x0100;
        }
        if self.checking_disabled {
            flags |= 0x0010;
        }
        if truncated {
            flags |= 0x0200;
        }
        let mut out = Vec::with_capacity(HEADER + self.question.len());
        out.extend_from_slice(&self.id.to_be_bytes());
        out.extend_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(self.question);
        out
    }
}

/// A response saying `rcode` (FORMERR, NOTIMP) to a message that is no
/// query this module reads, made from its header alone; `None` if it has
/// none or is a response itself.
pub fn refusal(message: &[u8], rcode: u8) -> Option<Vec<u8>> {
    let header = Header::read(message).ok()?;
    if header.flags & 0x8000 != 0 {
        return None;
    }
    // QR, the opcode and RD as sent, RA, the code.
    let flags = 0x8000 | (header.flags & 0x7900) | 0x0080 | u16::from(rcode & 0x0f);
    let mut out = Vec::with_capacity(HEADER);
    out.extend_from_slice(&header.id.to_be_bytes());
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(&[0; 8]);
    Some(out)
}

/// Whether `answer` is marked truncated (TC): the relay then asks the
/// resolver again over TCP.
pub fn is_truncated(answer: &[u8]) -> bool {
    answer.get(2).is_some_and(|flags| flags & 0x02 != 0)
}

/// The response code of `answer`.
pub fn rcode(answer: &[u8]) -> Option<u8> {
    answer.get(3).map(|flags| flags & 0x0f)
}

/// A query type's name for the log: `A`, `AAAA`, or its number.
pub fn type_name(qtype: u16) -> String {
    match qtype {
        1 => "A".to_owned(),
        2 => "NS".to_owned(),
        5 => "CNAME".to_owned(),
        6 => "SOA".to_owned(),
        12 => "PTR".to_owned(),
        15 => "MX".to_owned(),
        16 => "TXT".to_owned(),
        28 => "AAAA".to_owned(),
        33 => "SRV".to_owned(),
        65 => "HTTPS".to_owned(),
        255 => "ANY".to_owned(),
        other => format!("TYPE{other}"),
    }
}

struct Header {
    id: u16,
    flags: u16,
    questions: u16,
    answers: u16,
    authorities: u16,
    additional: u16,
}

impl Header {
    fn read(message: &[u8]) -> Result<Self, DnsError> {
        if message.len() > MAX_MESSAGE {
            return Err(DnsError::TooLong);
        }
        let header = message.get(..HEADER).ok_or(DnsError::TooShort)?;
        let word = |at: usize| u16::from_be_bytes([header[at], header[at + 1]]);
        Ok(Self {
            id: word(0),
            flags: word(2),
            questions: word(4),
            answers: word(6),
            authorities: word(8),
            additional: word(10),
        })
    }

    fn opcode(&self) -> u16 {
        (self.flags >> 11) & 0x0f
    }
}

/// A name without compression starting at `at`: as text, and where it
/// ends.
fn read_name(message: &[u8], mut at: usize) -> Result<(String, usize), DnsError> {
    let start = at;
    let mut labels: Vec<String> = Vec::new();
    loop {
        let length = usize::from(*message.get(at).ok_or(DnsError::Truncated)?);
        if length == 0 {
            at += 1;
            break;
        }
        // 0xc0 and above are pointers, 0x40 to 0xbf reserved label types.
        if length > 63 {
            return Err(DnsError::BadName);
        }
        let label = message.get(at + 1..at + 1 + length).ok_or(DnsError::Truncated)?;
        labels.push(label_text(label));
        at += 1 + length;
        if at - start > MAX_NAME {
            return Err(DnsError::BadName);
        }
    }
    if at - start > MAX_NAME {
        return Err(DnsError::BadName);
    }
    let name = if labels.is_empty() { ".".to_owned() } else { labels.join(".") };
    Ok((name, at))
}

fn label_text(label: &[u8]) -> String {
    let mut text = String::with_capacity(label.len());
    for &byte in label {
        if byte.is_ascii_graphic() && byte != b'.' && byte != b'\\' {
            text.push(char::from(byte));
        } else {
            text.push_str(&format!("\\{byte:03}"));
        }
    }
    text
}

struct Record {
    rtype: u16,
    class: u16,
    ttl: u32,
    end: usize,
}

/// A resource record at `at`: its owner name may be compressed (a pointer
/// ends it), the rest is fixed fields and the data.
fn read_record(message: &[u8], mut at: usize) -> Result<Record, DnsError> {
    let start = at;
    loop {
        let length = *message.get(at).ok_or(DnsError::Truncated)?;
        match length {
            0 => {
                at += 1;
                break;
            }
            0xc0..=0xff => {
                message.get(at + 1).ok_or(DnsError::Truncated)?;
                at += 2;
                break;
            }
            64..=0xbf => return Err(DnsError::BadName),
            _ => at += 1 + usize::from(length),
        }
        if at - start > MAX_NAME {
            return Err(DnsError::BadName);
        }
    }
    let fixed = message.get(at..at + 10).ok_or(DnsError::Truncated)?;
    let rtype = u16::from_be_bytes([fixed[0], fixed[1]]);
    let class = u16::from_be_bytes([fixed[2], fixed[3]]);
    let ttl = u32::from_be_bytes([fixed[4], fixed[5], fixed[6], fixed[7]]);
    let data = usize::from(u16::from_be_bytes([fixed[8], fixed[9]]));
    let end = at + 10 + data;
    if end > message.len() {
        return Err(DnsError::Truncated);
    }
    Ok(Record { rtype, class, ttl, end })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fuzz::{ROUNDS, Rng};

    /// A query as a stub resolver sends it, with EDNS if `edns` is set.
    pub(crate) fn query(id: u16, name: &str, qtype: u16, edns: Option<u16>) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&0x0100u16.to_be_bytes());
        out.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, u8::from(edns.is_some())]);
        for label in name.split('.').filter(|label| !label.is_empty()) {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out.extend_from_slice(&qtype.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        if let Some(size) = edns {
            out.push(0);
            out.extend_from_slice(&TYPE_OPT.to_be_bytes());
            out.extend_from_slice(&size.to_be_bytes());
            out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        }
        out
    }

    #[test]
    fn frames_carry_their_length() {
        let message = query(7, "example.com", TYPE_A, None);
        let framed = frame(&message).unwrap();
        assert_eq!(frame_length([framed[0], framed[1]]), Ok(message.len()));
        assert_eq!(&framed[2..], &message[..]);
        assert_eq!(frame(&[0; 11]), Err(DnsError::TooShort));
        assert_eq!(frame(&vec![0; MAX_MESSAGE + 1]), Err(DnsError::TooLong));
        assert_eq!(frame_length([0, 11]), Err(DnsError::TooShort));
        assert_eq!(frame_length([0xff, 0xff]), Ok(MAX_MESSAGE));
    }

    #[test]
    fn queries_are_read() {
        let message = query(0x1234, "Example.COM", TYPE_AAAA, Some(1232));
        let query = parse_query(&message).unwrap();
        assert_eq!(query.id, 0x1234);
        assert_eq!(query.name, "Example.COM");
        assert_eq!(query.qtype, TYPE_AAAA);
        assert_eq!(query.qclass, 1);
        assert_eq!(query.udp_limit, 1232);
        let plain = super::tests::query(1, "a.b", TYPE_A, None);
        assert_eq!(parse_query(&plain).unwrap().udp_limit, UDP_MIN);
        let small = super::tests::query(1, "a.b", TYPE_A, Some(100));
        assert_eq!(parse_query(&small).unwrap().udp_limit, UDP_MIN);
        let root = super::tests::query(1, "", 2, None);
        assert_eq!(parse_query(&root).unwrap().name, ".");
    }

    #[test]
    fn odd_bytes_in_names_are_escaped() {
        let mut message = query(1, "x", TYPE_A, None);
        // The label "x" becomes "a.\\\n".
        message.splice(12..14, [4, b'a', b'.', b'\\', b'\n']);
        assert_eq!(parse_query(&message).unwrap().name, "a\\046\\092\\010");
    }

    #[test]
    fn what_is_no_standard_query_is_refused() {
        let good = query(1, "example.com", TYPE_A, None);
        let mut response = good.clone();
        response[2] |= 0x80;
        assert_eq!(parse_query(&response), Err(DnsError::NotAQuery));
        let mut notify = good.clone();
        notify[2] |= 4 << 3;
        assert_eq!(parse_query(&notify), Err(DnsError::NotStandard));
        let mut two = good.clone();
        two[5] = 2;
        assert_eq!(parse_query(&two), Err(DnsError::QuestionCount));
        let mut answers = good.clone();
        answers[7] = 1;
        assert_eq!(parse_query(&answers), Err(DnsError::Answers));
        let mut pointer = good.clone();
        pointer[12] = 0xc0;
        assert_eq!(parse_query(&pointer), Err(DnsError::BadName));
        assert_eq!(parse_query(&good[..good.len() - 1]), Err(DnsError::Truncated));
        assert_eq!(parse_query(&good[..13]), Err(DnsError::Truncated));
        assert_eq!(parse_query(&good[..5]), Err(DnsError::TooShort));
        let mut trailing = good.clone();
        trailing.push(0);
        assert_eq!(parse_query(&trailing), Err(DnsError::TrailingBytes));
        let mut long = query(1, "x", TYPE_A, None);
        let labels: Vec<u8> = (0..5).flat_map(|_| std::iter::once(63).chain([b'a'; 63])).collect();
        long.splice(12..14, labels);
        assert_eq!(parse_query(&long), Err(DnsError::BadName));
        assert_eq!(parse_query(&vec![0; MAX_MESSAGE + 1]), Err(DnsError::TooLong));
        // An additional record cut short, and one with a bad name.
        let edns = query(1, "a", TYPE_A, Some(1232));
        assert_eq!(parse_query(&edns[..edns.len() - 3]), Err(DnsError::Truncated));
        let mut bad = edns.clone();
        let at = bad.len() - 11;
        bad[at] = 0x40;
        assert_eq!(parse_query(&bad), Err(DnsError::BadName));
    }

    #[test]
    fn additional_records_may_point_back() {
        // A TSIG-like record whose owner is a pointer to the question.
        let mut message = query(9, "example.com", TYPE_A, None);
        message[11] = 1;
        message.extend_from_slice(&[0xc0, 12, 0, 250, 0, 255, 0, 0, 0, 0, 0, 2, 1, 2]);
        assert_eq!(parse_query(&message).unwrap().udp_limit, UDP_MIN);
    }

    #[test]
    fn answers_made_here() {
        let message = query(0xbeef, "example.com", TYPE_AAAA, Some(1232));
        let query = parse_query(&message).unwrap();
        let empty = query.empty_answer();
        assert_eq!(&empty[..2], &[0xbe, 0xef]);
        assert_eq!(empty[2], 0x81, "QR and RD");
        assert_eq!(empty[3], 0x80, "RA, NOERROR");
        assert_eq!(&empty[4..12], &[0, 1, 0, 0, 0, 0, 0, 0]);
        assert!(query.answered_by(&empty));
        assert!(!is_truncated(&empty));
        assert_eq!(rcode(&query.servfail()), Some(SERVFAIL));
        let truncated = query.truncated();
        assert!(is_truncated(&truncated));
        assert_eq!(rcode(&truncated), Some(NOERROR));
        assert_eq!(rcode(&[]), None);
        // Without RD the answer has none.
        let mut plain = message.clone();
        plain[2] = 0;
        assert_eq!(parse_query(&plain).unwrap().empty_answer()[2], 0x80);
    }

    #[test]
    fn the_resolver_is_asked_the_question_alone() {
        // EDNS with a client subnet option and the DO flag, and a record
        // after it: none of it goes on but DO.
        let mut message = query(0x4242, "Example.com", TYPE_A, None);
        message[11] = 2;
        message.extend_from_slice(&[0, 0, 41, 0x10, 0, 0, 0, 0x80, 0, 0, 8, 0, 8, 0, 4, 0, 1, 24, 0]);
        message.extend_from_slice(&[0xc0, 12, 0, 250, 0, 255, 0, 0, 0, 0, 0, 2, 1, 2]);
        let query = parse_query(&message).unwrap();
        assert_eq!(query.udp_limit, 4096);
        let upstream = query.upstream();
        let mut expected = vec![0x42, 0x42, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 1];
        expected.extend_from_slice(&[7, b'E', b'x', b'a', b'm', b'p', b'l', b'e', 3, b'c', b'o', b'm', 0]);
        expected.extend_from_slice(&[0, 1, 0, 1]);
        expected.extend_from_slice(&[0, 0, 41, 0x04, 0xd0, 0, 0, 0x80, 0, 0, 0]);
        assert_eq!(upstream, expected);
        // What is asked reads as a query, and its answer answers the guest's.
        let asked = parse_query(&upstream).unwrap();
        assert_eq!((asked.id, asked.qtype, asked.udp_limit), (0x4242, TYPE_A, 1232));
        let mut answer = upstream.clone();
        answer[2] |= 0x80;
        assert!(query.answered_by(&answer));
        // Without RD, none is asked for.
        let mut plain = super::tests::query(1, "a", TYPE_A, None);
        plain[2] = 0;
        assert_eq!(parse_query(&plain).unwrap().upstream()[2], 0);
    }

    /// A client that validates DNSSEC itself asks for its records (DO) and
    /// that the resolver not withhold what does not validate (CD): both go
    /// on, and nothing else of its EDNS record.
    #[test]
    fn a_validating_clients_do_and_cd_go_on() {
        let mut validating = query(0x5151, "example.com", TYPE_A, Some(4096));
        validating[3] |= 0x10;
        let at = validating.len() - 2;
        // The TTL's flags: DO, and a bit no flag yet, which stays behind;
        // an extended code and version 1 stay behind too.
        validating[at - 4..at].copy_from_slice(&[5, 1, 0x80, 0x01]);
        let query = parse_query(&validating).unwrap();
        let upstream = query.upstream();
        assert_eq!(&upstream[2..4], &[0x01, 0x10], "RD and CD");
        let opt = &upstream[upstream.len() - 11..];
        assert_eq!(opt, &[0, 0, 41, 0x04, 0xd0, 0, 0, 0x80, 0, 0, 0]);
        let asked = parse_query(&upstream).unwrap();
        assert_eq!(asked.upstream(), upstream);
        // CD comes back in the answers made here, as RD does.
        assert_eq!(query.empty_answer()[3] & 0x10, 0x10);
        assert_eq!(query.servfail()[3] & 0x10, 0x10);
        // Neither asked: neither sent.
        let plain = super::tests::query(1, "example.com", TYPE_A, Some(1232));
        let plain = parse_query(&plain).unwrap();
        let upstream = plain.upstream();
        assert_eq!(&upstream[2..4], &[0x01, 0x00]);
        assert_eq!(upstream[upstream.len() - 4], 0, "no DO");
        assert_eq!(plain.empty_answer()[3] & 0x10, 0);
        // DO without EDNS cannot be: a query without OPT asks for none.
        let bare = super::tests::query(1, "example.com", TYPE_A, None);
        let upstream = parse_query(&bare).unwrap().upstream();
        assert_eq!(upstream[upstream.len() - 4], 0);
    }

    #[test]
    fn other_classes_are_read_and_refused() {
        let mut chaos = query(6, "version.bind", 16, None);
        let at = chaos.len() - 1;
        chaos[at] = 3;
        let query = parse_query(&chaos).unwrap();
        assert_eq!(query.qclass, 3);
        let refused = query.refused();
        assert_eq!(rcode(&refused), Some(REFUSED));
        assert!(query.answered_by(&refused));
    }

    #[test]
    fn answers_must_match_their_query() {
        let message = query(5, "example.com", TYPE_A, None);
        let query = parse_query(&message).unwrap();
        let mut answer = query.empty_answer();
        answer[13] = b'E';
        assert!(query.answered_by(&answer), "case may differ");
        let mut other = answer.clone();
        other[1] = 6;
        assert!(!query.answered_by(&other), "another id");
        let mut asking = answer.clone();
        asking[2] &= 0x7f;
        assert!(!query.answered_by(&asking), "not a response");
        let mut renamed = answer.clone();
        renamed[14] = b'z';
        assert!(!query.answered_by(&renamed), "another name");
        // Type and class are numbers: no case folded there.
        let type_at = message.len() - 4;
        let https = super::tests::query(5, "example.com", 65, None);
        let https = parse_query(&https).unwrap();
        let mut svcb_ish = https.empty_answer();
        assert!(https.answered_by(&svcb_ish));
        svcb_ish[type_at + 1] = 97;
        assert!(!https.answered_by(&svcb_ish), "type 97 for 65");
        let mut chaos = answer.clone();
        chaos[type_at + 3] = 3;
        assert!(!query.answered_by(&chaos), "another class");
        let mut odd = super::tests::query(5, "example.com", TYPE_A, None);
        odd[type_at + 3] = 65;
        let odd = parse_query(&odd).unwrap();
        let mut folded = odd.empty_answer();
        assert!(odd.answered_by(&folded));
        folded[type_at + 3] = 97;
        assert!(!odd.answered_by(&folded), "class 97 for 65");
        assert!(!query.answered_by(&answer[..14]));
        assert!(!query.answered_by(&[0; 4]));
    }

    #[test]
    fn refusals_need_a_header() {
        let message = query(3, "example.com", TYPE_A, None);
        let refused = refusal(&message, NOTIMP).unwrap();
        assert_eq!(refused.len(), HEADER);
        assert_eq!(&refused[..2], &[0, 3]);
        assert_eq!(rcode(&refused), Some(NOTIMP));
        assert_eq!(refused[2] & 0x80, 0x80);
        assert_eq!(refusal(&message[..5], FORMERR), None);
        let mut response = message.clone();
        response[2] |= 0x80;
        assert_eq!(refusal(&response, FORMERR), None);
    }

    #[test]
    fn type_names() {
        assert_eq!(type_name(TYPE_A), "A");
        assert_eq!(type_name(TYPE_AAAA), "AAAA");
        assert_eq!(type_name(65), "HTTPS");
        assert_eq!(type_name(99), "TYPE99");
        for qtype in [2, 5, 6, 12, 15, 16, 33, 255] {
            assert!(!type_name(qtype).starts_with("TYPE"));
        }
    }

    #[test]
    fn no_input_makes_the_decoders_panic() {
        let valid = vec![
            query(1, "example.com", TYPE_A, None),
            query(2, "github.com", TYPE_AAAA, Some(1232)),
            query(3, "", 2, Some(4096)),
        ];
        let mut rng = Rng::new(0xd45);
        for _ in 0..ROUNDS {
            let input = rng.input(&valid, 300);
            if let Ok(query) = parse_query(&input) {
                assert!(query.udp_limit >= UDP_MIN);
                assert!(query.answered_by(&query.empty_answer()));
                assert!(query.answered_by(&query.servfail()));
                assert!(query.truncated().len() <= input.len());
                let upstream = query.upstream();
                let asked = parse_query(&upstream).unwrap();
                assert_eq!((asked.id, &asked.name, asked.qtype), (query.id, &query.name, query.qtype));
                assert_eq!(asked.upstream(), upstream);
            }
            let _ = refusal(&input, FORMERR);
            let _ = is_truncated(&input);
            if input.len() >= 2 {
                let _ = frame_length([input[0], input[1]]);
            }
        }
    }
}
