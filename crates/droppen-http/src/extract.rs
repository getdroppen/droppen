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

mod json_body;

use gotcha::axum::body::Bytes;
use gotcha::axum::extract::rejection::{PathRejection, QueryRejection};
use gotcha::axum::extract::{FromRequest, FromRequestParts, Request};
use gotcha::axum::http::request::Parts;
use gotcha::axum::http::{header, HeaderMap, StatusCode};
use gotcha::oas::{Parameter, RequestBody};
use gotcha::{Either, Json, ParameterProvider, Path, Query};
use serde::de::DeserializeOwned;

use super::error::ApiError;

pub use json_body::{deserialize_json, JsonBodyError, ONE_FIELD};

/// A JSON body whose rejection is a `400 {"error": …}` with a sanitized message
/// that never echoes input values, dynamic map keys, or logs the raw error.
pub struct ApiJson<T>(pub T);

impl<T, S> FromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        if !is_json_content_type(request.headers()) {
            return Err(ApiError::bad_request("Expected request with `Content-Type: application/json`"));
        }
        let bytes = Bytes::from_request(request, state).await.map_err(|err| {
            if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::bad_request("request body too large")
            } else {
                ApiError::bad_request("failed to read request body")
            }
        })?;
        deserialize_json(&bytes)
            .map(ApiJson)
            .map_err(|err| ApiError::bad_request(err.into_message()))
    }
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

fn is_json_content_type(headers: &HeaderMap) -> bool {
    let Some(content_type) = headers.get(header::CONTENT_TYPE) else {
        return false;
    };
    let Ok(content_type) = content_type.to_str() else {
        return false;
    };
    let essence = content_type.split(';').next().unwrap_or("").trim();
    let Some((ty, subtype)) = essence.split_once('/') else {
        return false;
    };
    if !ty.eq_ignore_ascii_case("application") {
        return false;
    }
    let subtype = subtype.trim();
    subtype.eq_ignore_ascii_case("json")
        || subtype
            .rsplit_once('+')
            .is_some_and(|(prefix, suffix)| !prefix.is_empty() && suffix.eq_ignore_ascii_case("json"))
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use gotcha::axum::body::{to_bytes, Body};
    use gotcha::axum::extract::DefaultBodyLimit;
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

    #[derive(Debug, Deserialize)]
    #[serde(untagged)]
    enum AnswerValue {
        Text(String),
        Flag(bool),
    }

    #[derive(Debug, PartialEq, Eq, Hash)]
    struct CustomKey(String);

    impl<'de> Deserialize<'de> for CustomKey {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            let value = String::deserialize(deserializer)?;
            if value == "ok" {
                Ok(Self(value))
            } else {
                Err(serde::de::Error::custom(format!("invalid key: {value}")))
            }
        }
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

    /// Refuses everything, in the words of [`ONE_FIELD`] and what it was given.
    #[derive(Debug)]
    struct OneOf;

    impl<'de> Deserialize<'de> for OneOf {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            let value = String::deserialize(deserializer)?;
            Err(serde::de::Error::custom(format!("{ONE_FIELD}{value}")))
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
    struct Flattened {
        #[serde(flatten)]
        extra: HashMap<String, u32>,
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
        answers: HashMap<String, AnswerValue>,
        #[serde(default)]
        mode_values: HashMap<String, Mode>,
        #[serde(default)]
        custom_map: HashMap<CustomKey, u32>,
        #[serde(default)]
        modes: HashMap<Mode, String>,
        #[serde(default)]
        strict: Option<StrictPayload>,
        #[serde(default)]
        flattened: Option<Flattened>,
        #[serde(default)]
        custom: Option<CustomToken>,
        #[serde(default)]
        one: Option<OneOf>,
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
        let body = r#"{"count":3,"flag":"a","kind":"fast","nested":{"port":8080},"items":[{"port":80}],"headers":{"ok":1},"answers":{"q1":"yes","q2":true},"mode_values":{"m1":"fast"},"custom_map":{"ok":7},"modes":{"slow":"v"},"strict":{"count":2},"flattened":{"k":9},"custom":"ok"}"#;
        let request = Request::builder()
            .method("POST")
            .uri("/test")
            .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
            .body(Body::from(body))
            .expect("valid request");
        let ApiJson(payload) = ApiJson::<Payload>::from_request(request, &()).await.expect("valid payload");
        assert_eq!(payload.count, 3);
        assert_eq!(payload.flag, Some('a'));
        assert_eq!(payload.kind, Some(Mode::Fast));
        assert_eq!(payload.nested.map(|n| n.port), Some(8080));
        assert_eq!(payload.items.len(), 1);
        assert_eq!(payload.headers.get("ok"), Some(&1));
        assert!(matches!(payload.answers.get("q1"), Some(AnswerValue::Text(s)) if s == "yes"));
        assert!(matches!(payload.answers.get("q2"), Some(AnswerValue::Flag(true))));
        assert_eq!(payload.mode_values.get("m1"), Some(&Mode::Fast));
        assert_eq!(payload.custom_map.get(&CustomKey("ok".to_string())), Some(&7));
        assert_eq!(payload.modes.get(&Mode::Slow).map(String::as_str), Some("v"));
        assert_eq!(payload.strict.map(|s| s.count), Some(2));
        assert_eq!(payload.flattened.and_then(|f| f.extra.get("k").copied()), Some(9));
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

        // One error of a type's own is passed on, and only as a whole.
        let (_, _, msg) = reject_json::<Payload>(r#"{"count":1,"one":""}"#, true, None).await;
        assert_eq!(msg, "one: exactly one field is allowed");
        let (_, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"one":" {SECRET}"}}"#), true, None).await;
        assert_eq!(msg, "one: invalid value");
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
        assert_eq!(msg, "modes.<key>: unknown variant");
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
    async fn api_json_redacts_all_map_keys_including_identifier_shaped_secrets() {
        let pat_secret = ["ghp", "_", "0123456789abcdef0123456789abcdef0123"].concat();
        let aws_secret = ["AKIA", "TESTKEY000000000"].concat();
        let camel_secret = "skSecretToken123";

        for key in [SECRET, pat_secret.as_str(), aws_secret.as_str(), camel_secret, "safe_key"] {
            let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"headers":{{"{key}":"bad"}}}}"#), true, None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(msg, "headers.<key>: invalid type");
            assert!(!raw.contains(key), "leaked map key {key}: {raw}");
        }

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"answers":{{"{pat_secret}":5}}}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "answers.<key>: invalid value");
        assert!(!raw.contains(&pat_secret), "leaked pat secret: {raw}");

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"mode_values":{{"{pat_secret}":"bogus"}}}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "mode_values.<key>: unknown variant");
        assert!(!raw.contains(&pat_secret), "leaked pat secret: {raw}");

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"custom_map":{{"{camel_secret}":1}}}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "custom_map.<key>: invalid value");
        assert!(!raw.contains(camel_secret), "leaked custom key secret: {raw}");

        let (status, raw, msg) = reject_json::<Payload>(&format!(r#"{{"count":1,"flattened":{{"{pat_secret}":"bad"}}}}"#), true, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(msg, "flattened: invalid type");
        assert!(!raw.contains(&pat_secret), "leaked flattened key secret: {raw}");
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
