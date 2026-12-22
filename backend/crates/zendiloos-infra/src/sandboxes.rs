//! Adapters of the Sandboxes context besides the agent's and the
//! database's: the relay's control connection ([`RelayClient`]; in the
//! simulation [`SimulatedRelay`]), its connection log kept ([`log`]), the
//! terminals' channels ([`TerminalHub`]), new ids, the ports of the NAS's
//! own services from the other contexts ([`ServicesForSandboxes`]), and,
//! for the Storage context, the sandboxes defined again once a volume's
//! mounts came back ([`SandboxesFollowVolumes`]) and, from it, whether a
//! pool is gone for good ([`LostStoragePools`]).

pub mod log;
mod relay;
mod terminals;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use async_trait::async_trait;
pub use relay::{CONTROL_SOCKET, RelayClient};
pub use terminals::TerminalHub;
use zendiloos_certificates::application::Certificates;
use zendiloos_firewall::domain::{DISCOVERY_TCP, NFS_PORTS, SMB_TCP, UPS_TCP};
use zendiloos_kernel::{PortError, RequestContext};
use zendiloos_sandboxes::application::{
    HostServices, LostPools, RelayControl, RelayError, RunningSandbox, SandboxIds, Sandboxes,
};
use zendiloos_storage::application::imports::PoolImports;
use zendiloos_storage::application::ports::VolumeObserver;
use zendiloos_storage::domain::{AbsentPools, VolumeNumber};
use zendiloos_system::application::SystemUseCases;

/// [`VolumeObserver`] for the Sandboxes context: once a volume's mounts
/// came back (a pool of the old installation imported after a
/// configuration was restored, its mounts made at the start), the
/// sandboxes libvirt has no domain for are defined again where their disks
/// are now, and a base image missing is built again (docs/architecture.md,
/// 4.17). Sandboxes is made after Storage, so it is handed over once it is
/// there ([`SandboxesFollowVolumes::follow`]); before, nothing follows, and
/// the start looks at them itself.
#[derive(Clone, Default)]
pub struct SandboxesFollowVolumes {
    sandboxes: Arc<OnceLock<Sandboxes>>,
}

impl SandboxesFollowVolumes {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn follow(&self, sandboxes: Sandboxes) {
        let _ = self.sandboxes.set(sandboxes);
    }
}

#[async_trait]
impl VolumeObserver for SandboxesFollowVolumes {
    async fn volume_back(&self, volume: VolumeNumber, context: &RequestContext) {
        let Some(sandboxes) = self.sandboxes.get() else { return };
        match sandboxes.define_missing(context).await {
            Ok(done) if !done.defined.is_empty() => tracing::info!(
                volume = volume.get(),
                defined = done.defined.join(", "),
                "sandboxes: defined again once the volume was back"
            ),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(volume = volume.get(), %error, "sandboxes: cannot follow a volume back")
            }
        }
    }

    /// The sandboxes wait for the volume's mounts: their disks are zvols of
    /// the pool and their storage is mounted with it.
    async fn pool_imported(&self, _: &str, _: &RequestContext) {}
}

/// [`LostPools`] from the Storage context: what it offers to forget (on no
/// disk here), and a pool it no longer knows of, forgotten already.
#[derive(Clone)]
pub struct LostStoragePools(PoolImports);

impl LostStoragePools {
    pub fn new(imports: PoolImports) -> Self {
        Self(imports)
    }
}

#[async_trait]
impl LostPools for LostStoragePools {
    async fn lost(&self, pool: &str, context: &RequestContext) -> Result<bool, PortError> {
        let absent =
            self.0.absent(context).await.map_err(|error| PortError::new("the pools' imports", error))?;
        Ok(lost(&absent, pool))
    }
}

fn lost(absent: &AbsentPools, pool: &str) -> bool {
    let known = absent.names_taken.iter().any(|name| name == pool)
        || absent.foreign.iter().any(|found| found.name == pool);
    absent.missing.iter().any(|missing| missing.name == pool) || !known
}

/// The relay of the simulated agent's NAS, for development: always
/// there, taking every set.
#[derive(Default)]
pub struct SimulatedRelay(Mutex<BTreeSet<u32>>);

#[async_trait]
impl RelayControl for SimulatedRelay {
    fn connected(&self) -> bool {
        true
    }

