//! MCP server URLs: validation, log-safe and masked forms, and query values as secrets.

use std::collections::{HashMap, HashSet};

use super::MAX_URL;

/// Minimum length of a URL query parameter value included in exact-value redaction.
const MIN_QUERY_SECRET_LEN: usize = 8;

/// Validate an HTTP MCP endpoint URL (`http://` or `https://`, with host,
/// without embedded credentials or control characters).
///
/// Note: private/loopback hosts are permitted so self-hosted and local MCP
/// servers work (only primary credentials / `Posture` may configure or check
/// them). Plain `http://` to a non-loopback host transmits `Authorization`
/// headers in cleartext; a warning about that is planned for the settings UI.
pub fn validate_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    if url.is_empty() {
        return Err("an HTTP MCP server requires a URL".into());
    }
    if url.len() > MAX_URL {
        return Err(format!("the MCP server URL must be at most {MAX_URL} bytes"));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("the MCP server URL must not contain whitespace or control characters".into());
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| "the MCP server URL is not a valid http:// or https:// URL".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("the MCP server URL must use http:// or https://".into());
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("the MCP server URL must include a host".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("put credentials in headers rather than embedding them in the URL".into());
    }
    Ok(url.to_string())
}

/// `scheme://host[:port]/path` of `parsed`, without userinfo, query or fragment.
fn url_base(parsed: &reqwest::Url) -> Option<String> {
    let host = parsed.host_str()?;
    Some(match parsed.port() {
        Some(port) => format!("{}://{}:{}{}", parsed.scheme(), host, port, parsed.path()),
        None => format!("{}://{}{}", parsed.scheme(), host, parsed.path()),
    })
}

/// Return `scheme://host[:port]/path` for safe logging and auditing, stripping
/// any userinfo, query string, and fragment.
pub fn sanitize_url_for_log(raw: &str) -> String {
    reqwest::Url::parse(raw.trim())
        .ok()
        .and_then(|parsed| url_base(&parsed))
        .unwrap_or_default()
}

/// Return `scheme://host[:port]/path` with query parameter names preserved and
/// every query value masked as `[redacted]` (bare query tokens without `=` are
/// masked completely; fragments and userinfo are stripped). Used for API
/// responses (`McpServer::info`) so URL query credentials are never echoed.
/// A credential in the URL *path* is not recognized; it belongs in a header.
pub fn mask_url_query(raw: &str) -> String {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return String::new();
    };
    let Some(base) = url_base(&parsed) else {
        return String::new();
    };
    let Some(raw_query) = parsed.query() else {
        return base;
    };
    let masked: Vec<String> = raw_query
        .split('&')
        .filter(|seg| !seg.is_empty())
        .map(|seg| match seg.split_once('=') {
            Some((key, _)) if !key.is_empty() => format!("{key}={MASKED_QUERY_VALUE}"),
            _ => MASKED_QUERY_VALUE.to_string(),
        })
        .collect();
    if masked.is_empty() {
        base
    } else {
        format!("{base}?{}", masked.join("&"))
    }
}

/// What [`mask_url_query`] shows in place of a query value.
const MASKED_QUERY_VALUE: &str = "[redacted]";

fn is_masked_query_value(value: &str) -> bool {
    value == MASKED_QUERY_VALUE || value.eq_ignore_ascii_case("%5Bredacted%5D")
}

/// `raw` with each query value [`mask_url_query`] masked put back from
/// `stored`, so a client that saves the URL it was shown keeps the
/// credential rather than replacing it with the mask. A masked `name=` takes
/// the saved value of the same occurrence of `name` (counting every `name=`,
/// masked or not); a masked bare token, the saved bare token in the same
/// position among the bare ones. A mask with no saved value to stand for is
/// refused: the client cannot have seen one.
pub(super) fn unmask_url_query(raw: &str, stored: &str) -> Result<String, String> {
    let raw = raw.trim();
    let (main, fragment) = match raw.split_once('#') {
        Some((main, fragment)) => (main, Some(fragment)),
        None => (raw, None),
    };
    let Some((before, query)) = main.split_once('?') else {
        return Ok(raw.to_string());
    };
    let masked_name = |segment: &str| match segment.split_once('=') {
        Some((name, value)) if !name.is_empty() && is_masked_query_value(value) => Some(name.to_string()),
        _ => None,
    };
    let masked_bare = |segment: &str| is_masked_query_value(segment);
    if !query.split('&').any(|segment| masked_name(segment).is_some() || masked_bare(segment)) {
        return Ok(raw.to_string());
    }

    // The saved values, split the way `mask_url_query` split them.
    let mut saved_named: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut saved_bare: Vec<&str> = Vec::new();
    let parsed = reqwest::Url::parse(stored.trim()).ok();
    let saved_query = parsed.as_ref().and_then(reqwest::Url::query).unwrap_or_default();
    for segment in saved_query.split('&').filter(|segment| !segment.is_empty()) {
        match segment.split_once('=') {
            Some((name, value)) if !name.is_empty() => saved_named.entry(name).or_default().push(value),
            _ => saved_bare.push(segment),
        }
    }
    let missing = || "the URL has a masked query value ([redacted]) with no saved value to keep; enter the value itself".to_string();
    // Occurrences are counted over every segment, masked or typed in, so the
    // second `name=` takes the second saved value whatever the first holds.
    let mut named_seen: HashMap<&str, usize> = HashMap::new();
    let mut bare_seen = 0;
    let mut segments = Vec::new();
    for segment in query.split('&') {
        if segment.is_empty() {
            segments.push(segment.to_string());
            continue;
        }
        match segment.split_once('=') {
            Some((name, _)) if !name.is_empty() => {
                let seen = named_seen.entry(name).or_default();
                let at = *seen;
                *seen += 1;
                if masked_name(segment).is_some() {
                    let value = saved_named.get(name).and_then(|values| values.get(at)).ok_or_else(missing)?;
                    segments.push(format!("{name}={value}"));
                    continue;
                }
            }
            _ => {
                let at = bare_seen;
                bare_seen += 1;
                if masked_bare(segment) {
                    segments.push(saved_bare.get(at).ok_or_else(missing)?.to_string());
                    continue;
                }
            }
        }
        segments.push(segment.to_string());
    }
    let mut url = format!("{before}?{}", segments.join("&"));
    if let Some(fragment) = fragment {
        url.push('#');
        url.push_str(fragment);
    }
    Ok(url)
}

/// Extract URL query parameter values of at least [`MIN_QUERY_SECRET_LEN`]
/// bytes in **both** their raw percent-encoded form and percent-decoded form so
/// exact-value redaction catches encoded URLs (e.g. in logs or error snippets)
/// as well as decoded echoes.
pub fn url_query_secrets(raw: &str) -> Vec<String> {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    if let Some(raw_query) = parsed.query() {
        for seg in raw_query.split('&').filter(|s| !s.is_empty()) {
            let candidate = match seg.split_once('=') {
                Some((_, val)) => val,
                None => seg,
            };
            if candidate.len() >= MIN_QUERY_SECRET_LEN && seen.insert(candidate.to_string()) {
                out.push(candidate.to_string());
            }
        }
    }
    for (_, value) in parsed.query_pairs() {
        if value.len() >= MIN_QUERY_SECRET_LEN && seen.insert(value.as_ref().to_string()) {
            out.push(value.into_owned());
        }
    }
    out
}
