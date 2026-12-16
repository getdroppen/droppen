//! Sessions: discovery, the shapes the API speaks in about them, and what is
//! kept about each one: its attention and read marks, titles, pins, archive and
//! ownership, the session list and the usage stats.
//!
//! Every session is a file some CLI wrote, and this crate names no CLI: each
//! one's transcripts are read through the [`Transcripts`] port, which each
//! provider's reader implements (`droppen_provider_claude_code::sessions::claude`,
//! `droppen_provider_codex::sessions::codex`, `droppen_provider_acp::sessions`), and the
//! entry hands them in as one [`TranscriptSources`].
//!
//! A name in backticks such as `feed` in these docs is a module of the server,
//! which this crate cannot link to.
//!
//! Mirrors the former TypeScript server's `schemas.ts` plus the discovery halves
//! of its `claude.ts` and `session-feed.ts`.

pub mod account;
pub mod agent_names;
pub mod attention;
pub mod chat_delivery;
pub mod children;
pub mod compressed;
pub mod context;
pub mod delivery;
pub mod gone;
pub mod index;
pub mod item_log;
pub mod loader;
pub mod mentions;
pub mod owned_sessions;
pub mod pins;
pub mod purge;
pub mod reference;
pub mod repo;
pub mod resume;
pub mod sidecars;
pub mod sources;
pub mod stats;
pub mod titles;
pub mod tool_display;
pub mod util;

mod choice;
mod models;
mod resident;
mod signature;
mod status;

use std::collections::{HashMap, HashSet};

use droppen_http::openapi_ext::Nullable;
use droppen_instance::identity::ServerId;
use droppen_instance::paths::Paths;

pub use models::{CliChoice, Injection, InjectionRunState, SessionDetail, SessionList, SessionSummary, Settings};
pub use purge::Purged;
pub use reference::SessionRef;
pub use resident::{BackgroundTask, QueuedMessage, ResidentInfo, ResidentPhase, TurboLive};
pub use signature::{file_signature, growth, may_have_grown, Growth};
pub use sources::{DiskPresence, TranscriptSources, Transcripts};
pub use status::{chats_cwd, ScopeFilter, SessionActivity, SessionScope, SessionStatus, Source};

/// What the driver subsystem knows about the sessions being listed.
///
/// A snapshot, taken once per listing and read per row, in the same shape and
/// for the same reason as the account bindings [`TranscriptSources::list_and_filter`] is handed:
/// the session module describes rows and must not reach into the subsystem that
/// drives them, and a per-row lock of the injection registry would be a lock
/// per row.
#[derive(Debug, Default, Clone)]
pub struct DriverStates {
    /// Whose snapshot this is. Every map below is keyed by
    /// [`SessionRef::scoped_key`], so reading one back needs the server that
    /// wrote it — which, for a snapshot taken from this process' own registry,
    /// is always the local one.
    server: ServerId,
    /// [`SessionRef::scoped_key`] -> resident state.
    ///
    /// Both sources are keyed the same way. They were not: claude residents
    /// were filed under the bare session id and codex ones under `codex/{id}`,
    /// an asymmetry nothing outside this snapshot could see and nothing inside
    /// it relied on.
    residents: HashMap<String, ResidentInfo>,
    /// [`SessionRef::scoped_key`] of every run this server has in flight,
    /// resident or not. This also covers legacy Codex exec processes adopted
    /// during an upgrade.
    running: HashSet<String>,
    /// [`SessionRef::scoped_key`] -> finish time of the last run this server
    /// saw end.
    ///
    /// Codex normally writes `turn_aborted` before an interrupted process exits,
    /// but a hard stop can leave its rollout ending in `task_started`. The
    /// transcript then guesses `running` forever (or at least until its
    /// fifteen-minute freshness window expires) even though the driver just
    /// reaped the process. The finish time lets the driver correct that stale
    /// tail without masking a newer Codex process that appended afterwards.
    finished: HashMap<String, String>,
}

impl DriverStates {
    /// Build a snapshot from what the injection registry answered.
    pub fn new(server: ServerId, residents: HashMap<String, ResidentInfo>, running: HashSet<String>, finished: HashMap<String, String>) -> Self {
        Self {
            server,
            residents,
            running,
            finished,
        }
    }

    /// The key every map here is filed under — the registry's own.
    fn key(&self, source: Source, id: &str) -> String {
        SessionRef::new(self.server.clone(), source, id).scoped_key()
    }

