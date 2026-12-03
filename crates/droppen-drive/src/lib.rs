//! Driving sessions: start one, send to one, stop one, rename, archive, and the
//! composer preferences that decide what a spawn is asked for.
//!
//! The routes are ports of the session-driving half of the former TypeScript
//! server's `app.ts`; the composer preferences are a port of its
//! `composer-prefs.ts`. The title and archive stores the routes write live in
//! [`droppen_sessions::titles`] and [`droppen_sessions::archive`], which the
//! session list is built from.
//!
//! [`Drive`] is the one field this subsystem adds to `AppState`. It owns the
//! account store, the setup-token captures, the injection registry, the quota
//! cache and the composer preferences, so the merge surface in `api/mod.rs`
//! stays a single line.

pub mod agents;
mod attachments;
pub mod composer_prefs;
/// A provider and a transcript reader of the tests' own, for the tests of the
/// drive's own rules.
#[cfg(test)]
pub(crate) mod fake;
pub(crate) mod idempotent;
pub mod routes;
pub mod chats;
pub mod feed;
pub mod peek;
pub mod schedule;
/// What the server's tests reach of the drive that production code does not.
/// Only built for tests and with the `test-support` feature.
#[cfg(any(test, feature = "test-support"))]
pub mod testing;

use std::sync::Arc;

use droppen_accounts::login::Logins;
use droppen_accounts::quota::QuotaCache;
use droppen_accounts::store::AccountsStore;
use droppen_auth::Auth;
use droppen_provider::{InjectionRegistry, ProviderRegistry, SpawnDecoration};
use droppen_instance::paths::Paths;
use droppen_sessions::{titles, TranscriptSources};

pub use routes::DriveState;

/// Everything needed to drive the local CLIs, as one piece of application state.
pub struct Drive {
    /// Where everything is discovered and written.
    pub paths: Arc<Paths>,
    /// Each CLI's transcripts, which the session routes, the feeds and the
    /// cloud streams list and read sessions through.
    pub transcripts: TranscriptSources,
    /// The stored logins, for both CLIs.
    ///
    /// Behind an `Arc` because the injection registry holds the same store: a
    /// spawn's captured output is redacted against the credentials this server
    /// injected, and the only thing that knows what those are is this.
    pub accounts: Arc<AccountsStore>,
    /// Every run remote-hand started.
    pub injections: Arc<InjectionRegistry>,
    /// Every CLI this server drives: what the routes, the feeds and the
    /// schedules ask about a session's runs, whichever CLI it is.
    pub providers: Arc<ProviderRegistry>,
    /// Claude quota readings per login — off the sessions' own
    /// `rate_limit_event`s first, the `claude -p /usage` fallback second.
    ///
    /// Behind an `Arc` because the injection registry holds the same one: its
    /// drivers are where the session readings come from.
    pub quota: Arc<QuotaCache>,
    /// Composer model/effort/permission choices, shared across devices.
    pub composer: composer_prefs::ComposerPrefsStore,
    /// User-set session titles.
    pub titles: titles::TitlesStore,
    /// Which session directories are gone, as the new-session picker last
    /// asked: kept for half a minute, each directory looked at once at a time.
    pub gone_dirs: droppen_sessions::gone::GoneDirs,
    /// Local accounts, live logins, tickets and failed-login counters.
    ///
    /// Here rather than as a field of its own on
    /// `api::AppState` so the merge surface stays one line, and because
    /// the `/api/auth/*` routes reach it exactly the way every other subsystem
    /// reaches its own state. `app::RemoteHandApp::prepare` takes a
    /// second handle to it for the middleware, which runs outside the router and
    /// so cannot go through `State<AppState>`.
    pub auth: Arc<Auth>,
    /// In-memory rate limits and hop counts for the local MCP agent bus.
    pub agents: agents::AgentsBus,
    /// What the agent bus's status receipts remember between events
    /// ([`agents::status`]).
    pub agent_status: agents::StatusReceipts,
}

