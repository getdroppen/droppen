//! Shared post-turn idle-exit policy across Claude Code, Codex, and ACP.
//!
//! Reads the user's machine-wide preferences from `scope::PREFS` in
//! `config_db` (`idleExitSeconds` and `keepPinnedAlive`), honors the
//! `DROPPEN_RESIDENT_IDLE_MS` environment override when present, and checks
//! instance-local session pins via [`droppen_sessions::pins::is_pinned`].
//!
//! Because preferences live in SQLite rather than process environment
//! variables, changes made in Settings take effect on both server and Desktop
//! (Tauri sidecar) without restarting, and live idle drivers re-evaluate the
//! policy dynamically.

use std::time::Duration;

use droppen_instance::db::scope;
use droppen_instance::paths::Paths;
use droppen_sessions::Source;

/// Environment variable overriding the post-turn idle grace period in
/// milliseconds (`0` disables automatic idle exit).
pub const ENV_VAR: &str = "DROPPEN_RESIDENT_IDLE_MS";

/// Default post-turn idle grace period (60 seconds).
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(60);

/// Maximum configurable idle grace period in seconds (24 hours).
pub const MAX_IDLE_EXIT_SECONDS: u32 = 86_400;

/// How often an idle driver re-evaluates live database preferences and pin
/// state so Settings changes and pin toggles take effect promptly.
pub const LIVE_POLICY_POLL: Duration = Duration::from_secs(1);

/// Parse `DROPPEN_RESIDENT_IDLE_MS` into an explicit override:
/// - `None`: env var unset or invalid (fall back to stored preferences).
/// - `Some(None)`: `"0"` explicitly disables automatic idle exit.
/// - `Some(Some(d))`: positive millisecond override.
pub fn parse_env_idle_ms(raw: Option<&str>) -> Option<Option<Duration>> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let ms = trimmed.parse::<u64>().ok()?;
    if ms == 0 {
        Some(None)
    } else {
        Some(Some(Duration::from_millis(ms)))
    }
}

/// Read the `DROPPEN_RESIDENT_IDLE_MS` environment override, if set.
pub fn env_override() -> Option<Option<Duration>> {
    parse_env_idle_ms(std::env::var(ENV_VAR).ok().as_deref())
}

/// Read the configured post-turn idle grace from `scope::PREFS` in `config_db`.
///
/// Missing or invalid rows fall back to [`DEFAULT_IDLE_EXIT`] (60 s); `"0"`
/// returns `None` (automatic idle exit disabled).
pub fn configured_grace(paths: &Paths) -> Option<Duration> {
    let raw = droppen_instance::db::at(paths.config_db()).kv_get(scope::PREFS, "idleExitSeconds");
    match raw.as_deref().and_then(|s| s.trim().parse::<u32>().ok()) {
        Some(0) => None,
        Some(secs) if secs <= MAX_IDLE_EXIT_SECONDS => Some(Duration::from_secs(u64::from(secs))),
        _ => Some(DEFAULT_IDLE_EXIT),
    }
}

/// Whether the user enabled the optional pinned-session exemption
/// (`keepPinnedAlive == "on"` in `scope::PREFS`).
pub fn keep_pinned_alive(paths: &Paths) -> bool {
    droppen_instance::db::at(paths.config_db())
        .kv_get(scope::PREFS, "keepPinnedAlive")
        .as_deref()
        == Some("on")
}

/// Effective post-turn idle grace for session `(source, id)` right now.
///
/// Precedence:
/// 1. `env_override` (`Some(None)` disables; `Some(Some(d))` sets base grace).
/// 2. Stored `idleExitSeconds` in `scope::PREFS` (`0` disables; default 60 s).
/// 3. If `keepPinnedAlive == "on"` and the session is pinned on this instance,
///    returns `None` (exempt from automatic idle exit).
pub fn effective_grace(
    paths: &Paths,
    env_override: Option<Option<Duration>>,
    source: Source,
    id: &str,
) -> Option<Duration> {
    let base = match env_override {
        Some(explicit) => explicit,
        None => configured_grace(paths),
    };
    let grace = base?;
    if keep_pinned_alive(paths) && droppen_sessions::pins::is_pinned(paths, source, id) {
        return None;
    }
    Some(grace)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_pref(paths: &Paths, key: &str, value: &str) {
        droppen_instance::db::at(paths.config_db())
            .write(|tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO kv (scope, key, value) VALUES (?1, ?2, ?3)",
                    (scope::PREFS, key, value),
                )?;
                Ok(())
            })
            .expect("write pref");
    }

    #[test]
    fn parse_env_idle_ms_handles_absent_zero_positive_and_invalid() {
        assert_eq!(parse_env_idle_ms(None), None);
        assert_eq!(parse_env_idle_ms(Some("")), None);
        assert_eq!(parse_env_idle_ms(Some("bogus")), None);
        assert_eq!(parse_env_idle_ms(Some("-5")), None);
        assert_eq!(parse_env_idle_ms(Some("0")), Some(None));
        assert_eq!(parse_env_idle_ms(Some(" 0 ")), Some(None));
        assert_eq!(parse_env_idle_ms(Some("2500")), Some(Some(Duration::from_millis(2500))));
    }

    #[test]
    fn effective_grace_respects_defaults_prefs_env_and_pinned_exemption() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        // Default when unset is 60s.
        assert_eq!(
            effective_grace(&paths, None, Source::Claude, "s1"),
            Some(DEFAULT_IDLE_EXIT)
        );

        // Stored pref overrides default; 0 disables.
        set_pref(&paths, "idleExitSeconds", "120");
        assert_eq!(
            effective_grace(&paths, None, Source::Codex, "s1"),
            Some(Duration::from_secs(120))
        );
        set_pref(&paths, "idleExitSeconds", "0");
        assert_eq!(effective_grace(&paths, None, Source::Acp, "s1"), None);

        // Invalid or out-of-range stored value falls back to default 60s.
        set_pref(&paths, "idleExitSeconds", "999999");
        assert_eq!(
            effective_grace(&paths, None, Source::Claude, "s1"),
            Some(DEFAULT_IDLE_EXIT)
        );

        // Env override beats stored pref.
        set_pref(&paths, "idleExitSeconds", "300");
        assert_eq!(
            effective_grace(&paths, Some(Some(Duration::from_millis(500))), Source::Claude, "s1"),
            Some(Duration::from_millis(500))
        );
        assert_eq!(effective_grace(&paths, Some(None), Source::Claude, "s1"), None);

        // Pinned session is NOT exempt when keepPinnedAlive is off (default).
        droppen_sessions::pins::set(&paths, Source::Codex, "pinned-1", true).expect("pin");
        assert_eq!(
            effective_grace(&paths, None, Source::Codex, "pinned-1"),
            Some(Duration::from_secs(300))
        );

        // Turning keepPinnedAlive on exempts ONLY pinned sessions.
        set_pref(&paths, "keepPinnedAlive", "on");
        assert_eq!(effective_grace(&paths, None, Source::Codex, "pinned-1"), None);
        assert_eq!(
            effective_grace(&paths, Some(Some(Duration::from_millis(500))), Source::Codex, "pinned-1"),
            None
        );
        assert_eq!(
            effective_grace(&paths, None, Source::Codex, "unpinned-1"),
            Some(Duration::from_secs(300))
        );

        // Unpinning immediately restores automatic idle exit.
        droppen_sessions::pins::set(&paths, Source::Codex, "pinned-1", false).expect("unpin");
        assert_eq!(
            effective_grace(&paths, None, Source::Codex, "pinned-1"),
            Some(Duration::from_secs(300))
        );
    }
}
