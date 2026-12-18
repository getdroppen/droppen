//! Cross-restart adoption, state sweeping, watching, and stopping of app instances.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use droppen_base::procs;
use droppen_base::time::iso8601;

#[cfg(doc)]
use super::launch::supervise;
use super::record::{self, AppRecord};
use super::{AppDataRootExt, AppInfo, AppType, Instance, Occupant, Origin, Registry, Survivor, REAP_AFTER, WATCH_POLL};

impl Registry {
    /// What became of one record: the pid and the port, asked separately.
    ///
    /// Separately because the interesting failures are the ones where the two
    /// disagree, and a single "is it up" would collapse them into each other.
    ///
    /// The pid question is *identity*, not liveness: a recycled number is alive
    /// and is not the app, and adopting on liveness alone would put a stranger's
    /// process in the list and eventually signal it. A record written before the
    /// token existed carries none and falls back to liveness, which is the same
    /// trade `provider::runs` makes — a guard that cannot tell must not
    /// refuse, or every restart would throw away a live editor.
    async fn survivor(&self, record: &AppRecord) -> Survivor {
        match (
            procs::is_same_process(record.pid, record.pid_token.as_deref()),
            self.occupant(record.port).await,
        ) {
            (true, Occupant::Ours) => Survivor::Alive,
            (true, Occupant::Nobody) => Survivor::Stranded,
            // Either the pid was recycled and the port is a stranger's, or the
            // pid is gone and something else — even another `code-server` —
            // has the port. Nothing here is ours to adopt or to signal.
            (_, Occupant::Foreign) | (false, Occupant::Ours) => Survivor::Usurped,
            (false, Occupant::Nobody) => Survivor::Dead,
        }
    }

    /// Pick up every app in `apps.json` that is still there, and tidy the rest.
    ///
    /// Runs at boot, after the instance lock and before the listener exists: a
    /// `GET /api/apps` must never answer from a half-read record, and a server
    /// that does not own the instance must not touch another server's apps.
    ///
    /// The four outcomes, and why each does what it does:
    ///
    /// 1. **alive** — the pid is still the process the record was written for,
    ///    and the port answers like `code-server`. Adopt it; the `/embed` proxy
    ///    works again the moment it is in the list.
    /// 2. **stranded** — pid there, nothing on the port. The app is serving
    ///    nobody and holds a state directory; stop it, but only once
    ///    [`still_ours`] has agreed twice over that the pid is what it says.
    /// 3. **usurped** — something else holds the port. Drop the record and say
    ///    so loudly, but signal nothing: after a pid has been recycled, the
    ///    process at that number may be anything at all, and killing a
    ///    stranger's service is the worst thing this code could do.
    /// 4. **dead** — neither. Drop the record.
    pub async fn readopt_all(self: &Arc<Self>) -> usize {
        let mut records = record::load(&self.instance.apps_file());
        // Oldest first, so the titles come back in the order the user made them
        // — the counter is all an adopted app has to be named from.
        records.sort_by(|left, right| left.started_at.cmp(&right.started_at));

        let mut adopted: Vec<(AppRecord, Arc<AtomicBool>)> = Vec::new();
        for record in records {
            match self.survivor(&record).await {
                Survivor::Alive => {
                    let exited = Arc::new(AtomicBool::new(false));
                    let counter = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let info = AppInfo {
                        id: record.id.clone(),
                        kind: record.kind,
                        title: format!("vscode {counter}"),
                        created_at: record.started_at.clone(),
                    };
                    tracing::info!(app = %record.id, pid = record.pid, port = record.port, "adopted a surviving app");
                    self.lock().push(Instance {
                        info,
                        port: record.port,
                        exited: exited.clone(),
                        pid: Some(record.pid),
                        pid_token: record.pid_token.clone(),
                        cwd: record.cwd.clone(),
                        origin: Origin::Adopted,
                    });
                    adopted.push((record, exited));
                }
                Survivor::Stranded => {
                    if still_ours(record.pid, record.pid_token.as_deref(), record.kind.program()).await {
                        tracing::info!(
                            app = %record.id,
                            pid = record.pid,
                            port = record.port,
                            "an app survived without its port; stopping it"
                        );
                        procs::terminate_group(record.pid);
                    } else {
                        tracing::warn!(
                            app = %record.id,
                            pid = record.pid,
                            "an app's pid is now something else entirely; leaving it alone"
                        );
                    }
                }
                Survivor::Usurped => tracing::warn!(
                    app = %record.id,
                    pid = record.pid,
                    port = record.port,
                    "the recorded port is held by something that is not this app; dropping the record and signalling nothing"
                ),
                Survivor::Dead => tracing::info!(app = %record.id, pid = record.pid, "an app did not survive the restart"),
            }
        }

        // One rewrite for the whole boot: whatever is in the list now is what
        // the *next* boot should find, and everything else is gone from it.
        self.refresh();
        let count = adopted.len();
        for (record, exited) in adopted {
            tokio::spawn(watch(Arc::downgrade(self), record, exited));
        }
        self.sweep_state().await;
        count
    }

