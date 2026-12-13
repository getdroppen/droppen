//! Driving sessions: start one, send to one, stop one, rename, archive, and the
//! composer preferences that decide what a spawn is asked for.
//!
//! The routes are ports of the session-driving half of the former TypeScript
//! server's `app.ts`; the composer preferences are a port of its
//! `composer-prefs.ts`. The title store the routes write lives in
//! [`droppen_sessions::titles`], which the session list is built from;
//! archiving is handled directly by each provider.
//!
//! [`Drive`] is the one field this subsystem adds to `AppState`. It owns the
//! account store, the setup-token captures, the injection registry, the quota
//! cache and the composer preferences, so the merge surface in `api/mod.rs`
//! stays a single line.

pub mod agents;
mod attachments;
pub mod composer_prefs;
mod credential_settings;
pub mod mcp;
pub(crate) mod mcp_io;
/// A provider and a transcript reader of the tests' own, for the tests of the
/// drive's own rules.
#[cfg(test)]
pub(crate) mod fake;
pub(crate) mod idempotent;
pub mod routes;
pub mod chats;
pub mod feed;
pub mod inputs;
pub mod peek;
pub mod schedule;
pub mod voice;
/// What the server's tests reach of the drive that production code does not.
/// Only built for tests and with the `test-support` feature.
#[cfg(any(test, feature = "test-support"))]
pub mod testing;

use std::sync::Arc;

use droppen_accounts::login::Logins;
use droppen_accounts::quota::QuotaCache;
use droppen_accounts::store::AccountsStore;
use droppen_auth::Auth;
use droppen_provider::{ExtraSecrets, InjectionRegistry, ProviderRegistry, SpawnDecoration};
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
    /// Instance-scoped extra MCP servers for agent sessions.
    pub mcp: Arc<mcp::McpServers>,
    /// The speech-to-text providers voice input sends its recordings to.
    pub voice: Arc<voice::VoiceProviders>,
}

/// The credentials the drive's own settings hold, as one source for
/// [`droppen_provider::RunHost::redact`]: the extra MCP servers' and the
/// voice providers' keys.
struct StoredSecrets {
    mcp: Arc<mcp::McpServers>,
    voice: Arc<voice::VoiceProviders>,
}

