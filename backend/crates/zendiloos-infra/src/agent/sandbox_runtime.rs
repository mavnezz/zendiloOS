//! [`SandboxRuntime`] through the system agent: each sandbox becomes a
//! checked [`SandboxSpec`], with the guest's configuration made here from
//! `zendiloos-sandbox-proto`'s document (its name, the NAS's time zone, its
//! agent, the gateway's environment with a placeholder of its Anthropic
//! key's kind, and the command run at start) and its folder's share
//! located by id. libvirt's answers are read back here.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use zendiloos_agent_proto::{
    AgentTransport, AppFolder, ErrorCode, PoolName, Request, Response, SandboxBase, SandboxCheckpointAt,
    SandboxCid, SandboxFolder, SandboxGuestConfig, SandboxId, SandboxSpec, SandboxSpecFields, SandboxStorage,
    ShareName, SnapshotNote, UserName, VmUuid, VolumeNumber,
};
use zendiloos_kernel::{PortError, RequestContext};
use zendiloos_sandbox_proto::config::{self, GuestConfig};
use zendiloos_sandboxes::application::{
    DomainAgain, HostError, KeptOnHost, KeyRepository, RuntimeStats, SandboxRuntime, SandboxShares,
};
use zendiloos_sandboxes::domain::{AgentKind, Counters, Sandbox, Storage, note};

use super::{WHAT, agent_error, call, call_raw, refusal, unexpected};

/// The guest's account, as the base image has it.
const GUEST_ACCOUNT: &str = "agent";

pub struct AgentSandboxRuntime {
    transport: Arc<dyn AgentTransport>,
    shares: Arc<dyn SandboxShares>,
    /// What kind of key the sandbox's Anthropic key is: its placeholder is
    /// of the same kind.
    keys: Arc<dyn KeyRepository>,
    /// Its link names the NAS's time zone; `/etc/timezone` beside it.
    localtime: PathBuf,
    timezone: PathBuf,
}

impl AgentSandboxRuntime {
    pub fn new(
        transport: Arc<dyn AgentTransport>,
        shares: Arc<dyn SandboxShares>,
        keys: Arc<dyn KeyRepository>,
    ) -> Self {
        Self {
            transport,
            shares,
            keys,
            localtime: PathBuf::from("/etc/localtime"),
            timezone: PathBuf::from("/etc/timezone"),
        }
    }

    /// The time zone read elsewhere, for tests.
    pub fn time_zone_at(self, localtime: PathBuf, timezone: PathBuf) -> Self {
        Self { localtime, timezone, ..self }
    }

    /// The NAS's time zone as the time zone database names it: the link
    /// `/etc/localtime` into `/usr/share/zoneinfo`, else `/etc/timezone`,
    /// else UTC.
    fn time_zone(&self) -> String {
        let linked = std::fs::read_link(&self.localtime).ok().and_then(|target| {
            let target = target.to_string_lossy().into_owned();
            target.split_once("zoneinfo/").map(|(_, zone)| zone.to_owned())
        });
        let written = || {
            std::fs::read_to_string(&self.timezone)
                .ok()
                .and_then(|text| text.lines().next().map(|line| line.trim().to_owned()))
        };
        linked
            .filter(|zone| config::time_zone(zone))
            .or_else(|| written().filter(|zone| config::time_zone(zone)))
            .unwrap_or_else(|| "UTC".to_owned())
    }

