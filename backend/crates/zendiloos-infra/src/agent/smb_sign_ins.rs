use std::sync::Arc;

use async_trait::async_trait;
use zendiloos_agent_proto::{
    AgentTransport, MAX_SMB_CLIENT_RANGES, Request, Response, SmbClientRange, SmbClientRanges,
    SmbSignInPosition,
};
use zendiloos_identity::application::ports::{SmbFailure, SmbFailures, SmbRefusal, SmbSignIns};
use zendiloos_identity::domain::{AccountName, AddressRange};
use zendiloos_kernel::{PortError, RequestContext, Timestamp};

use super::{WHAT, call, expect_done, unexpected};

/// [`SmbSignIns`] through the agent, which reads Samba's log and writes
/// its configuration.
pub struct AgentSmbSignIns {
    transport: Arc<dyn AgentTransport>,
}

impl AgentSmbSignIns {
    pub fn new(transport: Arc<dyn AgentTransport>) -> Self {
        Self { transport }
    }
}

/// The first [`MAX_SMB_CLIENT_RANGES`]: Samba goes through all of them for
/// every connection.
fn ranges(ranges: &[AddressRange]) -> Result<SmbClientRanges, PortError> {
    if ranges.len() > MAX_SMB_CLIENT_RANGES {
        tracing::warn!(
            blocked = ranges.len(),
            most = MAX_SMB_CLIENT_RANGES,
            "too many addresses for SMB: the rest is refused by the web interface only"
        );
    }
    // Both sides follow the same rules; a failure here is a bug.
    let ranges = ranges
        .iter()
        .take(MAX_SMB_CLIENT_RANGES)
        .map(|range| SmbClientRange::new(range.network(), range.prefix()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| PortError::new(WHAT, e))?;
    SmbClientRanges::new(ranges).map_err(|e| PortError::new(WHAT, e))
}

#[async_trait]
impl SmbSignIns for AgentSmbSignIns {
    async fn refuse(&self, refusal: &SmbRefusal, close: &[AddressRange]) -> Result<(), PortError> {
        let request = Request::RefuseSmbClients {
            refused: ranges(&refusal.refused)?,
            except: ranges(&refusal.allowed)?,
            close: ranges(close)?,
        };
        expect_done(self.transport.as_ref(), request, &RequestContext::default()).await
    }

    async fn failures(&self, after: Option<&str>) -> Result<SmbFailures, PortError> {
        // One that cannot be read is none: it goes on with what comes next.
        let after = after.and_then(|after| {
            serde_json::from_str::<SmbSignInPosition>(after)
                .inspect_err(|error| tracing::warn!(%error, "up to where SMB's log was read is lost"))
                .ok()
        });
        let request = Request::SmbSignInFailures { after };
        match call(self.transport.as_ref(), request, &RequestContext::default()).await? {
            Response::SmbSignInFailures { failures, position } => Ok(SmbFailures {
                failures: failures
                    .into_iter()
                    .filter_map(|failure| {
                        Some(SmbFailure {
                            address: failure.address,
                            account: AccountName::parse(failure.account.as_str()).ok()?,
                            at: Timestamp::from_unix_seconds(failure.at),
                            count: failure.count,
                        })
                    })
                    .collect(),
                position: serde_json::to_string(&position).map_err(|e| PortError::new(WHAT, e))?,
            }),
            other => Err(unexpected(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_sim::SimulatedAgent;

    use super::*;

    fn range(text: &str) -> AddressRange {
        AddressRange::parse(text).unwrap()
    }

    #[tokio::test]
    async fn blocks_become_agent_requests() {
        let agent = Arc::new(SimulatedAgent::new());
        let smb = AgentSmbSignIns::new(agent.clone());
        let refusal = SmbRefusal {
            refused: vec![range("192.0.2.7"), range("2001:db8:1::/64")],
            allowed: vec![range("192.168.1.0/24")],
        };

        smb.refuse(&refusal, &[range("192.0.2.7")]).await.unwrap();

        let sent = |address: &str, prefix| SmbClientRange::new(address.parse().unwrap(), prefix).unwrap();
        let list = |ranges: Vec<SmbClientRange>| SmbClientRanges::new(ranges).unwrap();
        assert_eq!(
            agent.received(),
            [Request::RefuseSmbClients {
                refused: list(vec![sent("192.0.2.7", 32), sent("2001:db8:1::", 64)]),
                except: list(vec![sent("192.168.1.0", 24)]),
                close: list(vec![sent("192.0.2.7", 32)]),
            }]
        );
    }

    #[tokio::test]
    async fn more_than_samba_takes_are_cut_not_refused() {
        let agent = Arc::new(SimulatedAgent::new());
        let many = (0..u32::try_from(MAX_SMB_CLIENT_RANGES).unwrap() + 5)
            .map(|i| AddressRange::single(std::net::IpAddr::from((0x0a00_0000 + i).to_be_bytes())))
            .collect();
        let refusal = SmbRefusal { refused: many, allowed: vec![] };
        AgentSmbSignIns::new(agent.clone()).refuse(&refusal, &[]).await.unwrap();
        let Request::RefuseSmbClients { refused, .. } = &agent.received()[0] else {
            panic!("another request")
        };
        assert_eq!(refused.as_slice().len(), MAX_SMB_CLIENT_RANGES);
        assert_eq!(refused.as_slice()[0].to_string(), "10.0.0.0", "the first are the most important");
    }

    #[tokio::test]
    async fn failures_come_once_with_the_position_kept() {
        let agent = Arc::new(SimulatedAgent::new());
        let smb = AgentSmbSignIns::new(agent.clone());
        let start = smb.failures(None).await.unwrap();
        assert!(start.failures.is_empty());

        agent.fail_smb_sign_in("192.0.2.7".parse().unwrap(), "anna", 1000, 3);
        let found = smb.failures(Some(&start.position)).await.unwrap();
        assert_eq!(
            found.failures,
            [SmbFailure {
                address: "192.0.2.7".parse().unwrap(),
                account: AccountName::parse("anna").unwrap(),
                at: Timestamp::from_unix_seconds(1000),
                count: 3
            }]
        );
        assert!(smb.failures(Some(&found.position)).await.unwrap().failures.is_empty());
        let lost = smb.failures(Some("not a position")).await.unwrap();
        assert!(lost.failures.is_empty(), "from now on, as at the first start");
    }
}
