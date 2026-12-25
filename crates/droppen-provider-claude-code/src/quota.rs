//! Claude's quota readings: the windows a `rate_limit_event` carries, the
//! login a session's reading is filed under, and the `/usage` probe that
//! reads a login nothing has run under lately. The files the readings are kept
//! in are the accounts' ([`droppen_accounts::quota::readings`]).

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use droppen_accounts::parse_auth_status;
use droppen_accounts::quota::{CliTextExt, ProbeRoots, QuotaWindow, UsageLogin, UsageProbe};
use droppen_accounts::rest::iso_ms;
use droppen_sessions::util::try_parse;
use droppen_base::process_env::{apply_env, claude_env};
use droppen_base::time::{iso8601, now_ms};
use droppen_instance::paths::ClaudeRoot;

/// `/usage` is a local slash command: it queries the usage endpoint directly, so
/// the run costs no tokens and takes ~1.5 s. `--no-session-persistence` keeps the
/// probe out of the session list.
const USAGE_ARGS: [&str; 5] = ["-p", "/usage", "--output-format", "json", "--no-session-persistence"];
const USAGE_TIMEOUT: Duration = Duration::from_secs(20);
/// Who is signed in, as the CLI itself sees it. Read off the disk and the
/// environment in about a tenth of a second.
const STATUS_ARGS: [&str; 3] = ["auth", "status", "--json"];
/// Short, because the login's probe lock is held meanwhile, and signing in and
/// verifying wait only 10 s for it.
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
/// Longer than a probe that finds nobody signed in can take: both commands,
/// and a little for collecting what they print and writing it down.
pub(crate) const PROBE_SPAN: Duration = USAGE_TIMEOUT.saturating_add(STATUS_TIMEOUT).saturating_add(Duration::from_secs(5));
/// The most of a probe's stdout, or stderr, that is judged; excess bytes are
/// drained so the child never blocks on a full pipe.
const MAX_PROBE_OUTPUT: usize = 1024 * 1024;

/// Which login a session's reading belongs to.
///
/// * a session bound to an account bills that account, whichever root it is in;
/// * a session with no account in the user's own `~/.claude` bills the local
///   login;
/// * a session with no account in this instance's managed root runs on whatever
///   login that root itself holds — some other login, of nobody's choosing here —
///   and its reading is dropped rather than filed under the wrong name. So is one
///   whose root cannot be told.
pub fn session_login(account: Option<&str>, root: Option<ClaudeRoot>) -> Option<UsageLogin> {
    match (account, root) {
        (Some(id), _) => Some(UsageLogin::Account(id.to_string())),
        (None, Some(ClaudeRoot::Local)) => Some(UsageLogin::Local),
        (None, _) => None,
    }
}

/// The label and length of one `unifiedWindows` key, named the way
/// [`parse_claude_usage`] names the probe's windows, so the two sources
/// merge by label.
///
/// * `five_hour` → `5h`, `seven_day` → `weekly`;
/// * `seven_day_<family>` → `weekly (<Family>)`, spelled as the CLI's own
///   `/usage` report spells it — which for Sonnet is `Current week (Sonnet
///   only)`, read out of the formatter in claude 2.1.281;
/// * `seven_day_overage_included` → `weekly (Fable)`. **Inferred** from one
///   sample, whose CLI text was "You've reached your Fable limit". The CLI
///   itself scopes the window to a list of models that need usage credits past
///   it, so should that list ever hold more than Fable, this label will be too
///   narrow;
/// * any other `seven_day_<x>` → `weekly (<x>)`, as it comes;
/// * anything else is not a window this knows the length of, and is skipped.
fn unified_window_label(key: &str) -> Option<(String, i64)> {
    const WEEK: i64 = 10080;
    match key {
        "five_hour" => Some(("5h".to_string(), 300)),
        "seven_day" => Some(("weekly".to_string(), WEEK)),
        "seven_day_overage_included" => Some(("weekly (Fable)".to_string(), WEEK)),
        _ => {
            let scope = key.strip_prefix("seven_day_").filter(|scope| !scope.is_empty())?;
            let scope = match scope {
                "opus" => "Opus",
                "sonnet" => "Sonnet only",
                "haiku" => "Haiku",
                "fable" => "Fable",
                other => other,
            };
            Some((format!("weekly ({scope})"), WEEK))
        }
    }
}

