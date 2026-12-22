//! A provider and a transcript reader of the tests' own, for the tests of the
//! drive's own rules: the attachment routes, an answer's length, the feeds'
//! frames and back-pressure. No CLI's rule is pinned through them, so none is
//! built: each port is answered by a stand-in that writes nothing and starts
//! nothing.
//!
//! A fake session is a file under the data directory's `fake-sessions`, one
//! line per transcript item: each line is read back as a user's text
//! ([`TranscriptItem::user_text`]), or, written `agent@<timestamp> <text>`, as
//! an agent's message stamped `<timestamp>`; and the last one names the
//! model, as a CLI's newest entry names what it runs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use droppen_accounts::login::Logins;
use droppen_http::openapi_ext::Nullable;
use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::{ClaudeRoot, Paths};
use droppen_provider::models::{ModelList, Models, ModelsQuery, StartedOn};
use droppen_provider::{
    Capabilities, DriverStatesBuilder, InjectError, InjectionRegistry, Provider, ProviderRegistry, ProviderRuns, QueueOutcome,
    ResidentState, Run, RunHost, SendTo, Sent, SpawnGate, StartAt,
};
use droppen_sessions::context::ContextUsage;
use droppen_sessions::item_log::ItemLog;
use droppen_sessions::resume::{Resumable, ResumableLines, Resumed};
use droppen_sessions::util::{ItemKind, Role, TranscriptItem};
use droppen_sessions::{CliChoice, Injection, SessionStatus, SessionSummary, Source, TranscriptSources, Transcripts};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

use super::Drive;

/// The source the fakes answer for. Any would do; the drive asks the
/// provider of a session's source, whichever it is.
pub(crate) const SOURCE: Source = Source::Claude;

/// The id prefix of a fake session this server did not make: its row says
/// `external`, as a transcript found in the user's own CLI directory does.
pub(crate) const EXTERNAL: &str = "external-";

/// A drive over a fresh instance at `dir`: the fake provider and the fake
/// reader for [`SOURCE`], the accounts on stand-in logins, and no notify
/// channel: no notify credential, and spawns decorated with nothing.
pub(crate) fn drive(dir: &Path) -> (Arc<Paths>, Arc<Drive>) {
    drive_reading(
        dir,
        FakeReader {
            resumable: false,
            probe_error_on_missing: false,
        },
    )
}

/// [`drive`], where missing transcript probes return [`droppen_sessions::DiskPresence::Error`]
/// (simulating an unreadable root alongside a readable one).
pub(crate) fn drive_with_probe_error(dir: &Path) -> (Arc<Paths>, Arc<Drive>) {
    drive_reading(
        dir,
        FakeReader {
            resumable: false,
            probe_error_on_missing: true,
        },
    )
}

/// [`drive`], over a reader whose parse goes on from the last one, as a real
/// CLI's can ([`droppen_sessions::resume::Resumable`]).
pub(crate) fn drive_resumable(dir: &Path) -> (Arc<Paths>, Arc<Drive>) {
    drive_reading(
        dir,
        FakeReader {
            resumable: true,
            probe_error_on_missing: false,
        },
    )
}

fn drive_reading(dir: &Path, reader: FakeReader) -> (Arc<Paths>, Arc<Drive>) {
    let paths = Arc::new(Paths::new(dir.to_path_buf()));
    let instance = InstanceDirs::new(&paths.data_dir(), droppen_instance::instance::DEFAULT_INSTANCE).expect("valid name");
    let auth = droppen_auth::Auth::new(
        &paths,
        &instance,
        &droppen_http::config::AuthSettings::default(),
        false,
        droppen_auth::LoopbackCredentials::none(),
    );
    let mut sources = TranscriptSources::default();
    sources.register(Arc::new(reader));
    let drive = Drive::new(paths.clone(), &instance, auth, sources, register, Logins::stand_ins(), droppen_provider::testing::no_decoration());
    (paths, drive)
}

/// The fake provider, and no other.
fn register(providers: &mut ProviderRegistry, registry: &Arc<InjectionRegistry>) {
    providers.register(Arc::new(FakeProvider {
        runs: Arc::new(FakeRuns { host: registry.host.clone() }),
    }));
}

