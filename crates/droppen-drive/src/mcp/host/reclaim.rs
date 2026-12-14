//! Process-wide registry, drain-aware lease reclamation, and crash-recovery
//! record persistence for hosted stdio MCP processes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::{lock, Hosted, Shared, StdioHosts, MARKER, STOP_GRACE};

/// Marks a [`Hosted`] process as running `initialize` until dropped.
pub(crate) struct InitializeGuard<'a>(&'a Hosted);

impl Drop for InitializeGuard<'_> {
    fn drop(&mut self) {
        self.0.initializing.store(false, Ordering::SeqCst);
    }
}

/// What is written down for the next start (`RECORD`): the run's [`MARKER`]
/// value, and its process groups.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Record {
    pub(super) marker: String,
    pub(super) groups: Vec<Recorded>,
}

/// One process group of a [`Record`].
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Recorded {
    pub(super) pgid: u32,
    pub(super) started: Option<String>,
    pub(super) boot: Option<String>,
}

fn hosts_registry() -> &'static Mutex<HashMap<PathBuf, Vec<Weak<Shared>>>> {
    static HOSTS: OnceLock<Mutex<HashMap<PathBuf, Vec<Weak<Shared>>>>> = OnceLock::new();
    HOSTS.get_or_init(Mutex::default)
}

pub(super) fn register_hosts(shared: &Arc<Shared>) {
    let mut map = lock(hosts_registry());
    let entries = map.entry(shared.instance_db.clone()).or_default();
    entries.retain(|weak| weak.strong_count() > 0);
    entries.push(Arc::downgrade(shared));
}

pub(super) fn unregister_hosts(shared: &Arc<Shared>) {
    let mut map = lock(hosts_registry());
    if let Some(entries) = map.get_mut(&shared.instance_db) {
        entries.retain(|weak| weak.upgrade().is_some_and(|s| !Arc::ptr_eq(&s, shared)));
        if entries.is_empty() {
            map.remove(&shared.instance_db);
        }
    }
}

/// Reclaim every hosted stdio process bound to `(instance_db, session_key,
/// nonce)` and return completion receivers for each.
///
/// Idle processes and processes still running `initialize` (which have not yet
/// handed an `Mcp-Session-Id` or HTTP 200 SSE stream to their caller) are
/// stopped immediately. Already-initialized processes with an in-flight request
/// (such as `tools/list`) are allowed to finish that request for up to
/// [`STOP_GRACE`] before being stopped, preventing SSE stream truncation on
/// Codex startup lease rebind.
pub(crate) fn stop_lease(instance_db: &Path, session_key: &str, nonce: &str) -> Vec<watch::Receiver<bool>> {
    let live_hosts: Vec<Arc<Shared>> = {
        let mut map = lock(hosts_registry());
        let Some(entries) = map.get_mut(instance_db) else {
            return Vec::new();
        };
        let mut upgraded = Vec::with_capacity(entries.len());
        entries.retain(|weak| match weak.upgrade() {
            Some(shared) => {
                upgraded.push(shared);
                true
            }
            None => false,
        });
        if entries.is_empty() {
            map.remove(instance_db);
        }
        upgraded
    };
    let mut pending = Vec::new();
    for shared in live_hosts {
        let matching: Vec<Arc<Hosted>> = lock(&shared.table)
            .hosted
            .values()
            .filter(|one| one.session_key == session_key && one.nonce == nonce)
            .cloned()
            .collect();
        for one in matching {
            pending.push(one.stop_after_inflight("the agent process that started it ended"));
        }
    }
    pending
}

impl Hosted {
    pub(super) fn is_initializing(&self) -> bool {
        self.initializing.load(Ordering::SeqCst)
    }

    pub(super) fn is_idle(&self) -> bool {
        let state = lock(&self.state);
        state.open.is_empty() && state.delivering == 0
    }

