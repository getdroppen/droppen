//! The plugin host: which plugins this instance has installed, which of them
//! it has on, where their code is served from, and each one's private document
//! store.
//!
//! A name in backticks such as `agent::bridge` in these docs is a module of the
//! server, which this crate cannot link to.
//!
//! # What a plugin is here
//!
//! A plugin is a front-end package installed into one instance at runtime
//! (`docs/plugins/runtime.md`): `plugin install <file.tgz>`, `POST
//! /api/plugins`, or Settings › Plugins. It ships no server code; the server
//! unpacks and checks it ([`install`]), keeps its documents behind the generic
//! routes in [`routes`], and serves its code to this instance's own pages from
//! `GET /plugins/<key>/<id>/<build>/<path>` ([`serve`]). The web build carries
//! no plugin code at all, and is the same build everywhere.
//!
//! # On or off
//!
//! Per instance, never per machine — two instances share one binary and one
//! machine-wide database, and a switch that flipped both would be the bug this
//! design exists to avoid. In order:
//!
//! 1. the configuration (`[plugins] disable` beats `enable`; see
//!    [`droppen_http::config::PluginSettings`]), which also makes the switch read-only;
//! 2. the instance's own decision, a row in its `state.db` (`kv`, scope
//!    `plugins`), written by the settings page or the CLI — and by an install,
//!    which switches the plugin on;
//! 3. off.
//!
//! And only ever when the plugin's `engines.droppen` admits this host's SDK. The
//! decision is read on every call rather than cached, so `remote-hand-server
//! plugin enable` takes effect on a running server at its next request.
//!
//! # Shown on droppen.app
//!
//! A second switch per plugin, apart from on or off: whether this instance
//! lets droppen.app show it (`docs/plugins/cloud.md`). Off unless switched on
//! here, by the settings page or the CLI. The configuration does not pin it,
//! and a bridged (`cloud:`) caller can neither read nor change it. It is a row
//! of its own in the same scope, keyed `cloud:<id>`, and like the on/off
//! decision it outlives an upgrade, an uninstall and a purge. It takes effect
//! only while the plugin is on.
//!
//! # The capability key
//!
//! A page cannot send its bearer header with `import()`, and a query string
//! would not survive the plugin's own relative chunk imports, so the code's
//! URL carries an instance-wide secret as a path segment: 128 bits as hex in
//! the instance's `state.db`, made on first need and stable across restarts.
//! It reaches a page only inside [`droppen_plugin_sdk::PluginStatus::entry`],
//! and that only through a signed-in, non-cloud caller: the `/api/plugins…`
//! handlers and the asset route refuse a bridged (`cloud:`) identity, the
//! feed's own per-subscriber filter (`droppen_drive::feed::global`) hands a `cloud:`
//! subscriber `plugins: []`, and `agent::bridge` refuses the plugin paths for
//! a device before they reach this server. The asset route compares the key
//! in constant time ([`Plugins::asset`]).
//!
//! # Leaving no trace
//!
//! A plugin that is not on never touches the disk: its store is opened lazily,
//! by the first call that passed [`Plugins::require_enabled`], and nothing else
//! opens it. A store whose file has gone (`plugin purge` moved it aside) is
//! forgotten and reopened rather than written through a handle to a moved file.

mod assets;
pub mod cli;
pub mod install;
pub mod routes;
pub mod serve;
mod status;
pub mod store;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
pub mod wire;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use droppen_http::refresh::Refresh;
use droppen_instance::paths::Paths;
use droppen_plugin_sdk::{valid_id, Doc, DocMeta, DocWrite, Manifest, PluginStatus, PutDoc};
use serde::Serialize;

#[cfg(test)]
use assets::content_type;
pub use assets::{entry_url, Asset, PackageBundle, PackageEncoding, PackageFile, MAX_PACKAGE_BUNDLE_BYTES};
use install::{InstallError, Installed};
pub use status::{CloudDecision, Decision, DecisionReason, PluginManifestExt};
pub use store::{Store, StoreError};

/// What the host tells every client over the feed, tagged `type`.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum FeedFrame<'a> {
    /// A document moved: which, and to what revision.
    PluginDoc { plugin: &'a str, name: &'a str, revision: u64 },
    /// The current list, as `GET /api/plugins` answers it.
    Plugins { plugins: Vec<PluginStatus> },
}

impl FeedFrame<'_> {
    fn publish(&self, feed: &Refresh) {
        // Strings, numbers and the plugin list, which always encode.
        if let Ok(frame) = serde_json::to_string(self) {
            feed.publish(frame);
        }
    }
}