/// Outcome for a gated [`FakeProvider`] archive call in route tests.
pub(crate) enum ArchiveOutcome {
    Ok(droppen_provider::ArchiveCleanup),
    Err(String),
    Panic(&'static str),
}

struct ArchiveGate {
    entered_tx: tokio::sync::oneshot::Sender<()>,
    release_rx: tokio::sync::oneshot::Receiver<()>,
    outcome: ArchiveOutcome,
}

static ARCHIVE_GATES: OnceLock<Mutex<HashMap<(PathBuf, String), ArchiveGate>>> = OnceLock::new();
static ARCHIVED_SESSIONS: OnceLock<Mutex<HashSet<(PathBuf, String)>>> = OnceLock::new();

/// Pause the next [`FakeProvider`] archive of `(paths, id)` until the returned
/// release sender fires, returning `entered_rx` (notified once `archive` has
/// started) and `release_tx`.
pub(crate) fn gate_archive(
    paths: &Paths,
    id: &str,
    outcome: ArchiveOutcome,
) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    ARCHIVE_GATES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(
            (paths.home.clone(), id.to_string()),
            ArchiveGate {
                entered_tx,
                release_rx,
                outcome,
            },
        );
    (entered_rx, release_tx)
}

/// Whether [`FakeProvider`] completed archiving `(paths, id)`.
pub(crate) fn was_archived(paths: &Paths, id: &str) -> bool {
    ARCHIVED_SESSIONS
        .get()
        .is_some_and(|set| set.lock().unwrap_or_else(|error| error.into_inner()).contains(&(paths.home.clone(), id.to_string())))
}

fn mark_archived(key: (PathBuf, String)) {
    ARCHIVED_SESSIONS
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(key);
}

/// Where fake session `id`'s transcript is under `paths`.
pub(crate) fn session_file(paths: &Paths, id: &str) -> PathBuf {
    paths.data_dir().join("fake-sessions").join(format!("{id}.jsonl"))
}

/// Write fake session `id` with `lines`, one transcript item each; its file.
pub(crate) fn session(paths: &Paths, id: &str, lines: &str) -> PathBuf {
    let file = session_file(paths, id);
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("fake sessions dir");
    std::fs::write(&file, lines).expect("fake transcript");
    file
}

/// Have fake session `id`'s CLI write `lines` while the session's state is
/// read: they are appended to its transcript, once, right after its model
/// is next read. A turn that starts between two reads.
pub(crate) fn writes_next(paths: &Paths, id: &str, lines: &str) {
    let file = pending_write(&session_file(paths, id));
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("fake writes dir");
    std::fs::write(&file, lines).expect("a fake write");
}

/// Where the lines a fake session's CLI writes next wait: beside
/// `fake-sessions`, so that no listing takes them for a session.
fn pending_write(transcript: &Path) -> PathBuf {
    let sessions = transcript.parent().expect("fake-sessions");
    sessions.with_file_name("fake-writes").join(transcript.file_name().expect("a file name"))
}

/// Turns `from..from + turns` of a fake session: four items each, the
/// prompt, a reply, a tool call and its output, each a few hundred bytes.
pub(crate) fn turns(from: usize, turns: usize) -> String {
    let mut out = String::new();
    for turn in from..from + turns {
        let reply = format!("Turn {turn}: ") + &"Here is what I found while reading the code, and what I intend to do next. ".repeat(6);
        let output = format!("output of turn {turn}: ") + &"-rw-r--r--  1 user  staff  4096 Sep 29 00:00 some/path/to/a/file.rs ".repeat(12);
        for line in [format!("please look at part {turn} of the codebase"), reply, format!("ls -la part{turn}"), output] {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// One line of a fake transcript as its item; see the module docs.
fn item_of(line: &str) -> TranscriptItem {
    match line.strip_prefix("agent@").and_then(|rest| rest.split_once(' ')) {
        Some((at, text)) => droppen_sessions::util::make_item(Role::Assistant, ItemKind::Text, text, Some(at)),
        None => TranscriptItem::user_text(line, None),
    }
}

/// The fake reader: a session is its file under `fake-sessions`, found by
/// id, owned by this server (unless its id says otherwise: [`EXTERNAL`]),
/// each line one user's text.
struct FakeReader {
    /// Whether its parse goes on from the last one ([`drive_resumable`]).
    resumable: bool,
    /// Whether `transcript_disk_presence` reports `DiskPresence::Error` when a
    /// session file is not found (simulating a partial-root I/O failure).
    probe_error_on_missing: bool,
}

/// Each line one item, from where `lines` start, after `items`.
async fn read_on(mut lines: ResumableLines, items: Vec<Arc<TranscriptItem>>) -> std::io::Result<Resumed> {
    let mut log = ItemLog::resume(items);
    while let Some(line) = lines.next_line().await? {
        log.push(item_of(&line));
    }
    let (items, changed_from) = log.into_parts();
    Ok(Resumed {
        items,
        changed_from,
        point: lines.point(),
        state: Box::new(()),
    })
}

/// A line is an item whatever came before it, so a parse keeps nothing to go
/// on from but where it stopped.
impl Resumable for FakeReader {
    fn read<'a>(&'a self, _paths: &'a Paths, _file_path: &'a Path, lines: ResumableLines) -> BoxFuture<'a, std::io::Result<Resumed>> {
        Box::pin(read_on(lines, Vec::new()))
    }

    fn resume<'a>(
        &'a self,
        _paths: &'a Paths,
        _file_path: &'a Path,
        lines: ResumableLines,
        items: Vec<Arc<TranscriptItem>>,
        _state: Box<dyn std::any::Any + Send>,
    ) -> BoxFuture<'a, std::io::Result<Option<Resumed>>> {
        Box::pin(async move { read_on(lines, items).await.map(Some) })
    }
}