    /// This server's resident for a session, if it has one.
    pub fn resident(&self, source: Source, id: &str) -> Option<ResidentInfo> {
        self.residents.get(&self.key(source, id)).cloned()
    }

    /// Every `<source>/<id>` key with a live resident or in-flight run on this
    /// server (for example a freshly started session whose transcript has not
    /// yet hit disk).
    pub fn local_resident_keys(&self) -> Vec<String> {
        let prefix = format!("{}/", self.server.as_str());
        self.residents
            .keys()
            .chain(self.running.iter())
            .filter_map(|scoped| scoped.strip_prefix(&prefix).map(str::to_owned))
            .collect()
    }

    /// Whether this server has a run in flight for a session.
    fn injecting(&self, source: Source, id: &str) -> bool {
        self.running.contains(&self.key(source, id))
    }

    /// When the last run this server knew about finished, if it has finished.
    fn finished_at(&self, source: Source, id: &str) -> Option<&str> {
        self.finished.get(&self.key(source, id)).map(String::as_str)
    }

    /// Fold the driver's account into every row.
    ///
    /// Called from [`TranscriptSources::list_and_filter`] *before* [`crate::attention::apply`],
    /// because `unread` is computed from `status` and the corrected status is
    /// the one it must be computed from: a session whose resident is mid-turn
    /// is not waiting on the user, whatever the tail of its transcript looks
    /// like.
    pub fn apply(&self, transcripts: &TranscriptSources, sessions: &mut [SessionSummary]) {
        for summary in sessions {
            let resident = self.resident(summary.source, &summary.id);
            let injecting = self.injecting(summary.source, &summary.id);
            let finished_at = self
                .finished_at(summary.source, &summary.id)
                .filter(|_| transcripts.settles_reaped_runs(summary.source));
            apply_driver(summary, resident.as_ref(), injecting, finished_at);
        }
    }
}

/// Correct one row with what the driver knows, where it knows anything.
///
/// The rule for the contradiction this exists to settle: **the driver wins.**
/// `status` is a heuristic over a file; a resident is the process writing that
/// file, and it knows whether a turn is in flight without having to guess. So a
/// session whose resident is working, starting, or holding a queue is reported
/// as `running` however the transcript reads — which is what stops a phone
/// showing "waiting for your input" at a session that is thirty seconds into a
/// half-hour turn.
///
/// It normally corrects *upwards*. A resident that is genuinely idle leaves
/// `status` alone, because the transcript is then the better witness: it can
/// tell "waiting on you" from "nothing to say", and the driver cannot. The one
/// downward correction is a Codex run the driver reaped after the rollout's
/// last write: no process remains, so a `task_started` tail is stale. A rollout
/// written after that finish wins again, preserving the guard against a Codex
/// process started somewhere else.
///
/// `finished_at` is when the driver's last run ended, given only for a source
/// whose reader settles on it ([`Transcripts::settles_reaped_runs`]).
pub fn apply_driver(summary: &mut SessionSummary, resident: Option<&ResidentInfo>, injecting: bool, finished_at: Option<&str>) {
    let codex_run_ended_after_last_write = finished_at.is_some_and(|finished_at| summary.updated_at.as_str() < finished_at);
    summary.activity = match resident {
        Some(resident) => resident.activity(),
        None if injecting => SessionActivity::Working,
        None if codex_run_ended_after_last_write => SessionActivity::Idle,
        None => SessionActivity::from_status(summary.status),
    };
    if summary.activity == SessionActivity::Working || summary.activity == SessionActivity::Queued {
        summary.status = SessionStatus::Running;
        // Read off the transcript, a question is not holding up a turn that is
        // running, or one about to run the message that answers it. A resident
        // overrides this just below with the one account that is not a guess.
        summary.asking = false;
    } else if codex_run_ended_after_last_write && summary.status == SessionStatus::Running {
        // The closest transcript-native equivalent is `turn_aborted`, which
        // Codex's own parser classifies as Waiting. It also keeps partial output
        // eligible for attention instead of pretending the aborted turn wrote
        // nothing at all.
        summary.status = SessionStatus::Waiting;
    }
    // A resident's own word on whether it is blocked on the user, and the only
    // one there is for a session this server drives: claude asks *mid-turn*
    // and the turn stays in flight until the answer comes, so a rule that read
    // "working" as "not asking" would hide every question it holds. Codex
    // never asks, and its resident says so.
    if let Some(resident) = resident {
        summary.asking = resident.asking;
    }
    summary.resident = Nullable(resident.cloned());
}

