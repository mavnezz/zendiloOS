//! Who SMB refuses, and the wrong passwords given over it.

use std::fmt;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::UserName;

/// A client of SMB, or a network of them: `192.0.2.7`, `198.51.100.0/24`,
/// `2001:db8:1::/64`. It ends up in Samba's configuration, so it is only
/// ever an address and how many of its bits count, the others zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "RangeFields", into = "RangeFields")]
pub struct SmbClientRange {
    address: IpAddr,
    prefix: u8,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RangeFields {
    address: IpAddr,
    prefix: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not an address or network of SMB clients")]
pub struct InvalidSmbClientRange;

fn bits(address: IpAddr) -> u8 {
    if address.is_ipv4() { 32 } else { 128 }
}

/// The mask of the first `prefix` bits, in the family of `address`.
fn mask(address: IpAddr, prefix: u8) -> IpAddr {
    match address {
        IpAddr::V4(_) => {
            let bits = u32::MAX.checked_shl(32 - u32::from(prefix.min(32))).unwrap_or(0);
            IpAddr::from(bits.to_be_bytes())
        }
        IpAddr::V6(_) => {
            let bits = u128::MAX.checked_shl(128 - u32::from(prefix.min(128))).unwrap_or(0);
            IpAddr::from(bits.to_be_bytes())
        }
    }
}

fn masked(address: IpAddr, prefix: u8) -> IpAddr {
    match (address, mask(address, prefix)) {
        (IpAddr::V4(address), IpAddr::V4(mask)) => IpAddr::V4(address & mask),
        (IpAddr::V6(address), IpAddr::V6(mask)) => IpAddr::V6(address & mask),
        (address, _) => address,
    }
}

impl SmbClientRange {
    /// `prefix` at most the address's length, the bits after it zero; an
    /// IPv4 address as such, never mapped into IPv6, as Samba sees it.
    pub fn new(address: IpAddr, prefix: u8) -> Result<Self, InvalidSmbClientRange> {
        let valid = prefix <= bits(address)
            && masked(address, prefix) == address
            && address.to_canonical() == address;
        if valid { Ok(Self { address, prefix }) } else { Err(InvalidSmbClientRange) }
    }

    pub fn address(self) -> IpAddr {
        self.address
    }

    /// One address, not a network.
    pub fn is_single(self) -> bool {
        self.prefix == bits(self.address)
    }

    pub fn contains(self, address: IpAddr) -> bool {
        let address = address.to_canonical();
        address.is_ipv4() == self.address.is_ipv4() && masked(address, self.prefix) == self.address
    }

    /// Whether some address is in both.
    pub fn overlaps(self, other: Self) -> bool {
        self.contains(other.address) || other.contains(self.address)
    }
}

/// As Samba's `hosts deny` takes it. Samba reads what follows the slash as
/// a number of bits only up to two digits, and three as an address: with
/// `/120` it would refuse every IPv6 client. Those masks are written out.
impl fmt::Display for SmbClientRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_single() {
            write!(f, "{}", self.address)
        } else if self.prefix < 100 {
            write!(f, "{}/{}", self.address, self.prefix)
        } else {
            write!(f, "{}/{}", self.address, mask(self.address, self.prefix))
        }
    }
}

impl TryFrom<RangeFields> for SmbClientRange {
    type Error = InvalidSmbClientRange;

    fn try_from(fields: RangeFields) -> Result<Self, Self::Error> {
        Self::new(fields.address, fields.prefix)
    }
}

impl From<SmbClientRange> for RangeFields {
    fn from(range: SmbClientRange) -> Self {
        Self { address: range.address, prefix: range.prefix }
    }
}

/// Most ranges one request may name, of each kind: Samba goes through all
/// of them for every connection.
pub const MAX_SMB_CLIENT_RANGES: usize = 4096;

/// Ranges of clients, [`MAX_SMB_CLIENT_RANGES`] at most.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<SmbClientRange>", into = "Vec<SmbClientRange>")]
pub struct SmbClientRanges(Vec<SmbClientRange>);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("at most {MAX_SMB_CLIENT_RANGES} addresses and networks")]
pub struct TooManySmbClientRanges;

