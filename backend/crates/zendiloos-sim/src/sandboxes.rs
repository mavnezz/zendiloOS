//! Sandboxes, simulated: the plugin's packages, its storage on one pool and
//! the base images on it, with the lines a build writes; sandboxes made,
//! started and stopped, their use, and a terminal channel whose guest
//! answers as the guest tools would (its frames written here by hand: the
//! simulation knows only the agent's protocol). Nothing is fetched, built
//! or run.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::Instant;

use zendiloos_agent_proto::{
    ErrorCode, Request, Response, SandboxBase, SandboxBaseBuilt, SandboxBaseFacts, SandboxId, SandboxKept,
    SandboxSpec, SandboxStorage,
};

/// A sandbox as the simulation keeps it.
#[derive(Debug, Clone)]
struct SimSandbox {
    spec: SandboxSpec,
    /// Since when it runs.
    running: Option<Instant>,
    /// Paused, as QEMU does where a write finds no space.
    paused: bool,
}

/// What a base image holds once built, as the prototype's did.
const BASE_BYTES: u64 = 812 << 20;

#[derive(Debug, Default)]
pub(crate) struct SimSandboxes {
    /// The plugin's packages installed (its run of apt).
    pub(crate) installed: bool,
    storage: Option<SandboxStorage>,
    /// The base images built, and how many disks are clones of each.
    bases: BTreeMap<SandboxBase, u32>,
    sandboxes: BTreeMap<SandboxId, SimSandbox>,
}