impl FakeReader {
    /// Session `id`'s row, when its file is there: owned, unless `id` starts
    /// with [`EXTERNAL`].
    fn row(paths: &Paths, id: &str) -> Option<SessionSummary> {
        let file = session_file(paths, id);
        let size = std::fs::metadata(&file).ok()?.len();
        let scope = if id.starts_with(EXTERNAL) { "external" } else { "owned" };
        let row = serde_json::json!({
            "pinned": false, "id": id, "source": SOURCE.as_str(), "scope": scope, "server": "fake", "title": "a fake session",
            "cwd": "/tmp", "repoKey": null, "gitBranch": null, "updatedAt": "2026-10-10T00:00:00.000Z", "createdAt": "2026-10-10T00:00:00.000Z",
            "sizeBytes": size, "filePath": file.to_string_lossy(), "status": "idle", "activity": "idle", "resident": null,
            "claudeRoot": null, "accountId": null, "attentionAt": null, "unread": false, "unreadCount": 0, "acpAgent": null,
        });
        Some(serde_json::from_value(row).expect("a fake session row"))
    }
}

impl Transcripts for FakeReader {
    fn source(&self) -> Source {
        SOURCE
    }

    fn list<'a>(&'a self, paths: &'a Paths, _bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(async move {
            let Ok(entries) = std::fs::read_dir(paths.data_dir().join("fake-sessions")) else {
                return Vec::new();
            };
            entries
                .flatten()
                .filter_map(|entry| entry.path().file_stem().and_then(|stem| Self::row(paths, &stem.to_string_lossy())))
                .collect()
        })
    }

    fn find<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<SessionSummary>> {
        Box::pin(std::future::ready(Self::row(paths, id)))
    }

    /// A session whose id starts `archived-` is one archived already.
    fn is_archived<'a>(&'a self, _paths: &'a Paths, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(std::future::ready(id.starts_with("archived-")))
    }

    fn transcript_disk_presence<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, droppen_sessions::DiskPresence> {
        let probe_error_on_missing = self.probe_error_on_missing;
        Box::pin(async move {
            if Self::row(paths, id).is_some() {
                droppen_sessions::DiskPresence::Present
            } else if probe_error_on_missing {
                droppen_sessions::DiskPresence::Error
            } else {
                droppen_sessions::DiskPresence::Missing
            }
        })
    }

    // A fake session sits in no Claude root.
    fn find_root<'a>(&'a self, _paths: &'a Paths, _id: &'a str) -> BoxFuture<'a, Option<ClaudeRoot>> {
        Box::pin(std::future::ready(None))
    }

    fn parse<'a>(&'a self, _paths: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, std::io::Result<Vec<TranscriptItem>>> {
        Box::pin(async move {
            let text = tokio::fs::read_to_string(file_path).await?;
            Ok(text.lines().map(item_of).collect())
        })
    }

    fn resumable(&self) -> Option<&dyn Resumable> {
        self.resumable.then_some(self as &dyn Resumable)
    }

    // The last line names the model; then a write made pending lands
    // ([`writes_next`]).
    fn cli_choice<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<CliChoice>> {
        Box::pin(async move {
            let model = tokio::fs::read_to_string(file_path).await.ok()?.lines().last()?.to_string();
            let pending = pending_write(file_path);
            if let Ok(lines) = std::fs::read_to_string(&pending) {
                std::fs::remove_file(&pending).expect("a fake write lands once");
                let mut transcript = std::fs::OpenOptions::new().append(true).open(file_path).expect("a fake transcript");
                std::io::Write::write_all(&mut transcript, lines.as_bytes()).expect("a fake write");
            }
            Some(CliChoice {
                model: Nullable(Some(model)),
                effort: Nullable(None),
                permission: Nullable(None),
                at: Nullable(None),
            })
        })
    }

    fn context<'a>(&'a self, _file_path: &'a Path) -> BoxFuture<'a, Option<ContextUsage>> {
        Box::pin(std::future::ready(None))
    }

    fn spoken_texts(&self, _entry: &Map<String, Value>) -> Vec<String> {
        Vec::new()
    }

    fn external_reason(&self) -> String {
        "this fake session was started elsewhere".to_string()
    }

    fn live_block(&self, _status: SessionStatus) -> Option<String> {
        None
    }

    fn foreign_sessions(&self) -> bool {
        false
    }

    fn on_owned<'a>(&'a self, _paths: &'a Paths, _id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    fn watch_dirs<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, Vec<PathBuf>> {
        Box::pin(std::future::ready(vec![paths.data_dir().join("fake-sessions")]))
    }

    fn has_own_sessions<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, bool> {
        Box::pin(std::future::ready(paths.data_dir().join("fake-sessions").is_dir()))
    }
}

