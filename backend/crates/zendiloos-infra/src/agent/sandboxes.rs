//! [`SandboxHost`] through the system agent: the plugin's facts, its
//! packages through the package runner, its storage and the base images,
//! every value checked once more as a protocol type. The pools come from
//! the storage context's view of the host, as for the VMs.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use zendiloos_agent_proto::{
    AgentTransport, ErrorCode, PackageRunState, PackageTask, PoolName, Report, Request, Response,
    SandboxBase, VolumeNumber,
};
use zendiloos_kernel::{PortError, RequestContext};
use zendiloos_sandboxes::application::{
    BaseBuilt, BaseOnHost, HostError, HostFacts, Lines, SandboxHost, SandboxPool,
};
use zendiloos_sandboxes::domain::Storage;
use zendiloos_storage::application::ports::ZfsSource;
use zendiloos_storage::domain::VdevState;

use super::{AgentStorage, WHAT, agent_error, call, call_raw, call_raw_reporting, refusal, unexpected};

const PACKAGES_POLL: Duration = Duration::from_secs(2);
const PACKAGES_TIMEOUT: Duration = Duration::from_secs(3600);

pub struct AgentSandboxes {
    transport: Arc<dyn AgentTransport>,
    storage: AgentStorage,
    /// How long apt's run is looked at.
    poll: Duration,
}

impl AgentSandboxes {
    pub fn new(transport: Arc<dyn AgentTransport>) -> Self {
        Self { storage: AgentStorage::new(transport.clone()), transport, poll: PACKAGES_POLL }
    }

    /// Looks at apt's run every `poll`, for tests.
    pub fn polling(self, poll: Duration) -> Self {
        Self { poll, ..self }
    }

    fn transport(&self) -> &dyn AgentTransport {
        self.transport.as_ref()
    }
}

fn host_answer(response: Response) -> Result<Response, HostError> {
    match response {
        Response::Error { code: ErrorCode::Forbidden | ErrorCode::Conflict, message } => {
            Err(HostError::Refused(refusal(&message)))
        }
        Response::Error { code: ErrorCode::Failed, message } => Err(HostError::Failed(message)),
        Response::Error { code, message } => Err(agent_error(code, &message).into()),
        other => Ok(other),
    }
}

fn invalid(what: &str) -> HostError {
    HostError::Port(PortError::new(WHAT, format!("not a valid {what} for the agent")))
}

fn place(storage: &Storage) -> Result<(PoolName, VolumeNumber), HostError> {
    Ok((
        PoolName::parse(&storage.pool).map_err(|_| invalid("pool name"))?,
        VolumeNumber::new(storage.volume).map_err(|_| invalid("volume number"))?,
    ))
}

fn base(number: u32) -> Result<SandboxBase, HostError> {
    SandboxBase::new(number).map_err(|_| invalid("base image's number"))
}

/// ZFS's word for a pool's health.
fn health(state: VdevState) -> &'static str {
    match state {
        VdevState::Online => "online",
        VdevState::Degraded => "degraded",
        VdevState::Faulted => "faulted",
        VdevState::Offline => "offline",
        VdevState::Removed => "removed",
        VdevState::Unavailable => "unavailable",
        VdevState::Suspended => "suspended",
        VdevState::Unknown => "unknown",
    }
}

/// The build's lines, on to the job.
struct Forward<'a>(&'a dyn Lines);

impl Report for Forward<'_> {
    fn step(&self, _: &str, _: Option<u8>) {}

    fn line(&self, line: &str) {
        self.0.line(line);
    }
}

