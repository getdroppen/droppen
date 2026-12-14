//! The terminal registry and client attachments.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use droppen_base::process_env::{self, Env};
use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;
use droppen_pty::client::{self, Link};
use droppen_pty::proto::{self, Frame, Meta, Resize};
use droppen_pty::sidecar::{self, Sidecars};

#[cfg(doc)]
use super::entry::Sink;
use super::entry::{Entry, Listeners, Replay};
use super::link::{await_link, identify, reap_killed, start_link, terminate_shim, SpawnShimExt};
use super::{Chunk, CreateSpec, ExitHook, TerminalError, TerminalInfo, CLEARED_NOTE, MAX_TERMINALS, READOPT_BUDGET, TERM};
#[cfg(doc)]
use super::{BUFFER_CAP, LISTENER_QUEUE_CAP};

/// Every live terminal.
///
/// Lives in the application state rather than in a `static` — like
/// `droppen_drive::feed::FeedRegistry`, and for the same reason: two servers in one
/// process (which is what the integration tests run) must not share or reap each
/// other's terminals. With shims that reason is stronger, not weaker: the
/// registry is scoped to one [`InstanceDirs`], and two registries on different
/// instances cannot see each other's shims at all.
pub struct Registry {
    /// Where a terminal starts when no `cwd` is given, and the boundary
    /// [`Registry::resolve_safe`] refuses to let one escape.
    paths: Arc<Paths>,
    /// The instance directory this registry owns. Every sidecar lives under it.
    pub(super) instance: Arc<InstanceDirs>,
    pub(super) entries: Mutex<HashMap<String, Arc<Entry>>>,
    /// Terminals that have been killed but whose shims have not confirmed it yet.
    ///
    /// A killed terminal leaves the registry at once — it is gone as far as the
    /// API is concerned — but its shim is still being wound down by
    /// [`reap_killed`]. Keeping a reference here is what lets [`Registry::kill_all`]
    /// finish the job synchronously if the process is about to end, which is the
    /// difference between a test binary that leaves no shells behind and one
    /// that leaves one per kill.
    pub(super) dying: Mutex<Vec<Arc<Entry>>>,
    /// Hands out [`Entry::seq`]; monotonic for the life of the *terminal*, not
    /// the process — adoption restores it from the meta files.
    created: AtomicU64,
}

impl Registry {
    /// An empty registry on `paths`, owning `instance`.
    pub fn new(paths: Arc<Paths>, instance: Arc<InstanceDirs>) -> Arc<Self> {
        Arc::new(Self {
            paths,
            instance,
            entries: Mutex::new(HashMap::new()),
            dying: Mutex::new(Vec::new()),
            created: AtomicU64::new(0),
        })
    }

    /// Every terminal whose process is still running.
    pub fn list(&self) -> Vec<TerminalInfo> {
        let entries = self.entries.lock().expect("terminal registry poisoned");
        let mut live: Vec<&Arc<Entry>> = entries.values().filter(|entry| !entry.exited.load(Ordering::SeqCst)).collect();
        live.sort_by_key(|entry| entry.seq);
        live.into_iter()
            .map(|entry| entry.info.lock().expect("terminal info poisoned").clone())
            .collect()
    }

    /// A terminal running the user's login shell.
    pub async fn create_terminal(self: &Arc<Self>, cwd: Option<String>, title: Option<String>) -> Result<TerminalInfo, TerminalError> {
        let mut spec = CreateSpec::new(login_shell(), vec!["-l".to_string()]);
        spec.cwd = cwd;
        spec.title = title;
        self.create_terminal_with(spec).await
    }

