//! Antigravity (`agy`) rate-limit, quota-exhaustion, and authentication error
//! classification for [`droppen_accounts::rest::LimitLog`] and rotation.

use droppen_accounts::limits::{self, Verdict, SCOPE_ALL};
use droppen_accounts::rest;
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
    // The CLI's own banner names no window, only when it lifts: one further
    // out than the five-hour window can be is a weekly one.
    if quota_words(&lower) {
        let until_ms = limits::read_text(trimmed, None).and_then(|v| v.until_ms);
        let weekly = until_ms.is_some_and(|until| until.saturating_sub(rest::now_ms()) > FIVE_HOURS_MS + FIVE_HOURS_SLACK_MS);
        return Some(Verdict {
            class: if weekly { LimitClass::Weekly } else { LimitClass::Session },
            scope,
            until_ms,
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

/// The longest a five-hour window can be from its reset.
const FIVE_HOURS_MS: i64 = 5 * 60 * 60 * 1000;

/// How far past [`FIVE_HOURS_MS`] a reset may still be the five-hour
/// window's: the CLI counts from when it printed, this clock from now.
const FIVE_HOURS_SLACK_MS: i64 = 5 * 60 * 1000;

/// Whether `lower` says a quota ran out the way Antigravity does:
/// `Individual quota reached`, `third-party quota reached`, `You've reached
/// your <model> quota limit`, `You have reached your quota`, `Model quota
/// exhausted`.
fn quota_words(lower: &str) -> bool {
    lower.contains("quota reached")
        || lower.contains("quota exhausted")
        || ["you've reached your", "you’ve reached your", "you have reached your"]
            .iter()
            .filter_map(|lead| lower.find(lead).map(|at| &lower[at + lead.len()..]))
            .any(|rest| rest.split(['.', '\n']).next().is_some_and(|sentence| sentence.contains("quota")))
}

/// The most characters a reply can have and still be Antigravity's quota
/// banner rather than an answer, as for claude's ([`limits::is_definitive`]).
pub const BANNER_MAX_CHARS: usize = 300;

/// Antigravity's quota banner, read off the text a turn ended on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Banner {
    /// The limit it says was hit.
    pub verdict: Verdict,
    /// It carries what only the CLI puts there: its warning sign, or when the
    /// quota comes back. Without either, only the account's own reading can
    /// say the quota is spent.
    pub marked: bool,
}

/// Whether `text`, all a turn said after its last tool call (or after the
/// model's last reply, when the quota ran out between two), is Antigravity's
/// own quota banner: the way agy 1.5 reports a spent quota, as the turn's
/// answer, ending it `end_turn` like any other.
///
/// ```text
/// ⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 115h46m36s.
/// ```
///
/// A turn's text is the model's own answer, and an answer may well quote the
/// banner. So the whole of it must be one short line ([`BANNER_MAX_CHARS`])
/// of the banner's sentences and no others: which quota ran out
/// ([`banner_lead`]), then only how to get more and when it comes back
/// ([`banner_follows`]). An answer that says the banner and goes on to
/// explain it, on that line or the next, has said more than the banner. It
/// must also classify as a quota limit; [`Banner::marked`] then says whether
/// it carries the CLI's marks.
pub fn quota_banner(text: &str, current_model: Option<&str>) -> Option<Banner> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains(['\n', '\r']) || trimmed.chars().count() > BANNER_MAX_CHARS {
        return None;
    }
    let warned = trimmed.starts_with('⚠');
    let body = trimmed
        .trim_start_matches(['⚠', '\u{fe0f}'])
        .trim_start()
        .to_lowercase()
        .replace('’', "'");
    let sentences = sentences(&body);
    if !sentences.first().is_some_and(|lead| banner_lead(lead)) || !sentences[1..].iter().all(|said| banner_follows(said)) {
        return None;
    }
    let verdict = classify_agy_error(trimmed, current_model).filter(|verdict| matches!(verdict.class, LimitClass::Session | LimitClass::Weekly))?;
    Some(Banner {
        marked: warned || verdict.until_ms.is_some(),
        verdict,
    })
}

/// The sentences of `text`, each without its stop. A stop ends one where the
/// text ends or goes on with a space or another script: not inside `1.5s` or
/// a URL.
fn sentences(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let ends = match c {
            '。' | '！' | '？' => true,
            '.' | '!' | '?' => chars.peek().is_none_or(|&(_, next)| next.is_whitespace() || !next.is_ascii()),
            _ => false,
        };
        if ends {
            found.push(text[start..at].trim());
            start = at + c.len_utf8();
        }
    }
    let rest = text[start..].trim();
    if !rest.is_empty() {
        found.push(rest);
    }
    found
}

/// Whether `sentence`, lower-cased, is the one Antigravity's quota banner
/// opens with, all of it: which quota ran out, named in at most three words
/// (`Individual quota reached`, `Weekly quota reached`, `Model quota
/// exhausted`, `You've reached your Gemini quota limit`, `You have reached
/// your quota`), or the model's capacity (`You have exhausted your capacity
/// on this model`).
fn banner_lead(sentence: &str) -> bool {
    let words: Vec<&str> = sentence.split_whitespace().collect();
    let said = match words.as_slice() {
        ["you've", said @ ..] | ["you", "have", said @ ..] => said,
        [named @ .., "quota", "reached" | "exhausted"] => return named.len() <= 3,
        _ => return false,
    };
    match said {
        ["reached", "your", named @ .., "quota"] | ["reached", "your", named @ .., "quota", "limit"] => named.len() <= 3,
        ["exhausted", "your", "capacity"] | ["exhausted", "your", "capacity", "on", "this", "model"] => true,
        _ => false,
    }
}

/// Whether `sentence`, lower-cased, is one the banner goes on with: how to
/// get more quota, or when it comes back. As short as the CLI's are; one
/// that goes on to explain is the model's.
fn banner_follows(sentence: &str) -> bool {
    let words: Vec<&str> = sentence.split_whitespace().collect();
    let words = match words.as_slice() {
        ["please", rest @ ..] => rest,
        all => all,
    };
    match words {
        ["upgrade", rest @ ..] => rest.len() <= 8,
        ["try", "again", rest @ ..] => rest.len() <= 3,
        ["resets" | "reset", "in" | "at" | "on", rest @ ..] => (1..=4).contains(&rest.len()),
        ["switch", "to", rest @ ..] => rest.len() <= 4,
        _ => false,
    }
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

#[cfg(test)]
mod banner_tests;
