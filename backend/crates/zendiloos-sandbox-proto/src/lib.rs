//! The wire formats of the sandboxes (docs/architecture.md, 4.18): what a
//! sandbox's guest tools, the relay on the host and zendiloosd say to each
//! other.
//!
//! - [`connect`]: the relay's connect handshake (`C <ip> <port>`, `OK`,
//!   `ERR <reason>`), on vsock port [`CONNECT_PORT`];
//! - [`dns`]: DNS messages framed by length, on vsock port [`DNS_PORT`], and
//!   the few answers the guest tools and the relay make themselves;
//! - [`terminal`]: the framed protocol on the terminal's virtio-serial
//!   channel, so one host connection carries several windows;
//! - [`config`]: the guest's configuration, read from fw_cfg;
//! - [`control`]: the relay's control socket, between zendiloosd and the
//!   relay: the running sandboxes with their keys, and the connection log;
//! - [`address`]: which destinations are closed to every sandbox.
//!
//! Pure: no I/O. Every decoder takes bytes from a side that is not trusted
//! (the guest is the agent's) and refuses what is malformed or too large
//! with an error; none panics.

pub mod address;
pub mod config;
pub mod connect;
pub mod control;
pub mod dns;
pub mod terminal;

#[cfg(test)]
mod fuzz;

/// The version of zendiloOS these tools come with: the package's, which
/// its build takes from `debian/changelog` (`ZENDILOOS_VERSION`), or the
/// crates' in a build without one. The relay says it in its `hello`, the
/// guest tools in their `Ready`.
pub const PACKAGE_VERSION: &str = match option_env!("ZENDILOOS_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// The host, as a guest addresses it over vsock (`VMADDR_CID_HOST`).
pub const HOST_CID: u32 = 2;

/// The lowest CID a guest can have: 0 is the hypervisor, 1 the local
/// loopback and 2 the host, which is where a process on the host comes from.
pub const FIRST_GUEST_CID: u32 = 3;

/// The relay's vsock port for TCP connections ([`connect`]).
pub const CONNECT_PORT: u32 = 1080;
/// The relay's vsock port for DNS queries ([`dns`]).
pub const DNS_PORT: u32 = 1053;
/// The relay's vsock port for the gateway: plain HTTP/1.1 from the guest.
pub const GATEWAY_PORT: u32 = 3129;

/// Where the gateway is in the guest: the guest tools pass this port on to
/// [`GATEWAY_PORT`] over vsock.
pub const GUEST_GATEWAY: &str = "http://127.0.0.1:3129";

/// The name of the terminal's virtio-serial channel
/// (`/dev/virtio-ports/<name>` in the guest).
pub const TERMINAL_CHANNEL: &str = "org.zendiloos.terminal";

/// The fw_cfg entry of the guest's configuration
/// (`/sys/firmware/qemu_fw_cfg/by_name/<name>/raw` in the guest).
pub const CONFIG_ENTRY: &str = "opt/org.zendiloos/config";

/// A name the guest sent (a TLS server name, an HTTP `Host`, a DNS
/// question), as the connection log keeps it: at most 253 characters,
/// printable ASCII and spaces, anything else a `?`.
pub fn log_name(raw: &[u8]) -> String {
    let shown = |byte: u8| byte.is_ascii_graphic() || byte == b' ';
    raw.iter().take(253).map(|&byte| if shown(byte) { char::from(byte) } else { '?' }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_for_the_log_are_printable_and_short() {
        assert_eq!(log_name(b"api.anthropic.com"), "api.anthropic.com");
        assert_eq!(log_name(b"a\nb\x1b[31m c\xc3\xa4"), "a?b?[31m c??");
        assert_eq!(log_name(&[b'x'; 400]).len(), 253);
        assert_eq!(log_name(b""), "");
    }
}
