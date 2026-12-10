//! Extractors that answer a malformed request the way the TypeScript server does.
//!
//! axum's own rejections are `text/plain`, and the status depends on how the
//! body failed: `422` for a well-formed JSON document of the wrong shape, `415`
//! for a missing content type, `400` for a path segment that will not parse.
//! `@hono/zod-validator` answers **every** one of those with
//! `c.json(result, 400)` (`@hono/zod-validator/dist/index.js:24`), and the web
//! client reads `.error` off a failed response.
//!
//! So each extractor here wraps its axum counterpart, keeps the same OpenAPI
//! contribution by delegating [`ParameterProvider`], and turns any rejection
//! into an [`ApiError`] — a `400` whose body is `{ "error": … }`.
//!
//! They are drop-in: `Json` → `ApiJson`, `Path` → `ApiPath`, `Query` → `ApiQuery`.

use std::error::Error as StdError;
use std::fmt::Write as _;

use gotcha::axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use gotcha::axum::extract::{FromRequest, FromRequestParts, Request};
use gotcha::axum::http::request::Parts;
use gotcha::axum::http::StatusCode;
use gotcha::oas::{Parameter, RequestBody};
use gotcha::{Either, Json, ParameterProvider, Path, Query};
use serde::de::DeserializeOwned;
use serde_path_to_error::Segment;

use super::error::ApiError;

/// A JSON body whose rejection is a `400 {"error": …}` with a sanitized message
/// that never echoes input values or logs the raw error.
pub struct ApiJson<T>(pub T);

impl<T, S> FromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(request, state).await {
            Ok(Json(value)) => Ok(ApiJson(value)),
            Err(rejected) => Err(ApiError::bad_request(sanitize_json_rejection(rejected.rejection()))),
        }
    }
}

/// Deserialize a JSON byte slice into `T`, returning a fail-closed, sanitized
/// error message suitable for an HTTP `400` response body.
///
/// The error string reports only safe field paths and error categories (or a
/// line/column location for syntax errors), never echoes raw input values or
/// unrecognized field/variant names, and writes nothing to logs.
pub fn deserialize_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut deserializer).map_err(|err| sanitize_path_error(&err))?;
    deserializer.end().map_err(|err| format_syntax_error(&err))?;
    Ok(value)
}

impl<T> ParameterProvider for ApiJson<T>
where
    Json<T>: ParameterProvider,
{
    fn generate(url: String) -> Either<Vec<Parameter>, RequestBody> {
        <Json<T> as ParameterProvider>::generate(url)
    }
}

/// Path segments whose rejection is a `400 {"error": …}`.
pub struct ApiPath<T>(pub T);

impl<T, S> FromRequestParts<S> for ApiPath<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Path::<T>::from_request_parts(parts, state).await {
            Ok(Path(value)) => Ok(ApiPath(value)),
            Err(rejected) => Err(ApiError::bad_request(body_text(rejected.rejection()))),
        }
    }
}

impl<T> ParameterProvider for ApiPath<T>
where
    Path<T>: ParameterProvider,
{
    fn generate(url: String) -> Either<Vec<Parameter>, RequestBody> {
        <Path<T> as ParameterProvider>::generate(url)
    }
}

/// A query string whose rejection is a `400 {"error": …}`.
pub struct ApiQuery<T>(pub T);

impl<T, S> FromRequestParts<S> for ApiQuery<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(ApiQuery(value)),
            Err(rejected) => Err(ApiError::bad_request(body_text(rejected.rejection()))),
        }
    }
}

impl<T> ParameterProvider for ApiQuery<T>
where
    Query<T>: ParameterProvider,
{
    fn generate(url: String) -> Either<Vec<Parameter>, RequestBody> {
        <Query<T> as ParameterProvider>::generate(url)
    }
}

/// What went wrong, in one line, without the status axum would have used.
trait RejectionText {
    fn text(&self) -> String;
}

macro_rules! rejection_text {
    ($($rejection:ty),+) => {$(
        impl RejectionText for $rejection {
            fn text(&self) -> String {
                self.body_text()
            }
        }
    )+};
}
rejection_text!(PathRejection, QueryRejection);

fn body_text(rejection: &impl RejectionText) -> String {
    // axum's text is multi-line for some rejections; the API's `error` is one.
    rejection.text().replace('\n', " ")
}

