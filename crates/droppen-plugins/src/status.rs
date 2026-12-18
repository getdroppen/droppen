//! Per-instance plugin switches, status evaluation, and feed announcements.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use droppen_instance::db::scope;
use droppen_plugin_sdk::{sdk_version, Manifest, PluginStatus};
use serde::{Deserialize, Serialize};

use super::assets::entry_url;
use super::install::Installed;
use super::{store, FeedFrame, PluginError, Plugins};

/// The `state.db` row holding `id`'s droppen.app switch, in scope `plugins`.
///
/// A key no plugin id can name: ids carry no `:`.
fn cloud_row(id: &str) -> String {
    format!("cloud:{id}")
}

/// Who switched a plugin, and through what.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionReason {
    /// The settings page (`PUT /api/plugins/{id}/enabled` or `…/cloud`).
    Settings,
    /// `remote-hand-server plugin enable|disable|cloud`.
    Cli,
    /// A decision written by the boot that moved a built-in feature into a
    /// plugin, which turned it on where it had data. Nothing writes it now, but
    /// the rows it wrote remain.
    Migrated,
    /// `plugin install` (or `POST /api/plugins`), which turns a plugin on.
    Install,
}

/// An instance's own decision about one plugin, as its `state.db` keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    /// On or off.
    pub enabled: bool,
    /// The signed-in user who decided, when there was one.
    pub by: Option<String>,
    /// When, ISO-8601.
    pub at: String,
    /// Through what.
    pub reason: DecisionReason,
}

/// An instance's decision to let droppen.app show one plugin, as its
/// `state.db` keeps it. Apart from the on/off [`Decision`]: the configuration
/// pins that one, and not this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudDecision {
    /// Shown or not.
    pub shown: bool,
    /// The signed-in user who decided, when there was one.
    pub by: Option<String>,
    /// When, ISO-8601.
    pub at: String,
    /// Through what.
    pub reason: DecisionReason,
}

impl Plugins {
    /// The instance's decision about `id`, if it ever made one.
    pub fn decision(&self, id: &str) -> Option<Decision> {
        let raw = droppen_instance::db::at(&self.instance_db).kv_get(scope::PLUGINS, id)?;
        serde_json::from_str(&raw)
            .map_err(|error| tracing::warn!(plugin = id, %error, "an unreadable plugin switch; treating it as never decided"))
            .ok()
    }

    pub(super) fn record(&self, id: &str, decision: &Decision) {
        let value = serde_json::to_string(decision).expect("a decision serialises");
        droppen_instance::db::at(&self.instance_db).kv_set(scope::PLUGINS, id, &value);
    }

    /// The instance's droppen.app decision about `id`, if it ever made one.
    pub fn cloud_decision(&self, id: &str) -> Option<CloudDecision> {
        let raw = droppen_instance::db::at(&self.instance_db).kv_get(scope::PLUGINS, &cloud_row(id))?;
        serde_json::from_str(&raw)
            .map_err(|error| tracing::warn!(plugin = id, %error, "an unreadable droppen.app switch; treating it as never decided"))
            .ok()
    }

    fn record_cloud(&self, id: &str, decision: &CloudDecision) {
        let value = serde_json::to_string(decision).expect("a decision serialises");
        droppen_instance::db::at(&self.instance_db).kv_set(scope::PLUGINS, &cloud_row(id), &value);
    }

    /// Every installed plugin as this instance sees it, by id.
    pub fn status(&self) -> Vec<PluginStatus> {
        let installed = self.installed();
        if installed.is_empty() {
            // Nothing installed: not even the instance database is consulted.
            return Vec::new();
        }
        let statuses: Vec<PluginStatus> = installed.iter().map(|package| self.evaluate(package, None)).collect();
        // The key is made only for a plugin that will actually hand its code
        // to a page; a list of plugins that are all off needs none.
        if !statuses.iter().any(|status| status.enabled) {
            return statuses;
        }
        let key = self.asset_key();
        installed.iter().map(|package| self.evaluate(package, Some(&key))).collect()
    }

