//! What this context needs from the outside world.

use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use zendiloos_kernel::{Actor, PortError, RequestContext, Secret, Timestamp};

use crate::domain::{
    Account, AccountId, AccountName, AddressRange, BlockedAddress, Group, GroupId, GroupName, NewAccount,
    NewGroup, NewSession, PasswordHash, PasswordPolicy, Preferences, RecoveryHash, SecuritySettings, Session,
    SessionDetails, SessionId, SetupCode, TokenHash, TotpSecret, TwoFactor,
};

#[async_trait]
pub trait AccountRepository: Send + Sync {
    async fn any_admin(&self) -> Result<bool, PortError>;

    async fn find_by_id(&self, id: AccountId) -> Result<Option<Account>, PortError>;

    async fn find_by_name(&self, name: &AccountName) -> Result<Option<Account>, PortError>;

    /// Stores `account` only if no administrator exists yet, atomically, so
    /// two concurrent setups cannot both succeed. `None` if one existed.
    async fn create_first_admin(&self, account: NewAccount) -> Result<Option<Account>, PortError>;

    /// Replaces the password hash and clears `password_change_required`.
    async fn update_password(
        &self,
        id: AccountId,
        hash: &PasswordHash,
        at: Timestamp,
    ) -> Result<(), PortError>;

    /// All accounts, ordered by name.
    async fn list(&self) -> Result<Vec<Account>, PortError>;

    /// `None` if the name is taken.
    async fn create(&self, account: NewAccount) -> Result<Option<Account>, PortError>;

    /// Stores full name, role, `disabled` and `updated_at` of `account`.
    async fn update(&self, account: &Account) -> Result<(), PortError>;

    /// Replaces the password hash and sets `password_change_required`.
    async fn reset_password(
        &self,
        id: AccountId,
        hash: &PasswordHash,
        at: Timestamp,
    ) -> Result<(), PortError>;

    /// Deletes the account with its sessions and group memberships.
    async fn delete(&self, id: AccountId) -> Result<(), PortError>;

    /// The account must choose a new password at its next login.
    async fn require_password_change(&self, id: AccountId) -> Result<(), PortError>;

    /// The password policy; the defaults until an administrator sets one.
    async fn password_policy(&self) -> Result<PasswordPolicy, PortError>;

    async fn set_password_policy(&self, policy: &PasswordPolicy) -> Result<(), PortError>;
}

#[async_trait]
pub trait GroupRepository: Send + Sync {
    /// All groups, ordered by name.
    async fn list(&self) -> Result<Vec<Group>, PortError>;

    async fn find_by_id(&self, id: GroupId) -> Result<Option<Group>, PortError>;

    /// `None` if the name is taken.
    async fn create(&self, group: NewGroup) -> Result<Option<Group>, PortError>;

    /// Stores description, members and `updated_at` of `group`.
    async fn update(&self, group: &Group) -> Result<(), PortError>;

    async fn delete(&self, id: GroupId) -> Result<(), PortError>;
}

/// Whether a name could be used on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Creation {
    Created,
    /// One made through this port before, which no account or group has,
    /// was taken over with its ID, which files on the pools have: it is not
    /// for a failed creation to remove.
    TakenOver,
    /// The operating system already has a user or group of that name.
    NameTaken,
}

/// The Linux users and groups behind accounts and groups, and their Samba
/// entries; needs the privileged agent. Only users and groups created
/// through this port can be changed through it.
#[async_trait]
pub trait SystemAccounts: Send + Sync {
    async fn create_user(&self, name: &AccountName, context: &RequestContext) -> Result<Creation, PortError>;

    async fn delete_user(&self, name: &AccountName, context: &RequestContext) -> Result<(), PortError>;

    /// The password for SMB. The web login keeps its own hash.
    async fn set_password(
        &self,
        name: &AccountName,
        password: &Secret,
        context: &RequestContext,
    ) -> Result<(), PortError>;

    async fn set_enabled(
        &self,
        name: &AccountName,
        enabled: bool,
        context: &RequestContext,
    ) -> Result<(), PortError>;

    async fn create_group(&self, name: &GroupName, context: &RequestContext) -> Result<Creation, PortError>;

    async fn delete_group(&self, name: &GroupName, context: &RequestContext) -> Result<(), PortError>;

    async fn set_group_members(
        &self,
        group: &GroupName,
        members: &[AccountName],
        context: &RequestContext,
    ) -> Result<(), PortError>;
}

#[async_trait]
pub trait SessionRepository: Send + Sync {
    async fn create(&self, session: NewSession) -> Result<SessionId, PortError>;

    async fn find_by_token_hash(&self, hash: &TokenHash) -> Result<Option<Session>, PortError>;

    async fn touch(&self, id: SessionId, at: Timestamp) -> Result<(), PortError>;