    /// A terminal running an arbitrary command; see [`CreateSpec`].
    ///
    /// The order is the recovery story in miniature: **meta first**, then the
    /// shim, then the link. A crash between the meta and the spawn leaves an
    /// identity with no socket, which adoption sweeps; a crash between the spawn
    /// and the link leaves a shim with an identity, which adoption *keeps*. The
    /// other order would lose a live shell.
    pub async fn create_terminal_with(self: &Arc<Self>, spec: CreateSpec) -> Result<TerminalInfo, TerminalError> {
        if self.count() >= MAX_TERMINALS {
            return Err(TerminalError::TooMany);
        }
        let workdir = match spec.cwd.as_deref().map(str::trim) {
            Some(cwd) if !cwd.is_empty() => spec.cwd.clone().expect("checked above"),
            _ => self.paths.home.to_string_lossy().into_owned(),
        };
        let mut env = spec.env.clone().unwrap_or_else(terminal_env);
        env.entry("TERM".to_string()).or_insert_with(|| TERM.to_string());

        let id = uuid::Uuid::new_v4().to_string();
        let seq = self.created.fetch_add(1, Ordering::SeqCst);
        let info = TerminalInfo {
            id: id.clone(),
            title: default_title(spec.title.as_deref(), self.count() + 1),
            cwd: workdir.clone(),
            created_at: droppen_base::time::iso8601(std::time::SystemTime::now()),
        };
        let sidecars = Sidecars::new(self.instance.pty_shims(), &id);
        let meta = Meta {
            id: id.clone(),
            title: info.title.clone(),
            cwd: info.cwd.clone(),
            created_seq: seq,
            shell: spec.command.clone(),
            created_at: info.created_at.clone(),
        };
        sidecars.write_meta(&meta).await.map_err(|error| {
            tracing::error!(%error, "cannot record a terminal's identity");
            TerminalError::Spawn
        })?;
        sidecars.ensure_socket_dir().map_err(|error| {
            tracing::error!(%error, "cannot create the shim's socket directory");
            sidecars.remove_all();
            TerminalError::Spawn
        })?;

        let shim_pid = sidecars
            .spawn_shim(&spec.command, &spec.args, &workdir, &env, spec.size)
            .await
            .map_err(|error| {
                tracing::error!(%error, command = %spec.command, "cannot spawn a pty shim");
                sidecars.remove_all();
                TerminalError::Spawn
            })?;

        let link = match await_link(&sidecars.socket(), 0).await {
            Ok(link) => link,
            Err(error) => {
                // The shim is running and holds a shell nothing will ever be
                // able to reach: it must not be left behind just because the
                // handshake failed.
                tracing::error!(%error, shim_pid, "a freshly spawned shim never answered; killing it");
                terminate_shim(shim_pid);
                sidecars.remove_all();
                return Err(TerminalError::Spawn);
            }
        };

        let (entry, outbound) = self.register(info.clone(), seq, sidecars, shim_pid, &link, spec.on_exit);
        // The size itself went to the shim, which opened the pty with it. All
        // that is left here is the latch: an attaching browser must not be able
        // to narrow a terminal whose width the server chose on purpose.
        if spec.size.is_some() {
            entry.size_locked.store(true, Ordering::SeqCst);
        }
        start_link(Arc::downgrade(self), entry, link, outbound, spec.on_data, Vec::new());
        Ok(info)
    }