    /// Mark this process as running `initialize` until the returned guard drops.
    pub(crate) fn begin_initialize(&self) -> InitializeGuard<'_> {
        self.initializing.store(true, Ordering::SeqCst);
        InitializeGuard(self)
    }

    /// Stop `self` immediately if it is idle or still running `initialize`;
    /// otherwise let its in-flight request(s) finish for up to [`STOP_GRACE`]
    /// and then stop it immediately.
    pub(super) fn stop_after_inflight(self: &Arc<Self>, why: &'static str) -> watch::Receiver<bool> {
        if self.is_idle() || self.is_initializing() || self.is_stopping() {
            return self.stop_in_background(why);
        }
        let done = self.stopped.subscribe();
        if self.draining.swap(true, Ordering::SeqCst) {
            return done;
        }
        // Re-check after setting `draining` so a request that finished right
        // before the flag was stored does not pay a task hop.
        if self.is_idle() || self.is_initializing() || self.is_stopping() {
            return self.stop_in_background(why);
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return self.stop_in_background(why);
        };
        let one = Arc::clone(self);
        runtime.spawn(async move {
            let deadline = tokio::time::Instant::now() + STOP_GRACE;
            loop {
                let notified = one.idle_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if one.is_idle() || one.is_initializing() || one.is_stopping() {
                    break;
                }
                if tokio::time::timeout_at(deadline, notified).await.is_err() {
                    break;
                }
            }
            one.stop_in_background(why);
        });
        done
    }
}

impl StdioHosts {
    /// Stop what an earlier run of this server on the instance left running
    /// (`RECORD`), as it died without stopping it, in this boot of the
    /// machine. For the owner of the instance, at its start, before any
    /// process of its own; this server writes the record from then on.
    /// Blocking. How many groups it stopped.
    pub(crate) fn reclaim(&self) -> usize {
        let record: Record = std::fs::read_to_string(&self.shared.record)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let boot = droppen_base::procs::boot_token();
        let marked = format!("{MARKER}={}", record.marker);
        let stopped: Vec<u32> = record
            .groups
            .iter()
            .filter(|group| boot.is_some() && group.boot == boot)
            .filter(|group| {
                if droppen_base::procs::alive(group.pgid) {
                    droppen_base::procs::is_same_process_strict(group.pgid, group.started.as_deref())
                } else {
                    !record.marker.is_empty() && droppen_base::procs::group_marked(group.pgid, &marked)
                }
            })
            .map(|group| group.pgid)
            .collect();
        #[cfg(unix)]
        droppen_base::procs::stop_groups_now(&stopped, STOP_GRACE, || {});
        let _ = std::fs::remove_file(&self.shared.record);
        self.shared.owner.store(true, Ordering::SeqCst);
        self.shared.write_record();
        if !stopped.is_empty() {
            tracing::info!(
                groups = stopped.len(),
                "mcp stdio: stopped the processes an earlier run of this server left"
            );
        }
        stopped.len()
    }
}

impl Shared {
    /// Write down the process groups that run, or none: the owner only, one
    /// write at a time, each of the table as it is then.
    pub(super) fn write_record(&self) {
        if !self.owner.load(Ordering::SeqCst) {
            return;
        }
        let _writing = lock(&self.writing);
        let boot = droppen_base::procs::boot_token();
        let groups: Vec<Recorded> = lock(&self.table)
            .hosted
            .values()
            .filter_map(|one| {
                one.pid.map(|pgid| Recorded {
                    pgid,
                    started: one.started.clone(),
                    boot: boot.clone(),
                })
            })
            .collect();
        if groups.is_empty() {
            let _ = std::fs::remove_file(&self.record);
            return;
        }
        let record = Record {
            marker: self.marker.clone(),
            groups,
        };
        let Ok(text) = serde_json::to_string(&record) else { return };
        let temp = self.record.with_extension("json.tmp");
        if std::fs::write(&temp, text).and_then(|()| std::fs::rename(&temp, &self.record)).is_err() {
            tracing::warn!(record = %self.record.display(), "mcp stdio: cannot write down the running processes");
        }
    }
}