fn sanitize_json_rejection(rejection: &JsonRejection) -> String {
    match rejection {
        JsonRejection::JsonDataError(err) => {
            let Some(inner) = err.source().and_then(StdError::source) else {
                return "invalid JSON body".to_string();
            };
            if let Some(path_err) = inner.downcast_ref::<serde_path_to_error::Error<serde_json::Error>>() {
                sanitize_path_error(path_err)
            } else if let Some(json_err) = inner.downcast_ref::<serde_json::Error>() {
                sanitize_json_error(json_err)
            } else {
                "invalid JSON body".to_string()
            }
        }
        JsonRejection::JsonSyntaxError(err) => {
            let Some(inner) = err.source().and_then(StdError::source) else {
                return "invalid JSON syntax".to_string();
            };
            if let Some(path_err) = inner.downcast_ref::<serde_path_to_error::Error<serde_json::Error>>() {
                format_syntax_error(path_err.inner())
            } else if let Some(json_err) = inner.downcast_ref::<serde_json::Error>() {
                format_syntax_error(json_err)
            } else {
                "invalid JSON syntax".to_string()
            }
        }
        JsonRejection::MissingJsonContentType(_) => "Expected request with `Content-Type: application/json`".to_string(),
        JsonRejection::BytesRejection(err) => {
            if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
                "request body too large".to_string()
            } else {
                "failed to read request body".to_string()
            }
        }
        _ => "invalid JSON body".to_string(),
    }
}

fn sanitize_path_error(err: &serde_path_to_error::Error<serde_json::Error>) -> String {
    match err.inner().classify() {
        serde_json::error::Category::Data => sanitize_data_error(Some(err.path()), err.inner()),
        serde_json::error::Category::Syntax | serde_json::error::Category::Eof | serde_json::error::Category::Io => format_syntax_error(err.inner()),
    }
}

fn sanitize_json_error(err: &serde_json::Error) -> String {
    match err.classify() {
        serde_json::error::Category::Data => sanitize_data_error(None, err),
        serde_json::error::Category::Syntax | serde_json::error::Category::Eof | serde_json::error::Category::Io => format_syntax_error(err),
    }
}

fn format_syntax_error(err: &serde_json::Error) -> String {
    if err.line() > 0 {
        format!("invalid JSON syntax (at line {} column {})", err.line(), err.column())
    } else {
        "invalid JSON syntax".to_string()
    }
}

enum DataErrorKind<'a> {
    Simple(&'static str),
    MissingField(Option<&'a str>),
    DuplicateField(Option<&'a str>),
    UnknownField,
    UnknownVariant(Option<&'a str>),
}

impl DataErrorKind<'_> {
    fn label(&self) -> &'static str {
        match self {
            Self::Simple(label) => label,
            Self::MissingField(_) => "missing field",
            Self::DuplicateField(_) => "duplicate field",
            Self::UnknownField => "unknown field",
            Self::UnknownVariant(_) => "unknown variant",
        }
    }
}

fn sanitize_data_error(path: Option<&serde_path_to_error::Path>, err: &serde_json::Error) -> String {
    let raw = err.to_string();
    let core = strip_line_col_suffix(&raw);
    let kind = classify_data_error(core);
    match format_safe_path(path, &kind) {
        Some(safe_path) => format!("{safe_path}: {}", kind.label()),
        None => format!("invalid JSON body: {}", kind.label()),
    }
}

fn strip_line_col_suffix(message: &str) -> &str {
    let Some((prefix, rest)) = message.rsplit_once(" at line ") else {
        return message;
    };
    let Some((line, col)) = rest.split_once(" column ") else {
        return message;
    };
    if !line.is_empty() && !col.is_empty() && line.bytes().all(|b| b.is_ascii_digit()) && col.bytes().all(|b| b.is_ascii_digit()) {
        prefix
    } else {
        message
    }
}

fn classify_data_error(core: &str) -> DataErrorKind<'_> {
    if core.starts_with("invalid type:") {
        DataErrorKind::Simple("invalid type")
    } else if core.starts_with("invalid value:") {
        DataErrorKind::Simple("invalid value")
    } else if core.starts_with("invalid length ") {
        DataErrorKind::Simple("invalid length")
    } else if core.starts_with("unknown variant ") {
        DataErrorKind::UnknownVariant(extract_unknown_variant(core))
    } else if core.starts_with("unknown field ") {
        DataErrorKind::UnknownField
    } else if core.starts_with("missing field `") {
        DataErrorKind::MissingField(extract_static_field(core, "missing field `"))
    } else if core.starts_with("duplicate field `") {
        DataErrorKind::DuplicateField(extract_static_field(core, "duplicate field `"))
    } else if core.starts_with("number out of range") {
        DataErrorKind::Simple("number out of range")
    } else {
        DataErrorKind::Simple("invalid value")
    }
}