impl Drive {
    /// Build the subsystem for one server instance.
    ///
    /// `instance` reaches this far in for one reason: the injection registry
    /// records its in-flight runs in the instance directory, so a restart can
    /// find them again. `auth` is built by the caller rather than here, because
    /// the middleware needs the same handle and is mounted outside the router.
    /// `providers` is the entry's `app::register_providers`, which
    /// names every CLI; `logins` likewise, each a CLI's own code, which only
    /// the entry names. `decoration` is what a spawn's environment gains: the
    /// entry's notify channel.
    pub fn new(
        paths: Arc<Paths>,
        instance: &droppen_instance::instance::InstanceDirs,
        auth: Arc<Auth>,
        transcripts: TranscriptSources,
        providers: fn(&mut ProviderRegistry, &Arc<InjectionRegistry>),
        logins: Logins,
        decoration: Arc<dyn SpawnDecoration>,
    ) -> Arc<Self> {
        let accounts = Arc::new(AccountsStore::new(paths.clone(), logins.clone()));
        let quota = Arc::new(QuotaCache::new(paths.clone(), logins));
        let injections = InjectionRegistry::new(paths.clone(), instance, accounts.clone(), quota.clone(), decoration);
        let composer = composer_prefs::ComposerPrefsStore::new(paths.clone());
        // A session whose picked mode would not run (an ACP session's Turbo)
        // has its pick put back by its driver.
        injections.host.attach_picks(Arc::new(composer.clone()));
        Arc::new(Self {
            auth,
            agents: agents::AgentsBus::default(),
            agent_status: agents::StatusReceipts::default(),
            providers: ProviderRegistry::new(injections.clone(), providers),
            injections,
            accounts,
            quota,
            composer,
            titles: titles::TitlesStore::new(paths.clone()),
            gone_dirs: Default::default(),
            paths,
            transcripts,
        })
    }

    /// What a session's CLI is asked for when this server runs no process for
    /// it: the composer's pick for the session, else the model the account it
    /// is bound to (`account_id`) names itself.
    ///
    /// Once the process is gone this is the best word on what the session
    /// runs: the composer's pick goes with its next message, and an account's
    /// own model is what a spawn with no `--model` runs. A long-context ask's
    /// `[1m]` is here and nowhere in the transcript. It is only a word, so its
    /// readers take the marker from it and nothing else, and only for the
    /// model the transcript names (`droppen_sessions::context::ContextUsage::run_by`).
    pub async fn asked_model(&self, source: droppen_sessions::Source, id: &str, account_id: Option<&str>) -> Option<String> {
        if let Some(model) = self.composer.session(source, id).and_then(|choice| choice.model.0) {
            return Some(model);
        }
        self.providers.models(source)?.account_model(account_id?).await
    }

    /// Resolve a session's persisted cold-resume picks, backfilling any missing
    /// fields from its transcript when available (never overwriting existing
    /// stored fields and never backfilling dangerous permissions).
    pub async fn cold_picks_for(
        &self,
        source: droppen_sessions::Source,
        id: &str,
        file_path: Option<&std::path::Path>,
        chat: bool,
    ) -> droppen_provider::Picks {
        let mut choice = self.composer.session(source, id).unwrap_or_default();
        let needs_backfill = choice.model.0.is_none()
            || choice.effort.0.is_none()
            || (!chat && choice.permission.0.is_none());
        if needs_backfill {
            if let Some(path) = file_path {
                if let Some(observed) = self.transcripts.cli_choice(source, path).await {
                    choice = self.composer.backfill_missing_sync(
                        source,
                        self.providers.model_rule(source),
                        id,
                        observed.model.0.as_deref(),
                        observed.effort.0.as_deref(),
                        if chat { None } else { observed.permission.0.as_deref() },
                    );
                }
            }
        }
        droppen_provider::Picks {
            model: choice.model.0,
            effort: choice.effort.0,
            permission: if chat { None } else { choice.permission.0 },
        }
    }

