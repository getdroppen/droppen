//! Restart-safe CLI drivers: Claude stream-json and Codex App Server.
//!
//! Both residents use the protocol-agnostic session shim. Legacy codex exec
//! runs are still adopted by PID until they finish, but no new exec is spawned.

#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;

#[cfg(test)]
use droppen_sessions::{InjectionRunState, Source};

mod adoption;
mod budget;
pub mod chat_attachments;
pub mod children;
pub mod common;
mod decoration;
pub mod drafts;
pub mod gate;
mod host;
pub mod idle_exit;
pub mod models;
mod operations;
mod options;
pub mod pending;
pub mod permissions;
mod prompt_store;
pub mod questions;
pub mod receipts;
mod registry;
pub mod rotation;
pub mod runs;
pub mod shim;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
mod traits;

pub use adoption::{signal_name, Adopted};
pub use budget::{agent_open_budget, AGENT_OPEN_BUDGET, AGENT_OPEN_TRIES, AGENT_RESTART_SLACK, AGENT_START_TIMEOUT};
pub use common::{AnswerOutcome, ApplyOutcome, PermissionOutcome, PermissionReply, Phase, QueueOutcome, Reply, ResidentState, StopTaskOutcome};
pub use decoration::{ExtraMcp, McpLease, SpawnDecoration, StdioMcpServer};
pub use gate::{SessionLease, SpawnGate, SpawnPermit};
pub use host::{env_ms, DriverStatesBuilder, InjectionRegistry, LivePermission, LivePermissionPolicy, ProviderRuns, RunEntry, RunHost, RunState};
pub use operations::{first_ahead_push, Sent};
pub use options::{
    attachment_suffix, claude_prompt, require_provider, AccountChoice, AccountFrom, InjectError, Picks, Placement, QueueAt, SendOptions,
};
pub use registry::{
    has_work_in_flight, ArchiveCleanup, ArchiveRefusal, Capabilities, ContinueError, PickedChoice, Provider, ProviderRegistry, Run, SendTo,
    StartAt,
};
pub use traits::{Alerts, ExtraSecrets, LastModelLookupError, PermissionPicks, SessionFeeds, StalePicks, WrittenAt};

// Crate items that `testing` and the tests below reach through the crate root.
#[cfg(any(test, feature = "test-support"))]
use adoption::signal;
#[cfg(any(test, feature = "test-support"))]
use host::Timings;
#[cfg(test)]
use operations::AHEAD_PUSH_WINDOW;

#[cfg(test)]
mod tests {
    /// A burst of moves ahead between the same two accounts pushes once; a
    /// different pair, or the same pair after the window, pushes again.
    #[test]
    fn a_burst_of_moves_ahead_between_two_accounts_pushes_once() {
        let t0 = std::time::Instant::now();
        assert!(super::first_ahead_push("burst-a", "burst-b", t0));
        assert!(!super::first_ahead_push("burst-a", "burst-b", t0 + std::time::Duration::from_secs(60)));
        assert!(super::first_ahead_push("burst-a", "burst-c", t0 + std::time::Duration::from_secs(61)));
        assert!(super::first_ahead_push(
            "burst-a",
            "burst-b",
            t0 + super::AHEAD_PUSH_WINDOW + std::time::Duration::from_secs(1)
        ));
    }

    use super::*;

    #[test]
    fn the_attachment_suffix_is_what_the_transcript_parser_reads_back() {
        let suffix = attachment_suffix(&["/tmp/a.png".to_string(), "/tmp/b.txt".to_string()]);
        let split = droppen_sessions::util::parse_attachment_suffix(&format!("hi{suffix}"));
        assert_eq!(split.text, "hi");
        assert_eq!(split.images, ["/tmp/a.png"]);
        assert_eq!(split.files[0].path, "/tmp/b.txt");
    }

