//! What the extra MCP surfaces redact, and how a bounded piece of upstream
//! text is redacted before it is clipped.
//!
//! The proxy and the checks redact many pieces of one exchange (every SSE
//! line, every tool name), so they read the stored secrets once, at its start,
//! into a [`Redactor`] rather than going back to the database per piece.
//!
//! JSON is redacted as JSON ([`Redactor::redact_json`]): each string is
//! decoded, redacted and, if that changed it, written back escaped. However an
//! upstream's encoder chose to escape a credential (`\u002B` for `+`, `\u0026`
//! for `&`, any mix), the decoded string holds it plainly. Only text that is
//! not JSON falls back to matching the escaped forms one by one.

use droppen_base::process_env::{credential_variants, redact_secrets, redact_values};
use droppen_provider::RunHost;

/// The values one exchange takes out, read once when it starts.
///
/// Every stored credential (the accounts' and every extra MCP server's), its
/// bare token when it carries an auth scheme, and the forms a JSON encoder may
/// write it in: an upstream that echoes a credential inside a JSON string
/// escapes it, and an exact match on the plain value would miss that.
pub(crate) struct Redactor {
    /// Every value and form, longest first.
    values: Vec<String>,
}

impl Redactor {
    /// What `host` would redact now.
    pub(crate) fn snapshot(host: &RunHost) -> Self {
        Self::of(host.known_secrets())
    }

    /// A redactor for exactly `secrets` (and their forms).
    pub(crate) fn of(secrets: impl IntoIterator<Item = String>) -> Self {
        let mut values = Vec::new();
        for secret in secrets {
            for form in credential_variants(&secret) {
                values.extend(json_escaped(form));
                values.push(form.to_string());
            }
        }
        values.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        values.dedup();
        Self { values }
    }

    /// `text` without any of the values, then without anything the `sk-…`
    /// pattern finds.
    pub(crate) fn redact(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        redact_secrets(&redact_values(text, self.values.iter().map(String::as_str)))
    }

    /// `text` redacted string by string when it is a JSON document, each
    /// string decoded first; [`Self::redact`] when it is not. Only a string
    /// that held a value is written anew: every other byte stays as it came.
    pub(crate) fn redact_json(&self, text: &str) -> String {
        if serde_json::from_str::<serde::de::IgnoredAny>(text).is_err() {
            return self.redact(text);
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find('"') {
            out.push_str(&rest[..start]);
            let literal = &rest[start..start + string_literal_len(&rest[start..])];
            match serde_json::from_str::<String>(literal) {
                Ok(decoded) => {
                    let redacted = self.redact(&decoded);
                    if redacted == decoded {
                        out.push_str(literal);
                    } else {
                        out.push_str(&serde_json::to_string(&redacted).unwrap_or_else(|_| "\"[redacted]\"".into()));
                    }
                }
                Err(_) => out.push_str(&self.redact(literal)),
            }
            rest = &rest[start + literal.len()..];
        }
        out.push_str(rest);
        out
    }

    /// Complete lines of an event stream: each `data:` line's payload through
    /// [`Self::redact_json`], every other line through [`Self::redact`].
    pub(crate) fn redact_sse(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            let (body, end) = match line.strip_suffix("\r\n").or_else(|| line.strip_suffix('\n')) {
                Some(body) => (body, &line[body.len()..]),
                None => (line, ""),
            };
            match body.strip_prefix("data:") {
                Some(payload) => {
                    let (space, payload) = payload.strip_prefix(' ').map_or(("", payload), |rest| (" ", rest));
                    out.push_str("data:");
                    out.push_str(space);
                    out.push_str(&self.redact_json(payload));
                }
                None => out.push_str(&self.redact(body)),
            }
            out.push_str(end);
        }
        out
    }
}

/// Length in bytes of the JSON string literal `text` starts with (its opening
/// `"` through its closing one), or all of `text` when it never closes.
fn string_literal_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut at = 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return at + 1,
            _ => at += 1,
        }
    }
    bytes.len()
}

/// The forms `value` takes inside a JSON string, other than itself: the
/// standard escapes (`"`, `\`, control characters), `/` written as `\/`, and
/// `\u00xx` for the characters HTML-safe encoders escape and for anything
/// beyond ASCII.
fn json_escaped(value: &str) -> Vec<String> {
    let standard = serde_json::to_string(value).map_or_else(|_| value.to_string(), |quoted| quoted[1..quoted.len() - 1].to_string());
    let slashed = standard.replace('/', "\\/");
    let mut unicode = String::with_capacity(standard.len());
    for c in standard.chars() {
        if matches!(c, '<' | '>' | '&' | '\'' | '=' | '+' | '/') || !c.is_ascii() {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                unicode.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            unicode.push(c);
        }
    }
    let mut forms: Vec<String> = Vec::new();
    for form in [standard, slashed, unicode] {
        if form != value && !forms.contains(&form) {
            forms.push(form);
        }
    }
    forms
}