impl ExtraSecrets for StoredSecrets {
    fn secrets(&self) -> Vec<String> {
        let mut secrets = self.mcp.secrets();
        secrets.extend(self.voice.secrets());
        secrets
    }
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
        let mcp = Arc::new(mcp::McpServers::new(paths.clone()));
        let voice = Arc::new(voice::VoiceProviders::new(paths.clone()));
        injections.host.attach_extra_secrets(Arc::new(StoredSecrets {
            mcp: mcp.clone(),
            voice: voice.clone(),
        }));
        Arc::new(Self {
            auth,
            agents: agents::AgentsBus::default(),
            agent_status: agents::StatusReceipts::default(),
            mcp,
            voice,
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

    /// Resolve a session's persisted cold-resume picks, backfilling only a
    /// missing **safe** permission mode from its transcript on cold sends when
    /// available (never overwriting existing stored fields, never backfilling
    /// dangerous permissions, and never pinning resolved/default `model` or
    /// `effort` from transcripts so account rotation and ACP defaults stay
    /// intact).
    pub async fn cold_picks_for(
        &self,
        source: droppen_sessions::Source,
        id: &str,
        file_path: Option<&std::path::Path>,
        chat: bool,
    ) -> droppen_provider::Picks {
        let mut choice = self.composer.session(source, id).unwrap_or_default();
        let key = droppen_sessions::reference::local_key(source, id);
        let needs_permission_backfill = !chat
            && choice.permission.0.is_none()
            && self.providers.capabilities(source).transcript_permission_backfill
            && !self.providers.has_resident(source, id)
            && !self.composer.was_permission_backfill_checked(&key);
        if needs_permission_backfill {
            if let Some(path) = file_path {
                if let Some(observed) = self.transcripts.cli_choice(source, path).await {
                    if let Some(perm) = observed.permission.0.as_deref() {
                        choice = self.composer.backfill_missing_sync(
                            source,
                            self.providers.model_rule(source),
                            id,
                            None,
                            None,
                            Some(perm),
                        );
                    }
                }
                self.composer.mark_permission_backfill_checked(key);
            }
        }
        droppen_provider::Picks {
            model: choice.model.0,
            effort: choice.effort.0,
            permission: if chat { None } else { choice.permission.0 },
        }
    }

    /// Boot-time orphan cleanup for per-session rows in `scope::SESSION_AGENT_NAMES`
    /// and `scope::COMPOSER` whose transcripts are confirmed absent on disk.
    ///
    /// Safety guarantees:
    /// * Never opens or touches sibling instances' `state.db` files.
    /// * For the machine-wide `scope::COMPOSER` table, ONLY considers keys
    ///   owned by **this** instance (`owned_sessions`, `SESSION_AGENT_NAMES`,
    ///   `AGENT_META`), leaving sibling instances, separate `DROPPEN_DATA_DIR`
    ///   servers sharing `config_db`, external sessions, and `defaults`
    ///   completely untouched.
    /// * Never deletes a row solely because `list()` skipped or failed to parse
    ///   it, or because probing a root hit a filesystem error: every candidate
    ///   is verified with
    ///   [`droppen_sessions::TranscriptSources::transcript_disk_presence`]
    ///   (which detects archived sessions whose transcript file was deleted on
    ///   disk while treating [`droppen_sessions::DiskPresence::Error`]
    ///   conservatively as present).
    /// * Enforces per-source safety bounds: if listing returned 0 sessions for
    ///   a source, that source is skipped; otherwise a single pass deletes at
    ///   most [`PRUNE_MAX_PER_SOURCE`] (50) rows — and at most half of
    ///   tracked rows when >= [`PRUNE_RATIO_MIN_TOTAL`] rows exist — leaving
    ///   any remaining backlog for subsequent boots rather than skipping all
    ///   or permanently leaking ownership. Both tables are pruned using one
    ///   unified key batch so they never drift apart.
    ///
    /// Returns `(pruned_composer, pruned_agent_names)`.
    pub async fn prune_orphaned_session_metadata(&self) -> (usize, usize) {
        let checked_sources: std::collections::HashSet<droppen_sessions::Source> =
            self.transcripts.iter().map(|reader| reader.source()).collect();
        if checked_sources.is_empty() {
            return (0, 0);
        }
        let bindings = std::collections::BTreeMap::new();
        let drivers = self.providers.driver_states();
        let live_keys: std::collections::HashSet<String> = drivers.local_resident_keys().into_iter().collect();
        let owned = droppen_sessions::owned_sessions::read(&self.paths).await;
        let agent_name_keys: std::collections::HashSet<String> =
            droppen_sessions::agent_names::all(&self.paths).into_keys().collect();
        let agent_meta_keys: std::collections::HashSet<String> =
            agents::store::all_meta(&self.paths).into_keys().collect();
        let belongs_to_this_instance = |key: &str, source: droppen_sessions::Source, id: &str| -> bool {
            owned.contains(source, id) || agent_name_keys.contains(key) || agent_meta_keys.contains(key)
        };

        let mut listed_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut listed_count_by_source: std::collections::HashMap<droppen_sessions::Source, usize> =
            std::collections::HashMap::new();
        for reader in self.transcripts.iter() {
            let source = reader.source();
            let active = reader.list(&self.paths, &bindings).await;
            let archived = reader.list_archived(&self.paths, &bindings).await;
            listed_count_by_source.insert(source, active.len() + archived.len());
            for summary in active.into_iter().chain(archived) {
                listed_keys.insert(droppen_sessions::reference::local_key(summary.source, &summary.id));
            }
        }

        // Collect the unified set of tracked candidate keys belonging to THIS
        // instance across `scope::COMPOSER` and `scope::SESSION_AGENT_NAMES`
        // so both tables stay in lockstep across capped multi-boot passes.
        let mut composer_eligible: std::collections::HashSet<String> = std::collections::HashSet::new();
        for key in self.composer.session_keys() {
            let Some((src, id)) = key.split_once('/') else {
                continue;
            };
            let Some(source) = droppen_sessions::Source::parse(src) else {
                continue;
            };
            if checked_sources.contains(&source) && belongs_to_this_instance(&key, source, id) {
                composer_eligible.insert(key);
            }
        }

        let mut name_eligible: std::collections::HashSet<String> = std::collections::HashSet::new();
        for key in agent_name_keys {
            let Some((src, _)) = key.split_once('/') else {
                continue;
            };
            let Some(source) = droppen_sessions::Source::parse(src) else {
                continue;
            };
            if checked_sources.contains(&source) {
                name_eligible.insert(key);
            }
        }

        let all_candidates: Vec<String> = composer_eligible
            .union(&name_eligible)
            .cloned()
            .collect();

        // Confirm on-disk absence once per unique candidate key not already
        // proven live or listed.
        let mut missing_confirmed: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
        for key in &all_candidates {
            if live_keys.contains(key) || listed_keys.contains(key) {
                missing_confirmed.insert(key.clone(), false);
                continue;
            }
            let Some((src, id)) = key.split_once('/') else {
                missing_confirmed.insert(key.clone(), false);
                continue;
            };
            let Some(source) = droppen_sessions::Source::parse(src) else {
                missing_confirmed.insert(key.clone(), false);
                continue;
            };
            let presence = self.transcripts.transcript_disk_presence(&self.paths, source, id).await;
            missing_confirmed.insert(key.clone(), !presence.treat_as_present());
        }

        let approved_batch = select_capped_prune_batch(
            &all_candidates,
            &missing_confirmed,
            &listed_count_by_source,
        );
        let composer_to_delete: Vec<String> = approved_batch
            .iter()
            .filter(|key| composer_eligible.contains(*key))
            .cloned()
            .collect();
        let names_to_delete: Vec<String> = approved_batch
            .iter()
            .filter(|key| name_eligible.contains(*key))
            .cloned()
            .collect();

        let pruned_composer = self.composer.delete_keys(&composer_to_delete);
        let pruned_names = droppen_sessions::agent_names::delete_keys(&self.paths, &names_to_delete);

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

/// Absolute cap on orphan session keys pruned per source in a single boot pass;
/// any remaining backlog stays owned and is drained on subsequent boots.
const PRUNE_MAX_PER_SOURCE: usize = 50;

/// Minimum tracked rows for a source before the proportional batch cap
/// (at most half of tracked rows per boot pass) engages.
const PRUNE_RATIO_MIN_TOTAL: usize = 10;

/// Select a deterministic, bounded batch of confirmed-missing keys per source.
///
/// * If listing returned 0 active+archived sessions for a source (`listed == 0`),
///   that source is skipped entirely (protects against unreadable roots).
/// * Otherwise, at most `min(PRUNE_MAX_PER_SOURCE, ratio_cap)` keys are deleted
///   per pass, leaving the rest for subsequent boots so a real backlog drains
///   steadily instead of leaking permanently.
fn select_capped_prune_batch(
    candidates: &[String],
    missing_confirmed: &std::collections::HashMap<String, bool>,
    listed_count_by_source: &std::collections::HashMap<droppen_sessions::Source, usize>,
) -> Vec<String> {
    let mut total_by_source: std::collections::HashMap<droppen_sessions::Source, usize> =
        std::collections::HashMap::new();
    let mut missing_by_source: std::collections::HashMap<droppen_sessions::Source, Vec<String>> =
        std::collections::HashMap::new();

    for key in candidates {
        let Some((src, _)) = key.split_once('/') else {
            continue;
        };
        let Some(source) = droppen_sessions::Source::parse(src) else {
            continue;
        };
        *total_by_source.entry(source).or_insert(0) += 1;
        if missing_confirmed.get(key).copied().unwrap_or(false) {
            missing_by_source.entry(source).or_default().push(key.clone());
        }
    }

    let mut approved = Vec::new();
    for (source, mut keys) in missing_by_source {
        keys.sort();
        let to_delete = keys.len();
        let total = total_by_source.get(&source).copied().unwrap_or(to_delete);
        let listed = listed_count_by_source.get(&source).copied().unwrap_or(0);
        if listed == 0 {
            tracing::warn!(
                source = source.as_str(),
                total,
                to_delete,
                "skipping orphan metadata prune: session listing returned 0 entries for source"
            );
            continue;
        }
        let ratio_cap = if total >= PRUNE_RATIO_MIN_TOTAL && to_delete * 2 > total {
            (total / 2).max(1)
        } else {
            to_delete
        };
        let cap = PRUNE_MAX_PER_SOURCE.min(ratio_cap);
        if to_delete > cap {
            tracing::warn!(
                source = source.as_str(),
                total,
                to_delete,
                batch_cap = cap,
                deferred = to_delete - cap,
                "capping orphan metadata prune pass; deferred keys remain owned for subsequent boots"
            );
            keys.truncate(cap);
        }
        approved.extend(keys);
    }
    approved
}

#[cfg(test)]
mod prune_tests {
    use droppen_instance::db::scope;
    use droppen_sessions::reference::local_key;
    use serde_json::json;

    #[tokio::test]
    async fn prune_never_touches_sibling_db_or_foreign_data_dir_composer_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, drive) = crate::fake::drive(dir.path());
        let src = crate::fake::SOURCE;

        // Seed 1 alive owned session and 1 deleted owned session (no file on disk).
        crate::fake::session(&paths, "alive-1", "hello\n");
        droppen_sessions::owned_sessions::record_as(&paths, src, "alive-1").await.expect("own alive");
        droppen_sessions::owned_sessions::record_as(&paths, src, "gone-1").await.expect("own gone");

        // Create a sibling instance with non-SQLite bytes in `state.db`: the old
        // `db::at` path would rename it to `.corrupt-*` or migrate it.
        let sibling_dir = paths.data_dir().join("instances").join("sibling");
        std::fs::create_dir_all(&sibling_dir).expect("sibling dir");
        let sibling_db = sibling_dir.join("state.db");
        let sentinel = b"not-a-sqlite-db-do-not-migrate-or-corrupt";
        std::fs::write(&sibling_db, sentinel).expect("write sibling sentinel");

        // Seed shared `config_db` with `defaults`, our alive & gone sessions,
        // PLUS a sibling / separate-DATA_DIR session NOT in our `owned_sessions`.
        let cfg = droppen_instance::db::at(paths.config_db());
        let row = json!({ "model": "opus", "updatedAt": "2026-12-03T00:00:00.000Z" }).to_string();
        cfg.kv_set(scope::COMPOSER, "defaults", &json!({ "claude": { "model": "opus" } }).to_string());
        cfg.kv_set(scope::COMPOSER, &local_key(src, "alive-1"), &row);
        cfg.kv_set(scope::COMPOSER, &local_key(src, "gone-1"), &row);
        cfg.kv_set(scope::COMPOSER, &local_key(src, "foreign-data-dir-sess"), &row);

        droppen_sessions::agent_names::observe(&paths, src, "alive-1", "repo-a1");
        droppen_sessions::agent_names::observe(&paths, src, "gone-1", "repo-b2");

        let (pruned_composer, pruned_names) = drive.prune_orphaned_session_metadata().await;
        assert_eq!(pruned_composer, 1, "only confirmed-missing owned session is pruned");
        assert_eq!(pruned_names, 1, "only confirmed-missing agent name is pruned");

        // N2: Sibling `state.db` is byte-for-byte untouched and no `.corrupt-*` created.
        assert_eq!(std::fs::read(&sibling_db).expect("read sibling"), sentinel);
        let sibling_entries: Vec<String> = std::fs::read_dir(&sibling_dir)
            .expect("read sibling dir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(sibling_entries, vec!["state.db".to_string()]);

        // N3: Foreign/sibling row, alive row, and `defaults` all survive untouched.
        assert!(cfg.kv_get(scope::COMPOSER, "defaults").is_some());
        assert!(cfg.kv_get(scope::COMPOSER, &local_key(src, "alive-1")).is_some());
        assert!(cfg.kv_get(scope::COMPOSER, &local_key(src, "foreign-data-dir-sess")).is_some());
        assert!(cfg.kv_get(scope::COMPOSER, &local_key(src, "gone-1")).is_none());
        assert!(droppen_sessions::agent_names::get(&paths, src, "alive-1").is_some());
        assert!(droppen_sessions::agent_names::get(&paths, src, "gone-1").is_none());
    }

    #[tokio::test]
    async fn prune_caps_backlog_and_drains_cleanly_across_multiple_boots() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, drive) = crate::fake::drive(dir.path());
        let src = crate::fake::SOURCE;
        let cfg = droppen_instance::db::at(paths.config_db());
        let row = json!({ "model": "opus", "updatedAt": "2026-12-03T00:00:00.000Z" }).to_string();

        // 1. Listing failure / empty corpus (`listed_count == 0`): must delete 0 rows!
        droppen_sessions::owned_sessions::record_as(&paths, src, "s1").await.expect("own");
        cfg.kv_set(scope::COMPOSER, &local_key(src, "s1"), &row);
        droppen_sessions::agent_names::observe(&paths, src, "s1", "repo-01");

        let (pc, pn) = drive.prune_orphaned_session_metadata().await;
        assert_eq!((pc, pn), (0, 0), "empty listing must skip pruning");
        assert!(cfg.kv_get(scope::COMPOSER, &local_key(src, "s1")).is_some());
        assert!(droppen_sessions::agent_names::get(&paths, src, "s1").is_some());

        // 2. Proportional cap: 12 owned rows (1 alive + 11 missing):
        //    Boot 1 caps at 6 (12/2), Boot 2 drains the remaining 5 in lockstep!
        crate::fake::session(&paths, "alive-only", "hi\n");
        droppen_sessions::owned_sessions::record_as(&paths, src, "alive-only").await.expect("own");
        cfg.kv_set(scope::COMPOSER, &local_key(src, "alive-only"), &row);
        droppen_sessions::agent_names::observe(&paths, src, "alive-only", "repo-00");
        for i in 2..=11 {
            let id = format!("s{i}");
            droppen_sessions::owned_sessions::record_as(&paths, src, &id).await.expect("own");
            cfg.kv_set(scope::COMPOSER, &local_key(src, &id), &row);
            droppen_sessions::agent_names::observe(&paths, src, &id, &format!("repo-{i:02x}"));
        }

        let (pc_b1, pn_b1) = drive.prune_orphaned_session_metadata().await;
        assert_eq!((pc_b1, pn_b1), (6, 6), "boot 1 caps deletion at half of 12 tracked rows");
        let (pc_b2, pn_b2) = drive.prune_orphaned_session_metadata().await;
        assert_eq!((pc_b2, pn_b2), (5, 5), "boot 2 drains the remaining 5 orphans");
        assert!(cfg.kv_get(scope::COMPOSER, &local_key(src, "alive-only")).is_some());
        assert!(droppen_sessions::agent_names::get(&paths, src, "alive-only").is_some());

        // 3. Absolute cap (50 per pass) + multi-boot drain: 60 alive + 120 missing
        //    drains across 3 boots (50 + 50 + 20) in lockstep across both tables!
        for i in 0..60 {
            let id = format!("live-{i:03}");
            crate::fake::session(&paths, &id, "ok\n");
            droppen_sessions::owned_sessions::record_as(&paths, src, &id).await.expect("own");
            cfg.kv_set(scope::COMPOSER, &local_key(src, &id), &row);
            droppen_sessions::agent_names::observe(&paths, src, &id, &format!("live-{i:03}"));
        }
        for i in 0..120 {
            let id = format!("backlog-{i:03}");
            droppen_sessions::owned_sessions::record_as(&paths, src, &id).await.expect("own");
            cfg.kv_set(scope::COMPOSER, &local_key(src, &id), &row);
            droppen_sessions::agent_names::observe(&paths, src, &id, &format!("back-{i:03}"));
        }

        let (c1, n1) = drive.prune_orphaned_session_metadata().await;
        assert_eq!((c1, n1), (50, 50), "boot 1 drains first 50");
        let (c2, n2) = drive.prune_orphaned_session_metadata().await;
        assert_eq!((c2, n2), (50, 50), "boot 2 drains next 50");
        let (c3, n3) = drive.prune_orphaned_session_metadata().await;
        assert_eq!((c3, n3), (20, 20), "boot 3 drains final 20");
        let (c4, n4) = drive.prune_orphaned_session_metadata().await;
        assert_eq!((c4, n4), (0, 0), "boot 4 has zero orphans left");
        assert!(cfg.kv_get(scope::COMPOSER, &local_key(src, "live-059")).is_some());
        assert!(droppen_sessions::agent_names::get(&paths, src, "live-059").is_some());
    }

    #[tokio::test]
    async fn prune_deletes_zero_rows_when_disk_probe_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (paths, drive) = crate::fake::drive_with_probe_error(dir.path());
        let src = crate::fake::SOURCE;
        let cfg = droppen_instance::db::at(paths.config_db());
        let row = json!({ "model": "opus", "updatedAt": "2026-12-03T00:00:00.000Z" }).to_string();

        // One readable session (`listed == 1`, so the `listed == 0` guard does
        // NOT trigger) plus 5 sessions whose probe returns `DiskPresence::Error`
        // (simulating e.g. an unreadable Managed root while Local still lists).
        crate::fake::session(&paths, "alive-1", "hi\n");
        droppen_sessions::owned_sessions::record_as(&paths, src, "alive-1").await.expect("own alive");
        cfg.kv_set(scope::COMPOSER, &local_key(src, "alive-1"), &row);
        droppen_sessions::agent_names::observe(&paths, src, "alive-1", "repo-00");
        for i in 1..=5 {
            let id = format!("err-{i}");
            droppen_sessions::owned_sessions::record_as(&paths, src, &id).await.expect("own err");
            cfg.kv_set(scope::COMPOSER, &local_key(src, &id), &row);
            droppen_sessions::agent_names::observe(&paths, src, &id, &format!("repo-{i:02x}"));
        }

        let (pc, pn) = drive.prune_orphaned_session_metadata().await;
        assert_eq!((pc, pn), (0, 0), "filesystem probe error must delete 0 rows");
        for i in 1..=5 {
            let id = format!("err-{i}");
            assert!(
                cfg.kv_get(scope::COMPOSER, &local_key(src, &id)).is_some(),
                "composer row for {id} must survive probe error"
            );
            assert!(
                droppen_sessions::agent_names::get(&paths, src, &id).is_some(),
                "agent name for {id} must survive probe error"
            );
        }
    }
}
