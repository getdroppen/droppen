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
mod tests;