/// The machine's memory and ZFS's least cache, as `SandboxHost` says.
const MEMORY: u64 = 16 << 30;
const ARC_MIN: u64 = 1 << 30;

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
                bases_known: self.storage.is_some(),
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
            | Request::RemoveSandboxStorage { pool, volume, .. }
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
            Request::CreateSandbox { spec } => self.create(spec),
            Request::DefineSandbox { spec } => match self.sandboxes.get_mut(&spec.id) {
                Some(sandbox) if sandbox.running.is_some() && sandbox.spec.memory_mib != spec.memory_mib => {
                    refused("its resources and folder change only while it is stopped")
                }
                Some(sandbox) => {
                    sandbox.spec = spec.clone();
                    Response::Done
                }
                None => refused(&format!("there is no sandbox {}", spec.id.as_str())),
            },
            Request::StartSandbox { spec } => self.start(spec),
            Request::DefineSandboxAgain { spec } => match self.sandboxes.get(&spec.id) {
                Some(_) => Response::SandboxDomainAgain { defined: false, missing: Vec::new() },
                // A configuration restored here: the simulation has no disks.
                None => Response::SandboxDomainAgain {
                    defined: false,
                    missing: vec![spec.id.system_disk(), spec.id.home_disk()],
                },
            },
            Request::StopSandbox { id, .. } => {
                if let Some(sandbox) = self.sandboxes.get_mut(id) {
                    sandbox.running = None;
                    sandbox.paused = false;
                }
                Response::Done
            }
            Request::ResumeSandbox { id } => match self.sandboxes.get_mut(id) {
                Some(sandbox) if sandbox.paused => {
                    sandbox.paused = false;
                    Response::Done
                }
                _ => refused("the sandbox is not paused"),
            },
            Request::ResetSandboxSystem { spec } => match self.sandboxes.get(&spec.id) {
                Some(sandbox) if sandbox.running.is_some() => refused("the sandbox runs: stop it first"),
                Some(_) if !self.bases.contains_key(&spec.base) => {
                    refused(&format!("the base image {} is not ready", spec.base.name()))
                }
                Some(sandbox) => {
                    let before = sandbox.spec.base;
                    if let Some(clones) = self.bases.get_mut(&before) {
                        *clones = clones.saturating_sub(1);
                    }
                    *self.bases.entry(spec.base).or_default() += 1;
                    if let Some(sandbox) = self.sandboxes.get_mut(&spec.id) {
                        sandbox.spec = spec.clone();
                    }
                    Response::Done
                }
                None => refused(&format!("there is no sandbox {}", spec.id.as_str())),
            },
            Request::RemoveSandbox { id, .. } => {
                if let Some(sandbox) = self.sandboxes.remove(id)
                    && let Some(clones) = self.bases.get_mut(&sandbox.spec.base)
                {
                    *clones = clones.saturating_sub(1);
                }
                Response::Done
            }
            Request::SandboxStats {} => self.stats(),
            Request::SandboxSerialLog { id } => Response::SandboxSerialLog {
                text: if self.sandboxes.contains_key(id) { serial_log(id) } else { String::new() },
            },
            _ => return None,
        })
    }

    /// Whether the sandbox runs.
    pub(crate) fn runs(&self, id: &SandboxId) -> bool {
        self.sandboxes.get(id).is_some_and(|sandbox| sandbox.running.is_some())
    }

    fn create(&mut self, spec: &SandboxSpec) -> Response {
        if self.storage.as_ref() != Some(&spec.storage) {
            return refused("the sandboxes' storage is not set up there");
        }
        if !self.bases.contains_key(&spec.base) {
            return refused(&format!("the base image {} is not ready", spec.base.name()));
        }
        if self.sandboxes.contains_key(&spec.id) {
            return refused(&format!("the sandbox {} is there already", spec.id.as_str()));
        }
        *self.bases.entry(spec.base).or_default() += 1;
        self.sandboxes
            .insert(spec.id.clone(), SimSandbox { spec: spec.clone(), running: None, paused: false });
        Response::Done
    }

    fn given(&self) -> u64 {
        self.sandboxes
            .values()
            .filter(|sandbox| sandbox.running.is_some())
            .map(|sandbox| u64::from(sandbox.spec.memory_mib) << 20)
            .sum()
    }

    fn start(&mut self, spec: &SandboxSpec) -> Response {
        let given = self.given();
        let Some(sandbox) = self.sandboxes.get_mut(&spec.id) else {
            return refused(&format!("there is no sandbox {}", spec.id.as_str()));
        };
        if sandbox.running.is_some() {
            return refused("the sandbox runs already");
        }
        if given + (u64::from(spec.memory_mib) << 20) + (2 << 30) + ARC_MIN > MEMORY {
            return refused("not enough memory");
        }
        sandbox.spec = spec.clone();
        sandbox.running = Some(Instant::now());
        Response::Done
    }

    /// `virsh list` and `domstats` as libvirt writes them: a running
    /// sandbox uses a fifth of a vCPU and a GiB of its memory.
    fn stats(&self) -> Response {
        let mut list = String::from(
            " Id   Name                             State\n-----------------------------------------------------\n",
        );
        let mut domstats = String::new();
        for (number, (id, sandbox)) in self.sandboxes.iter().enumerate() {
            let state = match sandbox.running {
                Some(_) if sandbox.paused => "paused",
                Some(_) => "running",
                None => "shut off",
            };
            let shown = if sandbox.running.is_some() { (number + 1).to_string() } else { "-".to_owned() };
            list.push_str(&format!(" {shown:<4} {:<32} {state}\n", id.domain()));
            if let Some(since) = sandbox.running {
                let nanos = since.elapsed().as_nanos() / 5 * u128::from(sandbox.spec.vcpus);
                let memory = u64::from(sandbox.spec.memory_mib) << 10;
                domstats.push_str(&format!(
                    "Domain: '{}'\n  cpu.time={nanos}\n  balloon.current={memory}\n  balloon.maximum={memory}\n  \
                     balloon.available={memory}\n  balloon.usable={}\n  balloon.rss={}\n\n",
                    id.domain(),
                    memory.saturating_sub(1 << 20),
                    600 << 10,
                ));
            }
        }
        Response::SandboxStats {
            virsh_list: list,
            domstats,
            given_bytes: self.given(),
            memory_bytes: MEMORY,
            arc_min_bytes: ARC_MIN,
            kept: self
                .sandboxes
                .values()
                .map(|sandbox| SandboxKept {
                    id: sandbox.spec.id.clone(),
                    cid: sandbox.spec.cid,
                    name: guest_name(&sandbox.spec),
                })
                .collect(),
        }
    }

    /// A running sandbox's terminal channel: a socket whose other end a
    /// thread serves as the guest tools would.
    pub(crate) fn terminal(&self, id: &SandboxId) -> (Response, Option<OwnedFd>) {
        let Some(sandbox) = self.sandboxes.get(id).filter(|sandbox| sandbox.running.is_some()) else {
            return (refused("the sandbox is not running"), None);
        };
        let (ours, theirs) = match UnixStream::pair() {
            Ok(pair) => pair,
            Err(e) => return (error(ErrorCode::Failed, &format!("no terminal: {e}")), None),
        };
        let name = guest_name(&sandbox.spec).unwrap_or_else(|| "sandbox".to_owned());
        std::thread::spawn(move || {
            let _ = serve_terminal(theirs, &name);
        });
        (Response::SandboxTerminal {}, Some(OwnedFd::from(ours)))
    }
}