    /// Boot-time orphan cleanup for per-session rows in `scope::SESSION_AGENT_NAMES`
    /// and `scope::COMPOSER` whose transcripts no longer exist on disk.
    ///
    /// Returns `(pruned_composer, pruned_agent_names)`. Always keeps live
    /// residents, non-archived sessions, and archived sessions; skips pruning
    /// the shared `scope::COMPOSER` table when sibling instances share
    /// `<data>/state.db` so another instance's managed sessions are never dropped.
    pub async fn prune_orphaned_session_metadata(&self) -> (usize, usize) {
        let checked_sources: std::collections::HashSet<droppen_sessions::Source> =
            self.transcripts.iter().map(|reader| reader.source()).collect();
        if checked_sources.is_empty() {
            return (0, 0);
        }
        let bindings = std::collections::BTreeMap::new();
        let drivers = self.providers.driver_states();
        let mut keep: std::collections::HashSet<String> = std::collections::HashSet::new();
        for summary in self.transcripts.list(&self.paths, &bindings, None).await {
            keep.insert(droppen_sessions::reference::local_key(summary.source, &summary.id));
        }
        for reader in self.transcripts.iter() {
            for summary in reader.list_archived(&self.paths, &bindings).await {
                keep.insert(droppen_sessions::reference::local_key(summary.source, &summary.id));
            }
        }
        for key in drivers.local_resident_keys() {
            keep.insert(key);
        }

        let pruned_names = droppen_sessions::agent_names::prune_orphans(&self.paths, &keep, &checked_sources);

        // `scope::COMPOSER` lives in the machine-wide `config_db` shared across
        // instances. Only prune rows whose transcript is gone when no sibling
        // instance directories share the data root, or include sibling
        // instances' owned/managed session keys first so a sibling's sessions
        // are never dropped.
        let mut composer_keep = keep;
        collect_sibling_instance_sessions(&self.paths, &mut composer_keep);
        let pruned_composer = self.composer.prune_orphans(&composer_keep, &checked_sources);

        if pruned_composer > 0 || pruned_names > 0 {
            tracing::info!(
                pruned_composer,
                pruned_names,
                "pruned orphan session metadata whose transcripts no longer exist"
            );
        }
        (pruned_composer, pruned_names)
    }
}

/// Collect session keys belonging to any sibling instance sharing this machine's
/// `data_dir` so boot pruning of the machine-wide `scope::COMPOSER` table never
/// removes another instance's active or archived sessions.
fn collect_sibling_instance_sessions(paths: &Paths, keep: &mut std::collections::HashSet<String>) {
    let instances_dir = paths.data_dir().join("instances");
    let Ok(entries) = std::fs::read_dir(&instances_dir) else {
        return;
    };
    let me = paths.instance();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name == me {
            continue;
        }
        let root = entry.path();
        if !root.is_dir() {
            continue;
        }
        // Sibling instance's own `state.db` holds its `owned-sessions`, `runs`,
        // and `agent-names` keys — any key known there belongs to that sibling.
        let sibling_db = root.join("state.db");
        if sibling_db.exists() {
            let db = droppen_instance::db::at(sibling_db);
            for key in db.kv_scope(droppen_instance::db::scope::SESSION_AGENT_NAMES).into_keys() {
                keep.insert(key);
            }
            for key in db.kv_scope(droppen_instance::db::scope::AGENT_META).into_keys() {
                keep.insert(key);
            }
            if let Ok(owned_raw) = db.read(|conn| {
                let mut stmt = conn.prepare("SELECT source, session_id FROM owned_sessions")?;
                let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
                Ok(rows.flatten().collect::<Vec<_>>())
            }) {
                for (src, id) in owned_raw {
                    keep.insert(format!("{src}/{id}"));
                }
            }
        }
        // Also scan sibling managed Claude transcripts (`claude/projects/*/*.jsonl`).
        if let Ok(projects) = std::fs::read_dir(root.join("claude").join("projects")) {
            for project in projects.flatten() {
                if let Ok(files) = std::fs::read_dir(project.path()) {
                    for file in files.flatten() {
                        let fname = file.file_name();
                        if let Some(stem) = fname.to_str().and_then(|s| s.strip_suffix(".jsonl")) {
                            keep.insert(format!("claude/{stem}"));
                        }
                    }
                }
            }
        }
        // Also scan sibling ACP transcripts (`acp/sessions/*/*.jsonl`).
        if let Ok(agents) = std::fs::read_dir(root.join("acp").join("sessions")) {
            for agent in agents.flatten() {
                if let Ok(files) = std::fs::read_dir(agent.path()) {
                    for file in files.flatten() {
                        let fname = file.file_name();
                        if let Some(stem) = fname.to_str().and_then(|s| s.strip_suffix(".jsonl")) {
                            keep.insert(format!("acp/{stem}"));
                        }
                    }
                }
            }
        }
    }
}
