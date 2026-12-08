//! [`CheckpointHost`] through the system agent: a sandbox's checkpoints are
//! its folder's share's snapshots, taken, listed and released by the agent,
//! which also reads what changed since one (`zfs diff`) and copies the
//! folder back from one in a unit of its own.

use std::sync::Arc;

use async_trait::async_trait;
use zendiloos_agent_proto::{
    AgentTransport, AppFolder, CheckpointWhy as ProtoWhy, PoolName, Request, Response, SandboxChangeKind,
    SandboxId, SandboxShare, ShareName, SnapshotLabel, SnapshotNote, VolumeNumber,
};
use zendiloos_kernel::{RequestContext, Timestamp};
use zendiloos_sandboxes::application::{CheckpointFound, CheckpointHost, FolderPlace, HostError, Undone};
use zendiloos_sandboxes::domain::{Change, ChangeKind, Changes, CheckpointWhy, Sandbox, note};

use super::sandbox_runtime::{host_answer, invalid};
use super::{call_raw, unexpected};

pub struct AgentCheckpoints {
    transport: Arc<dyn AgentTransport>,
}

impl AgentCheckpoints {
    pub fn new(transport: Arc<dyn AgentTransport>) -> Self {
        Self { transport }
    }

    async fn ask(&self, request: Request, context: &RequestContext) -> Result<Response, HostError> {
        host_answer(call_raw(self.transport.as_ref(), request, context).await?)
    }
}

fn share(place: &FolderPlace) -> Result<SandboxShare, HostError> {
    Ok(SandboxShare {
        pool: PoolName::parse(&place.pool).map_err(|_| invalid("pool name"))?,
        volume: VolumeNumber::new(place.volume).map_err(|_| invalid("volume number"))?,
        share: ShareName::parse(&place.share).map_err(|_| invalid("share name"))?,
    })
}

fn label(text: &str) -> Result<SnapshotLabel, HostError> {
    SnapshotLabel::parse(text).map_err(|_| invalid("checkpoint's label"))
}

fn sandbox_id(id: &str) -> Result<SandboxId, HostError> {
    SandboxId::parse(id).map_err(|_| invalid("sandbox id"))
}

fn why_of(why: ProtoWhy) -> CheckpointWhy {
    match why {
        ProtoWhy::Start => CheckpointWhy::Start,
        ProtoWhy::Hand => CheckpointWhy::Hand,
        ProtoWhy::Undo => CheckpointWhy::Undo,
    }
}

#[async_trait]
impl CheckpointHost for AgentCheckpoints {
    async fn take(
        &self,
        sandbox: &Sandbox,
        place: &FolderPlace,
        why: CheckpointWhy,
        context: &RequestContext,
    ) -> Result<String, HostError> {
        let request = Request::CheckpointSandbox {
            sandbox: sandbox_id(&sandbox.id)?,
            share: share(place)?,
            why: match why {
                CheckpointWhy::Start => ProtoWhy::Start,
                CheckpointWhy::Hand => ProtoWhy::Hand,
                CheckpointWhy::Undo => ProtoWhy::Undo,
            },
            note: SnapshotNote::parse(&note(&sandbox.name)).map_err(|_| invalid("note"))?,
        };
        match self.ask(request, context).await? {
            Response::SandboxCheckpoint { label } => Ok(label.into()),
            other => Err(unexpected(other).into()),
        }
    }

    async fn list(
        &self,
        place: &FolderPlace,
        context: &RequestContext,
    ) -> Result<Vec<CheckpointFound>, HostError> {
        match self.ask(Request::SandboxCheckpoints { share: share(place)? }, context).await? {
            Response::SandboxCheckpoints { checkpoints } => Ok(checkpoints
                .into_iter()
                .map(|found| CheckpointFound {
                    label: found.label.into(),
                    taken_at: Timestamp::from_unix_seconds(found.created),
                    used_bytes: found.used_bytes,
                    sandbox: found.sandbox.as_str().to_owned(),
                    why: found.why.map(why_of),
                })
                .collect()),
            other => Err(unexpected(other).into()),
        }
    }