    #[test]
    fn the_three_account_states_are_distinguishable() {
        assert_eq!(AccountChoice::from_request(None), AccountChoice::Unset);
        assert_eq!(AccountChoice::from_request(Some(None)), AccountChoice::Local);
        assert_eq!(AccountChoice::from_request(Some(Some("x".into()))), AccountChoice::Account("x".into()));
        assert_eq!(AccountChoice::Local.named(), None, "null is not an account");
        assert_eq!(
            AccountChoice::from_start_request(Some(Some("x".into())), Some(AccountFrom::Start)),
            AccountChoice::Rule("x".into()),
            "an account the start rule named is the rule's, not a pick"
        );
        assert_eq!(AccountChoice::Rule("x".into()).named(), None, "and nothing binds it as somebody's choice");
        assert_eq!(
            AccountChoice::from_start_request(Some(Some("x".into())), None),
            AccountChoice::Account("x".into())
        );
        assert_eq!(
            AccountChoice::from_start_request(Some(None), Some(AccountFrom::Start)),
            AccountChoice::Local
        );
    }

    #[test]
    fn an_environment_override_only_wins_when_it_is_a_positive_number() {
        assert_eq!(env_ms("DROPPEN_DEFINITELY_UNSET_TIMEOUT", Duration::from_secs(7)), Duration::from_secs(7));
    }

    /// The runs map as a driver keeps its sessions' turns in it: a turn put
    /// in is found by its session and source while it runs and not once it
    /// has ended, follows its session to a new id along with the id the
    /// watchdog reads, and goes when it is taken out.
    #[test]
    fn a_driver_s_turn_is_found_renamed_and_withdrawn_by_its_session() {
        let home = tempfile::tempdir().expect("tempdir");
        let host = testing::injection_registry(home.path()).host.clone();

        host.publish_run(Source::Claude, "first", RunEntry::resident_turn("first"));
        assert!(host.running_run(Source::Claude, "first").is_some());
        assert!(
            host.running_run(Source::Codex, "first").is_none(),
            "another source's session of that id has none"
        );

        host.rename_run(Source::Claude, "first", "second");
        assert!(host.run_injection(Source::Claude, "first").is_none(), "gone from the old id");
        let run = host.running_run(Source::Claude, "second").expect("under the new id");
        assert_eq!(run.state.lock().expect("run state").current_id, "second", "the id the watchdog reads");

        run.state.lock().expect("run state").state = InjectionRunState::Ok;
        assert!(host.running_run(Source::Claude, "second").is_none(), "an ended turn is not running");
        assert!(host.run_injection(Source::Claude, "second").is_some(), "though it is still in the map");
        host.withdraw_run(Source::Claude, "second");
        assert!(host.run_injection(Source::Claude, "second").is_none());
    }

    #[test]
    fn startup_mcp_sweep_preserves_live_and_post_snapshot_files() {
        let home = tempfile::tempdir().expect("tempdir");
        let registry = testing::injection_registry(home.path());
        let dir = registry.instance.ensure_mcp_configs().expect("mcp_configs dir");

        let orphan_json = dir.join("codex-orphan.json");
        let orphan_tmp = dir.join(".claude-crashed.json.tmp");
        let live_json = dir.join("claude-adopted.json");
        let unmanaged = dir.join("README.txt");
        for path in [&orphan_json, &orphan_tmp, &live_json, &unmanaged] {
            std::fs::write(path, b"{}").expect("write");
        }

        let candidates = registry.snapshot_mcp_config_candidates();

        // Simulate a concurrent respawn writing a brand-new config and temp file
        // while `adopt_all` is running after the pre-adoption snapshot.
        let respawned_json = dir.join("claude-respawned.json");
        let respawned_tmp = dir.join(".claude-respawned.json.1234.tmp");
        std::fs::write(&respawned_json, b"{}").expect("write respawned");
        std::fs::write(&respawned_tmp, b"{}").expect("write respawned tmp");

        let live = std::collections::HashSet::from(["claude-adopted.json".to_string()]);
        let removed = registry.sweep_orphan_mcp_configs(&candidates, &live);
        assert_eq!(removed, 2);
        assert!(!orphan_json.exists(), "pre-boot orphan json should be swept");
        assert!(!orphan_tmp.exists(), "pre-boot orphan tmp should be swept");
        assert!(live_json.exists(), "adopted live config must survive");
        assert!(unmanaged.exists(), "unmanaged files must survive");
        assert!(respawned_json.exists(), "file created after snapshot must survive");
        assert!(respawned_tmp.exists(), "in-flight tmp created after snapshot must survive");
    }