    /// The guest's configuration document of `sandbox`. The gateway puts
    /// the sandbox's key in place of the placeholder whatever its kind,
    /// but Claude Code holds a token's placeholder only where its key is a
    /// token: it then talks as a subscription's client.
    async fn guest(&self, sandbox: &Sandbox) -> Result<SandboxGuestConfig, HostError> {
        let token = match sandbox.keys.anthropic {
            Some(id) => self.keys.find(id).await?.is_some_and(|key| key.kind.token()),
            None => false,
        };
        let document = GuestConfig {
            version: config::VERSION,
            name: sandbox.name.clone(),
            time_zone: self.time_zone(),
            account: GUEST_ACCOUNT.to_owned(),
            agent: match sandbox.agent {
                AgentKind::ClaudeCode => config::AgentKind::ClaudeCode,
                AgentKind::Codex => config::AgentKind::Codex,
                AgentKind::Opencode => config::AgentKind::Opencode,
                AgentKind::Shell => config::AgentKind::Shell,
            },
            environment: config::gateway_environment(token),
            run_at_start: sandbox.run_at_start.clone(),
        };
        let text = document.to_json().map_err(|e| invalid(&format!("guest configuration ({e})")))?;
        SandboxGuestConfig::parse(&text).map_err(|_| invalid("guest configuration"))
    }

    pub(super) async fn spec(&self, sandbox: &Sandbox, storage: &Storage) -> Result<SandboxSpec, HostError> {
        let (folder, checkpoint) = match &sandbox.folder {
            Some(folder) => {
                let share = self
                    .shares
                    .locate(folder.share_id)
                    .await?
                    .ok_or_else(|| HostError::Refused("the share of its folder is gone".into()))?;
                // A read-write folder's checkpoint before each start, also
                // one the agent makes with the machine.
                let checkpoint = (!folder.read_only)
                    .then(|| -> Result<SandboxCheckpointAt, HostError> {
                        Ok(SandboxCheckpointAt {
                            pool: PoolName::parse(&share.pool).map_err(|_| invalid("pool name"))?,
                            note: SnapshotNote::parse(&note(&sandbox.name)).map_err(|_| invalid("note"))?,
                        })
                    })
                    .transpose()?;
                let folder = SandboxFolder {
                    volume: VolumeNumber::new(share.volume).map_err(|_| invalid("volume number"))?,
                    share: ShareName::parse(&share.name).map_err(|_| invalid("share name"))?,
                    path: AppFolder::parse(&folder.path).map_err(|_| invalid("folder"))?,
                    read_only: folder.read_only,
                };
                (Some(folder), checkpoint)
            }
            None => (None, None),
        };
        let fields = SandboxSpecFields {
            id: sandbox_id(&sandbox.id)?,
            uuid: VmUuid::parse(&sandbox.uuid).map_err(|_| invalid("UUID"))?,
            storage: place(storage)?,
            base: SandboxBase::new(sandbox.base).map_err(|_| invalid("base image's number"))?,
            cid: SandboxCid::new(sandbox.cid).map_err(|_| invalid("vsock address"))?,
            vcpus: sandbox.resources.vcpus,
            memory_mib: sandbox.resources.memory_mib,
            system_gib: sandbox.resources.system_gib,
            home_gib: sandbox.resources.home_gib,
            account: UserName::parse(&sandbox.account).map_err(|_| invalid("account"))?,
            folder,
            autostart: sandbox.autostart,
            guest: self.guest(sandbox).await?,
            checkpoint,
        };
        SandboxSpec::new(fields).map_err(|e| invalid(&e.to_string()))
    }

    async fn done(&self, request: Request, context: &RequestContext) -> Result<(), HostError> {
        match host_answer(call_raw(self.transport.as_ref(), request, context).await?)? {
            Response::Done => Ok(()),
            other => Err(unexpected(other).into()),
        }
    }
}

pub(super) fn invalid(what: &str) -> HostError {
    HostError::Port(PortError::new(WHAT, format!("not a valid {what} for the agent")))
}

pub(super) fn host_answer(response: Response) -> Result<Response, HostError> {
    match response {
        Response::Error { code: ErrorCode::Forbidden | ErrorCode::Conflict, message } => {
            Err(HostError::Refused(refusal(&message)))
        }
        Response::Error { code: ErrorCode::Failed, message } => Err(HostError::Failed(message)),
        Response::Error { code, message } => Err(agent_error(code, &message).into()),
        other => Ok(other),
    }
}