    async fn release(
        &self,
        id: &str,
        place: &FolderPlace,
        checkpoint: &str,
        context: &RequestContext,
    ) -> Result<(), HostError> {
        let request = Request::ReleaseSandboxCheckpoint {
            sandbox: sandbox_id(id)?,
            share: share(place)?,
            label: label(checkpoint)?,
        };
        match self.ask(request, context).await? {
            Response::Done => Ok(()),
            other => Err(unexpected(other).into()),
        }
    }

    async fn changes(
        &self,
        place: &FolderPlace,
        checkpoint: &str,
        limit: u32,
        context: &RequestContext,
    ) -> Result<Changes, HostError> {
        let request = Request::SandboxChanges {
            share: share(place)?,
            label: label(checkpoint)?,
            folder: AppFolder::parse(&place.path).map_err(|_| invalid("folder"))?,
            limit,
        };
        match self.ask(request, context).await? {
            Response::SandboxChanges { changes, total, more } => Ok(Changes {
                changes: changes
                    .into_iter()
                    .map(|change| Change {
                        kind: match change.kind {
                            SandboxChangeKind::Added => ChangeKind::Added,
                            SandboxChangeKind::Changed => ChangeKind::Changed,
                            SandboxChangeKind::Removed => ChangeKind::Removed,
                            SandboxChangeKind::Renamed => ChangeKind::Renamed,
                        },
                        path: change.path,
                        to: change.to,
                        folder: change.folder,
                    })
                    .collect(),
                total,
                more,
            }),
            other => Err(unexpected(other).into()),
        }
    }