    async fn delete(&self, id: SessionId) -> Result<(), PortError>;

    /// Ends every session of `account` except `keep`. Returns how many ended.
    async fn delete_others(&self, account: AccountId, keep: SessionId) -> Result<u64, PortError>;

    /// Ends every session of `account`. Returns how many ended.
    async fn delete_all(&self, account: AccountId) -> Result<u64, PortError>;

    /// Removes sessions past their lifetime or idle for `idle_timeout`.
    async fn delete_inactive(&self, now: Timestamp, idle_timeout: Duration) -> Result<u64, PortError>;

    /// Every stored session, newest first; ended ones may be among them.
    async fn list(&self) -> Result<Vec<SessionDetails>, PortError>;
}

/// The settings of [`SecuritySettings`] and the addresses refused.
#[async_trait]
pub trait SecurityRepository: Send + Sync {
    /// The defaults until an administrator sets them.
    async fn settings(&self) -> Result<SecuritySettings, PortError>;

    async fn save_settings(&self, settings: &SecuritySettings) -> Result<(), PortError>;

    /// Every block, the newest first; those that are over may be among them.
    async fn blocked(&self) -> Result<Vec<BlockedAddress>, PortError>;

    /// Adds `block`, or replaces the one for the same range.
    async fn block(&self, block: &BlockedAddress) -> Result<(), PortError>;

    /// `false` if `range` was not blocked.
    async fn unblock(&self, range: &AddressRange) -> Result<bool, PortError>;

    /// Removes blocks that are over. Returns how many.
    async fn delete_expired(&self, now: Timestamp) -> Result<u64, PortError>;

    /// Up to where the failures over SMB were read ([`SmbFailures`]).
    async fn smb_position(&self) -> Result<Option<String>, PortError>;

    async fn save_smb_position(&self, position: &str) -> Result<(), PortError>;
}

/// Whom SMB refuses: connections from `refused`, but not from `allowed`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SmbRefusal {
    /// The most important first.
    pub refused: Vec<AddressRange>,
    pub allowed: Vec<AddressRange>,
}

/// Wrong passwords given over SMB by one client for one account, at about
/// the same time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmbFailure {
    pub address: IpAddr,
    pub account: AccountName,
    pub at: Timestamp,
    pub count: u32,
}

/// What failed over SMB since the position given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SmbFailures {
    pub failures: Vec<SmbFailure>,
    /// Where to go on, in the words of whoever reads them.
    pub position: String,
}

/// Signing in over SMB, which Samba decides by itself.
#[async_trait]
pub trait SmbSignIns: Send + Sync {
    /// Has SMB refuse `refusal` from now on, in place of whom it refused
    /// before, and ends the connections open from `close`.
    async fn refuse(&self, refusal: &SmbRefusal, close: &[AddressRange]) -> Result<(), PortError>;

    /// The wrong passwords given since `after`; without one, none but the
    /// position to go on from.
    async fn failures(&self, after: Option<&str>) -> Result<SmbFailures, PortError>;
}

/// Told when an address was blocked after failed sign-ins, to notify the
/// administrators.
#[async_trait]
pub trait BlockObserver: Send + Sync {
    async fn blocked(&self, block: &BlockedAddress);
}

#[async_trait]
pub trait PasswordHasher: Send + Sync {
    async fn hash(&self, password: &Secret) -> Result<PasswordHash, PortError>;

    /// Checks `password` against `hash`. With `None` it takes as long as a
    /// real check and returns `false`, so whether an account exists cannot
    /// be told from the response time.
    async fn verify(&self, password: &Secret, hash: Option<&PasswordHash>) -> Result<bool, PortError>;
}

/// A new session token: the value for the cookie and the digest to store.
pub struct IssuedToken {
    pub token: Secret,
    pub hash: TokenHash,
}

/// Random tokens. Implementations must use a cryptographically secure
/// random source.
pub trait SessionTokens: Send + Sync {
    fn issue(&self) -> IssuedToken;

    /// The digest under which [`SessionTokens::issue`] stored `token`.
    fn digest(&self, token: &Secret) -> TokenHash;

    fn csrf_token(&self) -> Secret;

    fn link_token(&self) -> Secret;
}

/// Where the setup code lives while the initial setup is pending, and
/// whether the setup is open instead.
#[async_trait]
pub trait SetupCodes: Send + Sync {
    async fn current(&self) -> Result<Option<SetupCode>, PortError>;

    /// Returns the current code, creating a random one if there is none.
    async fn issue(&self) -> Result<SetupCode, PortError>;

    /// Removes the code; a no-op if there is none.
    async fn consume(&self) -> Result<(), PortError>;