fn place(storage: &Storage) -> Result<SandboxStorage, HostError> {
    Ok(SandboxStorage {
        pool: PoolName::parse(&storage.pool).map_err(|_| invalid("pool name"))?,
        volume: VolumeNumber::new(storage.volume).map_err(|_| invalid("volume number"))?,
    })
}

fn sandbox_id(id: &str) -> Result<SandboxId, HostError> {
    SandboxId::parse(id).map_err(|_| invalid("sandbox id"))
}

/// `virsh domstats` of the sandboxes: each one's counters, by id.
pub(crate) fn counters(text: &str) -> BTreeMap<String, Counters> {
    let mut all = BTreeMap::new();
    let mut current: Option<(String, Counters)> = None;
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("Domain: '").and_then(|rest| rest.strip_suffix('\'')) {
            all.extend(current.take());
            current = SandboxId::of_domain(name).map(|id| (id.as_str().to_owned(), Counters::default()));
            continue;
        }
        let Some((_, counters)) = current.as_mut() else { continue };
        let Some((key, value)) = line.trim().split_once('=') else { continue };
        let Ok(value) = value.parse::<u64>() else { continue };
        match key {
            "cpu.time" => counters.cpu_time_ns = Some(value),
            "balloon.current" => counters.memory_current_kib = Some(value),
            "balloon.available" => counters.memory_available_kib = Some(value),
            "balloon.usable" => counters.memory_usable_kib = Some(value),
            "balloon.unused" => counters.memory_unused_kib = Some(value),
            "balloon.rss" => counters.memory_rss_kib = Some(value),
            _ => {}
        }
    }
    all.extend(current);
    all
}

/// `virsh list --all` of the sandboxes: each one's state, by id.
pub(crate) fn states(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let _number = words.next()?;
            let id = SandboxId::of_domain(words.next()?)?;
            Some((id.as_str().to_owned(), words.collect::<Vec<_>>().join(" ")))
        })
        .collect()
}