/// The sandbox's name, as its guest's configuration has it.
fn guest_name(spec: &SandboxSpec) -> Option<String> {
    let guest: serde_json::Value = serde_json::from_str(spec.guest.as_str()).ok()?;
    guest.get("name")?.as_str().map(str::to_owned)
}

/// What a sandbox's serial console wrote as it booted.
fn serial_log(id: &SandboxId) -> String {
    format!(
        "Linux version 6.12.57+deb13-cloud-amd64\n[  OK  ] Reached target local-fs.target - Local File Systems.\n\
         [  OK  ] Started zendiloos-sandbox-network.service - zendiloOS sandbox: the network over vsock.\n\
         [  OK  ] Started zendiloos-sandbox-terminal.service - zendiloOS sandbox: the terminal channel.\n\
         Debian GNU/Linux 13 sandbox-{} ttyS0\n",
        &id.as_str()[..4]
    )
}

/// A frame of the terminal's channel: kind, session, length, payload.
fn frame(kind: u8, session: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    out.extend_from_slice(&session.to_be_bytes());
    out.extend_from_slice(&u32::try_from(payload.len()).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// The guest tools' side of the channel: `Ready`, then a prompt for each
/// window opened, what is typed echoed, a line for a new size.
fn serve_terminal(mut socket: UnixStream, name: &str) -> std::io::Result<()> {
    let mut ready = 1_u16.to_be_bytes().to_vec();
    ready.extend_from_slice(env!("CARGO_PKG_VERSION").as_bytes());
    socket.write_all(&frame(1, 0, &ready))?;
    loop {
        let mut header = [0_u8; 9];
        socket.read_exact(&mut header)?;
        let session = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
        let length = u32::from_be_bytes([header[5], header[6], header[7], header[8]]) as usize;
        if length > 64 * 1024 {
            return Ok(());
        }
        let mut payload = vec![0_u8; length];
        socket.read_exact(&mut payload)?;
        let answer = match header[0] {
            2 => format!("agent@{name}:/workspace$ ").into_bytes(),
            3 => {
                payload.iter().flat_map(|&b| if b == b'\r' { vec![b'\r', b'\n'] } else { vec![b] }).collect()
            }
            4 if payload.len() == 4 => {
                let (columns, rows) = (
                    u16::from_be_bytes([payload[0], payload[1]]),
                    u16::from_be_bytes([payload[2], payload[3]]),
                );
                format!("\r\n[{columns}x{rows}]\r\n").into_bytes()
            }
            _ => continue,
        };
        socket.write_all(&frame(3, session, &answer))?;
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
        let off = Request::RemoveSandboxStorage { pool: pool.clone(), volume, pool_gone: false };
        assert!(matches!(sim.handle(&off), Some(Response::Error { .. })), "a base is there");
        assert_eq!(sim.handle(&remove), Some(Response::Done));
        assert_eq!(sim.handle(&off), Some(Response::Done));
        assert!(matches!(sim.handle(&off), Some(Response::Error { .. })), "not set up any more");
        assert_eq!(sim.handle(&Request::Hello {}), None);
    }

    #[test]
    fn a_sandbox_is_made_started_watched_and_reached() {
        let mut sim = SimSandboxes { installed: true, ..SimSandboxes::default() };
        let (pool, volume) = (PoolName::parse("tank").unwrap(), VolumeNumber::new(1).unwrap());
        let base = SandboxBase::new(1).unwrap();
        sim.handle(&Request::SetUpSandboxStorage { pool: pool.clone(), volume });
        let spec: SandboxSpec = serde_json::from_value(serde_json::json!({
            "id": "0a1b2c3d4e5f", "uuid": "8b45cec4-586f-4885-973a-9e24c63b82fe",
            "storage": {"pool": "tank", "volume": 1}, "base": 1, "cid": 1000, "vcpus": 2,
            "memory_mib": 4096, "system_gib": 32, "home_gib": 8, "account": "alice", "folder": null,
            "autostart": false, "guest": "{\"name\":\"website\"}"
        }))
        .unwrap();
        assert!(
            matches!(
                sim.handle(&Request::CreateSandbox { spec: spec.clone() }),
                Some(Response::Error { .. })
            ),
            "no base"
        );
        sim.handle(&Request::BuildSandboxBase { pool, volume, base });
        assert_eq!(sim.handle(&Request::CreateSandbox { spec: spec.clone() }), Some(Response::Done));
        assert!(matches!(sim.terminal(&spec.id), (Response::Error { .. }, None)), "not running");
        assert_eq!(sim.handle(&Request::StartSandbox { spec: spec.clone() }), Some(Response::Done));
        let Some(Response::SandboxStats { virsh_list, domstats, given_bytes, .. }) =
            sim.handle(&Request::SandboxStats {})
        else {
            panic!("no stats")
        };
        assert!(virsh_list.contains("zendiloos-sandbox-0a1b2c3d4e5f   running"), "{virsh_list}");
        assert!(domstats.contains("balloon.maximum=4194304") && given_bytes == 4 << 30, "{domstats}");
        // The terminal: Ready, then a window with its prompt and its echo.
        let (answer, socket) = sim.terminal(&spec.id);
        assert_eq!(answer, Response::SandboxTerminal {});
        let mut socket = UnixStream::from(socket.unwrap());
        let mut ready = [0_u8; 9];
        socket.read_exact(&mut ready).unwrap();
        assert_eq!(ready[0], 1);
        let mut version = vec![0_u8; u32::from_be_bytes([ready[5], ready[6], ready[7], ready[8]]) as usize];
        socket.read_exact(&mut version).unwrap();
        assert_eq!(version[..2], 1_u16.to_be_bytes());
        let mut open = 80_u16.to_be_bytes().to_vec();
        open.extend_from_slice(&24_u16.to_be_bytes());
        open.extend_from_slice(b"main");
        socket.write_all(&frame(2, 1, &open)).unwrap();
        socket.write_all(&frame(3, 1, b"ls\r")).unwrap();
        let mut seen = Vec::new();
        while !String::from_utf8_lossy(&seen).contains("ls\r\n") {
            let mut header = [0_u8; 9];
            socket.read_exact(&mut header).unwrap();
            let mut payload =
                vec![0_u8; u32::from_be_bytes([header[5], header[6], header[7], header[8]]) as usize];
            socket.read_exact(&mut payload).unwrap();
            seen.extend(payload);
        }
        assert!(String::from_utf8_lossy(&seen).starts_with("agent@website:/workspace$ "));
        assert!(matches!(
            sim.handle(&Request::ResetSandboxSystem { spec: spec.clone() }),
            Some(Response::Error { .. })
        ));
        assert_eq!(
            sim.handle(&Request::StopSandbox { id: spec.id.clone(), force: false, unmark: false }),
            Some(Response::Done)
        );
        let Some(Response::SandboxSerialLog { text }) =
            sim.handle(&Request::SandboxSerialLog { id: spec.id.clone() })
        else {
            panic!("no log")
        };
        assert!(text.contains("zendiloos-sandbox-terminal.service"));
        let storage = SandboxStorage { pool: PoolName::parse("tank").unwrap(), volume };
        assert_eq!(
            sim.handle(&Request::RemoveSandbox { id: spec.id.clone(), storage, pool_gone: false }),
            Some(Response::Done)
        );
        assert_eq!(sim.bases.get(&base), Some(&0), "the base is free again");
    }
}
