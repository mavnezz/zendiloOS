//! The UPS's use cases: its page, its settings, installing NUT, finding a
//! UPS on USB, and the watch that turns its state into notifications.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Mutex;
use zendiloos_jobs::{Job, JobError, Jobs};
use zendiloos_kernel::{Actor, AuditEntry, AuditLog, Clock, Outcome, PortError, RequestContext, Timestamp};
use zendiloos_notify::{Level, NewNotification, Notifier};

use crate::domain::{
    Account, Event, Found, Invalid, Settings, ShutdownWhen, SnmpVersion, Source, UPS_NAME, UPS_PORT,
    UpsState, Watch,
};

/// The settings as they are kept, with the password of the NAS's own
/// account at NUT's server, which is made once and never shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub settings: Settings,
    pub local_password: String,
}

#[async_trait]
pub trait SettingsStore: Send + Sync {
    /// The settings; before any were saved, none with a new password.
    async fn load(&self) -> Result<Stored, PortError>;
    async fn save(&self, settings: &Settings, at: Timestamp) -> Result<(), PortError>;
    /// Whether the UPS's call for a new battery was told and is still
    /// there, kept across starts so that it is told once.
    async fn replace_battery_told(&self) -> Result<bool, PortError>;
    async fn set_replace_battery_told(&self, told: bool) -> Result<(), PortError>;
}

/// What of NUT is on the NAS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostFacts {
    /// NUT's server and monitor are installed.
    pub installed: bool,
    /// Its SNMP driver too.
    pub snmp: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// The host refused, with its reason.
    #[error("{0}")]
    Refused(String),
    /// A program failed, in its words.
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Port(#[from] PortError),
}

/// The NAS's side of NUT: its packages, its files and units.
#[async_trait]
pub trait UpsHost: Send + Sync {
    async fn facts(&self, context: &RequestContext) -> Result<HostFacts, PortError>;
    /// Installs NUT from Debian; returns when it is done.
    async fn install(&self, context: &RequestContext) -> Result<(), HostError>;
    /// Writes NUT's files for `stored` and starts what they need; without
    /// a UPS, stops everything. `if_not_taken` says what becomes of the
    /// files should NUT not take them.
    async fn apply(
        &self,
        stored: &Stored,
        if_not_taken: IfNotTaken,
        context: &RequestContext,
    ) -> Result<(), HostError>;
    /// The UPSes found on USB.
    async fn scan(&self, context: &RequestContext) -> Result<Vec<Found>, HostError>;
}

/// What becomes of NUT's files when NUT does not take them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IfNotTaken {
    /// Those from before go back: a change that is kept only once NUT
    /// took it, so that NUT runs on what the page still shows.
    PutBack,
    /// They stay as written: settings kept already, which the database
    /// describes and which are asked for again.
    Keep,
}

/// Where a UPS is asked for its state: a NUT server and the UPS's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub ups: String,
}

/// NUT's variables of a UPS, read from its server.
#[async_trait]
pub trait UpsLink: Send + Sync {
    /// The variables, or why there are none.
    async fn read(&self, target: &Target) -> Result<BTreeMap<String, String>, String>;
}

pub struct UpsPorts {
    pub store: Arc<dyn SettingsStore>,
    pub host: Arc<dyn UpsHost>,
    pub link: Arc<dyn UpsLink>,
    pub jobs: Jobs,
    pub notifier: Notifier,
    pub audit: Arc<dyn AuditLog>,
    pub clock: Arc<dyn Clock>,
}

