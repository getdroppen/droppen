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
    ///   owned by **this** instance (`owned_sessions`), leaving sibling
    ///   instances, separate `DROPPEN_DATA_DIR` servers sharing `config_db`,
    ///   external sessions, and `defaults` completely untouched.
    /// * Never deletes a row solely because `list()` skipped or failed to parse
    ///   it: every candidate is verified with `!is_archived` and `find_file == None`.
    /// * Enforces a per-source circuit breaker: if listing returned 0 sessions
    ///   for a source, or a single pass would delete more than
    ///   [`PRUNE_MAX_PER_SOURCE`] rows or more than 50% of >= [`PRUNE_RATIO_MIN_TOTAL`]
    ///   tracked rows for that source, pruning for that source is aborted and
    ///   logged.
    ///
    /// Returns `(pruned_composer, pruned_agent_names)`.
    pub async fn prune_orphaned_session_metadata(&self) -> (usize, usize) {
        self.prune_orphaned_session_metadata_with(None).await
    }

    /// Like [`Self::prune_orphaned_session_metadata`], also treating session
    /// ownership rows snapshotted prior to boot `prune_owned` (`extra_owned`)
    /// as belonging to this instance so their `composer_prefs` rows can still
    /// be cleaned up after `prune_owned` drops the `owned_sessions` row.
    pub async fn prune_orphaned_session_metadata_with(
        &self,
        extra_owned: Option<&droppen_sessions::owned_sessions::OwnedSessions>,
    ) -> (usize, usize) {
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
            owned.contains(source, id)
                || extra_owned.is_some_and(|pre| pre.contains(source, id))
                || agent_name_keys.contains(key)
                || agent_meta_keys.contains(key)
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

        // Partition candidates by source:
        // - `scope::COMPOSER` lives in the machine-wide `config_db`, so ONLY
        //   keys recorded in THIS instance's private ownership/lineage tables
        //   are eligible.
        // - `scope::SESSION_AGENT_NAMES` lives in THIS instance's private
        //   `state.db`, so all of its keys belong to this instance.
        let composer_candidates: Vec<String> = self
            .composer
            .session_keys()
            .into_iter()
            .filter(|key| {
                let Some((src, id)) = key.split_once('/') else {
                    return false;
                };
                let Some(source) = droppen_sessions::Source::parse(src) else {
                    return false;
                };
                checked_sources.contains(&source) && belongs_to_this_instance(key, source, id)
            })
            .collect();

        let agent_name_candidates: Vec<String> = agent_name_keys
            .into_iter()
            .filter(|key| {
                let Some((src, _)) = key.split_once('/') else {
                    return false;
                };
                let Some(source) = droppen_sessions::Source::parse(src) else {
                    return false;
                };
                checked_sources.contains(&source)
            })
            .collect();

        // Confirm on-disk absence once per unique candidate key not already
        // proven live or listed.
        let mut missing_confirmed: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
        for key in composer_candidates.iter().chain(agent_name_candidates.iter()) {
            if missing_confirmed.contains_key(key) {
                continue;
            }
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
            let archived = self.transcripts.is_archived(&self.paths, source, id).await;
            let exists = archived || self.transcripts.find_file(&self.paths, source, id).await.is_some();
            missing_confirmed.insert(key.clone(), !exists);
        }

        let composer_to_delete = select_keys_within_circuit_breaker(
            "composer_prefs",
            &composer_candidates,
            &missing_confirmed,
            &listed_count_by_source,
        );
        let names_to_delete = select_keys_within_circuit_breaker(
            "agent_names",
            &agent_name_candidates,
            &missing_confirmed,
            &listed_count_by_source,
        );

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

/// Absolute cap on orphan rows pruned per source in a single boot pass.
const PRUNE_MAX_PER_SOURCE: usize = 50;

/// Minimum tracked rows for a source before the proportional circuit breaker
/// (>50% missing in a single pass) engages.
const PRUNE_RATIO_MIN_TOTAL: usize = 10;

/// Apply the per-source circuit breaker before deleting confirmed-missing keys.
fn select_keys_within_circuit_breaker(
    store_name: &str,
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
    for (source, keys) in missing_by_source {
        let to_delete = keys.len();
        let total = total_by_source.get(&source).copied().unwrap_or(to_delete);
        let listed = listed_count_by_source.get(&source).copied().unwrap_or(0);
        if listed == 0 {
            tracing::warn!(
                store = store_name,
                source = source.as_str(),
                total,
                to_delete,
                "skipping orphan metadata prune: session listing returned 0 entries for source"
            );
            continue;
        }
        if to_delete > PRUNE_MAX_PER_SOURCE {
            tracing::warn!(
                store = store_name,
                source = source.as_str(),
                total,
                to_delete,
                cap = PRUNE_MAX_PER_SOURCE,
                "skipping orphan metadata prune: candidate count exceeds per-pass safety cap"
            );
            continue;
        }
        if total >= PRUNE_RATIO_MIN_TOTAL && to_delete * 2 > total {
            tracing::warn!(
                store = store_name,
                source = source.as_str(),
                total,
                to_delete,
                "skipping orphan metadata prune: >50% of tracked rows missing in a single pass"
            );
            continue;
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
    async fn prune_circuit_breaker_blocks_empty_listing_and_mass_deletes() {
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
        assert_eq!((pc, pn), (0, 0), "empty listing must trip circuit breaker");
        assert!(cfg.kv_get(scope::COMPOSER, &local_key(src, "s1")).is_some());
        assert!(droppen_sessions::agent_names::get(&paths, src, "s1").is_some());

        // 2. Proportional circuit breaker: 12 owned rows, 1 alive + 11 missing (>50% of >=10).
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

        let (pc2, pn2) = drive.prune_orphaned_session_metadata().await;
        assert_eq!((pc2, pn2), (0, 0), ">50% deletion ratio must trip circuit breaker");
        assert!(cfg.kv_get(scope::COMPOSER, &local_key(src, "s1")).is_some());

        // 3. Absolute cap circuit breaker: >50 missing rows even when ratio <50% (60 alive, 55 missing).
        for i in 0..60 {
            let id = format!("live-{i}");
            crate::fake::session(&paths, &id, "ok\n");
            droppen_sessions::owned_sessions::record_as(&paths, src, &id).await.expect("own");
            cfg.kv_set(scope::COMPOSER, &local_key(src, &id), &row);
        }
        for i in 12..=55 {
            let id = format!("s{i}");
            droppen_sessions::owned_sessions::record_as(&paths, src, &id).await.expect("own");
            cfg.kv_set(scope::COMPOSER, &local_key(src, &id), &row);
        }

        let (pc3, _) = drive.prune_orphaned_session_metadata().await;
        assert_eq!(pc3, 0, ">50 missing rows in one pass must trip absolute circuit breaker");
        assert!(cfg.kv_get(scope::COMPOSER, &local_key(src, "s55")).is_some());
    }
}
