//! Telling systemd that the network is up (`Type=notify`), without linking
//! libsystemd: docker and everything after `network-online.target` start
//! only then.

use std::ffi::OsStr;
use std::io;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};

/// Reports readiness for `Type=notify`. Does nothing outside systemd.
pub fn notify_ready() {
    if let Some(target) = std::env::var_os("NOTIFY_SOCKET")
        && let Err(error) = notify(&target, "READY=1")
    {
        tracing::warn!(%error, "cannot notify systemd");
    }
}

/// Sends `state` to the notification socket `target`: a path, or an
/// abstract socket name starting with `@`.
fn notify(target: &OsStr, state: &str) -> io::Result<()> {
    let address = match target.as_bytes().strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name)?,
        None => SocketAddr::from_pathname(target)?,
    };
    UnixDatagram::unbound()?.send_to_addr(state.as_bytes(), &address).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifies_a_path_and_an_abstract_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notify");
        let receiver = UnixDatagram::bind(&path).unwrap();
        notify(path.as_os_str(), "READY=1").unwrap();
        let mut buffer = [0u8; 16];
        let length = receiver.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..length], b"READY=1");
        let name = format!("zendiloos-guest-test-{}", std::process::id());
        let abstract_receiver =
            UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes()).unwrap()).unwrap();
        notify(OsStr::new(&format!("@{name}")), "READY=1").unwrap();
        let length = abstract_receiver.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..length], b"READY=1");
        assert!(notify(dir.path().join("none").as_os_str(), "READY=1").is_err());
        // Outside systemd: nothing.
        notify_ready();
    }
}