/// The fake provider: it runs [`SOURCE`]'s sessions on nothing. A message or
/// a new session is refused, so nothing is ever started.
struct FakeProvider {
    runs: Arc<FakeRuns>,
}

impl Provider for FakeProvider {
    fn source(&self) -> Source {
        SOURCE
    }

    /// Its sessions ask questions, so the drive's rules for answering one
    /// can be tested, and it takes scheduled runs, so a schedule's checks can
    /// be; nothing else.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            questions: true,
            schedules: true,
            ..Capabilities::default()
        }
    }

    fn run(&self) -> &dyn Run {
        self
    }

    fn runs(&self) -> Arc<dyn ProviderRuns> {
        self.runs.clone()
    }

    fn models(&self) -> &dyn Models {
        self
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Run for FakeProvider {
    fn send<'a>(&'a self, _gate: &'a SpawnGate, _to: SendTo<'a>) -> BoxFuture<'a, Result<Sent, InjectError>> {
        Box::pin(std::future::ready(Err(InjectError::message("the fake provider starts nothing"))))
    }

    fn start<'a>(&'a self, _gate: &'a SpawnGate, at: StartAt<'a>) -> BoxFuture<'a, Result<String, InjectError>> {
        Box::pin(async move {
            // A test that needs a start to succeed leaves `fake-start-ok` in the
            // directory the session would run in; its contents are the id. The
            // default stays "starts nothing". A start that succeeds leaves what
            // it was handed beside it, for the test to read.
            match tokio::fs::read_to_string(Path::new(at.cwd).join("fake-start-ok")).await {
                Ok(id) if !id.trim().is_empty() => {
                    let _ = tokio::fs::write(Path::new(at.cwd).join("fake-start-text"), at.text).await;
                    let flags = serde_json::json!({
                        "model": at.options.model,
                        "effort": at.options.effort,
                        "permission": at.options.permission,
                    });
                    let _ = tokio::fs::write(Path::new(at.cwd).join("fake-start-flags"), flags.to_string()).await;
                    Ok(id.trim().to_string())
                }
                _ => Err(InjectError::message("the fake provider starts nothing")),
            }
        })
    }

    /// A session whose id starts `ended-` is one whose first turn is already
    /// over, failed when the id ends `-failed`, for a test of a turn that ends
    /// before anyone asks.
    fn injection(&self, id: &str) -> Option<Injection> {
        let rest = id.strip_prefix("ended-")?;
        let error = rest.ends_with("-failed").then(|| "the fake turn failed".to_string());
        Some(Injection::finished(
            "2026-01-01T00:00:00Z".to_string(),
            "2026-01-01T00:00:01Z".to_string(),
            error,
            false,
        ))
    }

    fn resident(&self, _id: &str) -> Option<ResidentState> {
        None
    }

    /// A session whose id starts `busy-` is one still working, for a test of
    /// what a schedule does about it.
    fn schedule_busy(&self, id: &str) -> Option<&'static str> {
        id.starts_with("busy-").then_some("the fake session is busy")
    }

    fn drop_queued<'a>(&'a self, _id: &'a str, _qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        Box::pin(std::future::ready(QueueOutcome::NoResident))
    }

    fn steer_queued<'a>(&'a self, _id: &'a str, _qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        Box::pin(std::future::ready(QueueOutcome::NoResident))
    }

    fn interrupt(&self, _id: &str) -> bool {
        false
    }

    fn archive<'a>(&'a self, _gate: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<droppen_provider::ArchiveCleanup, String>> {
        let key = (self.runs.host.paths.home.clone(), id.to_string());
        let gated = ARCHIVE_GATES
            .get()
            .and_then(|map| map.lock().unwrap_or_else(|error| error.into_inner()).remove(&key));
        let Some(gate) = gated else {
            mark_archived(key);
            return Box::pin(std::future::ready(Ok(droppen_provider::ArchiveCleanup::default())));
        };
        match gate.outcome {
            ArchiveOutcome::Panic(message) => Box::pin(async move {
                let _ = gate.entered_tx.send(());
                let _ = gate.release_rx.await;
                std::panic::resume_unwind(Box::new(message))
            }),
            ArchiveOutcome::Ok(cleanup) => {
                let (result_tx, result_rx) = tokio::sync::oneshot::channel();
                tokio::spawn(async move {
                    let _ = gate.entered_tx.send(());
                    let _ = gate.release_rx.await;
                    mark_archived(key);
                    let _ = result_tx.send(Ok(cleanup));
                });
                Box::pin(async move {
                    result_rx
                        .await
                        .unwrap_or_else(|_| Err("fake archive task aborted".to_string()))
                })
            }
            ArchiveOutcome::Err(message) => {
                let (result_tx, result_rx) = tokio::sync::oneshot::channel();
                tokio::spawn(async move {
                    let _ = gate.entered_tx.send(());
                    let _ = gate.release_rx.await;
                    let _ = result_tx.send(Err(message));
                });
                Box::pin(async move {
                    result_rx
                        .await
                        .unwrap_or_else(|_| Err("fake archive task aborted".to_string()))
                })
            }
        }
    }
}