/// Redact a bounded read of upstream text so that clipping the result cannot
/// leave a piece of a secret behind.
///
/// A read that stopped at its bound (`truncated`) first drops its trailing
/// partial token: whatever was cut there is incomplete and would no longer
/// match. The rest is redacted whole, before the caller clips it, so the read
/// should run past the shown bound by the longest value it may hold.
pub(crate) fn redact_bounded(bytes: &[u8], truncated: bool, redact: impl Fn(&str) -> String) -> String {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    if truncated {
        let keep = text.rfind(char::is_whitespace).unwrap_or(0);
        text.truncate(keep);
    }
    redact(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_escaped_reflections_are_redacted_too() {
        let secret = "example/key+<value>=aaaaaaaa";
        let redactor = Redactor::of([format!("Bearer {secret}")]);
        for echoed in [
            secret.to_string(),
            secret.replace('/', "\\/"),
            "example\\u002fkey\\u002b\\u003cvalue\\u003e\\u003daaaaaaaa".to_string(),
            format!("Bearer {}", secret.replace('/', "\\/")),
        ] {
            let body = format!(r#"{{"error":"bad token {echoed}"}}"#);
            let out = redactor.redact(&body);
            assert!(!out.contains("aaaaaaaa"), "{echoed}: {out}");
        }

        let quoted = "example\"quote\\aaaaaaaa";
        let redactor = Redactor::of([quoted.to_string()]);
        let body = serde_json::json!({ "echo": quoted }).to_string();
        assert_eq!(redactor.redact(&body), r#"{"echo":"[redacted]"}"#);

        let accented = "example-clé-aaaaaaaa";
        let redactor = Redactor::of([accented.to_string()]);
        assert!(!redactor.redact(r#"{"echo":"example-clé-aaaaaaaa"}"#).contains("aaaaaaaa"));
    }

    /// N4: escapes the forms cannot list, as real encoders write them: .NET's
    /// `System.Text.Json` (`\u002B`, upper case, `/` and `=` left alone) and
    /// Go's `encoding/json` (`\u0026` only), in a body and in an SSE line.
    #[test]
    fn json_is_redacted_on_its_decoded_strings_whatever_the_escapes() {
        let dotnet = "example+key/aaaaaaaa=";
        let go = "example&key=bbbbbbbb";
        let redactor = Redactor::of([dotnet.to_string(), go.to_string()]);
        let dotnet_wire = "example\\u002Bkey/aaaaaaaa=";
        let go_wire = "example\\u0026key=bbbbbbbb";

        let body = format!(r#"{{"jsonrpc":"2.0","id":7,"error":{{"message":"bad key {dotnet_wire}","data":{{"{go_wire}":["{go_wire}"]}}}}}}"#);
        let out = redactor.redact_json(&body);
        assert!(!out.contains("aaaaaaaa") && !out.contains("bbbbbbbb"), "{out}");
        let value: serde_json::Value = serde_json::from_str(&out).expect("still JSON");
        assert_eq!(value["error"]["message"], "bad key [redacted]");
        assert_eq!(value["error"]["data"]["[redacted]"][0], "[redacted]");
        assert_eq!(value["id"], 7);

        let sse = format!("event: message\r\ndata: {{\"result\":\"{go_wire}\"}}\r\n\ndata:{{\"x\":\"{dotnet_wire}\"}}\n");
        let out = redactor.redact_sse(&sse);
        assert_eq!(out, "event: message\r\ndata: {\"result\":\"[redacted]\"}\r\n\ndata:{\"x\":\"[redacted]\"}\n");

        // Untouched JSON keeps its bytes; text that is not JSON still gets the forms.
        let clean = "{ \"b\" : 1.50, \"a\":\"caf\\u00e9\" }";
        assert_eq!(redactor.redact_json(clean), clean);
        assert_eq!(redactor.redact_json(&format!("not json {go}")), "not json [redacted]");
    }

    #[test]
    fn a_bounded_read_drops_its_cut_token_before_redacting() {
        let secret = "example-bounded-aaaaaaaa";
        let redactor = Redactor::of([secret.to_string()]);
        let full = format!("{} {secret} tail", "x".repeat(20));
        // Cut 10 bytes into the secret: the piece is dropped, not shown.
        let cut = &full.as_bytes()[..31];
        let out = redact_bounded(cut, true, |t| redactor.redact(t));
        assert_eq!(out, "x".repeat(20));
        // A complete read is redacted whole.
        let out = redact_bounded(full.as_bytes(), false, |t| redactor.redact(t));
        assert_eq!(out, format!("{} [redacted] tail", "x".repeat(20)));
    }
}