#[async_trait]
impl SandboxHost for AgentSandboxes {
    async fn facts(&self, context: &RequestContext) -> Result<HostFacts, PortError> {
        match call(self.transport(), Request::SandboxHost {}, context).await? {
            Response::SandboxHost {
                architecture,
                kvm,
                cpu_virtualization,
                vsock,
                cores,
                memory_bytes,
                missing,
                relay,
                relay_enabled,
                qemu_folder_overridden,
                ssh_generator_masked,
                storage,
                bases,
                bases_known,
                unused_storage,
            } => Ok(HostFacts {
                architecture,
                kvm,
                cpu_virtualization: cpu_virtualization.filter(|flag| flag == "vmx" || flag == "svm"),
                vsock,
                cores,
                memory_bytes,
                missing,
                relay,
                relay_enabled,
                qemu_folder_overridden,
                ssh_generator_masked,
                storage: storage.map(|storage| Storage {
                    pool: storage.pool.as_str().to_owned(),
                    volume: storage.volume.get(),
                }),
                bases: bases
                    .into_iter()
                    .map(|facts| BaseOnHost {
                        number: facts.base.get(),
                        ready: facts.ready,
                        bytes: facts.referenced_bytes,
                        clones: facts.clones,
                    })
                    .collect(),
                bases_known,
                unused_storage: unused_storage.into_iter().map(|pool| pool.as_str().to_owned()).collect(),
            }),
            other => Err(unexpected(other)),
        }
    }

    async fn pools(&self, context: &RequestContext) -> Result<Vec<SandboxPool>, PortError> {
        Ok(self
            .storage
            .pools(context)
            .await?
            .into_iter()
            .filter_map(|pool| {
                let space = pool.space;
                Some(SandboxPool {
                    storage: Storage { volume: pool.volume?.get(), pool: pool.name },
                    health: health(pool.state).to_owned(),
                    used_bytes: space.map_or(pool.allocated_bytes, |space| space.used_bytes),
                    available_bytes: space
                        .map_or(pool.size_bytes.saturating_sub(pool.allocated_bytes), |space| {
                            space.available_bytes
                        }),
                })
            })
            .collect())
    }

    async fn install(&self, context: &RequestContext) -> Result<(), HostError> {
        let request = Request::StartPackages { task: PackageTask::InstallSandboxes, release: None };
        let id = match host_answer(call_raw(self.transport(), request, context).await?)? {
            Response::PackagesStarted { id } => id,
            other => return Err(unexpected(other).into()),
        };
        // apt records its run; looked at until it ends, for an hour at most.
        let deadline = tokio::time::Instant::now() + PACKAGES_TIMEOUT;
        loop {
            tokio::time::sleep(self.poll).await;
            let run = match call(self.transport(), Request::PackagesState {}, context).await? {
                Response::Packages { run, .. } => run,
                other => return Err(unexpected(other).into()),
            };
            match run {
                Some(run) if run.id == id && run.state == PackageRunState::Succeeded => return Ok(()),
                Some(run) if run.id == id && run.state == PackageRunState::Failed => {
                    return Err(HostError::Failed(run.error.unwrap_or_else(|| "apt failed".into())));
                }
                _ if tokio::time::Instant::now() > deadline => {
                    return Err(HostError::Failed("apt did not finish within an hour".into()));
                }
                _ => {}
            }
        }
    }

    async fn set_up_storage(&self, storage: &Storage, context: &RequestContext) -> Result<(), HostError> {
        let (pool, volume) = place(storage)?;
        match host_answer(
            call_raw(self.transport(), Request::SetUpSandboxStorage { pool, volume }, context).await?,
        )? {
            Response::Done => Ok(()),
            other => Err(unexpected(other).into()),
        }
    }

    async fn build_base(
        &self,
        storage: &Storage,
        number: u32,
        lines: &dyn Lines,
        context: &RequestContext,
    ) -> Result<BaseBuilt, HostError> {
        let (pool, volume) = place(storage)?;
        let request = Request::BuildSandboxBase { pool, volume, base: base(number)? };
        match host_answer(call_raw_reporting(self.transport(), request, &Forward(lines), context).await?)? {
            Response::SandboxBaseBuilt { built } => {
                Ok(BaseBuilt { debian: built.debian, kernel: built.kernel, bytes: built.referenced_bytes })
            }
            other => Err(unexpected(other).into()),
        }
    }