    /// [`Self::status`], off the async runtime: it reads the instance's
    /// database and lists a directory, and runs on every feed attach.
    pub async fn status_async(self: &Arc<Self>) -> Vec<PluginStatus> {
        let plugins = self.clone();
        tokio::task::spawn_blocking(move || plugins.status()).await.unwrap_or_else(|error| {
            tracing::error!(%error, "cannot read the plugins' status");
            Vec::new()
        })
    }

    /// Every installed plugin that droppen.app may show (`enabled && cloud`),
    /// with `entry: None` so the instance's capability key never leaves the
    /// machine (`docs/plugins/cloud.md` §6).
    pub fn cloud_status(&self) -> Vec<PluginStatus> {
        let installed = self.installed();
        if installed.is_empty() {
            return Vec::new();
        }
        installed
            .iter()
            .map(|package| self.evaluate(package, None))
            .filter(|status| status.enabled && status.cloud)
            .collect()
    }

    /// [`Self::cloud_status`], off the async runtime.
    pub async fn cloud_status_async(self: &Arc<Self>) -> Vec<PluginStatus> {
        let plugins = self.clone();
        tokio::task::spawn_blocking(move || plugins.cloud_status()).await.unwrap_or_else(|error| {
            tracing::error!(%error, "cannot read the cloud plugins' status");
            Vec::new()
        })
    }

    /// Whether `id` is installed, enabled (and compatible), and switched on for
    /// droppen.app.
    pub fn is_cloud_enabled(&self, id: &str) -> bool {
        self.status_of(id).is_some_and(|status| status.enabled && status.cloud)
    }

    /// [`Self::is_cloud_enabled`], off the async runtime.
    pub async fn is_cloud_enabled_async(self: &Arc<Self>, id: String) -> bool {
        let plugins = self.clone();
        tokio::task::spawn_blocking(move || plugins.is_cloud_enabled(&id)).await.unwrap_or(false)
    }

    /// Require that `id` is installed, enabled, and switched on for
    /// droppen.app; anything else is `PluginError::NotFound` so a cloud caller
    /// cannot tell an unknown plugin from a local-only or disabled one.
    pub fn require_cloud_enabled(&self, id: &str) -> Result<PluginStatus, PluginError> {
        let status = self.status_of(id).ok_or_else(|| PluginError::NotFound(id.to_string()))?;
        if !status.enabled || !status.cloud {
            return Err(PluginError::NotFound(id.to_string()));
        }
        Ok(status)
    }

    /// One installed plugin as this instance sees it.
    pub fn status_of(&self, id: &str) -> Option<PluginStatus> {
        let package = self.installed_package(id)?;
        let status = self.evaluate(&package, None);
        if status.enabled {
            let key = self.asset_key();
            return Some(self.evaluate(&package, Some(&key)));
        }
        Some(status)
    }

    pub(super) fn evaluate(&self, package: &Installed, key: Option<&str>) -> PluginStatus {
        let manifest = &package.manifest;
        let id = manifest.id.as_str();
        let mut status = manifest.effective(
            self.force_on.contains(id),
            self.force_off.contains(id),
            self.decision(id).as_ref(),
            &package.build,
        );
        if status.enabled {
            if let Some(key) = key {
                status.entry = Some(entry_url(key, id, &package.build, &package.entry));
            }
        }
        status.cloud = self.cloud_decision(id).is_some_and(|decision| decision.shown);
        status.notices = self.notice_list(id);
        status.notice = (!status.notices.is_empty()).then(|| status.notices.iter().map(|n| n.text.as_str()).collect::<Vec<_>>().join("；"));
        status
    }

    /// Whether `id` is installed, on here and compatible.
    pub fn is_enabled(&self, id: &str) -> bool {
        self.status_of(id).is_some_and(|status| status.enabled)
    }

    /// Turn `id` on or off for this instance. Refused for a plugin this
    /// instance has not installed, and for one the configuration pins.
    pub fn set_enabled(&self, id: &str, enabled: bool, by: Option<&str>, reason: DecisionReason) -> Result<PluginStatus, PluginError> {
        if self.installed_package(id).is_none() {
            return Err(PluginError::NotFound(id.to_string()));
        }
        if self.force_on.contains(id) || self.force_off.contains(id) {
            return Err(PluginError::Forced(id.to_string()));
        }
        self.record(
            id,
            &Decision {
                enabled,
                by: by.map(str::to_string),
                at: store::now(),
                reason,
            },
        );
        tracing::info!(plugin = id, enabled, ?by, ?reason, "plugin switched");
        self.announce_status();
        self.status_of(id).ok_or_else(|| PluginError::NotFound(id.to_string()))
    }

