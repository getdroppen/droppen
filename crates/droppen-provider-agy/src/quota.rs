//! Antigravity (`agy usage --json`) quota probing and window parsing.

use std::path::Path;
use std::time::Duration;

use droppen_accounts::quota::{CliTextExt, ProbeRoots, QuotaProbeError, QuotaWindow, UsageProbe};
use droppen_acp::acp_base_env;
use droppen_base::process_env::{apply_env, resolve_on_path};
use serde::Deserialize;

/// Timeout for a single `agy usage --json` probe.
const USAGE_TIMEOUT: Duration = Duration::from_secs(20);

/// Environment variable that forces `agy` to store and read OAuth tokens in
/// files inside `--gemini-dir` / `$HOME/.gemini` instead of the OS keychain.
pub const AGY_FILE_TOKEN_ENV: &str = "AGY_CLI_FORCE_FILE_TOKEN_STORAGE";

#[derive(Debug, Deserialize)]
struct UsageEnvelope {
    status: Option<String>,
    command: Option<UsageCommand>,
}

#[derive(Debug, Deserialize)]
struct UsageCommand {
    data: Option<UsageData>,
}

#[derive(Debug, Deserialize)]
struct UsageData {
    #[serde(default)]
    groups: Vec<UsageGroup>,
}

#[derive(Debug, Deserialize)]
struct UsageGroup {
    #[serde(default)]
    name: String,
    #[serde(default)]
    buckets: Vec<UsageBucket>,
}

#[derive(Debug, Deserialize)]
struct UsageBucket {
    #[serde(default)]
    id: String,
    #[serde(default)]
    window: String,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
}

/// Parse the JSON output of `agy usage --json` into [`QuotaWindow`] entries.
pub fn parse_usage_json(stdout: &str) -> Option<Vec<QuotaWindow>> {
    let start = stdout.find('{')?;
    let end = stdout.rfind('}')?;
    if end <= start {
        return None;
    }
    let parsed: UsageEnvelope = serde_json::from_str(&stdout[start..=end]).ok()?;
    if parsed.status.as_deref().is_some_and(|s| !s.eq_ignore_ascii_case("SUCCESS")) {
        return None;
    }
    let groups = parsed.command?.data?.groups;
    let mut windows = Vec::new();
    for group in groups {
        let group_lower = group.name.to_ascii_lowercase();
        let is_gemini = group_lower.contains("gemini");
        let is_3p = group_lower.contains("claude") || group_lower.contains("gpt");
        for bucket in group.buckets {
            let Some(remaining) = bucket.remaining_fraction.filter(|v| v.is_finite()) else {
                continue;
            };
            let used = ((1.0 - remaining.clamp(0.0, 1.0)) * 100.0 * 10.0).round() / 10.0;
            let (label, minutes) = match (bucket.id.as_str(), bucket.window.as_str()) {
                ("gemini-5h", _) => ("5h (Gemini)".to_string(), 300),
                ("gemini-weekly", _) => ("weekly (Gemini)".to_string(), 7 * 24 * 60),
                ("3p-5h", _) => ("5h (Claude & GPT)".to_string(), 300),
                ("3p-weekly", _) => ("weekly (Claude & GPT)".to_string(), 7 * 24 * 60),
                (_, "5h") if is_gemini => ("5h (Gemini)".to_string(), 300),
                (_, "weekly") if is_gemini => ("weekly (Gemini)".to_string(), 7 * 24 * 60),
                (_, "5h") if is_3p => ("5h (Claude & GPT)".to_string(), 300),
                (_, "weekly") if is_3p => ("weekly (Claude & GPT)".to_string(), 7 * 24 * 60),
                (_, "5h") => ("5h".to_string(), 300),
                (_, "weekly") => ("weekly".to_string(), 7 * 24 * 60),
                (id, _) if !id.is_empty() => (id.to_string(), 0),
                _ => continue,
            };
            // Epoch-zero (`1970-01-01T00:00:00Z`) means the bucket has not been
            // touched yet and has no active reset deadline.
            let resets_at = bucket
                .reset_time
                .filter(|t| !t.is_empty() && !t.starts_with("1970-01-01"));
            windows.push(QuotaWindow::new(label, minutes, used, resets_at));
        }
    }
    Some(windows)
}

