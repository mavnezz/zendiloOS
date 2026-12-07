//! Bounded context Sandboxes: small virtual machines in which a coding agent
//! works on a folder of a share without reaching the rest of the NAS
//! (docs/architecture.md, 4.17). This part holds the App Center's plugin:
//! the hardware check, its packages from Debian, its storage on a pool and
//! the base images every sandbox's system disk is cloned from.

pub mod application;
pub mod domain;

#[cfg(any(test, feature = "testing"))]
pub mod testing;