    async fn undo(
        &self,
        id: &str,
        place: &FolderPlace,
        checkpoint: &str,
        context: &RequestContext,
    ) -> Result<Undone, HostError> {
        let request = Request::UndoSandboxFolder {
            sandbox: sandbox_id(id)?,
            share: share(place)?,
            label: label(checkpoint)?,
            folder: AppFolder::parse(&place.path).map_err(|_| invalid("folder"))?,
        };
        match self.ask(request, context).await? {
            Response::SandboxFolderUndone { written, removed, kept } => Ok(Undone { written, removed, kept }),
            other => Err(unexpected(other).into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_agent_proto::{ErrorCode, SandboxChange, SandboxCheckpointFacts};
    use zendiloos_sandboxes::domain::{AgentKind, Record, Resources};
    use zendiloos_sim::SimulatedAgent;

    use super::*;
    use crate::agent::scripted::Scripted;

    fn website() -> Sandbox {
        Sandbox {
            id: "0a1b2c3d4e5f".into(),
            name: "website".into(),
            agent: AgentKind::Shell,
            account: "alice".into(),
            folder: None,
            resources: Resources::default(),
            autostart: false,
            keys: Default::default(),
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

    fn projects() -> FolderPlace {
        FolderPlace { pool: "tank".into(), volume: 1, share: "projects".into(), path: "web/site".into() }
    }

    #[tokio::test]
    async fn the_agent_is_asked_for_the_shares_snapshots_of_the_folder() {
        let label = SnapshotLabel::parse("zdl-2026-12-07_10.00.00").unwrap();
        let agent = Arc::new(Scripted::answering([
            Response::SandboxCheckpoint { label: label.clone() },
            Response::SandboxCheckpoints {
                checkpoints: vec![SandboxCheckpointFacts {
                    label: label.clone(),
                    created: 1_796_000_000,
                    used_bytes: 4096,
                    sandbox: SandboxId::parse("0a1b2c3d4e5f").unwrap(),
                    why: Some(ProtoWhy::Hand),
                }],
            },
            Response::SandboxChanges {
                changes: vec![SandboxChange {
                    kind: SandboxChangeKind::Renamed,
                    path: "a".into(),
                    to: Some("b".into()),
                    folder: false,
                }],
                total: 7,
                more: true,
            },
            Response::SandboxFolderUndone { written: 3, removed: 1, kept: 9 },
            Response::Done,
        ]));
        let host = AgentCheckpoints::new(agent.clone());
        let context = RequestContext::default();
        let taken = host.take(&website(), &projects(), CheckpointWhy::Hand, &context).await.unwrap();
        assert_eq!(taken, label.as_str());
        let listed = host.list(&projects(), &context).await.unwrap();
        assert_eq!(
            (listed[0].sandbox.as_str(), listed[0].why, listed[0].taken_at.unix_seconds()),
            ("0a1b2c3d4e5f", Some(CheckpointWhy::Hand), 1_796_000_000)
        );
        let changes = host.changes(&projects(), label.as_str(), 10, &context).await.unwrap();
        assert_eq!((changes.total, changes.more, changes.changes[0].kind), (7, true, ChangeKind::Renamed));
        let undone = host.undo("0a1b2c3d4e5f", &projects(), label.as_str(), &context).await.unwrap();
        assert_eq!(undone, Undone { written: 3, removed: 1, kept: 9 });
        host.release("0a1b2c3d4e5f", &projects(), label.as_str(), &context).await.unwrap();
        let asked = agent.asked();
        let Request::CheckpointSandbox { note, why, share, .. } = &asked[0] else { panic!("{asked:?}") };
        assert_eq!(
            (note.as_str(), *why, share.share.as_str()),
            ("sandbox website", ProtoWhy::Hand, "projects")
        );
        let Request::SandboxChanges { folder, limit, .. } = &asked[2] else { panic!("{asked:?}") };
        assert_eq!((folder.as_str(), *limit), ("web/site", 10));
        assert!(matches!(asked[3], Request::UndoSandboxFolder { .. }));
        // A label that is none of ours never reaches the agent.
        assert!(host.changes(&projects(), "-rf", 10, &context).await.is_err());
        assert_eq!(agent.asked().len(), 5);
    }

    #[tokio::test]
    async fn a_refusal_is_the_hosts() {
        let agent = Arc::new(Scripted::refusing(ErrorCode::Conflict, "refused: taken"));
        let host = AgentCheckpoints::new(agent);
        let taken = host.take(&website(), &projects(), CheckpointWhy::Hand, &RequestContext::default()).await;
        assert!(matches!(taken, Err(HostError::Refused(_))), "{taken:?}");
    }

    #[tokio::test]
    async fn against_the_simulation() {
        let sim = Arc::new(SimulatedAgent::new());
        let context = RequestContext::default();
        let made = sim
            .call(
                Request::CreateShare {
                    pool: PoolName::parse("tank").unwrap(),
                    volume: VolumeNumber::new(1).unwrap(),
                    name: ShareName::parse("media").unwrap(),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(made, Response::Done);
        let place =
            FolderPlace { pool: "tank".into(), volume: 1, share: "media".into(), path: "work".into() };
        let host = AgentCheckpoints::new(sim);
        let first = host.take(&website(), &place, CheckpointWhy::Hand, &context).await.unwrap();
        let second = host.take(&website(), &place, CheckpointWhy::Undo, &context).await.unwrap();
        assert_ne!(first, second, "the next second's label");
        let listed = host.list(&place, &context).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert!(host.release("0a1b2c3d4e6f", &place, &first, &context).await.is_err(), "another's");
        host.release("0a1b2c3d4e5f", &place, &first, &context).await.unwrap();
        assert_eq!(host.list(&place, &context).await.unwrap().len(), 1);
        assert_eq!(host.changes(&place, &second, 2, &context).await.unwrap().changes.len(), 2);
        assert_eq!(host.undo("0a1b2c3d4e5f", &place, &second, &context).await.unwrap().kept, 40);
    }
}
