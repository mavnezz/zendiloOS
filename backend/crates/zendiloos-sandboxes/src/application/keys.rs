//! The keys the gateway adds (docs/architecture.md, 4.17 *Keys*): added,
//! renamed, replaced and removed by administrators, shown without their
//! secret with the sandboxes that use them; a key a sandbox uses is not
//! removed. A change reaches the relay at once for the sandboxes that run.

use std::collections::BTreeMap;

use async_trait::async_trait;
use zendiloos_kernel::{Actor, PortError, RequestContext, Timestamp};

use super::{Sandboxes, SandboxesError, outcome};
use crate::domain::{
    GatewayKey, GivenSecret, Key, KeyKind, KeySecret, Provider, Sandbox, SandboxKeys, check_key_name,
};

/// What a change of a key came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyChange {
    Changed,
    Gone,
    /// Another key has that name.
    NameTaken,
}

/// What a removal came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyRemoval {
    Removed,
    Gone,
    /// A sandbox uses it: the database refused.
    InUse,
}

/// The keys as zendiloosd keeps them: each secret in its key's row, which
/// only zendiloosd reads (and the encrypted configuration backup carries);
/// nothing returns it but [`KeyRepository::secrets`], for the relay.
#[async_trait]
pub trait KeyRepository: Send + Sync {
    /// By name.
    async fn list(&self) -> Result<Vec<Key>, PortError>;
    async fn find(&self, id: i64) -> Result<Option<Key>, PortError>;
    /// Its id; none where the name is taken.
    async fn add(
        &self,
        name: &str,
        kind: KeyKind,
        secret: &KeySecret,
        at: Timestamp,
    ) -> Result<Option<i64>, PortError>;
    /// Its name, and its secret where one is given (`at` then says when).
    async fn change(
        &self,
        id: i64,
        name: &str,
        secret: Option<&KeySecret>,
        at: Timestamp,
    ) -> Result<KeyChange, PortError>;
    async fn remove(&self, id: i64) -> Result<KeyRemoval, PortError>;
    /// The kinds and secrets of the keys named, those that are there.
    async fn secrets(&self, ids: &[i64]) -> Result<BTreeMap<i64, GatewayKey>, PortError>;
}

/// A key as the Keys page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyView {
    pub key: Key,
    /// The sandboxes that use it, by name.
    pub used_by: Vec<String>,
}

/// A key to add; its `Debug` shows nothing of the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewKey {
    pub name: String,
    pub kind: KeyKind,
    pub secret: GivenSecret,
}

/// A key's change: its name, and a new secret where one is given; its
/// `Debug` shows nothing of the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEdit {
    pub name: String,
    pub secret: Option<GivenSecret>,
}

/// The secret as given, checked; the error names nothing of it.
fn secret(given: &GivenSecret) -> Result<KeySecret, SandboxesError> {
    KeySecret::new(given.expose()).map_err(|e| SandboxesError::Invalid(e.0))
}

impl Sandboxes {
    /// Every key with the sandboxes that use it, by name.
    pub async fn keys(&self) -> Result<Vec<KeyView>, SandboxesError> {
        let sandboxes = self.ports.sandboxes.list().await?;
        let keys = self.ports.keys.list().await?;
        Ok(keys.into_iter().map(|key| KeyView { used_by: users(&sandboxes, key.id), key }).collect())
    }

    async fn key_view(&self, id: i64) -> Result<KeyView, SandboxesError> {
        let key = self.ports.keys.find(id).await?.ok_or(SandboxesError::NotFound)?;
        let sandboxes = self.ports.sandboxes.list().await?;
        Ok(KeyView { used_by: users(&sandboxes, id), key })
    }