impl TranscriptSources {
    /// Every session both CLIs know about, filtered and newest first.
    ///
    /// The one place the session list is assembled. `GET /api/sessions` and the
    /// global feed's snapshot are two views of the same list, and the delta the feed
    /// pushes is only meaningful if the row the client already holds came out of the
    /// same discovery, the same hiding rule and the same order — so they share this
    /// rather than each spelling it out.
    ///
    /// `bindings` is the session-to-account map, which only the caller can read
    /// (it lives in the accounts store, and this module sits below it).
    ///
    /// `scope` decides *whose* sessions are listed, and is applied after discovery
    /// rather than during it: a session that exists in both Claude roots is one row,
    /// owned, and must not reappear as an external one because the external half of
    /// the pair is still on disk.
    pub async fn list_and_filter(
        &self,
        paths: &Paths,
        bindings: &std::collections::BTreeMap<String, String>,
        drivers: &DriverStates,
        source: Option<Source>,
        query: Option<&str>,
        scope: ScopeFilter,
    ) -> Vec<SessionSummary> {
        let listed = self.list(paths, bindings, source).await;

        // Instant chats live in their own list, not the session sidebar.
        let hidden = chats_cwd(paths).to_string_lossy().into_owned();
        let mut sessions: Vec<SessionSummary> = listed
            .into_iter()
            .filter(|session| session.cwd.as_ref().map(String::as_str) != Some(hidden.as_str()))
            .filter(|session| scope.admits(session.scope))
            .collect();

        if let Some(needle) = query.filter(|needle| !needle.is_empty()) {
            let needle = needle.to_lowercase();
            sessions.retain(|session| {
                session.title.to_lowercase().contains(&needle) || session.cwd.as_ref().is_some_and(|cwd| cwd.to_lowercase().contains(&needle))
            });
        }
        // `localeCompare` on ISO-8601 timestamps is a plain lexicographic compare.
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        // After the truncation-free sort but before the caller pages: `attentionAt`,
        // `unread` and `repoKey` are part of a row, and this is the one place a row
        // is made.
        //
        // The driver goes first, and the order is load-bearing: `apply` corrects
        // `status`, and `unread` is computed *from* `status` — so a session whose
        // resident is mid-turn has to be known to be mid-turn before the badge is
        // decided, or the phone lights up for a session that is busy working.
        drivers.apply(self, &mut sessions);
        // After the driver: a Claude child counts as working only while its
        // parent is, and that is the driver's answer.
        children::apply(paths, self, &mut sessions).await;
        attention::apply(paths, self, &mut sessions).await;
        repo::apply(&mut sessions).await;
        pins::apply(paths, &mut sessions);
        sessions.sort_by_key(|session| !session.pinned);
        sessions
    }

    /// One session's list row, whatever CLI it belongs to, without the driver's
    /// overlay.
    pub async fn find_summary(&self, paths: &Paths, source: Source, id: &str) -> Option<SessionSummary> {
        self.get(source)?.find(paths, id).await
    }
}

/// How many recent working directories the new-session picker offers.
pub const RECENT_CWDS_LIMIT: usize = 8;

impl TranscriptSources {
    /// Distinct working directories, the most recently *started in* first.
    ///
    /// Ranked by each directory's newest session **creation**, not its newest
    /// activity. The difference is the whole point: one long-running session that is
    /// still being appended to would otherwise pin its directory to the top forever,
    /// which is the opposite of the question the picker asks — "where have I been
    /// starting work lately".
    ///
    /// Paths come back exactly as the session list reports them, absolute and
    /// unabbreviated; shortening `$HOME` to `~` is the client's display choice, and
    /// doing it here would hand back a path nothing can `cd` into.
    ///
    /// Two things it deliberately does not inherit from the sidebar:
    ///
    /// * **every scope counts.** "Where was I working" is a fact about the machine,
    ///   not about which server made the session, and a fresh instance whose picker
    ///   offered nothing would be worse than useless.
    /// * **one entry per repository.** Four worktrees of one project are four
    ///   directories but one place the user thinks of, so they collapse to whichever
    ///   was started in most recently, keyed by `repoKey`. A directory that is not in
    ///   a repository is its own key, so nothing outside git is merged with anything.
    pub async fn recent_cwds(&self, paths: &Paths, bindings: &std::collections::BTreeMap<String, String>, source: Option<Source>) -> Vec<String> {
        // No driver snapshot: this answers "where was I working", which is a
        // question about creation times and says nothing about what is running.
        let sessions = self
            .list_and_filter(paths, bindings, &DriverStates::default(), source, None, ScopeFilter::All)
            .await;
        // repository -> (creation of the newest session in it, the cwd that session ran in)
        let mut newest: std::collections::HashMap<String, (String, String)> = std::collections::HashMap::new();
        for session in sessions {
            let Some(cwd) = session.cwd.as_ref().filter(|cwd| !cwd.is_empty()).cloned() else {
                continue;
            };
            let key = session.repo_key.as_ref().cloned().unwrap_or_else(|| cwd.clone());
            let entry = newest.entry(key).or_default();
            // ISO-8601 compares lexicographically, as everywhere else in this module.
            if session.created_at > entry.0 {
                *entry = (session.created_at, cwd);
            }
        }
        let mut ranked: Vec<(String, String)> = newest.into_values().map(|(created_at, cwd)| (cwd, created_at)).collect();
        // Newest first; ties broken by name so the answer is stable across calls.
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.into_iter().take(RECENT_CWDS_LIMIT).map(|(cwd, _)| cwd).collect()
    }