#[async_trait]
impl SandboxRuntime for AgentSandboxRuntime {
    async fn create(
        &self,
        sandbox: &Sandbox,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<(), HostError> {
        let spec = self.spec(sandbox, storage).await?;
        self.done(Request::CreateSandbox { spec }, context).await
    }

    async fn define(
        &self,
        sandbox: &Sandbox,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<(), HostError> {
        let spec = self.spec(sandbox, storage).await?;
        self.done(Request::DefineSandbox { spec }, context).await
    }

    async fn start(
        &self,
        sandbox: &Sandbox,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<Option<String>, HostError> {
        let spec = self.spec(sandbox, storage).await?;
        match host_answer(call_raw(self.transport.as_ref(), Request::StartSandbox { spec }, context).await?)?
        {
            Response::SandboxStarted { checkpoint } => Ok(checkpoint.map(String::from)),
            // An agent of the release before checkpoints.
            Response::Done => Ok(None),
            other => Err(unexpected(other).into()),
        }
    }

    async fn define_again(
        &self,
        sandbox: &Sandbox,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<DomainAgain, HostError> {
        let spec = self.spec(sandbox, storage).await?;
        match host_answer(
            call_raw(self.transport.as_ref(), Request::DefineSandboxAgain { spec }, context).await?,
        )? {
            Response::SandboxDomainAgain { missing, .. } if !missing.is_empty() => {
                Ok(DomainAgain::DisksMissing(missing))
            }
            Response::SandboxDomainAgain { defined: true, .. } => Ok(DomainAgain::Defined),
            Response::SandboxDomainAgain { .. } => Ok(DomainAgain::There),
            other => Err(unexpected(other).into()),
        }
    }

    async fn stop(&self, id: &str, force: bool, context: &RequestContext) -> Result<(), HostError> {
        self.done(Request::StopSandbox { id: sandbox_id(id)?, force, unmark: false }, context).await
    }

    async fn stop_unrecorded(&self, id: &str, context: &RequestContext) -> Result<(), HostError> {
        self.done(Request::StopSandbox { id: sandbox_id(id)?, force: false, unmark: true }, context).await
    }

    async fn resume(&self, id: &str, context: &RequestContext) -> Result<(), HostError> {
        self.done(Request::ResumeSandbox { id: sandbox_id(id)? }, context).await
    }

    async fn reset(
        &self,
        sandbox: &Sandbox,
        storage: &Storage,
        context: &RequestContext,
    ) -> Result<(), HostError> {
        let spec = self.spec(sandbox, storage).await?;
        self.done(Request::ResetSandboxSystem { spec }, context).await
    }

    async fn remove(
        &self,
        id: &str,
        storage: &Storage,
        pool_gone: bool,
        context: &RequestContext,
    ) -> Result<(), HostError> {
        let request = Request::RemoveSandbox { id: sandbox_id(id)?, storage: place(storage)?, pool_gone };
        self.done(request, context).await
    }

    async fn stats(&self, context: &RequestContext) -> Result<RuntimeStats, PortError> {
        match call(self.transport.as_ref(), Request::SandboxStats {}, context).await? {
            Response::SandboxStats {
                virsh_list,
                domstats,
                given_bytes,
                memory_bytes,
                arc_min_bytes,
                kept,
            } => Ok(RuntimeStats {
                states: states(&virsh_list),
                kept: kept
                    .into_iter()
                    .map(|kept| KeptOnHost {
                        id: kept.id.as_str().to_owned(),
                        cid: kept.cid.get(),
                        name: kept.name,
                    })
                    .collect(),
                counters: counters(&domstats),
                given_bytes,
                memory_bytes,
                arc_min_bytes,
            }),
            other => Err(unexpected(other)),
        }
    }

    async fn serial_log(&self, id: &str, context: &RequestContext) -> Result<String, HostError> {
        match host_answer(
            call_raw(self.transport.as_ref(), Request::SandboxSerialLog { id: sandbox_id(id)? }, context)
                .await?,
        )? {
            Response::SandboxSerialLog { text } => Ok(text),
            other => Err(unexpected(other).into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_kernel::Timestamp;
    use zendiloos_sandboxes::application::ShareRef;
    use zendiloos_sandboxes::domain::{Folder, Record, Resources};
    use zendiloos_sim::SimulatedAgent;

    use zendiloos_sandboxes::domain::{KeyKind, SandboxKeys};
    use zendiloos_sandboxes::testing::MemoryKeys;

    use super::*;
    use crate::agent::scripted::Scripted;

    struct Projects;

    #[async_trait]
    impl SandboxShares for Projects {
        async fn locate(&self, share_id: i64) -> Result<Option<ShareRef>, PortError> {
            Ok((share_id == 7).then(|| ShareRef { name: "projects".into(), volume: 1, pool: "tank".into() }))
        }
    }

    fn sandbox() -> Sandbox {
        Sandbox {
            id: "0a1b2c3d4e5f".into(),
            name: "website".into(),
            agent: AgentKind::ClaudeCode,
            account: "alice".into(),
            folder: Some(Folder { share_id: 7, path: "web/site".into(), read_only: false }),
            resources: Resources::default(),
            autostart: true,
            keys: SandboxKeys::default(),
            run_at_start: None,
            checkpoints_keep: 10,
            openings: Vec::new(),
            cid: 1000,
            uuid: "8b45cec4-586f-4885-973a-9e24c63b82fe".into(),
            base: 1,
            record: Record::Ready,
            created_at: Timestamp::from_unix_seconds(1),
            started_at: None,
            stopped_at: None,
        }
    }

    fn tank() -> Storage {
        Storage { pool: "tank".into(), volume: 1 }
    }

    #[tokio::test]
    async fn the_agent_is_given_a_checked_spec_with_the_guests_configuration() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/usr/share/zoneinfo/Europe/Berlin", dir.path().join("localtime"))
            .unwrap();
        let agent = Arc::new(Scripted::answering([Response::SandboxStarted { checkpoint: None }]));
        let runtime =
            AgentSandboxRuntime::new(agent.clone(), Arc::new(Projects), Arc::new(MemoryKeys::default()))
                .time_zone_at(dir.path().join("localtime"), dir.path().join("timezone"));
        runtime.start(&sandbox(), &tank(), &RequestContext::default()).await.unwrap();
        let Request::StartSandbox { spec } = agent.only() else { panic!("not a start") };
        assert_eq!((spec.cid.get(), spec.base.get(), spec.vcpus, spec.memory_mib), (1000, 1, 2, 4096));
        let at = spec.checkpoint.clone().expect("a read-write folder's checkpoint at each start");
        assert_eq!((at.pool.as_str(), at.note.as_str()), ("tank", "sandbox website"));
        let folder = spec.folder.unwrap();
        assert_eq!(
            (folder.share.as_str(), folder.path.as_str(), folder.volume.get()),
            ("projects", "web/site", 1)
        );
        let guest = GuestConfig::parse(spec.guest.as_str().as_bytes()).unwrap();
        assert_eq!(
            (guest.name.as_str(), guest.time_zone.as_str(), guest.account.as_str()),
            ("website", "Europe/Berlin", "agent")
        );
        assert_eq!(guest.agent, config::AgentKind::ClaudeCode);
        assert_eq!(guest.environment["ANTHROPIC_BASE_URL"], "http://127.0.0.1:3129/anthropic");
        assert_eq!(guest.environment["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], "1");
        assert_eq!(guest.environment["ANTHROPIC_API_KEY"], "zendiloos-gateway");
        assert_eq!(guest.run_at_start, None);
        // No link: /etc/timezone, then UTC.
        std::fs::remove_file(dir.path().join("localtime")).unwrap();
        std::fs::write(dir.path().join("timezone"), "America/New_York\n").unwrap();
        assert_eq!(runtime.time_zone(), "America/New_York");
        std::fs::write(dir.path().join("timezone"), "../../etc/shadow\n").unwrap();
        assert_eq!(runtime.time_zone(), "UTC");
        // A share that is gone: refused before the agent is asked.
        let mut lost = sandbox();
        lost.folder.as_mut().unwrap().share_id = 8;
        assert!(matches!(
            runtime.start(&lost, &tank(), &RequestContext::default()).await,
            Err(HostError::Refused(_))
        ));
    }

    /// A sandbox given a subscription token: Claude Code holds a token's
    /// placeholder; OpenCode and the command run at start reach the guest.
    #[tokio::test]
    async fn the_guest_holds_a_placeholder_of_its_keys_kind() {
        let keys = Arc::new(MemoryKeys::default());
        let token = keys.add_key("Max", KeyKind::ClaudeToken, "sk-ant-oat01-SECRET");
        let agent = Arc::new(Scripted::answering([Response::Done, Response::Done]));
        let runtime = AgentSandboxRuntime::new(agent.clone(), Arc::new(Projects), keys.clone());
        let mut given = sandbox();
        given.agent = AgentKind::Opencode;
        given.keys.anthropic = Some(token);
        given.run_at_start = Some("opencode run 'tidy up'".into());
        runtime.define(&given, &tank(), &RequestContext::default()).await.unwrap();
        let Request::DefineSandbox { spec } = agent.only() else { panic!("not a definition") };
        let guest = GuestConfig::parse(spec.guest.as_str().as_bytes()).unwrap();
        assert_eq!(guest.agent, config::AgentKind::Opencode);
        assert_eq!(guest.environment["CLAUDE_CODE_OAUTH_TOKEN"], "zendiloos-gateway");
        assert!(!guest.environment.contains_key("ANTHROPIC_API_KEY"));
        assert_eq!(guest.run_at_start.as_deref(), Some("opencode run 'tidy up'"));
        assert!(!spec.guest.as_str().contains("SECRET"), "never a key in the guest's configuration");
    }

    #[test]
    fn libvirts_words_are_read_for_the_sandboxes_alone() {
        let list = " Id   Name                             State\n----\n 3    zendiloos-sandbox-0a1b2c3d4e5f   running\n \
                    -    zendiloos-sandbox-0a1b2c3d4e6f   shut off\n 4    zendiloos-0a1b2c3d4e5f   running\n";
        let states = states(list);
        assert_eq!(states.len(), 2);
        assert_eq!(states["0a1b2c3d4e6f"], "shut off");
        let stats = "Domain: 'zendiloos-sandbox-0a1b2c3d4e5f'\n  cpu.time=5\n  balloon.available=4194304\n  \
                     balloon.usable=3145728\n  balloon.rss=600000\nDomain: 'zendiloos-0a1b2c3d4e5f'\n  cpu.time=9\n";
        let counters = counters(stats);
        assert_eq!(counters.len(), 1);
        assert_eq!(counters["0a1b2c3d4e5f"].memory_used_bytes(), Some(1 << 30));
    }

    #[tokio::test]
    async fn against_the_simulation() {
        let sim = Arc::new(SimulatedAgent::new());
        let host =
            super::super::AgentSandboxes::new(sim.clone()).polling(std::time::Duration::from_millis(100));
        let context = RequestContext::default();
        use zendiloos_sandboxes::application::{Lines, SandboxHost};
        struct Quiet;
        impl Lines for Quiet {
            fn line(&self, _: &str) {}
        }
        host.install(&context).await.unwrap();
        let storage = host.pools(&context).await.unwrap()[0].storage.clone();
        host.set_up_storage(&storage, &context).await.unwrap();
        host.build_base(&storage, 1, &Quiet, &context).await.unwrap();
        let runtime =
            AgentSandboxRuntime::new(sim.clone(), Arc::new(Projects), Arc::new(MemoryKeys::default()));
        let mut box_ = sandbox();
        box_.folder = None;
        runtime.create(&box_, &storage, &context).await.unwrap();
        runtime.start(&box_, &storage, &context).await.unwrap();
        let stats = runtime.stats(&context).await.unwrap();
        assert_eq!(stats.power("0a1b2c3d4e5f"), zendiloos_sandboxes::domain::Power::Running);
        assert!(stats.counters.contains_key("0a1b2c3d4e5f"));
        assert!(runtime.serial_log("0a1b2c3d4e5f", &context).await.unwrap().contains("Linux"));
        let kept = KeptOnHost { id: "0a1b2c3d4e5f".into(), cid: 1000, name: Some("website".into()) };
        assert_eq!(stats.kept, [kept]);
        assert!(matches!(runtime.resume("0a1b2c3d4e5f", &context).await, Err(HostError::Refused(_))));
        runtime.stop("0a1b2c3d4e5f", false, &context).await.unwrap();
        runtime.remove("0a1b2c3d4e5f", &storage, false, &context).await.unwrap();
        let stats = runtime.stats(&context).await.unwrap();
        assert!(stats.states.is_empty() && stats.kept.is_empty());
    }

    /// One no record knows is shut down and does not start with the machine
    /// again; an ordinary stop leaves that as it is.
    #[tokio::test]
    async fn only_a_stop_of_one_unrecorded_takes_its_start_with_the_machine() {
        let agent = Arc::new(Scripted::answering([Response::Done, Response::Done]));
        let runtime =
            AgentSandboxRuntime::new(agent.clone(), Arc::new(Projects), Arc::new(MemoryKeys::default()));
        let context = RequestContext::default();
        runtime.stop("0a1b2c3d4e5f", true, &context).await.unwrap();
        runtime.stop_unrecorded("0a1b2c3d4e5f", &context).await.unwrap();
        let id = SandboxId::parse("0a1b2c3d4e5f").unwrap();
        assert_eq!(
            agent.asked(),
            [
                Request::StopSandbox { id: id.clone(), force: true, unmark: false },
                Request::StopSandbox { id, force: false, unmark: true },
            ]
        );
    }
}
