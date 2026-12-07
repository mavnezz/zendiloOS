//! Sandboxes, simulated: the plugin's packages, its storage on one pool and
//! the base images on it, with the lines a build writes. Nothing is
//! fetched or built.

use std::collections::BTreeMap;

use zendiloos_agent_proto::{
    ErrorCode, Request, Response, SandboxBase, SandboxBaseBuilt, SandboxBaseFacts, SandboxStorage,
};

/// What a base image holds once built, as the prototype's did.
const BASE_BYTES: u64 = 812 << 20;

#[derive(Debug, Default)]
pub(crate) struct SimSandboxes {
    /// The plugin's packages installed (its run of apt).
    pub(crate) installed: bool,
    storage: Option<SandboxStorage>,
    /// The base images built, and how many disks are clones of each.
    bases: BTreeMap<SandboxBase, u32>,
}

fn error(code: ErrorCode, message: &str) -> Response {
    Response::Error { code, message: message.to_owned() }
}

fn refused(message: &str) -> Response {
    error(ErrorCode::Forbidden, &format!("refused: {message}"))
}

/// What mmdebstrap and the unit write while a base is built, a few of its
/// many lines.
pub(crate) fn build_lines(request: &Request) -> Vec<String> {
    let Request::BuildSandboxBase { base, .. } = request else { return Vec::new() };
    [
        "== mount",
        "== mmdebstrap",
        "I: chroot architecture amd64 is equal to the host's architecture",
        "I: finding correct signed-by value...",
        "I: automatically chosen format: directory",
        "I: running apt-get update...",
        "I: downloading packages with apt...",
        "I: extracting archives...",
        "I: installing essential packages...",
        "I: installing remaining packages inside the chroot...",
        "update-initramfs: Generating /boot/initrd.img-6.12.57+deb13-cloud-amd64",
        "I: running --customize-hook in shell: sh -c 'chroot \"$1\" useradd --create-home --uid 1000 …' exec /volume1/@sandboxes/build/rootfs",
        "I: cleaning package lists and apt cache...",
        "I: success in 214.3260 seconds",
        "== kernel",
        "== ext4",
    ]
    .iter()
    .map(|line| (*line).to_owned())
    .chain(std::iter::once(format!("built {}", base.name())))
    .collect()
}

impl SimSandboxes {
    /// The packages the plugin brings, as the agent names those missing.
    const PACKAGES: [&str; 7] = [
        "libvirt-daemon",
        "libvirt-clients",
        "qemu-system-x86",
        "virtiofsd",
        "mmdebstrap",
        "e2fsprogs",
        "qemu-system-data",
    ];

