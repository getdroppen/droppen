//! Antigravity (`agy`) rate-limit, quota-exhaustion, and authentication error
//! classification for [`droppen_accounts::rest::LimitLog`] and rotation.

use droppen_accounts::limits::{self, Verdict, SCOPE_ALL};
use droppen_sessions::account::LimitClass;

use crate::login::agy_model_family;

/// Case-insensitive substrings indicating an Antigravity authentication refusal
/// or signed-out state (shared with [`crate::quota::is_not_logged_in`]).
pub(crate) const AUTH_MARKERS: [&str; 8] = [
    "please sign in",
    "not logged in",
    "not signed in",
    "unauthenticated",
    "invalid_grant",
    "token expired",
    "authentication failed",
    "login required",
];

/// Classify an error string returned by `agy acp` (from `session/prompt`,
/// `session/new`, `session/load`, or stderr) into a [`Verdict`], or `None`
/// when the error is not an account limit or authentication refusal.
pub fn classify_agy_error(text: &str, current_model: Option<&str>) -> Option<Verdict> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    // Context-window / prompt-size errors mention "limit" too and are never
    // account quota limits.
    const EXCLUDED: [&str; 6] = [
        "context length",
        "context window",
        "prompt is too long",
        "maximum context",
        "token limit exceeded for request",
        "input is too long",
    ];
    if EXCLUDED.iter().any(|needle| lower.contains(needle)) {
        return None;
    }

    // 1. Auth failures rest indefinitely until re-authenticated.
    if AUTH_MARKERS.iter().any(|needle| lower.contains(needle)) {
        return Some(Verdict {
            class: LimitClass::Auth,
            scope: SCOPE_ALL.to_string(),
            until_ms: None,
        });
    }

    // 2. Scope inference: Gemini vs Claude/GPT 3P pools when named, else the
    // running model's family if the error specifically indicates a model-group
    // quota; otherwise whole-account (`all`).
    let scope = if lower.contains("claude") || lower.contains("gpt") || lower.contains("third-party") || lower.contains("3p") {
        "3p".to_string()
    } else if lower.contains("gemini") {
        "gemini".to_string()
    } else {
        agy_model_family(current_model).unwrap_or(SCOPE_ALL).to_string()
    };

    // 3. Weekly vs 5-hour session quota exhaustion.
    if lower.contains("weekly limit") || lower.contains("weekly quota") {
        return Some(Verdict {
            class: LimitClass::Weekly,
            scope,
            until_ms: limits::read_text(trimmed, None).and_then(|v| v.until_ms),
        });
    }
    if lower.contains("5-hour")
        || lower.contains("5 hour")
        || lower.contains("five hour")
        || lower.contains("five-hour")
        || lower.contains("resource_exhausted")
        || lower.contains("quota exceeded")
        || lower.contains("usage limit")
        || lower.contains("limit reached")
        || lower.contains("exhausted your capacity")
    {
        return Some(Verdict {
            class: LimitClass::Session,
            scope,
            until_ms: limits::read_text(trimmed, None).and_then(|v| v.until_ms),
        });
    }

    // 4. Fallback to the shared classifier (handles 429, rate limits, auth 401/403).
    if let Some(mut verdict) = limits::read_text(trimmed, None) {
        if verdict.scope == SCOPE_ALL && matches!(verdict.class, LimitClass::Session | LimitClass::Weekly) {
            verdict.scope = scope;
        }
        return Some(verdict);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_resource_exhausted_for_gemini_model() {
        let verdict = classify_agy_error("RESOURCE_EXHAUSTED: You have exhausted your capacity on this model", Some("gemini-4-neon-high"))
            .expect("limit verdict");
        assert_eq!(verdict.class, LimitClass::Session);
        assert_eq!(verdict.scope, "gemini");
    }

    #[test]
    fn classifies_weekly_limit_for_3p_model() {
        let verdict = classify_agy_error("Claude and GPT weekly limit reached", Some("claude-opus-5-5-high")).expect("weekly");
        assert_eq!(verdict.class, LimitClass::Weekly);
        assert_eq!(verdict.scope, "3p");
    }

    #[test]
    fn classifies_auth_error() {
        let verdict = classify_agy_error("Please sign in to continue", None).expect("auth");
        assert_eq!(verdict.class, LimitClass::Auth);
        assert_eq!(verdict.scope, SCOPE_ALL);
    }

    #[test]
    fn ignores_context_length_errors() {
        assert_eq!(classify_agy_error("Prompt is too long: exceeds context window limit", Some("gemini-4-neon-high")), None);
    }
}