    /// Every working directory of the machine's sessions, once each: what
    /// [`gone::GoneDirs`] looks at. Every scope counts, as in
    /// [`Self::recent_cwds`].
    pub async fn session_cwds(&self, paths: &Paths, bindings: &std::collections::BTreeMap<String, String>) -> std::collections::BTreeSet<String> {
        self.list_and_filter(paths, bindings, &DriverStates::default(), None, None, ScopeFilter::All)
            .await
            .iter()
            .filter_map(|session| session.cwd.as_ref().filter(|cwd| !cwd.is_empty()).cloned())
            .collect()
    }
}

/// The `error` a send to somebody else's session is refused with.
///
/// A machine-readable token rather than a sentence, like `account_required`
/// beside it: the client turns it into a read-only notice, and a wording change
/// must not break that.
pub const EXTERNAL_SESSION_ERROR: &str = "external_session";

impl TranscriptSources {
    /// Whether the composer may send to this session, and why not.
    ///
    /// `scope` is the ownership arm: a session this server did not make is
    /// browse-only, because resuming it would interleave this server's turns
    /// with those of whoever actually owns it. `injecting` is the injection arm:
    /// a one-shot run remote-hand started blocks the composer regardless of what
    /// the CLI's own registration says. `status` is the live-process arm, which
    /// each CLI answers itself ([`Transcripts::live_block`]).
    ///
    /// `resident` is what a session driven by a process rather than a run needs, and
    /// it lifts both of the other two block arms:
    ///
    /// * **the injection arm.** A second `claude --print` against one transcript
    ///   would be two agents writing over each other, which is what an in-flight
    ///   run is refused for. One process taking messages in order cannot do that,
    ///   so a message sent mid-turn is queued behind it and the composer stays open.
    /// * **the live-process arm.** That arm exists to keep remote-hand out of a
    ///   conversation the user has open in their own terminal — and a resident
    ///   registers itself in exactly the same place, because it *is* a real
    ///   `claude`. Without this exemption the first turn would be the last one this
    ///   server could send.
    ///
    /// Ownership still outranks everything, including a resident: a run against an
    /// external session cannot exist, so reporting one would be a lie about a
    /// session this server has no claim on.
    pub fn sendability(&self, source: Source, scope: SessionScope, status: SessionStatus, injecting: bool, resident: bool) -> (bool, Option<String>) {
        if scope == SessionScope::External {
            return (false, Some(self.external_reason(source)));
        }
        if resident {
            return (true, None);
        }
        if injecting {
            return (false, Some("a message from Droppen is still running".into()));
        }
        match self.get(source).and_then(|reader| reader.live_block(status)) {
            Some(reason) => (false, Some(reason)),
            None => (true, None),
        }
    }
}

/// User-set titles, which outrank anything derived from a transcript.
///
/// Keyed `source:id` in one shared sidecar, so both CLIs read them through the
/// same filter.
pub async fn custom_titles(paths: &Paths, source: Source) -> HashMap<String, String> {
    let prefix = format!("{source}:");
    titles::all(paths)
        .into_iter()
        .filter_map(|(key, value)| {
            let id = key.strip_prefix(&prefix)?;
            Some((id.to_string(), value))
        })
        .collect()
}

#[cfg(test)]
mod tests;