    /// Re-attach to every shim this instance left behind, and return how many
    /// were adopted before [`READOPT_BUDGET`] ran out.
    ///
    /// Runs once at boot, *before* the listener exists, which is what shapes it:
    /// every terminal is adopted concurrently and the whole scan shares one
    /// budget. Serially, a directory of shims that will not answer cost a
    /// handshake timeout each before the next one was even tried, and the server
    /// bound nothing in the meantime — the failure a user sees is not a slow tab
    /// but a server that never starts.
    ///
    /// Anything still in flight when the budget runs out is left running rather
    /// than abandoned. It registers itself when the shim finally answers (see
    /// [`Registry::readopt_one`]), so a terminal adopted at t+12 s is late to
    /// `GET /api/terminals` and nothing worse.
    ///
    /// Concurrency cannot reorder the user's tabs, because the order was never
    /// registration order: [`Registry::list`] sorts on [`Entry::seq`], which
    /// comes off the meta file, and [`identify`] reads and orders every identity
    /// — the cap below then applies to that order — before the first handshake
    /// is attempted.
    pub async fn readopt_all(self: &Arc<Self>) -> usize {
        let dir = self.instance.pty_shims();
        let ids = sidecar::scan(&dir).await;
        let claimed: Vec<Sidecars> = ids.iter().map(|id| Sidecars::new(&dir, id)).collect();
        // Before anything else: sockets nothing claims are debris from a crash
        // between spawning a shim and recording what it was.
        sidecar::sweep_orphan_sockets(&dir, &claimed).await;

        let mut candidates = identify(&dir, &ids).await;
        // Taken from the identities rather than from what is adopted, and before
        // any of them is attached: a terminal created while a slow adoption is
        // still in flight must still sort after everything on disk.
        let highest = candidates.iter().map(|(meta, _)| meta.created_seq + 1).max().unwrap_or(0);
        self.created.fetch_max(highest, Ordering::SeqCst);

        // The same ceiling the create path enforces. An instance directory can
        // hold more than [`MAX_TERMINALS`] identities — a server that crashed
        // often enough leaves them — and adopting all of them would put the
        // registry somewhere `create_terminal_with` can never take it. The
        // extras keep their sidecars: their shells are alive, and removing the
        // identity is the one thing that would orphan one for good, so a boot
        // with room adopts them instead.
        let room = MAX_TERMINALS.saturating_sub(self.count());
        if candidates.len() > room {
            let over = candidates.split_off(room);
            tracing::warn!(
                over = over.len(),
                cap = MAX_TERMINALS,
                "more surviving terminals than the cap allows; leaving the newest for a later boot"
            );
        }

        let adopted = Arc::new(AtomicUsize::new(0));
        let tasks: Vec<_> = candidates
            .into_iter()
            .map(|(meta, sidecars)| {
                let registry = self.clone();
                let adopted = adopted.clone();
                tokio::spawn(async move {
                    if registry.readopt_one(meta, sidecars).await {
                        adopted.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        // Dropping the handles detaches rather than cancels, which is the whole
        // point: what the budget stops *waiting* for still runs to completion.
        if tokio::time::timeout(READOPT_BUDGET, futures_util::future::join_all(tasks)).await.is_err() {
            tracing::warn!(
                budget = ?READOPT_BUDGET,
                "adoption is taking longer than its budget; the rest will land while the server is already listening"
            );
        }
        adopted.load(Ordering::SeqCst)
    }

    /// Re-attach to one surviving shim, and say whether it became a terminal.
    ///
    /// Authority first and attachment last, because each step can only be
    /// trusted if the one before it held:
    ///
    /// 1. **tombstone** — the shell already exited. Report it and sweep; there
    ///    is nothing to attach to and a socket may still be lingering.
    /// 2. **socket** — absent, with no tombstone, means the shim died without
    ///    saying so. Report an unknown exit and sweep.
    /// 3. **corpse guards** — only now attach, and refuse if a tombstone
    ///    appeared during the handshake or if the pid the shim named is dead.
    ///    Both are the same failure: a shim minding a corpse would otherwise be
    ///    adopted as a working terminal that never produces another byte.
    ///
    /// The identity ([`identify`]) is read before any of this, so what arrives
    /// here is already known to be a terminal rather than debris.
    async fn readopt_one(self: &Arc<Self>, meta: Meta, mut sidecars: Sidecars) -> bool {
        let id = meta.id.clone();
        if let Some(tombstone) = sidecars.read_tombstone().await {
            tracing::info!(%id, exit_code = tombstone.exit_code, at = %tombstone.at, "a surviving terminal had already exited");
            sidecars.remove_all();
            return false;
        }
        if sidecars.tombstoned() {
            tracing::info!(%id, "a surviving terminal had already exited (status unreadable)");
            sidecars.remove_all();
            return false;
        }
        // The current fallback folder, then the pre-rename one: a shim started
        // before the rename is still serving its shell and must be adoptable.
        let Some(socket) = sidecars.adopt_socket() else {
            tracing::warn!(%id, "a pty shim went away without leaving an exit file");
            sidecars.remove_all();
            return false;
        };

        let cursor = sidecars.read_cursor().await;
        let link = match client::connect(&socket, cursor).await {
            Ok(link) => link,
            Err(error) => {
                tracing::warn!(%id, %error, "a pty shim would not answer; sweeping it");
                sidecars.remove_all();
                return false;
            }
        };
        // The guards run *after* the hello, because one of them needs what
        // the hello carries, and the other can only have become true during
        // it.
        if sidecars.tombstoned() || !droppen_base::procs::alive(link.shell_pid) {
            tracing::warn!(%id, shell_pid = link.shell_pid, "refusing to adopt a shim minding a dead shell");
            drop(link);
            sidecars.remove_all();
            return false;
        }

        let info = TerminalInfo {
            id: meta.id.clone(),
            title: meta.title.clone(),
            cwd: meta.cwd.clone(),
            created_at: meta.created_at.clone(),
        };
        // Registered before the repaint is asked for, which is what makes a slow
        // adoption merely late rather than lost: from the shim's hello onwards
        // the terminal is in the registry, whether or not [`READOPT_BUDGET`] is
        // still running.
        let (entry, outbound) = self.register(info, meta.created_seq, sidecars, 0, &link, None);
        entry.cursor.store(cursor, Ordering::SeqCst);
        entry.flushed.store(cursor, Ordering::SeqCst);
        // The repaint is fetched here, before the link task takes over, so the
        // first browser to arrive gets a screen rather than an empty pane that
        // fills in later.
        let (link, carry) = entry.adopt_snapshot(link).await;
        start_link(Arc::downgrade(self), entry, link, outbound, None, carry);
        true
    }

    /// Give a terminal a new display name.
    pub async fn rename_terminal(&self, id: &str, title: &str) -> Option<TerminalInfo> {
        let entry = self.live(id)?;
        let info = {
            let mut info = entry.info.lock().expect("terminal info poisoned");
            if !title.trim().is_empty() {
                info.title = title.trim().to_string();
            }
            info.clone()
        };
        // The meta file is what a restart rebuilds the list from, so a rename
        // that only changed memory would be undone by the next one.
        if let Some(mut meta) = entry.sidecars.read_meta().await {
            meta.title = info.title.clone();
            let _ = entry.sidecars.write_meta(&meta).await;
        }
        Some(info)
    }

    /// Drop what a terminal would replay to the next client to attach.
    ///
    /// The wizards call this the moment a credential appears on screen: the user
    /// watching live is meant to see it, but it must not sit in a 200 KiB buffer
    /// waiting to be repainted for whoever attaches later.
    ///
    /// The shim's own ring is out of reach — the protocol has no "forget" frame
    /// and is deliberately frozen — so the cursor is jumped to what has been
    /// consumed and written out immediately instead. That is what stops a
    /// restart from replaying the credential back out of the ring; the shim's
    /// memory still holds it until the wizard kills the terminal moments later,
    /// which is the same window the pty itself always had.
    pub fn clear_terminal_replay(&self, id: &str) -> bool {
        let Some(entry) = self.get(id) else { return false };
        {
            let mut replay = entry.replay.lock().expect("terminal replay poisoned");
            // Anything already coalesced is dropped with it; a flush that fires
            // afterwards finds nothing pending and is a no-op.
            replay.pending.clear();
            replay.buffer.clear();
            replay.buffer.push_str(CLEARED_NOTE);
        }
        entry.persist_cursor();
        true
    }

    /// Type into a terminal without attaching to it, and say whether it is live.
    ///
    /// [`Attachment::write`] is the browser's way in and registers a listener to
    /// get there. The account wizards need neither: they answer a prompt on the
    /// user's behalf — the OAuth code, typed by the server because the browser
    /// asking has no terminal of its own — and have no interest in the output.
    pub fn write_terminal(&self, id: &str, data: &str) -> bool {
        let Some(entry) = self.live(id) else { return false };
        entry.tell(Frame::raw(proto::INPUT, data.as_bytes().to_vec()));
        true
    }

    /// Kill a terminal's process. The exit hook fires here, not on the process's
    /// own exit, so a caller waiting on it is not left hanging.
    pub fn kill_terminal(self: &Arc<Self>, id: &str) -> bool {
        let Some(entry) = self.entries.lock().expect("terminal registry poisoned").remove(id) else {
            return false;
        };
        // A terminal whose process has already exited is only still registered
        // so its clients can read the exit note (`REAP_AFTER`), and closing its
        // tab in that window lands here. Taking it off the registry is all there
        // is to do: its link task has swept the sidecars and fired the exit hook
        // with the real status. A reaper would wait out a tombstone that is
        // already gone and then signal pids that may have been reused.
        if entry.exited.load(Ordering::SeqCst) {
            return true;
        }
        // The identity goes first and synchronously: everything after this is
        // asynchronous, and a crash in the middle must not leave behind a meta
        // file that the next boot would adopt as a terminal the user closed.
        entry.sidecars.remove_server_owned();
        entry.killed.store(true, Ordering::SeqCst);
        entry.tell(Frame::empty(proto::KILL));
        // -1: killed, so there is no exit status the wizard could report.
        entry.finish(-1);
        self.dying.lock().expect("terminal registry poisoned").push(entry.clone());
        tokio::spawn(reap_killed(Arc::downgrade(self), entry));
        true
    }

    /// Attach a client, returning the replay it should repaint with plus the
    /// handle that yields every later chunk.
    pub fn attach(&self, id: &str) -> Option<Attachment> {
        Some(self.live(id)?.attach())
    }

    /// Let go of every terminal without killing anything, and return how many.
    ///
    /// This is the point of the whole subsystem: the shell belongs to a shim
    /// that is *supposed* to outlive this process, and killing it here would
    /// throw away exactly what the user restarted the server to keep. So shutdown
    /// drops links and nothing else.
    ///
    /// The cursor is deliberately not written on the way out either — see
    /// [`droppen_pty::CURSOR_FLUSH_EVERY`].
    pub fn shutdown_all(&self) -> usize {
        let entries = self.drain();
        let count = entries.len();
        for entry in entries {
            entry.detach.cancel();
        }
        count
    }

    /// Kill every terminal and sweep its sidecars.
    ///
    /// Not part of shutdown, and deliberately not reachable from the API: it
    /// exists so a test can leave no shim processes behind. Signals rather than
    /// frames, so it works whether or not a link is healthy and needs no runtime
    /// to make progress.
    pub fn kill_all(&self) -> usize {
        let mut entries = self.drain();
        let count = entries.len();
        // Terminals that were killed a moment ago and whose shims are still
        // winding down count too: this may be the last thing this process does.
        entries.extend(self.dying.lock().expect("terminal registry poisoned").drain(..));
        for entry in entries {
            entry.detach.cancel();
            entry.signal_directly();
            entry.finish(-1);
            entry.sidecars.remove_all();
        }
        count
    }

    /// How many terminals are registered, exited-but-unreaped ones included.
    pub fn len(&self) -> usize {
        self.count()
    }

    /// Whether no terminal is registered.
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// Resolve a requested path (expanding a leading `~`) and make sure it stays
    /// inside the home directory.
    ///
    /// The terminal and the file browser must never disagree about what is
    /// inside the home directory, so the rule is [`crate::files::resolve_safe`]'s;
    /// only the error type is this module's.
    pub fn resolve_safe(&self, requested: &str) -> Result<String, TerminalError> {
        crate::files::resolve_safe(&self.paths, Some(requested))
            .map(|path| path.to_string_lossy().into_owned())
            .map_err(|_| TerminalError::Path)
    }

    /// Put an attached shim into the registry, returning it and the channel its
    /// link task will drain.
    ///
    /// Split from [`start_link`] so adoption can hold the link for one exchange
    /// — the repaint — before the task takes it over.
    pub(super) fn register(
        self: &Arc<Self>,
        info: TerminalInfo,
        seq: u64,
        sidecars: Sidecars,
        shim_pid: u32,
        link: &Link,
        on_exit: Option<ExitHook>,
    ) -> (Arc<Entry>, mpsc::UnboundedReceiver<Frame>) {
        let id = info.id.clone();
        let (outbound, outbound_rx) = mpsc::unbounded_channel();
        let entry = Arc::new(Entry {
            seq,
            info: Mutex::new(info),
            replay: Mutex::new(Replay::default()),
            listeners: Mutex::new(Listeners::default()),
            outbound,
            // Live: the caller is holding the link this entry is being built
            // around, and hands it to the link task a moment from now.
            linked: watch::Sender::new(true),
            sidecars,
            shim_pid,
            shell_pid: AtomicU32::new(link.shell_pid),
            exited: AtomicBool::new(false),
            on_exit: Mutex::new(on_exit),
            cursor: AtomicU64::new(0),
            flushed: AtomicU64::new(0),
            detach: CancellationToken::new(),
            killed: AtomicBool::new(false),
            size_locked: AtomicBool::new(false),
        });
        // Registered before the link task starts, so a shell that exits
        // immediately still finds an entry to mark exited.
        self.entries.lock().expect("terminal registry poisoned").insert(id, entry.clone());
        (entry, outbound_rx)
    }

    fn count(&self) -> usize {
        self.entries.lock().expect("terminal registry poisoned").len()
    }

    fn drain(&self) -> Vec<Arc<Entry>> {
        self.entries
            .lock()
            .expect("terminal registry poisoned")
            .drain()
            .map(|(_, entry)| entry)
            .collect()
    }

    fn get(&self, id: &str) -> Option<Arc<Entry>> {
        self.entries.lock().expect("terminal registry poisoned").get(id).cloned()
    }

    /// The entry for `id`, unless its process is already gone.
    fn live(&self, id: &str) -> Option<Arc<Entry>> {
        self.get(id).filter(|entry| !entry.exited.load(Ordering::SeqCst))
    }
}

/// A client's handle on a terminal; dropping it detaches.
pub struct Attachment {
    /// Everything the terminal has produced so far, capped at [`BUFFER_CAP`].
    pub replay: String,
    pub(super) entry: Arc<Entry>,
    pub(super) listener_id: u64,
    /// Shared with this client's [`Sink`]: bytes queued but not yet taken.
    pub(super) queued: Arc<AtomicUsize>,
    pub(super) rx: mpsc::UnboundedReceiver<Chunk>,
}

impl Attachment {
    /// The next coalesced output chunk, or `None` once the terminal is finished.
    ///
    /// [`Chunk::TooSlow`] means this client's queue passed
    /// [`LISTENER_QUEUE_CAP`] and the socket should say so and close.
    pub async fn next_chunk(&mut self) -> Option<Chunk> {
        let chunk = self.rx.recv().await?;
        if let Chunk::Data(data) = &chunk {
            self.queued.fetch_sub(data.len(), Ordering::SeqCst);
        }
        Some(chunk)
    }

    /// Send keystrokes to the process, and say whether they will get there.
    ///
    /// `false` is the state this handle exists to stop hiding: the terminal is
    /// listed, the shell is alive, and the link in between is not — so the
    /// keystroke is queued against a reconnect that may never come. A caller
    /// that ignores the answer is a pane that looks perfectly normal and does
    /// nothing at all.
    pub fn write(&self, data: &str) -> bool {
        self.entry.tell(Frame::raw(proto::INPUT, data.as_bytes().to_vec()));
        self.entry.is_linked()
    }

    /// Whether the server can reach this terminal's shell at the moment.
    pub fn is_linked(&self) -> bool {
        self.entry.is_linked()
    }

    /// A handle that resolves whenever the link goes down or comes back.
    ///
    /// Handed out rather than awaited through `&mut self` because the socket
    /// selects on this and [`Attachment::next_chunk`] at once, and two mutable
    /// borrows of one `Attachment` cannot both live in a `select!`.
    pub fn link_changes(&self) -> watch::Receiver<bool> {
        self.entry.linked.subscribe()
    }

    /// Tell the kernel the window resized, ignoring implausible sizes — and any
    /// size at all on a terminal whose width the server pinned (see
    /// [`CreateSpec::size`]).
    pub fn resize(&self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 || cols >= 1000 || rows >= 1000 || self.entry.size_locked.load(Ordering::SeqCst) {
            return;
        }
        self.entry.tell(Frame::json(proto::RESIZE, &Resize { cols, rows }));
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let mut listeners = self.entry.listeners.lock().expect("terminal listeners poisoned");
        listeners.sinks.retain(|sink| sink.id != self.listener_id);
    }
}

/// `terminal N`, unless the caller named it.
pub(super) fn default_title(title: Option<&str>, ordinal: usize) -> String {
    match title.map(str::trim) {
        Some(title) if !title.is_empty() => title.to_string(),
        _ => format!("terminal {ordinal}"),
    }
}

/// The user's login shell, falling back to zsh and then bash when `SHELL` is
/// unset or empty.
fn login_shell() -> String {
    match std::env::var("SHELL") {
        Ok(shell) if !shell.is_empty() => shell,
        _ if Path::new("/bin/zsh").exists() => "/bin/zsh".to_string(),
        _ => "/bin/bash".to_string(),
    }
}

/// The scrubbed environment every terminal starts with: [`droppen_base::process_env`]'s,
/// plus the `TERM` a pty needs and a spawned CLI does not.
pub(super) fn terminal_env() -> Env {
    process_env::clean_env([("TERM", TERM)])
}