    /// Delete the per-app state and logs of every app that is not running.
    ///
    /// A live app's settings directory is not dead weight — it is the open
    /// folder, the layout and the undo history of an editor the user still has
    /// in front of them, and deleting it pulls that out from under them. The log
    /// of an app that is gone is kept until the next boot on purpose: it is
    /// where a `code-server` that refused to start said why.
    async fn sweep_state(&self) {
        let keep: HashSet<String> = self.lock().iter().map(|instance| instance.info.id.clone()).collect();

        // Everything under the instance directory was put there by a server
        // holding this instance's lock — this one, or the one before it — so an
        // entry that is not a live app is this instance's own litter. Sweeping
        // by what is *there* rather than by what the journal still remembers is
        // what stops an app whose record was dropped two boots ago leaking its
        // state directory for ever.
        let root = self.instance.app_data_root();
        if let Ok(mut entries) = tokio::fs::read_dir(&root).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                let name = entry.file_name();
                // `<id>` is an app's state; `<id>.log` is what it said on its
                // way out. Both belong to the app the id names, and go together.
                let Some(name) = name.to_str() else { continue };
                if keep.contains(name.strip_suffix(".log").unwrap_or(name)) {
                    continue;
                }
                let path = entry.path();
                let _ = match entry.file_type().await {
                    Ok(kind) if kind.is_dir() => tokio::fs::remove_dir_all(&path).await,
                    _ => tokio::fs::remove_file(&path).await,
                };
            }
        }
    }

    /// Stop an app. `false` means there was no such instance.
    pub async fn close_app(&self, id: &str) -> bool {
        let Some(instance) = self.take(id) else { return false };
        instance.stop().await;
        true
    }

    /// Let go of every app, leaving every one of them running.
    ///
    /// Called from the shutdown supervisor: the app is *supposed* to outlive the
    /// server — that is what a restart-survivable editor means — and killing it
    /// would throw away exactly what the user restarted to keep. An app left
    /// holding a loopback port is not a leak; it is what the next boot adopts.
    ///
    /// `apps.json` is deliberately not rewritten, and the `detached` flag makes
    /// sure nothing else rewrites it either: it is the record the next boot
    /// adopts from, and it is already correct.
    pub fn shutdown_all(&self) -> usize {
        self.detached.store(true, Ordering::SeqCst);
        let mut instances = self.lock();
        let count = instances.len();
        instances.clear();
        count
    }

    /// Kill every app, sweep its record, and return how many were signalled.
    ///
    /// Not part of shutdown, and deliberately not reachable from the API: it
    /// exists so a test binary leaves no `code-server` processes behind, which
    /// detaching by design would otherwise guarantee it did. `SIGKILL` and no
    /// grace period, because this may be the last thing the process does and
    /// there is nobody left to escalate.
    ///
    /// The start-time token is the only guard available here — there is no
    /// runtime left to await a `ps` on — but it is the exact one, and an
    /// unguarded `SIGKILL` at a recorded pid is precisely how a stranger's
    /// process gets killed by a test tidying up after itself.
    pub fn kill_all(&self) -> usize {
        let mut instances = self.lock();
        let mut killed = 0;
        for instance in instances.drain(..) {
            let Some(pid) = instance.pid.filter(|_| !instance.exited.load(Ordering::SeqCst)) else {
                continue;
            };
            if instance.origin == Origin::Adopted && !procs::is_same_process(pid, instance.pid_token.as_deref()) {
                tracing::warn!(app = %instance.info.id, pid, "refusing to kill an adopted pid that is no longer the app it was recorded as");
                continue;
            }
            procs::signal_group(pid, libc::SIGKILL);
            killed += 1;
        }
        // Straight past the `detached` guard: a test that killed everything
        // must not leave a record of it behind for the next server on this
        // instance directory.
        record::save(&self.instance.apps_file(), &[]);
        killed
    }

    /// Register an already-listening loopback upstream as an app.
    ///
    /// The `/embed` proxy only ever asks "which port does this id mean", so
    /// this is the seam a test uses to put a real HTTP+websocket server behind
    /// an app id without a `code-server` install. Nothing in the server itself
    /// calls it; the returned instance has no process, so it is never recorded
    /// in `apps.json`, and [`close_app`] and [`kill_all`] drop it from the list
    /// and signal nothing.
    ///
    /// [`close_app`]: Registry::close_app
    /// [`kill_all`]: Registry::kill_all
    pub fn register_upstream(&self, port: u16) -> AppInfo {
        let counter = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let info = AppInfo {
            id: uuid::Uuid::new_v4().to_string(),
            kind: AppType::Vscode,
            title: format!("vscode {counter}"),
            created_at: iso8601(std::time::SystemTime::now()),
        };
        self.lock().push(Instance {
            info: info.clone(),
            port,
            exited: Arc::new(AtomicBool::new(false)),
            pid: None,
            pid_token: None,
            cwd: None,
            origin: Origin::Spawned,
        });
        info
    }
}