    pub(crate) fn handle(&mut self, request: &Request) -> Option<Response> {
        Some(match request {
            // The VMs' machine: an Intel CPU with KVM, and vsock.
            Request::SandboxHost {} => Response::SandboxHost {
                architecture: "amd64".into(),
                kvm: true,
                cpu_virtualization: Some("vmx".into()),
                vsock: true,
                cores: 8,
                memory_bytes: 16 << 30,
                missing: if self.installed {
                    Vec::new()
                } else {
                    Self::PACKAGES.iter().map(|package| (*package).to_owned()).collect()
                },
                relay: self.installed,
                relay_enabled: self.installed,
                qemu_folder_overridden: self.installed,
                ssh_generator_masked: self.installed,
                storage: self.storage.clone(),
                bases: self
                    .bases
                    .iter()
                    .map(|(base, clones)| SandboxBaseFacts {
                        base: *base,
                        ready: true,
                        referenced_bytes: BASE_BYTES,
                        clones: *clones,
                    })
                    .collect(),
                unused_storage: Vec::new(),
            },
            Request::SetUpSandboxStorage { .. } if !self.installed => {
                refused("the sandboxes' packages are not installed: install the plugin first")
            }
            Request::SetUpSandboxStorage { pool, volume } => match &self.storage {
                Some(storage) if &storage.pool != pool => {
                    refused(&format!("the sandboxes' storage is on {} already", storage.pool.as_str()))
                }
                _ => {
                    self.storage = Some(SandboxStorage { pool: pool.clone(), volume: *volume });
                    Response::Done
                }
            },
            Request::BuildSandboxBase { pool, volume, .. }
            | Request::RemoveSandboxBase { pool, volume, .. }
            | Request::RemoveSandboxStorage { pool, volume }
                if self
                    .storage
                    .as_ref()
                    .is_none_or(|storage| &storage.pool != pool || storage.volume != *volume) =>
            {
                refused("the sandboxes' storage is not set up there")
            }
            Request::RemoveSandboxStorage { .. } => match self.bases.keys().next() {
                Some(base) => refused(&format!(
                    "tank/zendiloos.sandboxes/{} is on the sandboxes' storage: remove its base image or sandbox first",
                    base.name()
                )),
                None => {
                    self.storage = None;
                    Response::Done
                }
            },
            Request::BuildSandboxBase { base, .. } if self.bases.contains_key(base) => {
                refused(&format!("{} is there already", base.name()))
            }
            Request::BuildSandboxBase { base, .. } => {
                self.bases.insert(*base, 0);
                Response::SandboxBaseBuilt {
                    built: SandboxBaseBuilt {
                        debian: "13.2".into(),
                        kernel: "6.12.57+deb13-cloud-amd64".into(),
                        referenced_bytes: BASE_BYTES,
                    },
                }
            }
            Request::RemoveSandboxBase { base, .. } => match self.bases.get(base) {
                Some(clones) if *clones > 0 => {
                    refused(&format!("{} is the system disk of {clones} sandboxes", base.name()))
                }
                _ => {
                    self.bases.remove(base);
                    Response::Done
                }
            },
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_agent_proto::{PoolName, VolumeNumber};

    use super::*;

    #[test]
    fn the_plugin_its_storage_and_its_bases() {
        let mut sim = SimSandboxes::default();
        let (pool, volume) = (PoolName::parse("tank").unwrap(), VolumeNumber::new(1).unwrap());
        let base = SandboxBase::new(1).unwrap();
        let set_up = Request::SetUpSandboxStorage { pool: pool.clone(), volume };
        let build = Request::BuildSandboxBase { pool: pool.clone(), volume, base };
        assert!(matches!(sim.handle(&set_up), Some(Response::Error { .. })), "not installed");
        sim.installed = true;
        assert!(matches!(sim.handle(&build), Some(Response::Error { .. })), "no storage");
        assert_eq!(sim.handle(&set_up), Some(Response::Done));
        let other = Request::SetUpSandboxStorage { pool: PoolName::parse("cold").unwrap(), volume };
        assert!(matches!(sim.handle(&other), Some(Response::Error { .. })), "one pool");
        assert!(matches!(sim.handle(&build), Some(Response::SandboxBaseBuilt { .. })));
        assert!(matches!(sim.handle(&build), Some(Response::Error { .. })), "not twice");
        let Some(Response::SandboxHost { bases, missing, .. }) = sim.handle(&Request::SandboxHost {}) else {
            panic!("no facts")
        };
        assert!(missing.is_empty() && bases.len() == 1 && bases[0].ready);
        assert!(build_lines(&build).len() > 5 && build_lines(&set_up).is_empty());
        sim.bases.insert(base, 1);
        let remove = Request::RemoveSandboxBase { pool: pool.clone(), volume, base };
        assert!(matches!(sim.handle(&remove), Some(Response::Error { .. })), "in use");
        sim.bases.insert(base, 0);
        let off = Request::RemoveSandboxStorage { pool: pool.clone(), volume };
        assert!(matches!(sim.handle(&off), Some(Response::Error { .. })), "a base is there");
        assert_eq!(sim.handle(&remove), Some(Response::Done));
        assert_eq!(sim.handle(&off), Some(Response::Done));
        assert!(matches!(sim.handle(&off), Some(Response::Error { .. })), "not set up any more");
        assert_eq!(sim.handle(&Request::Hello {}), None);
    }
}