    /// Adds a key (`sandboxes.key_add`, its name the target, never its
    /// secret).
    pub async fn add_key(
        &self,
        new: NewKey,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<KeyView, SandboxesError> {
        let name = check_key_name(&new.name).map_err(|e| SandboxesError::Invalid(e.0))?;
        let secret = secret(&new.secret)?;
        let added = self.ports.keys.add(&name, new.kind, &secret, self.ports.clock.now()).await;
        let done = match added {
            Ok(Some(id)) => Ok(id),
            Ok(None) => Err(SandboxesError::KeyNameTaken),
            Err(error) => Err(error.into()),
        };
        self.audit("sandboxes.key_add", outcome(&done), &name, actor, context).await;
        self.key_view(done?).await
    }

    /// Renames a key, and replaces its secret where one is given
    /// (`sandboxes.key_replace`; a rename alone `sandboxes.key_rename`): the
    /// relay is told at once for the sandboxes that run with it.
    pub async fn change_key(
        &self,
        id: i64,
        edit: KeyEdit,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<KeyView, SandboxesError> {
        let before = self.ports.keys.find(id).await?.ok_or(SandboxesError::NotFound)?;
        let name = check_key_name(&edit.name).map_err(|e| SandboxesError::Invalid(e.0))?;
        let secret = edit.secret.as_ref().map(secret).transpose()?;
        let action = if secret.is_some() { "sandboxes.key_replace" } else { "sandboxes.key_rename" };
        let changed = self.ports.keys.change(id, &name, secret.as_ref(), self.ports.clock.now()).await;
        let done = match changed {
            Ok(KeyChange::Changed) => Ok(()),
            Ok(KeyChange::Gone) => Err(SandboxesError::NotFound),
            Ok(KeyChange::NameTaken) => Err(SandboxesError::KeyNameTaken),
            Err(error) => Err(error.into()),
        };
        let target = if name == before.name { name.clone() } else { format!("{} → {name}", before.name) };
        self.audit(action, outcome(&done), &target, actor, context).await;
        done?;
        if secret.is_some()
            && let Err(error) = self.tell_relay().await
        {
            tracing::warn!(%error, "sandboxes: the relay gets the new key when it is back");
        }
        self.key_view(id).await
    }

    /// Removes a key no sandbox uses (`sandboxes.key_remove`); one in use
    /// is refused, naming the sandboxes.
    pub async fn remove_key(
        &self,
        id: i64,
        actor: &Actor,
        context: &RequestContext,
    ) -> Result<(), SandboxesError> {
        let key = self.ports.keys.find(id).await?.ok_or(SandboxesError::NotFound)?;
        let sandboxes = self.ports.sandboxes.list().await?;
        let used_by = users(&sandboxes, id);
        let done = if used_by.is_empty() {
            match self.ports.keys.remove(id).await {
                Ok(KeyRemoval::Removed) => Ok(()),
                Ok(KeyRemoval::Gone) => Err(SandboxesError::NotFound),
                // Given to a sandbox meanwhile.
                Ok(KeyRemoval::InUse) => {
                    Err(SandboxesError::KeyInUse(users(&self.ports.sandboxes.list().await?, id)))
                }
                Err(error) => Err(error.into()),
            }
        } else {
            Err(SandboxesError::KeyInUse(used_by))
        };
        self.audit("sandboxes.key_remove", outcome(&done), &key.name, actor, context).await;
        done
    }

    /// The keys chosen are there, each for the provider it is chosen for.
    pub(super) async fn check_keys(&self, keys: &SandboxKeys) -> Result<(), SandboxesError> {
        for (provider, id) in keys.chosen() {
            let key = self.ports.keys.find(id).await?.ok_or(SandboxesError::KeyUnknown(id))?;
            if key.kind.provider() != provider {
                let wanted = match provider {
                    Provider::Anthropic => "Anthropic",
                    Provider::Openai => "OpenAI",
                };
                return Err(SandboxesError::Invalid(format!(
                    "the key {} is not one of {wanted}'s",
                    key.name
                )));
            }
        }
        Ok(())
    }

    /// Each sandbox's keys as the relay adds them, by id: those `chosen`.
    pub(super) async fn gateway_keys(
        &self,
        chosen: &BTreeMap<String, SandboxKeys>,
    ) -> Result<BTreeMap<String, (Option<GatewayKey>, Option<GatewayKey>)>, PortError> {
        let mut ids: Vec<i64> = chosen.values().flat_map(|keys| keys.chosen().map(|(_, id)| id)).collect();
        ids.sort_unstable();
        ids.dedup();
        let secrets = if ids.is_empty() { BTreeMap::new() } else { self.ports.keys.secrets(&ids).await? };
        Ok(chosen
            .iter()
            .map(|(sandbox, keys)| {
                let of = |id: Option<i64>| id.and_then(|id| secrets.get(&id).cloned());
                (sandbox.clone(), (of(keys.anthropic), of(keys.openai)))
            })
            .collect())
    }
}

/// The names of the sandboxes that use the key `id`.
fn users(sandboxes: &[Sandbox], id: i64) -> Vec<String> {
    sandboxes.iter().filter(|sandbox| sandbox.keys.uses(id)).map(|sandbox| sandbox.name.clone()).collect()
}

#[cfg(test)]
#[path = "keys_tests.rs"]
mod tests;
