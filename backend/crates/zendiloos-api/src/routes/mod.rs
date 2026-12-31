mod accounts;
mod apps;
mod backup;
mod certificates;
mod channels;
pub(crate) mod configuration;
mod docker;
mod docker_volumes;
mod enclosure;
mod files;
mod firewall;
mod identity;
pub(crate) mod jobs;
pub(crate) mod live;
pub(crate) mod logs;
mod network;
mod removable;
mod sandbox_checkpoints;
mod sandbox_keys;
mod sandbox_network;
pub(crate) mod sandbox_terminal;
mod sandboxes;
mod security;
mod shares;
mod storage;
mod system;
mod tailscale;
pub(crate) mod terminal;
mod two_factor;
mod updates;
mod ups;
mod vm_backups;
pub(crate) mod vm_console;
mod vm_images;
mod vms;

use utoipa_axum::router::OpenApiRouter;

use crate::state::ApiState;

/// All routes of API version 1, relative to [`crate::API_V1`].
pub(crate) fn v1() -> OpenApiRouter<ApiState> {
    OpenApiRouter::new()
        .merge(system::routes())
        .merge(identity::routes())
        .merge(two_factor::routes())
        .merge(storage::routes())
        .merge(enclosure::routes())
        .merge(removable::routes())
        .merge(accounts::routes())
        .merge(logs::routes())
        .merge(jobs::routes())
        .merge(shares::routes())
        .merge(files::routes())
        .merge(network::routes())
        .merge(channels::routes())
        .merge(apps::routes())
        .merge(security::routes())
        .merge(docker::routes())
        .merge(docker_volumes::routes())
        .merge(updates::routes())
        .merge(ups::routes())
        .merge(tailscale::routes())
        .merge(certificates::routes())
        .merge(firewall::routes())
        .merge(vms::routes())
        .merge(sandboxes::routes())
        .merge(sandbox_keys::routes())
        .merge(sandbox_network::routes())
        .merge(sandbox_checkpoints::routes())
        .merge(backup::routes())
        .merge(configuration::routes())
}