    #[test]
    fn extra_secrets_are_redacted_alongside_accounts_and_patterns() {
        struct StaticSecrets(Vec<String>);
        impl ExtraSecrets for StaticSecrets {
            fn secrets(&self) -> Vec<String> {
                self.0.clone()
            }
        }

        let home = tempfile::tempdir().expect("tempdir");
        let registry = testing::injection_registry(home.path());
        registry.host.attach_extra_secrets(Arc::new(StaticSecrets(vec![
            "Bearer example-mcp-aaaaaaaa".to_string(),
            "example-env-bbbbbbbb".to_string(),
        ])));

        let raw = "401 for Bearer example-mcp-aaaaaaaa (bare: example-mcp-aaaaaaaa) and env example-env-bbbbbbbb plus sk-ant-cccccccccccc";
        let redacted = registry.host.redact(raw);
        assert!(!redacted.contains("example-mcp-aaaaaaaa"), "{redacted}");
        assert!(!redacted.contains("example-env-bbbbbbbb"), "{redacted}");
        assert!(!redacted.contains("cccccccccccc"), "{redacted}");
        assert_eq!(
            redacted,
            "401 for [redacted] (bare: [redacted]) and env [redacted] plus sk-ant-\u{2026}[redacted]"
        );
    }

    #[test]
    fn live_permission_enforces_stored_picks_per_policy_without_widening() {
        struct MemPicks(std::sync::Mutex<Option<String>>);
        impl PermissionPicks for MemPicks {
            fn fell_back(&self, _source: Source, _id: &str, permission: &str) {
                *self.0.lock().unwrap() = Some(permission.to_owned());
            }
            fn stored_permission(&self, _source: Source, _id: &str) -> Option<String> {
                self.0.lock().unwrap().clone()
            }
            fn clear_stale_picks(&self, _source: Source, _id: &str, stale: &StalePicks) {
                if stale.permission.is_some() {
                    *self.0.lock().unwrap() = None;
                }
            }
        }

        let home = tempfile::tempdir().expect("tempdir");
        let registry = testing::injection_registry(home.path());
        let picks = Arc::new(MemPicks(std::sync::Mutex::new(None)));
        registry.host.attach_picks(picks.clone());

        // No stored pick -> keep live under both policies.
        for policy in [LivePermissionPolicy::TightenDangerous, LivePermissionPolicy::ApplyNonWidening] {
            assert_eq!(
                registry.host.live_permission(Source::Claude, "s1", None, Some("bypassPermissions"), policy),
                LivePermission::KeepLive
            );
        }

        // Explicit permission always wins (except Ignore).
        *picks.0.lock().unwrap() = Some("plan".into());
        for policy in [LivePermissionPolicy::TightenDangerous, LivePermissionPolicy::ApplyNonWidening] {
            assert_eq!(
                registry
                    .host
                    .live_permission(Source::Claude, "s1", Some("bypassPermissions"), Some("auto"), policy),
                LivePermission::Explicit("bypassPermissions".into())
            );
        }

        // Ignore (instant chat) always keeps live.
        assert_eq!(
            registry
                .host
                .live_permission(Source::Claude, "s1", Some("plan"), Some("auto"), LivePermissionPolicy::Ignore),
            LivePermission::KeepLive
        );
        assert_eq!(
            registry
                .host
                .live_permission(Source::Claude, "s1", None, Some("bypassPermissions"), LivePermissionPolicy::Ignore),
            LivePermission::KeepLive
        );

        // Stored safe tightens dangerous or unknown live process under both policies.
        for policy in [LivePermissionPolicy::TightenDangerous, LivePermissionPolicy::ApplyNonWidening] {
            assert_eq!(
                registry
                    .host
                    .live_permission(Source::Claude, "s1", None, Some("bypassPermissions"), policy),
                LivePermission::Stored("plan".into())
            );
            assert_eq!(
                registry.host.live_permission(Source::Claude, "s1", None, None, policy),
                LivePermission::Stored("plan".into())
            );
        }

        // Safe -> safe: TightenDangerous keeps live; ApplyNonWidening adopts stored.
        assert_eq!(
            registry.host.live_permission(
                Source::Claude,
                "s1",
                None,
                Some("acceptEdits"),
                LivePermissionPolicy::TightenDangerous
            ),
            LivePermission::KeepLive
        );
        assert_eq!(
            registry.host.live_permission(
                Source::Codex,
                "s1",
                None,
                Some("auto"),
                LivePermissionPolicy::ApplyNonWidening
            ),
            LivePermission::Stored("plan".into())
        );

        // Stored dangerous NEVER widens a safe or unknown live process.
        *picks.0.lock().unwrap() = Some("bypassPermissions".into());
        for policy in [LivePermissionPolicy::TightenDangerous, LivePermissionPolicy::ApplyNonWidening] {
            assert_eq!(
                registry.host.live_permission(Source::Claude, "s1", None, Some("auto"), policy),
                LivePermission::KeepLive
            );
            assert_eq!(
                registry.host.live_permission(Source::Claude, "s1", None, None, policy),
                LivePermission::KeepLive
            );
        }

        // Stored dangerous while already dangerous: TightenDangerous keeps live, ApplyNonWidening adopts.
        assert_eq!(
            registry.host.live_permission(
                Source::Claude,
                "s1",
                None,
                Some("bypassPermissions"),
                LivePermissionPolicy::TightenDangerous
            ),
            LivePermission::KeepLive
        );
        assert_eq!(
            registry.host.live_permission(
                Source::Codex,
                "s1",
                None,
                Some("full-access"),
                LivePermissionPolicy::ApplyNonWidening
            ),
            LivePermission::Stored("bypassPermissions".into())
        );

        // Stale stored pick while dangerous refuses without clearing pick, records
        // a Skipped notice (cleared once a supported mode is picked), and dedups
        // repeated refusals to a single notice.
        *picks.0.lock().unwrap() = Some("removed-mode".into());
        for _ in 0..5 {
            let err = registry
                .host
                .reject_or_clear_stale_live_permission(Source::Acp, "s1", "Agent", "removed-mode", Some("yolo"))
                .expect_err("dangerous live process must refuse stale stored pick");
            assert!(err.contains("yolo") && err.contains("removed-mode"), "{err}");
        }
        assert_eq!(
            picks.0.lock().unwrap().as_deref(),
            Some("removed-mode"),
            "stored pick must remain so subsequent messages are also refused"
        );
        let notices = registry.host.session_notices(Source::Acp, "s1");
        assert_eq!(notices.len(), 1, "5 identical dangerous refusals must leave a single notice: {notices:?}");
        assert!(
            notices[0].starts_with("Skipped saved permission mode \"removed-mode\"")
                && notices[0].contains("yolo")
                && notices[0].contains("was refused")
                && notices[0].contains("at the time"),
            "unexpected dangerous refusal notice: {:?}",
            notices[0]
        );
        registry.host.clear_notices(Source::Acp, "s1");

        // Stale stored pick while safe clears pick, records the clear notice, and allows turn.
        registry
            .host
            .reject_or_clear_stale_live_permission(Source::Acp, "s1", "Agent", "removed-mode", Some("plan"))
            .expect("safe live process clears stale pick");
        assert_eq!(*picks.0.lock().unwrap(), None);
        assert!(
            registry
                .host
                .session_notices(Source::Acp, "s1")
                .iter()
                .any(|n| n.starts_with("Skipped saved permission mode") && n.contains("removed-mode")),
            "clearing stale pick while safe must record the Skipped notice"
        );
    }
}