    async fn remove_base(
        &self,
        storage: &Storage,
        number: u32,
        context: &RequestContext,
    ) -> Result<(), HostError> {
        let (pool, volume) = place(storage)?;
        let request = Request::RemoveSandboxBase { pool, volume, base: base(number)? };
        match host_answer(call_raw(self.transport(), request, context).await?)? {
            Response::Done => Ok(()),
            other => Err(unexpected(other).into()),
        }
    }

    async fn remove_storage(
        &self,
        storage: &Storage,
        pool_gone: bool,
        context: &RequestContext,
    ) -> Result<(), HostError> {
        let (pool, volume) = place(storage)?;
        let request = Request::RemoveSandboxStorage { pool, volume, pool_gone };
        match host_answer(call_raw(self.transport(), request, context).await?)? {
            Response::Done => Ok(()),
            other => Err(unexpected(other).into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use zendiloos_agent_proto::{PackageRun, SandboxBaseBuilt, SandboxBaseFacts, SandboxStorage};
    use zendiloos_sim::SimulatedAgent;

    use super::*;
    use crate::agent::scripted::Scripted;

    fn tank() -> Storage {
        Storage { pool: "tank".into(), volume: 1 }
    }

    #[derive(Default)]
    struct Heard(Mutex<Vec<String>>);

    impl Lines for Heard {
        fn line(&self, line: &str) {
            self.0.lock().unwrap().push(line.to_owned());
        }
    }

    #[tokio::test]
    async fn the_facts_come_as_the_agent_found_them() {
        let agent = Scripted::answering([Response::SandboxHost {
            architecture: "arm64".into(),
            kvm: true,
            cpu_virtualization: Some("odd".into()),
            vsock: false,
            cores: 4,
            memory_bytes: 4 << 30,
            missing: vec!["virtiofsd".into()],
            relay: true,
            relay_enabled: false,
            qemu_folder_overridden: true,
            ssh_generator_masked: true,
            storage: Some(SandboxStorage {
                pool: PoolName::parse("tank").unwrap(),
                volume: VolumeNumber::new(1).unwrap(),
            }),
            bases: vec![SandboxBaseFacts {
                base: SandboxBase::new(3).unwrap(),
                ready: true,
                referenced_bytes: 9,
                clones: 2,
            }],
            bases_known: true,
            unused_storage: vec![PoolName::parse("cold").unwrap()],
        }]);
        let host = AgentSandboxes::new(Arc::new(agent));
        let facts = host.facts(&RequestContext::default()).await.unwrap();
        assert_eq!(facts.cpu_virtualization, None, "only the flags the agent names");
        assert_eq!(facts.storage, Some(tank()));
        assert_eq!(facts.bases, [BaseOnHost { number: 3, ready: true, bytes: 9, clones: 2 }]);
        assert!(!facts.installed() && facts.memory_low() && facts.architecture_supported());
        assert!(!facts.host_prepared(), "the relay is there and not enabled");
        assert_eq!(facts.unused_storage, ["cold"]);
    }

    #[tokio::test]
    async fn a_build_tells_its_lines_and_what_it_built() {
        let agent = Arc::new(Scripted::reporting(
            vec![Response::Output { line: "I: downloading packages with apt...".into() }],
            Response::SandboxBaseBuilt {
                built: SandboxBaseBuilt { debian: "13.2".into(), kernel: "6.12".into(), referenced_bytes: 5 },
            },
        ));
        let host = AgentSandboxes::new(agent.clone());
        let heard = Heard::default();
        let built = host.build_base(&tank(), 4, &heard, &RequestContext::default()).await.unwrap();
        assert_eq!(built, BaseBuilt { debian: "13.2".into(), kernel: "6.12".into(), bytes: 5 });
        assert_eq!(*heard.0.lock().unwrap(), ["I: downloading packages with apt..."]);
        assert_eq!(
            agent.only(),
            Request::BuildSandboxBase {
                pool: PoolName::parse("tank").unwrap(),
                volume: VolumeNumber::new(1).unwrap(),
                base: SandboxBase::new(4).unwrap()
            }
        );
        // Never a number the agent would refuse to read.
        assert!(matches!(
            host.build_base(&tank(), 0, &heard, &RequestContext::default()).await,
            Err(HostError::Port(_))
        ));
    }

    #[tokio::test]
    async fn refusals_and_failures_keep_the_agents_words() {
        let refusing = AgentSandboxes::new(Arc::new(Scripted::refusing(
            ErrorCode::Forbidden,
            "refused: base-1 is the system disk of 2 sandboxes",
        )));
        match refusing.remove_base(&tank(), 1, &RequestContext::default()).await {
            Err(HostError::Refused(reason)) => assert_eq!(reason, "base-1 is the system disk of 2 sandboxes"),
            other => panic!("{other:?}"),
        }
        let failing =
            AgentSandboxes::new(Arc::new(Scripted::refusing(ErrorCode::Failed, "zfs failed: busy")));
        assert!(matches!(
            failing.set_up_storage(&tank(), &RequestContext::default()).await,
            Err(HostError::Failed(reason)) if reason == "zfs failed: busy"
        ));
    }

    #[tokio::test]
    async fn installing_waits_for_apts_run() {
        let run = |state| PackageRun {
            id: "ab12".into(),
            task: PackageTask::InstallSandboxes,
            state,
            step: "install".into(),
            started_at: 1,
            finished_at: None,
            error: Some("E: Unable to fetch some archives".into()),
            release: None,
            report: None,
        };
        let agent = Arc::new(Scripted::answering([
            Response::PackagesStarted { id: "ab12".into() },
            Response::Packages {
                run: Some(run(PackageRunState::Running)),
                update: None,
                running_kernel: None,
            },
            Response::Packages {
                run: Some(run(PackageRunState::Failed)),
                update: None,
                running_kernel: None,
            },
        ]));
        let host = AgentSandboxes::new(agent.clone()).polling(Duration::from_millis(1));
        match host.install(&RequestContext::default()).await {
            Err(HostError::Failed(reason)) => assert!(reason.contains("Unable to fetch"), "{reason}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            agent.asked()[0],
            Request::StartPackages { task: PackageTask::InstallSandboxes, release: None }
        );
    }

    #[tokio::test]
    async fn against_the_simulation() {
        let sim = Arc::new(SimulatedAgent::new());
        let host = AgentSandboxes::new(sim.clone()).polling(Duration::from_millis(200));
        let context = RequestContext::default();
        assert!(!host.facts(&context).await.unwrap().installed());
        host.install(&context).await.unwrap();
        assert!(host.facts(&context).await.unwrap().installed());
        let pools = host.pools(&context).await.unwrap();
        let first = pools.first().expect("the simulation has a pool").storage.clone();
        host.set_up_storage(&first, &context).await.unwrap();
        let heard = Heard::default();
        host.build_base(&first, 1, &heard, &context).await.unwrap();
        assert!(heard.0.lock().unwrap().len() > 5);
        let facts = host.facts(&context).await.unwrap();
        assert_eq!(facts.storage, Some(first.clone()));
        assert_eq!(facts.bases.len(), 1);
        host.remove_base(&first, 1, &context).await.unwrap();
        assert!(host.facts(&context).await.unwrap().bases.is_empty());
        host.remove_storage(&first, false, &context).await.unwrap();
        assert_eq!(host.facts(&context).await.unwrap().storage, None);
        let refused = host.remove_storage(&first, false, &context).await;
        assert!(matches!(refused, Err(HostError::Refused(_))), "{refused:?}");
    }
}