    async fn set_running(&self, running: &[RunningSandbox], _: &[u16]) -> Result<(), RelayError> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) =
            running.iter().map(|sandbox| sandbox.cid).collect();
        Ok(())
    }

    fn held_cids(&self) -> BTreeSet<u32> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// [`HostServices`] from the other contexts: the web interface's ports
/// (also those of a change waiting for confirmation) and the SSH server's,
/// as they are set now; Samba's, NFS's, being found's and NUT's server's,
/// which are fixed (the firewall's list), whether they run or not. What
/// cannot be read now is as it was read last; before the first reading,
/// the defaults (80, 443 and 22).
pub struct ServicesForSandboxes {
    certificates: Certificates,
    system: SystemUseCases,
    /// The web interface's ports and SSH's, as last read.
    last: Mutex<(Vec<u16>, u16)>,
}

impl ServicesForSandboxes {
    pub fn new(certificates: Certificates, system: SystemUseCases) -> Self {
        Self { certificates, system, last: Mutex::new((vec![80, 443], 22)) }
    }
}

#[async_trait]
impl HostServices for ServicesForSandboxes {
    async fn ports(&self, context: &RequestContext) -> Vec<u16> {
        let (mut web, mut ssh) = self.last.lock().unwrap_or_else(PoisonError::into_inner).clone();
        match self.certificates.web_server(context).await {
            Ok(server) => {
                web = std::iter::once(server.current)
                    .chain(server.pending.map(|(pending, _)| pending))
                    .flat_map(|server| server.http_port.into_iter().chain([server.https_port]))
                    .collect();
            }
            Err(error) => tracing::warn!(%error, "sandboxes: cannot read the web interface's ports"),
        }
        match self.system.get_ssh.execute(context).await {
            Ok(status) => ssh = status.port,
            Err(error) => tracing::warn!(%error, "sandboxes: cannot read SSH's port"),
        }
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = (web.clone(), ssh);
        let mut ports: Vec<u16> = web
            .into_iter()
            .chain([ssh])
            .chain(SMB_TCP)
            .chain(NFS_PORTS)
            .chain(DISCOVERY_TCP)
            .chain(UPS_TCP)
            .collect();
        ports.sort_unstable();
        ports.dedup();
        ports
    }
}

/// Ids and UUIDs at random from the system's source.
pub struct RandomSandboxIds;

impl SandboxIds for RandomSandboxIds {
    fn new_id(&self) -> String {
        let mut bytes = [0_u8; 6];
        getrandom::fill(&mut bytes).expect("the system's random source is available");
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Version 4 (random), RFC 9562's variant.
    fn new_uuid(&self) -> String {
        let mut bytes = [0_u8; 16];
        getrandom::fill(&mut bytes).expect("the system's random source is available");
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_storage::domain::{ImportablePool, KnownPool};

    use super::*;

    #[test]
    fn ids_are_twelve_hex_digits_and_uuids_version_four() {
        let id = RandomSandboxIds.new_id();
        assert!(
            id.len() == 12 && id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "{id}"
        );
        let uuid = RandomSandboxIds.new_uuid();
        assert_eq!((uuid.len(), &uuid[14..15]), (36, "4"));
        assert_ne!(RandomSandboxIds.new_id(), id);
    }

    /// Lost is what no disk here holds, known to the storage or forgotten;
    /// one that is imported, or could be, is not.
    #[test]
    fn a_pool_is_lost_where_neither_an_import_nor_a_disk_has_it() {
        let known = |name: &str| KnownPool {
            name: name.into(),
            volume: VolumeNumber::new(1).unwrap(),
            shares: Vec::new(),
            guid: None,
            docker: false,
        };
        let found = ImportablePool {
            name: "stray".into(),
            id: 7,
            state: "UNAVAIL".into(),
            other_host: false,
            can_import: false,
            status: None,
            action: None,
            devices: Vec::new(),
        };
        let absent = AbsentPools {
            missing: vec![known("cold")],
            foreign: vec![found],
            names_taken: vec!["cold".into(), "tank".into()],
            ..AbsentPools::default()
        };
        assert!(lost(&absent, "cold") && lost(&absent, "forgotten"));
        assert!(!lost(&absent, "tank") && !lost(&absent, "stray"));
    }
}