    /// Whether the setup is open: this machine was installed from
    /// zendiloOS's ISO, so no code is asked for and whoever comes first from
    /// the NAS's own network becomes the first administrator.
    async fn is_open(&self) -> Result<bool, PortError>;

    /// Ends an open setup; a no-op if it is not open.
    async fn close(&self) -> Result<(), PortError>;
}

/// Each account's second factor: the secret of its authenticator app and
/// what is left of its recovery codes.
#[async_trait]
pub trait TwoFactorRepository: Send + Sync {
    /// `None` for an account that never set one up.
    async fn find(&self, account: AccountId) -> Result<Option<TwoFactor>, PortError>;

    /// Stores `two_factor`, replacing what the account had.
    async fn save(&self, two_factor: &TwoFactor) -> Result<(), PortError>;

    /// Forgets the account's second factor; a no-op if it has none.
    async fn delete(&self, account: AccountId) -> Result<(), PortError>;

    /// The accounts whose sign-ins ask for a second factor.
    async fn enabled(&self) -> Result<Vec<AccountId>, PortError>;
}

/// The arithmetic and randomness of second factors. Implementations must
/// use a cryptographically secure random source.
pub trait OneTimeCodes: Send + Sync {
    /// A new secret for an authenticator app.
    fn new_secret(&self) -> TotpSecret;

    /// The code an app shows for `secret` in time step `step` (RFC 6238:
    /// HMAC-SHA-1, six digits).
    fn code(&self, secret: &TotpSecret, step: u64) -> String;

    /// New recovery codes, normalized (no dash), as many as
    /// [`RECOVERY_CODES`](crate::domain::RECOVERY_CODES).
    fn recovery_codes(&self) -> Vec<Secret>;

    /// What is kept of a normalized recovery code.
    fn digest(&self, code: &str) -> RecoveryHash;
}

/// Each account's [`Preferences`].
#[async_trait]
pub trait PreferenceRepository: Send + Sync {
    /// Nothing chosen for an account that never saved any.
    async fn load(&self, account: AccountId) -> Result<Preferences, PortError>;

    async fn save(&self, account: AccountId, preferences: Preferences) -> Result<(), PortError>;
}

/// Told about changes to groups that others keep state about. The
/// Sharing context writes Samba's configuration again and ends the open
/// connections of shares where a member who left (or one who came, where
/// the group is denied) may do less now; nothing in the shares' files
/// changes.
#[async_trait]
pub trait GroupObserver: Send + Sync {
    /// The members of `group` changed; `before` were its members until
    /// now. The change stands whatever this answers.
    async fn members_changed(
        &self,
        group: GroupId,
        before: &[AccountId],
        context: &RequestContext,
    ) -> Result<(), PortError>;

    /// `group` is about to be deleted; it and its members still exist.
    async fn deleting(
        &self,
        group: GroupId,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<(), PortError>;
}

/// What happens to an account's access everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessChange {
    Disabled,
    /// Enabled again.
    Enabled,
    Deleted,
    /// Its role only reads from now on ([`crate::domain::Role::ReadOnly`]).
    OnlyReads,
    /// Its role no longer only reads.
    MayWrite,
}

/// Told when an account's access ends, shrinks to reading or comes back.
/// The Sharing context has Samba deny a disabled account by name, lets one
/// whose role only reads write nowhere, and ends the open connections of
/// the shares where the account may do less.
#[async_trait]
pub trait AccountObserver: Send + Sync {
    /// `change` is about to happen to `account`;
    /// nothing has changed yet. Returns what is noted now for after the
    /// change (the shares the account can use, while its rules and groups
    /// are still there); an error refuses the change.
    async fn access_changing(
        &self,
        account: AccountId,
        change: AccessChange,
    ) -> Result<Vec<String>, PortError>;

    /// The change was made; `noted` is what [`Self::access_changing`]
    /// returned. The change stands whatever this answers.
    async fn access_changed(
        &self,
        account: AccountId,
        change: AccessChange,
        noted: &[String],
        context: &RequestContext,
    ) -> Result<(), PortError>;
}

/// Sandboxes (the Sandboxes context's) and the accounts they work for: a
/// sandbox's folder is served as its account, so such an account stays.
#[async_trait]
pub trait AccountSandboxes: Send + Sync {
    /// The names of the sandboxes that work for the account named `account`.
    async fn working_for(&self, account: &str) -> Result<Vec<String>, PortError>;
}

/// The networks the NAS is on itself.
#[async_trait]
pub trait LocalNetworks: Send + Sync {
    /// The IPv6 networks it is on (on-link): those of the addresses on its
    /// interfaces and those it reaches without a gateway: the LAN's /64, a
    /// ULA network, the link-local one.
    async fn ipv6_on_link(&self) -> Result<Vec<AddressRange>, PortError>;
}