impl Models for FakeProvider {
    fn list<'a>(&'a self, _query: &'a ModelsQuery) -> BoxFuture<'a, Result<ModelList, String>> {
        Box::pin(std::future::ready(Err("the fake provider lists no models".to_string())))
    }

    fn ids<'a>(&'a self, _account_id: Option<&'a str>) -> BoxFuture<'a, Vec<String>> {
        Box::pin(std::future::ready(Vec::new()))
    }

    // Nothing here is entitled to an opinion on an effort.
    fn accepted_efforts<'a>(&'a self, _model: Option<&'a str>) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(std::future::ready(None))
    }

    // Without `auto`, so a start that names no mode is given none.
    fn permission_is_known(&self, permission: &str) -> bool {
        matches!(permission, "plan" | "acceptEdits" | "bypassPermissions")
    }

    /// A session whose id starts `unsaid-` never says what it runs on, for a
    /// test of who waits for it.
    fn started_on<'a>(&'a self, _query: &'a ModelsQuery, id: &'a str, model: Option<&'a str>, effort: Option<&'a str>) -> BoxFuture<'a, StartedOn> {
        if id.starts_with("unsaid-") {
            return Box::pin(std::future::pending());
        }
        Box::pin(std::future::ready(StartedOn::picked(model, effort)))
    }

    // No fake session is bound to an account that names a model.
    fn account_model<'a>(&'a self, _account_id: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(std::future::ready(None))
    }
}

/// The fake provider's runs, on the registry's host: there are never any.
struct FakeRuns {
    host: Arc<RunHost>,
}

impl ProviderRuns for FakeRuns {
    fn source(&self) -> Source {
        SOURCE
    }

    fn host(&self) -> &Arc<RunHost> {
        &self.host
    }

    fn add_to(&self, _states: &mut DriverStatesBuilder) {}

    fn cli_name(&self) -> &'static str {
        "the fake CLI"
    }
}