/// Whether `agy` output says nobody is signed in.
pub fn is_not_logged_in(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const MARKERS: [&str; 6] = [
        "please sign in",
        "not logged in",
        "not signed in",
        "unauthenticated",
        "unauthorized",
        "login required",
    ];
    MARKERS.iter().any(|m| lower.contains(m)) || lower.mentions_status("401", None)
}

/// Run `agy usage --json` against the user's own home (`account_home = None`)
/// or an isolated managed account home (`account_home = Some(<data>/accounts/<id>/agy)`).
pub async fn probe_agy_usage(roots: &ProbeRoots, account_home: Option<&Path>) -> UsageProbe {
    let mut env = acp_base_env(roots.home());
    let Some(program) = resolve_on_path("agy", &env) else {
        return UsageProbe {
            windows: Vec::new(),
            error: Some(QuotaProbeError::ProbeFailed),
            rate_limited: false,
        };
    };
    if let Some(home) = account_home {
        env.insert("HOME".to_string(), home.to_string_lossy().into_owned());
        env.insert(AGY_FILE_TOKEN_ENV.to_string(), "1".to_string());
    }

    let scratch = match tempfile::Builder::new().prefix("droppen-agy-usage-").tempdir() {
        Ok(dir) => dir,
        Err(_) => {
            return UsageProbe {
                windows: Vec::new(),
                error: Some(QuotaProbeError::ProbeFailed),
                rate_limited: false,
            };
        }
    };

    let mut command = tokio::process::Command::new(program);
    command
        .args(["usage", "--json"])
        .current_dir(scratch.path())
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    apply_env(&mut command, &env);

    let output = match tokio::time::timeout(USAGE_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(_)) | Err(_) => {
            return UsageProbe {
                windows: Vec::new(),
                error: Some(QuotaProbeError::ProbeFailed),
                rate_limited: false,
            };
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}");

    if output.status.success() {
        if let Some(windows) = parse_usage_json(&stdout) {
            return UsageProbe {
                windows,
                error: None,
                rate_limited: false,
            };
        }
    }

    if combined.is_rate_limited() {
        return UsageProbe {
            windows: Vec::new(),
            error: Some(QuotaProbeError::ProbeFailed),
            rate_limited: true,
        };
    }

    if is_not_logged_in(&combined) {
        return UsageProbe {
            windows: Vec::new(),
            error: Some(QuotaProbeError::NotLoggedIn),
            rate_limited: false,
        };
    }

    UsageProbe {
        windows: Vec::new(),
        error: Some(QuotaProbeError::ProbeFailed),
        rate_limited: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_USAGE_JSON: &str = r#"{"conversation_id":"","status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.75,"reset_time":"2026-12-16T04:13:16Z"},{"id":"gemini-5h","window":"5h","remaining_fraction":0.2,"reset_time":"2026-12-09T09:13:16Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"},{"id":"3p-5h","window":"5h","remaining_fraction":0.5,"reset_time":"2026-12-09T10:00:00Z"}]}]}}}"#;

    #[test]
    fn parses_real_agy_usage_json() {
        let windows = parse_usage_json(SAMPLE_USAGE_JSON).expect("valid usage json");
        assert_eq!(windows.len(), 4);
        assert_eq!(windows[0].label, "weekly (Gemini)");
        assert_eq!(windows[0].used_percent, 25.0);
        assert_eq!(windows[0].resets_at.0.as_deref(), Some("2026-12-16T04:13:16Z"));

        assert_eq!(windows[1].label, "5h (Gemini)");
        assert_eq!(windows[1].used_percent, 80.0);
        assert_eq!(windows[1].window_minutes, 300);

        assert_eq!(windows[2].label, "weekly (Claude & GPT)");
        assert_eq!(windows[2].used_percent, 0.0);
        assert_eq!(windows[2].resets_at.0, None, "epoch-zero reset time is treated as absent");

        assert_eq!(windows[3].label, "5h (Claude & GPT)");
        assert_eq!(windows[3].used_percent, 50.0);
    }

    #[test]
    fn detects_signed_out_message() {
        assert!(is_not_logged_in("Error: Please sign in to view account usage."));
        assert!(is_not_logged_in("HTTP 401 Unauthorized"));
        assert!(!is_not_logged_in("temporary network timeout"));
    }
}