/// Reading the windows out of a `rate_limit_event`'s `rate_limit_info`.
pub trait RateLimitWindows {
    /// The windows in a `rate_limit_event`'s `rate_limit_info`, whatever its
    /// status.
    ///
    /// `utilization` is a fraction; the panel speaks percent to one decimal,
    /// as the probe's report does. `resetsAt` is epoch seconds. A window with
    /// no utilization is skipped rather than read as zero.
    fn windows_from_rate_limit_info(&self) -> Vec<QuotaWindow>;
}

impl RateLimitWindows for Value {
    fn windows_from_rate_limit_info(&self) -> Vec<QuotaWindow> {
    let Some(Value::Object(unified)) = self.get("unifiedWindows") else {
        return vec![];
    };
    let mut windows: Vec<(bool, QuotaWindow)> = Vec::new();
    for (key, raw) in unified {
        let Some((label, minutes)) = unified_window_label(key) else {
            tracing::debug!(window = %key, "quota: skipping a unifiedWindows entry of unknown length");
            continue;
        };
        let Some(utilization) = raw.get("utilization").and_then(Value::as_f64).filter(|u| u.is_finite()) else {
            continue;
        };
        let used = (utilization * 1000.0).round() / 10.0;
        let resets_at = raw
            .get("resetsAt")
            .and_then(Value::as_f64)
            .filter(|secs| secs.is_finite() && *secs > 0.0)
            .map(|secs| iso_ms((secs * 1000.0) as i64));
        // A family's own key outranks the inferred one if both ever arrive in
        // one event: `seven_day_fable` would say what `overage_included` guesses.
        let inferred = key == "seven_day_overage_included";
        let candidate = QuotaWindow::new(label, minutes, used, resets_at);
        match windows.iter_mut().find(|(_, existing)| existing.label == candidate.label) {
            Some(slot) if slot.0 && !inferred => *slot = (inferred, candidate),
            Some(_) => {}
            None => windows.push((inferred, candidate)),
        }
    }
    windows.into_iter().map(|(_, window)| window).collect()
    }
}

// ------------------------------------------------------------- the /usage probe