fn extract_static_field<'a>(core: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = core.strip_prefix(prefix)?;
    let name = rest.strip_suffix('`')?;
    is_safe_identifier(name).then_some(name)
}

fn extract_unknown_variant(core: &str) -> Option<&str> {
    let rest = core.strip_prefix("unknown variant `")?;
    if let Some(name) = rest.strip_suffix("`, there are no variants") {
        return Some(name);
    }
    let idx = rest.rfind("`, expected ")?;
    Some(&rest[..idx])
}

fn is_safe_identifier(segment: &str) -> bool {
    let Some((&first, rest)) = segment.as_bytes().split_first() else {
        return false;
    };
    rest.len() < 48 && (first.is_ascii_alphabetic() || first == b'_') && rest.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

fn format_safe_path(path: Option<&serde_path_to_error::Path>, kind: &DataErrorKind<'_>) -> Option<String> {
    let mut segments: Vec<&Segment> = path.into_iter().flat_map(serde_path_to_error::Path::iter).collect();

    if matches!(kind, DataErrorKind::UnknownField) && matches!(segments.last(), Some(Segment::Map { .. })) {
        segments.pop();
    }

    let redact_last_map = match (kind, segments.last()) {
        (DataErrorKind::UnknownVariant(Some(variant)), Some(Segment::Map { key })) => key == variant,
        _ => false,
    };

    let mut out = String::new();
    let last_index = segments.len().saturating_sub(1);
    for (idx, segment) in segments.iter().enumerate() {
        match segment {
            Segment::Seq { index } => {
                let _ = write!(out, "[{index}]");
            }
            Segment::Map { key } | Segment::Enum { variant: key } => {
                if !out.is_empty() {
                    out.push('.');
                }
                if (redact_last_map && idx == last_index) || !is_safe_identifier(key) {
                    out.push_str("<key>");
                } else {
                    out.push_str(key);
                }
            }
            Segment::Unknown => {}
        }
    }

    if let DataErrorKind::MissingField(Some(field)) | DataErrorKind::DuplicateField(Some(field)) = kind {
        let already_tail = matches!(segments.last(), Some(Segment::Map { key }) if key == field);
        if !already_tail {
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(field);
        }
    }

    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use gotcha::axum::body::{to_bytes, Body};
    use gotcha::axum::extract::DefaultBodyLimit;
    use gotcha::axum::http::{header, StatusCode};
    use gotcha::axum::response::IntoResponse;
    use serde::Deserialize;

    use super::*;

    const SECRET: &str = "sk-secret-sentinel-998877";
    const ALPHA_SECRET: &str = "ghp_secret_sentinel_998877";

    #[derive(Debug, PartialEq, Eq, Hash, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Mode {
        Fast,
        Slow,
    }

    #[derive(Debug)]
    struct CustomToken(String);

    impl<'de> Deserialize<'de> for CustomToken {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            let value = String::deserialize(deserializer)?;
            if value == "ok" {
                Ok(Self(value))
            } else {
                Err(serde::de::Error::custom(format!("rejected secret value: {value}")))
            }
        }
    }

    #[derive(Debug, Deserialize)]
    struct Nested {
        port: u16,
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StrictPayload {
        count: u32,
    }

    #[derive(Debug, Deserialize)]
    struct Payload {
        count: u32,
        #[serde(default)]
        flag: Option<char>,
        #[serde(default)]
        kind: Option<Mode>,
        #[serde(default)]
        nested: Option<Nested>,
        #[serde(default)]
        items: Vec<Nested>,
        #[serde(default)]
        headers: HashMap<String, u32>,
        #[serde(default)]
        modes: HashMap<Mode, String>,
        #[serde(default)]
        strict: Option<StrictPayload>,
        #[serde(default)]
        custom: Option<CustomToken>,
    }

    async fn reject_json<T: DeserializeOwned + std::fmt::Debug>(
        body: &str,
        with_content_type: bool,
        limit: Option<usize>,
    ) -> (StatusCode, String, String) {
        let mut builder = Request::builder().method("POST").uri("/test");
        if with_content_type {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        let mut request = builder.body(Body::from(body.to_owned())).expect("valid request");
        if let Some(max) = limit {
            DefaultBodyLimit::max(max).apply(&mut request);
        }
        let err = match ApiJson::<T>::from_request(request, &()).await {
            Ok(ApiJson(value)) => panic!("expected ApiJson rejection for body {body}, got {value:?}"),
            Err(err) => err,
        };
        let response = err.into_response();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("response body bytes");
        let raw = String::from_utf8(bytes.to_vec()).expect("utf8 response body");
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("json error response");
        let message = parsed["error"].as_str().expect("error string").to_owned();
        (status, raw, message)
    }

    #[tokio::test]
    async fn api_json_accepts_valid_payload() {
        let body = r#"{"count":3,"flag":"a","kind":"fast","nested":{"port":8080},"items":[{"port":80}],"headers":{"ok":1},"modes":{"slow":"v"},"strict":{"count":2},"custom":"ok"}"#;
        let request = Request::builder()
            .method("POST")
            .uri("/test")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .expect("valid request");
        let ApiJson(payload) = ApiJson::<Payload>::from_request(request, &()).await.expect("valid payload");
        assert_eq!(payload.count, 3);
        assert_eq!(payload.flag, Some('a'));
        assert_eq!(payload.kind, Some(Mode::Fast));
        assert_eq!(payload.nested.map(|n| n.port), Some(8080));
        assert_eq!(payload.items.len(), 1);
        assert_eq!(payload.headers.get("ok"), Some(&1));
        assert_eq!(payload.modes.get(&Mode::Slow).map(String::as_str), Some("v"));
        assert_eq!(payload.strict.map(|s| s.count), Some(2));
        assert_eq!(payload.custom.map(|c| c.0).as_deref(), Some("ok"));
    }

    #[tokio::test]
    async fn api_json_redacts_invalid_type_and_preserves_safe_paths() {
        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":"{SECRET}"}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "count: invalid type");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"nested":{{"port":"{SECRET}"}}}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "nested.port: invalid type");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"items":[{{"port":80}},{{"port":"{SECRET}"}}]}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "items[1].port: invalid type");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");
    }

    #[tokio::test]
    async fn api_json_redacts_invalid_value_and_custom_deserialize_errors() {
        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"flag":"{SECRET}"}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "flag: invalid value");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"custom":"{SECRET}"}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "custom: invalid value");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");
    }

    #[tokio::test]
    async fn api_json_redacts_unknown_variant_and_unknown_field_names() {
        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"kind":"{SECRET}"}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "kind: unknown variant");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"modes":{{"{ALPHA_SECRET}":"x"}}}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "modes: unknown variant");
        assert!(!raw.contains(ALPHA_SECRET), "leaked alpha secret: {raw}");

        let (status, raw, msg) = reject_json::<StrictPayload>(&format!(r#"{{"{SECRET}":1}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "invalid JSON body: unknown field");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");

        let (status, raw, msg) = reject_json::<StrictPayload>(&format!(r#"{{"{ALPHA_SECRET}":1}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "invalid JSON body: unknown field");
        assert!(!raw.contains(ALPHA_SECRET), "leaked alpha secret: {raw}");

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"strict":{{"{ALPHA_SECRET}":1}}}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "strict: unknown field");
        assert!(!raw.contains(ALPHA_SECRET), "leaked alpha secret: {raw}");
    }

    #[tokio::test]
    async fn api_json_redacts_unsafe_map_keys_and_keeps_safe_identifiers() {
        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"headers":{{"{SECRET}":"bad"}}}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "headers.<key>: invalid type");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");

        let long_key = "a".repeat(49);
        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"headers":{{"{long_key}":"bad"}}}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "headers.<key>: invalid type");
        assert!(!raw.contains(&long_key), "leaked long key: {raw}");

        let (status, _, msg) = reject_json::<Payload>(r#"{"count":1,"headers":{"safe_key":"bad"}}"#, true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "headers.safe_key: invalid type");
    }

    #[tokio::test]
    async fn api_json_preserves_missing_and_duplicate_schema_field_names() {
        let (status, _, msg) = reject_json::<Payload>(r#"{}"#, true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "count: missing field");

        let (status, _, msg) = reject_json::<Payload>(r#"{"count":1,"nested":{}}"#, true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "nested.port: missing field");

        let (status, _, msg) = reject_json::<Payload>(r#"{"count":1,"count":2}"#, true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "count: duplicate field");
    }

    #[tokio::test]
    async fn api_json_sanitizes_syntax_content_type_and_body_limit_rejections() {
        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"secret":"{SECRET}""#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(msg.starts_with("invalid JSON syntax (at line "), "unexpected syntax message: {msg}");
        assert!(msg.contains(" column "), "unexpected syntax message: {msg}");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1}} {SECRET}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(msg.starts_with("invalid JSON syntax (at line "), "unexpected trailing message: {msg}");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":"{SECRET}"}}"#), false, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "Expected request with `Content-Type: application/json`");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":"{SECRET}"}}"#), true, Some(8)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "request body too large");
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");
    }
}