    /// Let droppen.app show `id` for this instance, or stop it. Refused for a
    /// plugin this instance has not installed, and for a bridged (`cloud:`)
    /// caller — a lock of its own behind the routes'. Not refused for one the
    /// configuration pins: it pins on or off, not this.
    pub fn set_cloud(&self, id: &str, shown: bool, by: Option<&str>, reason: DecisionReason) -> Result<PluginStatus, PluginError> {
        if self.installed_package(id).is_none() || by.is_some_and(|by| by.starts_with("cloud:")) {
            return Err(PluginError::NotFound(id.to_string()));
        }
        self.record_cloud(
            id,
            &CloudDecision {
                shown,
                by: by.map(str::to_string),
                at: store::now(),
                reason,
            },
        );
        tracing::info!(plugin = id, shown, ?by, ?reason, "plugin's droppen.app switch set");
        self.announce_status();
        self.status_of(id).ok_or_else(|| PluginError::NotFound(id.to_string()))
    }

    /// Send every client the current list (`{"type":"plugins", …}`).
    pub fn announce_status(&self) {
        if let Some(feed) = &self.feed {
            FeedFrame::Plugins { plugins: self.status() }.publish(feed);
        }
    }

    fn notice_list(&self, id: &str) -> Vec<droppen_plugin_sdk::PluginNotice> {
        let mut list = Vec::new();
        if let Some(corpse) = reset_store(&self.dir(id)) {
            list.push(droppen_plugin_sdk::PluginNotice {
                id: "store-reset".into(),
                kind: "storeReset".into(),
                text: format!("存储已重置，旧文件在 {}", corpse.display()),
                at: String::new(),
                dismissible: false,
            });
        }
        list
    }
}

/// The newest `store.corrupt-<time>` a reset left beside a plugin's store.
fn reset_store(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let stamp: u64 = name.strip_prefix("store.corrupt-")?.parse().ok()?;
            Some((stamp, entry.path()))
        })
        .max()
        .map(|(_, path)| path)
}

/// Working out one plugin's switch.
pub trait PluginManifestExt {
    /// Configuration first, then the instance's decision, then off — and on
    /// only when compatible.
    fn effective(&self, force_on: bool, force_off: bool, decision: Option<&Decision>, build: &str) -> PluginStatus;
}

impl PluginManifestExt for Manifest {
    fn effective(&self, force_on: bool, force_off: bool, decision: Option<&Decision>, build: &str) -> PluginStatus {
        let manifest = self;
        let host = sdk_version();
        let compatible = manifest.compatible_with(&host);
        let (wanted, why_off, pinned) = if force_off {
            (false, Some("disabled by the server configuration".to_string()), true)
        } else if force_on {
            (true, None, true)
        } else if let Some(decision) = decision {
            let by = decision.by.as_deref().map(|by| format!(" by {by}")).unwrap_or_default();
            (decision.enabled, Some(format!("turned off on this instance{by}")), false)
        } else {
            (false, Some("installed, and off until switched on for this instance".to_string()), false)
        };
        let reason = if !compatible {
            Some(format!(
                "needs Droppen plugin SDK {}; this host implements {host}",
                manifest.engines.droppen
            ))
        } else if !wanted {
            why_off
        } else if pinned {
            Some("enabled by the server configuration".to_string())
        } else {
            None
        };
        PluginStatus {
            id: manifest.id.clone(),
            version: manifest.version.clone(),
            name: manifest.name.clone(),
            enabled: wanted && compatible,
            switched_on: wanted,
            compatible,
            forced: pinned,
            reason,
            notice: None,
            notices: Vec::new(),
            build: build.to_string(),
            entry: None,
            aliases: manifest.aliases.clone(),
            permissions: manifest.permissions.clone(),
            cloud: false,
        }
    }
}