/// The 5 h session window and the weekly ones, named the way codex windows are.
fn claude_window_label(raw: &str) -> (String, i64) {
    static WEEK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let week = WEEK.get_or_init(|| regex::Regex::new(r"(?i)^current week\s*\((.+)\)$").expect("valid week pattern"));
    let name = raw.trim();
    if let Some(caps) = week.captures(name) {
        let scope = caps[1].trim();
        let label = if scope.eq_ignore_ascii_case("all models") {
            "weekly".to_string()
        } else {
            format!("weekly ({scope})")
        };
        return (label, 10080);
    }
    if name.eq_ignore_ascii_case("current session") {
        return ("5h".to_string(), 300);
    }
    (name.to_string(), 0)
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

/// The reset label usually carries no year, so pick the one that puts it in the
/// future — but take the year the CLI printed when it printed one.
///
/// The CLI formats these with `Intl` and adds `year: "numeric"` only when the
/// reset falls in a different calendar year from *now*, so the year-bearing form
/// (`Jan 2, 2027 at 12am (UTC)`) shows up exactly at the turn of the year — the
/// one moment when guessing is hardest and being told is most useful.
///
/// The CLI separates date and time two ways: a comma (`Aug 11, 7:30am (UTC)`)
/// and ` at ` (`Sep 10 at 11:59am (UTC)`). Both are accepted, because the
/// separator is the CLI's presentation choice and a reading that silently loses
/// its reset instant is the one failure mode this parser must not have — a
/// cached reading from either era still resolves.
fn parse_resets_at(raw: Option<&str>, now_ms: i64) -> Option<String> {
    static RESET: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RESET.get_or_init(|| {
        regex::Regex::new(r"(?i)^([A-Za-z]{3})\s+(\d{1,2})(?:,\s*(\d{4}))?(?:,\s*|\s+at\s+)(\d{1,2})(?::(\d{2}))?\s*(am|pm)\s*\(UTC\)$")
            .expect("valid reset pattern")
    });
    let caps = re.captures(raw?.trim())?;
    let month = MONTHS.iter().position(|m| *m == caps[1].to_lowercase())? as i64;
    let day: i64 = caps[2].parse().ok()?;
    let stated_year: Option<i64> = caps.get(3).and_then(|m| m.as_str().parse().ok());
    let hour12: i64 = caps[4].parse::<i64>().ok()? % 12;
    let minute: i64 = caps.get(5).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    let hour = if caps[6].eq_ignore_ascii_case("pm") { hour12 + 12 } else { hour12 };

    // The day is the 1st plus the label's offset, so a day past the month's end
    // keeps normalising. The time of day stays plain arithmetic for the same
    // reason: a label the regex accepts but a calendar would not is read anyway.
    let at = |year: i64| -> Option<i64> {
        let first = chrono::NaiveDate::from_ymd_opt(year as i32, (month + 1) as u32, 1)?;
        let date = if day >= 1 {
            first.checked_add_days(chrono::Days::new((day - 1) as u64))?
        } else {
            first.checked_sub_days(chrono::Days::new(1))?
        };
        let midnight = date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis();
        Some(midnight + hour * 3_600_000 + minute * 60_000)
    };
    let timestamp = match stated_year {
        Some(year) => at(year)?,
        None => {
            use chrono::Datelike;
            let year = i64::from(chrono::DateTime::from_timestamp_millis(now_ms)?.year());
            let timestamp = at(year)?;
            // A window never resets in the past; a day of slack absorbs the rounding.
            if timestamp < now_ms - 24 * 60 * 60 * 1000 {
                at(year + 1)?
            } else {
                timestamp
            }
        }
    };
    Some(iso8601(std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(timestamp).ok()?)))
}

/// `Current session: 42% used · resets Sep 10 at 11:59am (UTC)` and friends.
pub fn parse_claude_usage(text: &str, now_ms: i64) -> Vec<QuotaWindow> {
    static LINE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = LINE
        .get_or_init(|| regex::Regex::new(r"(?m)^(.+?):\s*(\d+(?:\.\d+)?)%\s*used(?:\s*·\s*resets\s+(.+?))?\s*$").expect("valid usage-line pattern"));
    re.captures_iter(text)
        .filter_map(|caps| {
            let (label, minutes) = claude_window_label(&caps[1]);
            let used: f64 = caps[2].parse().ok()?;
            let clause = caps.get(3).map(|m| m.as_str());
            let resets_at = parse_resets_at(clause, now_ms);
            // A window that printed a reset clause we could not read is the one
            // way this parser fails quietly: the panel just shows no reset time,
            // which reads as "this window has none". Say it, with the clause
            // itself, so the next time the CLI reformats it costs one log line
            // rather than an investigation. One line per unparsed window, and a
            // probe runs every 180 s at the very most, so there is nothing to
            // rate-limit.
            if let (Some(clause), None) = (clause, &resets_at) {
                tracing::warn!(window = %label, clause = %clause, "quota: unrecognised reset label from `claude /usage`");
            }
            Some(QuotaWindow::new(label, minutes, used, resets_at))
        })
        .collect()
}

/// Claude Code's `/usage` probe, as something the probe roots run.
///
/// An extension trait rather than inherent methods: the roots are the quota
/// cache's, and the probe is Claude Code's.
pub(crate) trait ClaudeUsageProbeExt {
    /// Run `/usage` against one config root.
    ///
    /// `config_dir` `None` means the user's own login (whatever the CLI picks
    /// up by itself); anything else is an account's probe directory. `TZ` is
    /// pinned so the reset labels always carry `(UTC)`, which is the only form
    /// [`parse_resets_at`] understands.
    async fn claude_usage(&self, config_dir: Option<&Path>) -> UsageProbe;
}

