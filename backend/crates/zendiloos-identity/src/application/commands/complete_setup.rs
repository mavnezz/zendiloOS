use std::sync::Arc;

use zendiloos_kernel::{AuditEntry, Outcome, RequestContext, Secret};

use crate::application::context::Context;
use crate::application::{IdentityError, SignedIn};
use crate::domain::{AccountName, AuditAction, NewAccount, NewPassword, Role, is_own_network};

pub struct SetupInput {
    /// The code shown on the console; none for an open setup.
    pub setup_code: Option<Secret>,
    pub name: String,
    pub password: Secret,
}

/// Command: creates the first administrator, which completes the initial
/// setup, and signs them in. Requires the setup code shown on the console;
/// an open setup (a machine installed from the ISO) asks for none, but only
/// from the NAS's own network.
#[derive(Clone)]
pub struct CompleteSetup {
    context: Arc<Context>,
}

impl CompleteSetup {
    pub(crate) fn new(context: Arc<Context>) -> Self {
        Self { context }
    }

    pub async fn execute(
        &self,
        input: SetupInput,
        request: &RequestContext,
    ) -> Result<SignedIn, IdentityError> {
        let c = &self.context;
        let now = c.now();
        let audit = |outcome| AuditEntry::new(now, AuditAction::Setup.as_str(), outcome, request);

        let keys = c.throttle_keys(request, None).await;
        let attempt = c.begin_attempt(keys, request, now).await?;
        // One setup at a time: another of the same name would take over the
        // user this one makes, and remove it as it loses the race.
        let _changes = c.changes.lock().await;
        if c.ports.accounts.any_admin().await? {
            return Err(IdentityError::SetupCompleted);
        }

        let open = c.ports.setup_codes.is_open().await?;
        if open {
            // Behind nginx the address is the connection's own (X-Real-IP is
            // set by nginx, never passed on from the client).
            if !request.client_ip.is_some_and(is_own_network) {
                attempt.failed(request).await?;
                c.audit(audit(Outcome::Failure).reason("open_setup_from_elsewhere")).await?;
                return Err(IdentityError::SetupNotLocal);
            }
        } else {
            let code = c.ports.setup_codes.current().await?;
            let given = input.setup_code.as_ref().map(Secret::expose);
            if !code.zip(given).is_some_and(|(code, given)| code.matches(given)) {
                attempt.failed(request).await?;
                c.audit(audit(Outcome::Failure).reason("wrong_setup_code")).await?;
                return Err(IdentityError::InvalidSetupCode);
            }
        }
        drop(attempt);

        let name = AccountName::parse(input.name.trim())?;
        let policy = c.ports.accounts.password_policy().await?;
        let password = NewPassword::parse(input.password, &name, &policy)?;
        let creation = c.provision_user(&name, password.secret(), request).await?;
        let created = async {
            let password_hash = c.ports.hasher.hash(password.secret()).await?;
            let new_account = NewAccount {
                name: name.clone(),
                full_name: None,
                description: None,
                email: None,
                role: Role::Admin,
                password_hash,
                password_change_required: false,
                password_locked: false,
                created_at: now,
            };
            // `None`: another setup won the race.
            c.ports.accounts.create_first_admin(new_account).await?.ok_or(IdentityError::SetupCompleted)
        }
        .await;
        let account = match created {
            Ok(account) => account,
            Err(error) => {
                c.unprovision_user(&name, creation, request).await;
                return Err(error);
            }
        };

        c.ports.setup_codes.consume().await?;
        c.ports.setup_codes.close().await?;
        let mut entry = audit(Outcome::Success).by(&account.actor());
        if open {
            entry = entry.reason("open_setup");
        }
        c.audit(entry).await?;
        c.start_session(&account, request, now).await
    }
}