/// Whether `pid` is still the app it was recorded as, by both of the tests this
/// server has for it.
///
/// The start-time token is the exact one: two processes that shared a pid
/// necessarily started at different moments, so a token that disagrees is proof
/// of reuse. It is also the one that can abstain — a record written before the
/// guard existed carries none, and a platform may have none to give — and on its
/// own it would then wave a recycled pid straight through. The command line is
/// the weaker test but never abstains. So both are asked, and both must agree,
/// before anything of ours signals a process it did not spawn.
///
/// Asked in that order on purpose: a token that already disagrees settles it
/// without paying for a `ps`.
async fn still_ours(pid: u32, token: Option<&str>, program: &str) -> bool {
    procs::is_same_process(pid, token) && procs::is_running(pid, program).await
}

impl Instance {
    /// Ask an instance's process group to stop, if it is still ours to ask.
    ///
    /// The guard is only for an *adopted* pid: one this process spawned is still an
    /// unreaped child of ours, and a pid cannot be recycled before it is reaped.
    async fn stop(&self) {
        let Some(pid) = self.pid else { return };
        if self.exited.load(Ordering::SeqCst) {
            return;
        }
        if self.origin == Origin::Adopted && !still_ours(pid, self.pid_token.as_deref(), self.info.kind.program()).await {
            tracing::warn!(
                app = %self.info.id,
                pid,
                "refusing to signal an adopted pid that is no longer the app it was recorded as"
            );
            return;
        }
        procs::terminate_group(pid);
    }
}

/// Notice when an *adopted* app exits.
///
/// A spawned app has [`supervise`] holding its `Child` and is told the instant
/// it dies. An adopted one is a number in a list: nothing wakes anybody when it
/// goes, so `GET /api/apps` would advertise a dead editor until the next restart
/// unless something looks. A `Weak` so a shut-down registry is not kept alive by
/// its own watchers.
pub(super) async fn watch(registry: Weak<Registry>, record: AppRecord, exited: Arc<AtomicBool>) {
    let AppRecord { id, pid, ref pid_token, .. } = record;
    loop {
        tokio::time::sleep(WATCH_POLL).await;
        let Some(registry) = registry.upgrade() else { return };
        // Closed, or the server let go of it: either way there is nothing here
        // left to watch.
        if !registry.holds(&id) || exited.load(Ordering::SeqCst) {
            return;
        }
        // Identity rather than liveness, for the same reason adoption asks it:
        // a pid the kernel has handed on is not this app still running, and
        // reporting it as one would advertise a dead editor for ever.
        if procs::is_same_process(pid, pid_token.as_deref()) {
            continue;
        }
        exited.store(true, Ordering::SeqCst);
        registry.refresh();
        tracing::info!(app = %id, pid, "an adopted app exited");
        tokio::time::sleep(REAP_AFTER).await;
        registry.forget(&id);
        return;
    }
}
