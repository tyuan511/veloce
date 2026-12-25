//! Glue between saved connections and the running app: opening one into a provider,
//! and telling every window when the saved list changed.

use std::sync::Arc;

use gpui::{App, Global};
use veloce_store::SavedConnection;
use vfs_core::{RemoteProvider, VfsUri};

use crate::{
    connections::{self, Kind},
    i18n::trf,
    secrets,
};

/// Bumped whenever a connection is added or removed, so windows that show the list
/// (the sidebar) reload without the Settings window knowing about them.
#[derive(Default)]
pub struct ConnectionsRevision {
    counter: u64,
    /// A connection whose settings or secret just changed: any provider already
    /// connected with the old ones has to be dropped.
    pub edited: Option<i64>,
}

impl Global for ConnectionsRevision {}

pub fn notify_changed(cx: &mut App, edited: Option<i64>) {
    let counter = cx
        .try_global::<ConnectionsRevision>()
        .map_or(0, |r| r.counter)
        + 1;
    cx.set_global(ConnectionsRevision { counter, edited });
}

/// What the registry needs to mount a connection.
pub struct Mounted {
    pub id: String,
    pub provider: Arc<RemoteProvider>,
}

/// The id a connection carries inside its uris. The database id, not the name, so
/// renaming never invalidates open tabs.
pub fn uri_id(connection: &SavedConnection) -> String {
    connection.id.to_string()
}

pub fn root_uri(connection: &SavedConnection) -> Option<VfsUri> {
    let kind = Kind::from_key(&connection.kind)?;
    Some(VfsUri::remote(kind.scheme(), uri_id(connection), "/"))
}

/// Read the secret from the keychain and build the provider. Blocks on the keychain,
/// so call it off the UI thread.
pub fn mount(connection: &SavedConnection) -> Result<Mounted, String> {
    let kind = Kind::from_key(&connection.kind)
        .ok_or_else(|| trf("Unknown connection type {}", &[&connection.kind]))?;
    let secret = secrets::load(connection.id)
        .map_err(|error| trf("Cannot read the keychain: {}", &[&error]))?;
    let spec = connections::to_spec(kind, &connection.config, secret)?;
    let provider = RemoteProvider::connect(&spec).map_err(|error| error.to_string())?;
    Ok(Mounted {
        id: uri_id(connection),
        provider: Arc::new(provider),
    })
}

/// URI id for a zero-config host discovered from `~/.ssh/config`.
pub fn ssh_config_uri_id(alias: &str) -> String {
    format!("sshcfg-{alias}")
}

pub fn ssh_config_root_uri(alias: &str) -> VfsUri {
    VfsUri::remote(
        vfs_core::ProtocolScheme::Sftp,
        ssh_config_uri_id(alias),
        "/",
    )
}

/// Connect directly to a host parsed from `~/.ssh/config` without saving it first.
pub fn mount_ssh_host(entry: &vfs_core::ssh_config::SshHostEntry) -> Result<Mounted, String> {
    let user = entry
        .user
        .clone()
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_else(|| "root".to_string());
    let spec = vfs_core::RemoteSpec::Sftp {
        // Pass the alias when ProxyJump is set so system `ssh` honours the
        // full `~/.ssh/config` stanza including bastion jump hosts.
        host: if entry.proxy_jump.is_some() {
            entry.alias.clone()
        } else {
            entry.hostname.clone()
        },
        port: entry.port,
        user,
        key_path: entry.identity_file.clone(),
    };
    let provider = RemoteProvider::connect(&spec).map_err(|error| error.to_string())?;
    Ok(Mounted {
        id: ssh_config_uri_id(&entry.alias),
        provider: Arc::new(provider),
    })
}
