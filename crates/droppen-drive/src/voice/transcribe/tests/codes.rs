//! The error table, one provider at a time: each answer a provider
//! documents, and the code it comes back as.

use super::*;
use TranscribeCode::*;

/// What an answer is, its status, its body, and the code it maps to.
type Row = (&'static str, u16, Value, TranscribeCode);

fn maps(kind: VoiceProviderKind, rows: Vec<Row>) {
    for (what, status, body, want) in rows {
        assert_eq!(code_for(kind, &refused(status, body)), want, "{what}");
    }
}

fn openai_error(code: Value, kind: &str) -> Value {
    json!({ "error": { "message": "m", "type": kind, "code": code } })
}

fn openrouter_error(code: u16) -> Value {
    json!({ "error": { "code": code, "message": "m" } })
}

fn gemini_error(code: u16, status: &str, reason: Option<&str>) -> Value {
    let details = reason.map_or_else(Vec::new, |reason| {
        vec![json!({ "@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": reason })]
    });
    json!({ "error": { "code": code, "message": "m", "status": status, "details": details } })
}

fn fish_error(status: u16, code: Option<&str>) -> Value {
    match code {
        Some(code) => json!({ "status": status, "message": "m", "code": code, "request_id": "r-1" }),
        None => json!({ "status": status, "message": "m" }),
    }
}

#[test]
fn openai_answers_map_to_their_codes() {
    let request = "invalid_request_error";
    maps(
        VoiceProviderKind::Openai,
        vec![
            ("bad key", 401, openai_error(json!("invalid_api_key"), request), InvalidKey),
            (
                "credit by code",
                429,
                openai_error(json!("credit_balance_exhausted"), "insufficient_quota"),
                OutOfCredit,
            ),
            ("credit by type", 429, openai_error(Value::Null, "insufficient_quota"), OutOfCredit),
            ("rate", 429, openai_error(json!("rate_limit_exceeded"), "requests"), RateLimited),
            ("slow down", 429, openai_error(json!("slow_down"), "requests"), RateLimited),
            ("bad audio", 400, openai_error(json!("invalid_value"), request), UnsupportedAudio),
            ("short audio", 400, openai_error(json!("audio_too_short"), request), TooShort),
            (
                "region",
                403,
                openai_error(json!("unsupported_country_region_territory"), "request_forbidden"),
                UpstreamRejected,
            ),
            ("no model", 404, openai_error(json!("model_not_found"), request), UpstreamRejected),
            (
                "overloaded",
                503,
                openai_error(json!("server_is_overloaded"), "server_error"),
                UpstreamUnavailable,
            ),
            ("failed", 500, openai_error(Value::Null, "server_error"), UpstreamUnavailable),
        ],
    );
}

/// OpenRouter speaks through the OpenAI adapter.
#[test]
fn openrouter_answers_map_to_their_codes() {
    maps(
        VoiceProviderKind::Openai,
        vec![
            ("bad key", 401, openrouter_error(401), InvalidKey),
            ("credit", 402, openrouter_error(402), OutOfCredit),
            ("large", 413, openrouter_error(413), TooLong),
            ("rate", 429, openrouter_error(429), RateLimited),
            ("bad request", 400, openrouter_error(400), UnsupportedAudio),
            ("bad gateway", 502, openrouter_error(502), UpstreamUnavailable),
            ("timeout", 504, openrouter_error(504), UpstreamUnavailable),
            ("cloudflare", 524, openrouter_error(524), UpstreamUnavailable),
            ("overloaded", 529, openrouter_error(529), UpstreamUnavailable),
        ],
    );
}

#[test]
fn gemini_answers_map_to_their_codes() {
    let argument = "INVALID_ARGUMENT";
    maps(
        VoiceProviderKind::Gemini,
        vec![
            ("bad key", 400, gemini_error(400, argument, Some("API_KEY_INVALID")), InvalidKey),
            ("bad body", 400, gemini_error(400, argument, None), UnsupportedAudio),
            ("other reason", 400, gemini_error(400, argument, Some("BAD_AUDIO")), UnsupportedAudio),
            ("region", 400, gemini_error(400, "FAILED_PRECONDITION", None), UpstreamRejected),
            ("denied", 403, gemini_error(403, "PERMISSION_DENIED", None), InvalidKey),
            ("prepay", 402, gemini_error(402, "RESOURCE_EXHAUSTED", None), OutOfCredit),
            ("rate", 429, gemini_error(429, "RESOURCE_EXHAUSTED", None), RateLimited),
            ("internal", 500, gemini_error(500, "INTERNAL", None), UpstreamUnavailable),
            ("unavailable", 503, gemini_error(503, "UNAVAILABLE", None), UpstreamUnavailable),
            ("deadline", 504, gemini_error(504, "DEADLINE_EXCEEDED", None), UpstreamUnavailable),
            ("no model", 404, gemini_error(404, "NOT_FOUND", None), UpstreamRejected),
        ],
    );
}

#[test]
fn fish_answers_map_to_their_codes() {
    maps(
        VoiceProviderKind::Fish,
        vec![
            ("too long", 400, fish_error(400, Some("audio_too_long")), TooLong),
            ("too short", 400, fish_error(400, Some("audio_too_short")), TooShort),
            ("bad audio", 400, fish_error(400, Some("invalid_audio")), UnsupportedAudio),
            ("bad audio, transcribe-1", 400, fish_error(400, None), UnsupportedAudio),
            ("bad key", 401, fish_error(401, None), InvalidKey),
            ("credit", 402, fish_error(402, None), OutOfCredit),
            ("large", 413, fish_error(413, Some("request_too_large")), TooLong),
            ("media type", 415, fish_error(415, Some("unsupported_media_type")), UpstreamRejected),
            ("busy", 429, fish_error(429, None), RateLimited),
            ("busy, rejected upstream", 429, fish_error(429, Some("upstream_rejected")), RateLimited),
            ("failed", 500, fish_error(500, None), UpstreamUnavailable),
            ("internal error", 500, fish_error(500, Some("internal_error")), UpstreamUnavailable),
            ("timed out", 503, fish_error(503, Some("upstream_timeout")), UpstreamUnavailable),
        ],
    );
}

/// Fish's `400`s that are the request's, not the recording's: nobody is
/// told to record again for a parameter this server sent.
#[test]
fn fish_request_errors_are_not_the_recordings() {
    maps(
        VoiceProviderKind::Fish,
        vec![
            ("unparsable body", 400, fish_error(400, Some("invalid_request")), UpstreamRejected),
            ("bad parameter", 400, fish_error(400, Some("invalid_parameter")), UpstreamRejected),
            ("rejected upstream", 400, fish_error(400, Some("upstream_rejected")), UpstreamRejected),
        ],
    );
}

#[test]
fn a_redirect_or_an_unknown_answer_is_upstream_rejected() {
    maps(VoiceProviderKind::Openai, vec![("a redirect", 307, Value::Null, UpstreamRejected)]);
    maps(VoiceProviderKind::Gemini, vec![("a redirect", 302, Value::Null, UpstreamRejected)]);
    maps(
        VoiceProviderKind::Fish,
        vec![
            ("a redirect", 308, Value::Null, UpstreamRejected),
            ("an unknown 4xx", 418, Value::Null, UpstreamRejected),
        ],
    );
}
