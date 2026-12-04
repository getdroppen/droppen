//! What the extra MCP surfaces redact, and how a bounded piece of upstream
//! text is redacted before it is clipped.
//!
//! The proxy and the checks redact many pieces of one exchange (every SSE
//! line, every tool name), so they read the stored secrets once, at its start,
//! into a [`Redactor`] rather than going back to the database per piece.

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