impl ClaudeUsageProbeExt for ProbeRoots {
    async fn claude_usage(&self, config_dir: Option<&Path>) -> UsageProbe {
        let limits = ProbeTimeouts {
            usage: USAGE_TIMEOUT,
            status: STATUS_TIMEOUT,
        };
        claude_usage_with(self, Path::new("claude"), config_dir, limits).await
    }
}

/// How long each command of one probe may take.
#[derive(Clone, Copy)]
struct ProbeTimeouts {
    usage: Duration,
    status: Duration,
}

/// Inner body of [`ClaudeUsageProbeExt::claude_usage`], parameterised on
/// `program` and `timeouts` so unit tests can exercise timeout graceful shutdown
/// without spawning the real CLI.
async fn claude_usage_with(roots: &ProbeRoots, program: &Path, config_dir: Option<&Path>, timeouts: ProbeTimeouts) -> UsageProbe {
    let env = match config_dir {
        Some(dir) => claude_env([
            ("CLAUDE_CONFIG_DIR".to_string(), dir.to_string_lossy().into_owned()),
            ("TZ".to_string(), "UTC".to_string()),
        ]),
        None => claude_env([("TZ", "UTC")]),
    };
    // One way to start the CLI for both questions below, so that the second is
    // asked of the login the first was.
    let command = |args: &[&str]| {
        let mut command = tokio::process::Command::new(program);
        command.args(args).current_dir(config_dir.unwrap_or_else(|| roots.home()));
        apply_env(&mut command, &env);
        command
    };

    // Non-zero exit, timeout, or no CLI at all: the login may be perfectly fine,
    // so this must not read as "you need to log in again". A timeout runs
    // SIGTERM → grace → SIGKILL so a CLI that was mid-refresh can finish
    // writing back its credentials before exiting.
    let Ok(Some(output)) = crate::probe_proc::run_output_graceful(&mut command(&USAGE_ARGS), timeouts.usage, MAX_PROBE_OUTPUT).await else {
        return UsageProbe::failed(false);
    };

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let rate_limited = stdout.is_rate_limited() || stderr.is_rate_limited();

    if !output.status.success() {
        return UsageProbe::failed(rate_limited);
    }

    // Fall back to raw stdout if the CLI ever stops wrapping the reply in JSON.
    let text = try_parse(stdout.trim())
        .and_then(|payload| payload.get("result").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| stdout.clone());
    let windows = parse_claude_usage(&text, now_ms());

    if !windows.is_empty() {
        // A reading is a reading: whatever else was printed alongside it, this
        // config dir answered, so there is nothing to back off from.
        return UsageProbe::ok(windows);
    }
    // A 429 says the reading did not happen. Taking it for a missing login
    // would send a perfectly good account back through `auth login`.
    if rate_limited {
        return UsageProbe::failed(true);
    }
    // No window and no reason. `/usage` says exactly the same, and exits 0, when
    // nobody is signed in, when the login has no plan to report on (a gateway,
    // an API key, Bedrock, Vertex), and when the usage endpoint did not answer a
    // subscription. So the CLI is asked who is signed in. That command only
    // looks for a token, and by itself would take a revoked one for a login. But
    // `/usage` has just tried it, and the CLI drops a token that was refused.
    let status = crate::probe_proc::run_output_graceful(&mut command(&STATUS_ARGS), timeouts.status, MAX_PROBE_OUTPUT).await;
    match status {
        Ok(Some(status)) if says_signed_out(&String::from_utf8_lossy(&status.stdout)) => UsageProbe::not_logged_in(),
        _ => UsageProbe::failed(false),
    }
}

/// Whether `claude auth status --json` says that nobody is signed in.
///
/// Only the words `"loggedIn": false` do. The exit code does not: it is 1 for
/// that answer, but also for a CLI too old to know the command.
fn says_signed_out(stdout: &str) -> bool {
    // Read as a `Value`: `parse_auth_status` finds the object behind a banner,
    // and of all it holds only this field, with exactly this value, counts.
    parse_auth_status(stdout).is_some_and(|status| status.get("loggedIn").and_then(Value::as_bool) == Some(false))
}

#[cfg(test)]
mod tests;
