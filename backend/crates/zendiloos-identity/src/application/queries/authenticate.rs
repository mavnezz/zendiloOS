use std::sync::Arc;

use zendiloos_kernel::{Secret, constant_time_eq};

use crate::application::context::{Context, summary};
use crate::application::{AuthContext, Credentials, IdentityError, SessionProof};
use crate::domain::Session;

/// Query: resolves what a request shows of its session to the signed-in
/// account.
///
/// Not entirely free of side effects: it keeps an active session alive and
/// removes one that has ended.
#[derive(Clone)]
pub struct Authenticate {
    context: Arc<Context>,
}

impl Authenticate {
    pub(crate) fn new(context: Arc<Context>) -> Self {
        Self { context }
    }

    /// For a request: the caller counts as active, which keeps the session
    /// alive.
    pub async fn execute(&self, credentials: &Credentials) -> Result<AuthContext, IdentityError> {
        self.resolve(credentials, true).await
    }

    /// For long-lived connections that only check the session is still
    /// valid: does not count as activity, so an open page alone does not
    /// keep a session alive.
    pub async fn verify(&self, credentials: &Credentials) -> Result<AuthContext, IdentityError> {
        self.resolve(credentials, false).await
    }

    async fn resolve(&self, credentials: &Credentials, touch: bool) -> Result<AuthContext, IdentityError> {
        let c = &self.context;
        let now = c.now();
        let policy = &c.session_policy().await?;
        let sessions = &c.ports.sessions;

        let hash = c.ports.tokens.digest(&credentials.token);
        let session = sessions.find_by_token_hash(&hash).await?.ok_or(IdentityError::Unauthenticated)?;
        // Before anything else: whoever has the cookie alone neither gets in
        // nor keeps the session alive.
        if !proven(&session, &credentials.proof) {
            return Err(IdentityError::Unauthenticated);
        }
        if !session.is_active(now, policy) {
            sessions.delete(session.id).await?;
            return Err(IdentityError::Unauthenticated);
        }
        let account = match c.ports.accounts.find_by_id(session.account_id).await? {
            Some(account) if !account.disabled => account,
            _ => {
                sessions.delete(session.id).await?;
                return Err(IdentityError::Unauthenticated);
            }
        };
        if touch && session.needs_touch(now, policy) {
            sessions.touch(session.id, now).await?;
        }

        Ok(AuthContext { session_id: session.id, expires_at: session.expires_at, account: summary(&account) })
    }
}

/// Whether the request knows the session's second secret. An empty one
/// (never issued) proves nothing.
fn proven(session: &Session, proof: &SessionProof) -> bool {
    let (expected, sent): (&Secret, &Secret) = match proof {
        SessionProof::CsrfToken(sent) => (&session.csrf_token, sent),
        SessionProof::LinkToken(sent) => (&session.link_token, sent),
    };
    !expected.expose().is_empty() && constant_time_eq(sent.expose().as_bytes(), expected.expose().as_bytes())
}