#[derive(Debug, thiserror::Error)]
pub enum UpsError {
    #[error(transparent)]
    Invalid(#[from] Invalid),
    #[error("Network UPS Tools are not installed")]
    NotInstalled,
    #[error("Network UPS Tools are installed already")]
    Installed,
    #[error("NUT's SNMP driver is not installed")]
    SnmpMissing,
    /// No password is kept for this account: it has to be typed.
    #[error("the password is needed")]
    PasswordNeeded,
    /// No community is kept for this address: it has to be typed.
    #[error("the community is needed")]
    CommunityNeeded,
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    HostFailed(String),
    #[error(transparent)]
    Port(#[from] PortError),
}

impl From<HostError> for UpsError {
    fn from(error: HostError) -> Self {
        match error {
            HostError::Refused(reason) => Self::Refused(reason),
            HostError::Failed(reason) => Self::HostFailed(reason),
            HostError::Port(error) => Self::Port(error),
        }
    }
}

/// Where the UPS is, as an administrator sets it: a password or community
/// left out stays the one that is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceInput {
    Usb { driver: String, vendor_id: Option<String>, product_id: Option<String>, serial: Option<String> },
    Snmp { address: String, community: Option<String>, version: SnmpVersion },
    Server { host: String, port: u16, ups: String, user: String, password: Option<String> },
    Simulated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountInput {
    pub user: String,
    pub password: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsInput {
    pub source: Option<SourceInput>,
    pub shutdown: ShutdownWhen,
    pub cut_power: bool,
    pub serve: Option<AccountInput>,
}

/// The UPS as its page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overview {
    pub facts: HostFacts,
    pub settings: Settings,
    /// What the UPS says; none without a UPS, and while it does not answer.
    pub state: Option<UpsState>,
}

#[derive(Clone)]
pub struct Ups {
    ports: Arc<UpsPorts>,
    watch: Arc<Mutex<Watch>>,
    /// One change of the settings at a time, from reading those kept to
    /// keeping the new ones: two at once could leave NUT on one and the
    /// database on the other.
    changing: Arc<Mutex<()>>,
}

/// Where the UPS of `settings` is asked: NUT's server on the NAS for a UPS
/// of its own, the other device's otherwise.
pub fn target(settings: &Settings) -> Option<Target> {
    match settings.source.as_ref()? {
        Source::Server { host, port, ups, .. } => {
            Some(Target { host: host.clone(), port: *port, ups: ups.clone() })
        }
        _ => Some(Target { host: "127.0.0.1".into(), port: UPS_PORT, ups: UPS_NAME.into() }),
    }
}

/// The settings `input` asks for, with the secrets it left out taken from
/// `kept`: a network card's community if its address is the same, a
/// server's password if host and account are, the account's for other
/// devices if its name is.
fn merged(input: SettingsInput, kept: &Settings) -> Result<Settings, UpsError> {
    let source = match input.source {
        None => None,
        Some(SourceInput::Usb { driver, vendor_id, product_id, serial }) => {
            Some(Source::Usb { driver, vendor_id, product_id, serial })
        }
        Some(SourceInput::Snmp { address, community, version }) => {
            let community = match community.filter(|community| !community.is_empty()) {
                Some(community) => community,
                None => match &kept.source {
                    Some(Source::Snmp { address: kept_address, community, .. })
                        if kept_address.eq_ignore_ascii_case(&address) =>
                    {
                        community.clone()
                    }
                    _ => return Err(UpsError::CommunityNeeded),
                },
            };
            Some(Source::Snmp { address, community, version })
        }
        Some(SourceInput::Simulated) => Some(Source::Simulated),
        Some(SourceInput::Server { host, port, ups, user, password }) => {
            let password = match password.filter(|password| !password.is_empty()) {
                Some(password) => password,
                None => match &kept.source {
                    Some(Source::Server { host: kept_host, user: kept_user, password, .. })
                        if kept_host.eq_ignore_ascii_case(&host) && *kept_user == user =>
                    {
                        password.clone()
                    }
                    _ => return Err(UpsError::PasswordNeeded),
                },
            };
            Some(Source::Server { host, port, ups, user, password })
        }
    };
    let serve = match input.serve {
        None => None,
        Some(AccountInput { user, password }) => {
            let password = match password.filter(|password| !password.is_empty()) {
                Some(password) => password,
                None => match &kept.serve {
                    Some(account) if account.user == user => account.password.clone(),
                    _ => return Err(UpsError::PasswordNeeded),
                },
            };
            Some(Account { user, password })
        }
    };
    Ok(Settings { source, shutdown: input.shutdown, cut_power: input.cut_power, serve })
}

/// What `event` tells: a power cut with what happens next and how much
/// the battery holds, a shutdown with its reason.
fn notification(event: Event, settings: &Settings, state: Option<&UpsState>) -> NewNotification {
    match event {
        Event::OnBattery => {
            let told = NewNotification::new(Level::Warning, "ups_on_battery");
            let mut told = match settings.shutdown {
                ShutdownWhen::LowBattery => told.with("when", "low_battery"),
                ShutdownWhen::ChargeBelow(percent) => {
                    told.with("when", "charge_below").with("percent", percent.to_string())
                }
                ShutdownWhen::AfterMinutes(minutes) => {
                    told.with("when", "after_minutes").with("minutes", minutes.to_string())
                }
            };
            if let Some(charge) = state.and_then(|state| state.charge_percent) {
                told = told.with("charge", charge.to_string());
            }
            if let Some(seconds) = state.and_then(|state| state.runtime_seconds) {
                told = told.with("runtime", (seconds / 60).to_string());
            }
            told
        }
        Event::OnMains => NewNotification::new(Level::Success, "ups_on_mains"),
        Event::ShuttingDown => {
            let battery = state.is_some_and(|state| state.low_battery);
            NewNotification::new(Level::Error, "ups_shutdown")
                .with("why", if battery { "battery" } else { "time" })
        }
        Event::Unreachable => NewNotification::new(Level::Warning, "ups_unreachable"),
        Event::ReplaceBattery => NewNotification::new(Level::Warning, "ups_replace_battery"),
    }
}

/// A use case's error as its job tells it.
fn job_error(error: &UpsError) -> JobError {
    let code = match error {
        UpsError::Refused(_) | UpsError::Invalid(_) => "refused",
        _ => "agent_failed",
    };
    JobError::new(code, Some(error.to_string()))
}

impl Ups {
    pub fn new(ports: UpsPorts) -> Self {
        Self { ports: Arc::new(ports), watch: Arc::default(), changing: Arc::default() }
    }

    async fn state(&self, settings: &Settings) -> Option<UpsState> {
        let target = target(settings)?;
        match self.ports.link.read(&target).await {
            Ok(variables) => UpsState::from_variables(&variables),
            Err(reason) => {
                tracing::debug!(%reason, host = %target.host, "ups: no answer");
                None
            }
        }
    }

    pub async fn overview(&self, context: &RequestContext) -> Result<Overview, UpsError> {
        let facts = self.ports.host.facts(context).await?;
        let settings = self.ports.store.load().await?.settings;
        let state = if facts.installed { self.state(&settings).await } else { None };
        Ok(Overview { facts, settings, state })
    }

    /// Whether other devices may follow the UPS through the NAS: NUT's
    /// server then listens on the network.
    pub async fn serving(&self) -> Result<bool, PortError> {
        let settings = self.ports.store.load().await?.settings;
        Ok(settings.source.is_some() && settings.serve.is_some())
    }

    /// Puts the settings in force, then keeps them: what NUT refused is
    /// not kept.
    pub async fn set(
        &self,
        input: SettingsInput,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<Overview, UpsError> {
        let done = self.change(input, context).await;
        let target = match &done {
            Ok(settings) => settings.source.as_ref().map_or("none", Source::kind),
            Err(_) => "",
        };
        let outcome = if done.is_ok() { Outcome::Success } else { Outcome::Failure };
        self.audit("ups.update", outcome, target, actor, context).await;
        done?;
        // The driver needs a moment before it has spoken to the UPS; the
        // page asks again by itself.
        self.overview(context).await
    }

    async fn change(&self, input: SettingsInput, context: &RequestContext) -> Result<Settings, UpsError> {
        let _changing = self.changing.lock().await;
        let kept = self.ports.store.load().await?;
        let settings = merged(input, &kept.settings)?.checked()?;
        let facts = self.ports.host.facts(context).await?;
        if settings.source.is_some() {
            if !facts.installed {
                return Err(UpsError::NotInstalled);
            }
            if matches!(settings.source, Some(Source::Snmp { .. })) && !facts.snmp {
                return Err(UpsError::SnmpMissing);
            }
        }
        if facts.installed {
            let stored = Stored { settings: settings.clone(), local_password: kept.local_password };
            self.ports.host.apply(&stored, IfNotTaken::PutBack, context).await?;
        }
        self.ports.store.save(&settings, self.ports.clock.now()).await?;
        if settings.source != kept.settings.source {
            // Another UPS, or none: what the old one asked for is gone.
            self.ports.store.set_replace_battery_told(false).await?;
        }
        self.watch.lock().await.forget();
        Ok(settings)
    }

    /// At zendiloosd's start: the machine follows the settings kept, as
    /// after a configuration was restored on it. Where they are in force
    /// already the host changes nothing. Without NUT there is nothing to
    /// do: settings that wait are put in force once it is installed. Should
    /// NUT not take them, its files stay as the settings say, not as they
    /// were.
    pub async fn apply_kept(&self, context: &RequestContext) -> Result<(), UpsError> {
        if !self.ports.host.facts(context).await?.installed {
            return Ok(());
        }
        let _changing = self.changing.lock().await;
        let stored = self.ports.store.load().await?;
        self.ports.host.apply(&stored, IfNotTaken::Keep, context).await?;
        Ok(())
    }

    /// Installs NUT from Debian, in a job; settings that are there already
    /// (from a configuration that was restored) are put in force after it.
    pub async fn install(&self, actor: &Actor, context: &RequestContext) -> Result<Job, UpsError> {
        let facts = self.ports.host.facts(context).await?;
        if facts.installed && facts.snmp {
            return Err(UpsError::Installed);
        }
        let this = self.clone();
        let (who, context) = (actor.clone(), context.clone());
        let job = self
            .ports
            .jobs
            .start("ups.install", Some("nut".into()), Some(actor), move |progress| async move {
                progress.step("packages", Some(0.05)).await;
                let done = this.installed(&context).await;
                let outcome = if done.is_ok() { Outcome::Success } else { Outcome::Failure };
                this.audit("ups.install", outcome, "nut", &who, &context).await;
                done.map_err(|error| job_error(&error))
            })
            .await?;
        Ok(job)
    }

    async fn installed(&self, context: &RequestContext) -> Result<(), UpsError> {
        self.ports.host.install(context).await?;
        let _changing = self.changing.lock().await;
        let stored = self.ports.store.load().await?;
        if stored.settings.source.is_some() {
            self.ports.host.apply(&stored, IfNotTaken::Keep, context).await?;
        }
        Ok(())
    }

    pub async fn scan(&self, context: &RequestContext) -> Result<Vec<Found>, UpsError> {
        if !self.ports.host.facts(context).await?.installed {
            return Err(UpsError::NotInstalled);
        }
        Ok(self.ports.host.scan(context).await?.into_iter().map(Found::settable).collect())
    }

    /// One look at the UPS, and a notification for what changed since the
    /// last. Called every few seconds; says whether the UPS runs on
    /// battery, when the next look is worth taking sooner.
    pub async fn watch(&self) -> bool {
        let settings = match self.ports.store.load().await {
            Ok(stored) => stored.settings,
            Err(error) => {
                tracing::warn!(%error, "ups: cannot read the settings");
                return false;
            }
        };
        let mut watch = self.watch.lock().await;
        if settings.source.is_none() {
            watch.forget();
            return false;
        }
        if watch.replace_told().is_none() {
            match self.ports.store.replace_battery_told().await {
                Ok(told) => watch.recall(told),
                Err(error) => tracing::warn!(%error, "ups: cannot read whether a new battery was asked for"),
            }
        }
        let told = watch.replace_told();
        // Following another device's UPS, a time on battery shows in no
        // state of the UPS: the clock tells it.
        watch.shut_down_after(match (&settings.source, settings.shutdown) {
            (Some(Source::Server { .. }), ShutdownWhen::AfterMinutes(minutes)) => Some(minutes),
            _ => None,
        });
        let state = self.state(&settings).await;
        let events = watch.observe(state.as_ref(), self.ports.clock.now().unix_seconds());
        let now = watch.replace_told();
        drop(watch);
        if let Some(now) = now.filter(|now| Some(*now) != told)
            && let Err(error) = self.ports.store.set_replace_battery_told(now).await
        {
            tracing::warn!(%error, "ups: cannot keep whether a new battery was asked for");
        }
        for event in events {
            self.ports.notifier.notify(notification(event, &settings, state.as_ref())).await;
        }
        state.is_some_and(|state| state.on_battery)
    }

    async fn audit(
        &self,
        action: &'static str,
        outcome: Outcome,
        target: &str,
        actor: &Actor,
        context: &RequestContext,
    ) {
        let mut entry = AuditEntry::new(self.ports.clock.now(), action, outcome, context).by(actor);
        if !target.is_empty() {
            entry = entry.target(target.to_owned());
        }
        if let Err(error) = self.ports.audit.record(entry).await {
            tracing::error!(%error, action, "ups: cannot write the audit log");
        }
    }
}

#[cfg(test)]
mod tests;
