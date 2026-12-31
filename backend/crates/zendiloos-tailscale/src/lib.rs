//! Bounded context Tailscale: the NAS as a device of its owner's Tailscale
//! network, reached from their phone and computers wherever they are,
//! without a port opened on the router (docs/architecture.md, 4.19).
//!
//! A plugin of the App Center installs and removes it; its page in the
//! control panel signs the NAS in and out, connects and disconnects it and
//! shows the network's devices. The NAS's key for the network expires
//! (after 180 days unless the owner switches that off), and with it the way
//! in from outside: that is told in time.
//!
//! The NAS only is reached: it forwards nothing for the network, takes no
//! routes or name servers from it, and is no way out into the internet.

pub mod application;
pub mod domain;

#[cfg(any(test, feature = "testing"))]
pub mod testing;