impl SmbClientRanges {
    pub fn new(ranges: Vec<SmbClientRange>) -> Result<Self, TooManySmbClientRanges> {
        if ranges.len() <= MAX_SMB_CLIENT_RANGES { Ok(Self(ranges)) } else { Err(TooManySmbClientRanges) }
    }

    pub fn as_slice(&self) -> &[SmbClientRange] {
        &self.0
    }

    pub fn contain(&self, address: IpAddr) -> bool {
        self.0.iter().any(|range| range.contains(address))
    }
}

impl TryFrom<Vec<SmbClientRange>> for SmbClientRanges {
    type Error = TooManySmbClientRanges;

    fn try_from(ranges: Vec<SmbClientRange>) -> Result<Self, Self::Error> {
        Self::new(ranges)
    }
}

impl From<SmbClientRanges> for Vec<SmbClientRange> {
    fn from(ranges: SmbClientRanges) -> Self {
        ranges.0
    }
}

/// How far Samba's log of failed sign-ins was read: in the file written
/// now and in the one before, which smbd processes that have not noticed
/// the change yet still write to. zendiloosd keeps it and gives it back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmbSignInPosition {
    pub files: Vec<SmbSignInFile>,
}

/// One file of that log, known by its inode and when it was made (an
/// inode's number is given again), read up to `offset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmbSignInFile {
    pub inode: u64,
    /// Nanoseconds since the epoch; 0 where the file system does not say.
    pub made: u64,
    pub offset: u64,
}

/// Wrong passwords given over SMB: by one client, for one account, within
/// one second. Never which passwords; Samba's log does not hold them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmbWrongPasswords {
    pub address: IpAddr,
    /// An account Samba knows: only for one is a password wrong.
    pub account: UserName,
    /// Unix seconds, by the NAS's clock.
    pub at: i64,
    pub count: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(address: &str, prefix: u8) -> SmbClientRange {
        SmbClientRange::new(address.parse().unwrap(), prefix).unwrap()
    }

    #[test]
    fn a_range_is_written_as_samba_reads_it() {
        assert_eq!(range("192.0.2.7", 32).to_string(), "192.0.2.7");
        assert_eq!(range("198.51.100.0", 24).to_string(), "198.51.100.0/24");
        assert_eq!(range("0.0.0.0", 0).to_string(), "0.0.0.0/0");
        assert_eq!(range("2001:db8:1::", 64).to_string(), "2001:db8:1::/64");
        assert_eq!(range("2001:db8::7", 128).to_string(), "2001:db8::7");
        assert_eq!(
            range("2001:db8::", 120).to_string(),
            "2001:db8::/ffff:ffff:ffff:ffff:ffff:ffff:ffff:ff00",
            "three digits would refuse every IPv6 client"
        );
    }

    #[test]
    fn only_networks_with_their_host_bits_zero() {
        for (address, prefix) in
            [("192.0.2.7", 24), ("192.0.2.7", 33), ("2001:db8::1", 64), ("::ffff:192.0.2.7", 128)]
        {
            assert!(SmbClientRange::new(address.parse().unwrap(), prefix).is_err(), "{address}/{prefix}");
        }
        let extra = serde_json::json!({ "address": "192.0.2.7", "prefix": 32, "name": "x" });
        assert!(serde_json::from_value::<SmbClientRange>(extra).is_err());
        let many = vec![range("192.0.2.7", 32); MAX_SMB_CLIENT_RANGES + 1];
        assert!(SmbClientRanges::new(many).is_err());
    }

    #[test]
    fn ranges_contain_and_overlap() {
        let lan = range("192.168.1.0", 24);
        assert!(lan.contains("192.168.1.7".parse().unwrap()));
        assert!(lan.contains("::ffff:192.168.1.7".parse().unwrap()), "IPv4 seen over IPv6");
        assert!(!lan.contains("192.168.2.7".parse().unwrap()) && !lan.contains("fd00::1".parse().unwrap()));
        assert!(lan.overlaps(range("192.168.1.7", 32)) && range("192.168.1.7", 32).overlaps(lan));
        assert!(!lan.overlaps(range("192.168.2.0", 24)) && !lan.overlaps(range("::", 0)));
        assert!(range("::", 0).contains("fd00::1".parse().unwrap()));
    }
}