/// Why a plugin call was refused.
#[derive(Debug, Clone, thiserror::Error)]
pub enum PluginError {
    /// No plugin of that id is installed on this instance (`404 plugin_not_found`).
    #[error("no plugin {0:?} is installed on this instance")]
    NotFound(String),
    /// Installed, but not on here, or incompatible (`404 plugin_disabled`).
    #[error("plugin {id:?} is not enabled on this instance{}", .reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default())]
    Disabled {
        /// The plugin.
        id: String,
        /// Its status's `reason`.
        reason: Option<String>,
    },
    /// The configuration pins it; the switch is read-only (`409 forced_by_config`).
    #[error("the server configuration pins plugin {0:?} on or off; change [plugins] enable/disable (or APP_PLUGINS__ENABLE/DISABLE) instead")]
    Forced(String),
    /// The store refused or failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// An install or an uninstall was refused.
    #[error(transparent)]
    Install(#[from] InstallError),
}

/// The plugin host of one instance. One per server, which its routes reach
/// through [`routes::PluginsState`].
pub struct Plugins {
    instance_dir: PathBuf,
    instance_db: PathBuf,
    force_on: BTreeSet<String>,
    force_off: BTreeSet<String>,
    feed: Option<Refresh>,
    stores: Mutex<HashMap<String, Arc<Store>>>,
    /// The capability key, once this process has read or made it.
    asset_key: Mutex<Option<String>>,
}

impl std::fmt::Debug for Plugins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugins")
            .field("instance_dir", &self.instance_dir)
            .field(
                "installed",
                &self.installed().iter().map(|package| package.manifest.id.as_str()).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// Taking a mutex back from a panic rather than propagating it.
trait LockRecoverExt<T> {
    /// Lock, recovering the guard a panic left poisoned.
    fn lock_or_recover(&self) -> MutexGuard<'_, T>;
}

impl<T> LockRecoverExt<T> for Mutex<T> {
    fn lock_or_recover(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Whether this request came over the cloud agent's bridge and speaks for a
/// device (`droppen_auth` resolves it from the agent's headers).
pub trait CloudIdentityExt {
    /// Whether this request came over the cloud agent's bridge and speaks for
    /// a device.
    fn is_cloud(&self) -> bool;

    /// Whether this request is the agent's own hub-copy syncer
    /// (`cloud:agent-sync`), which never sees plugin status or documents so
    /// the hub copy stays free of them (`docs/plugins/cloud.md` §6).
    fn is_agent_sync(&self) -> bool;
}

impl CloudIdentityExt for droppen_auth::MaybeIdentity {
    fn is_cloud(&self) -> bool {
        self.0.as_ref().is_some_and(|identity| identity.username.starts_with("cloud:"))
    }

    fn is_agent_sync(&self) -> bool {
        self.0.as_ref().is_some_and(|identity| identity.username == "cloud:agent-sync")
    }
}

impl Plugins {
    /// A host for the instance whose directory and `state.db` are given.
    /// Touches nothing on disk.
    pub fn new(
        instance_dir: impl Into<PathBuf>,
        instance_db: impl Into<PathBuf>,
        config: &droppen_http::config::PluginSettings,
        feed: Option<Refresh>,
    ) -> Self {
        Self {
            instance_dir: instance_dir.into(),
            instance_db: instance_db.into(),
            force_on: config.enabled(),
            force_off: config.disabled(),
            feed,
            stores: Mutex::new(HashMap::new()),
            asset_key: Mutex::new(None),
        }
    }

    /// The host of the instance `paths` names.
    pub fn load(paths: &Paths, config: &droppen_http::config::PluginSettings, feed: Option<Refresh>) -> Arc<Self> {
        Arc::new(Self::new(paths.instance_dir(), paths.instance_db(), config, feed))
    }

    /// `<instance>/plugin-packages`: every installed package, by id.
    pub fn packages_dir(&self) -> PathBuf {
        install::packages_dir(&self.instance_dir)
    }

    /// `<instance>/plugin-packages/<id>` — the unpacked package.
    pub fn package_dir(&self, id: &str) -> PathBuf {
        install::package_dir(&self.instance_dir, id)
    }

    /// `<instance>/plugins/<id>` — everything of one plugin's on this instance.
    pub fn dir(&self, id: &str) -> PathBuf {
        self.instance_dir.join("plugins").join(id)
    }

    /// `<instance>/plugins/<id>/store.db`.
    pub fn store_path(&self, id: &str) -> PathBuf {
        self.dir(id).join("store.db")
    }

    /// The instance directory.
    pub fn instance_dir(&self) -> &Path {
        &self.instance_dir
    }

    /// Every package installed in this instance, by id.
    ///
    /// Read from disk on every call rather than cached: an install or an
    /// uninstall made by the CLI beside a running server must be seen by that
    /// server's next request, and the list is a handful of small files.
    pub fn installed(&self) -> Vec<Installed> {
        let dir = self.packages_dir();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut installed = Vec::new();
        for entry in entries.filter_map(Result::ok) {
            // Install temporaries start with `.`, which no plugin id may, so
            // they are passed over here without a word.
            let Some(id) = entry.file_name().to_str().filter(|id| valid_id(id)).map(str::to_string) else {
                continue;
            };
            match install::read_package(&entry.path()) {
                Ok(package) => installed.push(package),
                Err(error) => tracing::warn!(plugin = id, %error, "an installed plugin cannot be read; leaving it out"),
            }
        }
        installed.sort_by(|left, right| left.manifest.id.cmp(&right.manifest.id));
        installed
    }

    /// One installed package, if it is there and readable.
    pub fn installed_package(&self, id: &str) -> Option<Installed> {
        valid_id(id).then(|| install::read_package(&self.package_dir(id)).ok()).flatten()
    }

    /// One installed plugin's manifest.
    pub fn manifest(&self, id: &str) -> Option<Manifest> {
        self.installed_package(id).map(|package| package.manifest)
    }

    /// Unpack and install `tarball` as this instance's copy of its plugin,
    /// replacing any previous install of the same id and switching it on
    /// (unless the configuration pins it off).
    pub fn install(&self, tarball: &[u8], by: Option<&str>) -> Result<PluginStatus, PluginError> {
        let installed = install::install(&self.instance_dir, tarball)?;
        let id = installed.manifest.id.as_str().to_string();
        if !self.force_on.contains(&id) && !self.force_off.contains(&id) {
            self.record(
                &id,
                &Decision {
                    enabled: true,
                    by: by.map(str::to_string),
                    at: store::now(),
                    reason: DecisionReason::Install,
                },
            );
        }
        tracing::info!(plugin = %id, build = %installed.build, version = %installed.manifest.version, ?by, "plugin installed");
        self.announce_status();
        self.status_of(&id).ok_or(PluginError::NotFound(id))
    }

    /// Remove the installed package of `id`. Its documents, its on/off
    /// decision and its droppen.app one stay for a later install.
    pub fn uninstall(&self, id: &str) -> Result<(), PluginError> {
        install::uninstall(&self.instance_dir, id)?;
        tracing::info!(plugin = id, "plugin uninstalled");
        self.announce_status();
        Ok(())
    }

    /// The store of a plugin that is on — opened, and made, on first use — or
    /// the reason it is refused. Every `/api/plugins/{id}/…` call starts here.
    pub fn require_enabled(&self, id: &str) -> Result<Arc<Store>, PluginError> {
        let status = self.status_of(id).ok_or_else(|| PluginError::NotFound(id.to_string()))?;
        if !status.enabled {
            return Err(PluginError::Disabled {
                id: id.to_string(),
                reason: status.reason,
            });
        }
        Ok(self.open_store(id))
    }

    /// The store of `id`, whatever its switch says: for the CLI, which decides
    /// for itself whether to make one.
    ///
    /// The handle is cached, but only for as long as its file is there: one
    /// moved aside since (a purge) is forgotten, and the store made afresh.
    pub(crate) fn open_store(&self, id: &str) -> Arc<Store> {
        let path = self.store_path(id);
        let mut stores = self.stores.lock_or_recover();
        if let Some(store) = stores.get(id) {
            if path.exists() {
                return store.clone();
            }
            tracing::warn!(plugin = id, path = %path.display(), "the plugin's store has gone from disk; opening a fresh one");
            droppen_instance::db::forget(&path);
            stores.remove(id);
        } else if !path.exists() {
            // Another handle in this process may still name a file that a CLI
            // in another process moved away.
            droppen_instance::db::forget(&path);
        }
        let store = Arc::new(Store::open(&path));
        stores.insert(id.to_string(), store.clone());
        store
    }

    /// The store of `id` if it already exists on disk; never makes one.
    pub(crate) fn existing_store(&self, id: &str) -> Option<Arc<Store>> {
        self.store_path(id).exists().then(|| self.open_store(id))
    }

    /// One document.
    pub fn get(&self, id: &str, name: &str) -> Result<Doc, PluginError> {
        let store = self.require_enabled(id)?;
        store.get(name)?.ok_or_else(|| StoreError::DocNotFound(name.to_string()).into())
    }

    /// Every document under `prefix`, without values.
    pub fn list(&self, id: &str, prefix: &str) -> Result<Vec<DocMeta>, PluginError> {
        Ok(self.require_enabled(id)?.list(prefix)?)
    }

    /// One compare-and-set write.
    pub fn put(&self, id: &str, name: &str, write: PutDoc, by: Option<&str>) -> Result<Doc, PluginError> {
        let store = self.require_enabled(id)?;
        let doc = store.put(name, write.expected_revision, write.value, by)?;
        self.published(id, std::slice::from_ref(&doc));
        Ok(doc)
    }

    /// Several compare-and-set writes, all or none.
    pub fn batch(&self, id: &str, writes: Vec<DocWrite>, by: Option<&str>) -> Result<Vec<Doc>, PluginError> {
        let store = self.require_enabled(id)?;
        let docs = store.batch(writes, by)?;
        self.published(id, &docs);
        Ok(docs)
    }

    /// Tell every client which documents moved.
    pub(crate) fn published(&self, id: &str, docs: &[Doc]) {
        if let Some(feed) = &self.feed {
            for doc in docs {
                FeedFrame::PluginDoc {
                    plugin: id,
                    name: &doc.name,
                    revision: doc.revision,
                }
                .publish(feed);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
