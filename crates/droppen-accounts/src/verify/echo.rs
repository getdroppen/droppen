//! Whether a CLI's own words can be shown.
//!
//! What a CLI says about a failure is often a gateway's answer or an error about
//! an address, and may repeat a value the CLI was started with. Such a value is
//! taken out where it stands as it was typed. It can come back in more shapes
//! than anyone can list, though, above all the parts of an address. So the words
//! are shown only when it is certain that none is left in them, and otherwise not
//! at all.

use droppen_base::process_env::{credential_variants, redact_values_and_secrets, MIN_REDACTABLE_SECRET};
use percent_encoding::percent_decode_str;

/// How often the escapes in a text are undone in search of a value: an answer
/// quoted inside another's is escaped twice, and two more are to spare.
const LAYERS: usize = 4;

/// `words` without any of `values`, nor anything else that is recognizably a
/// key; `None` when a value may still be in them.
///
/// `printed` is all the CLI printed, which `words` are a part of: a value broken
/// over two lines is only recognized where both of them are.
pub(super) fn quotable(words: &str, printed: [&str; 2], values: &[&str]) -> Option<String> {
    if values.iter().any(|value| has_secret_parts(value)) {
        return None;
    }
    let tokens = values.iter().filter_map(|value| header_token(value));
    let values: Vec<&str> = values.iter().copied().chain(tokens).flat_map(credential_variants).collect();
    let redact = |text: &str| redact_values_and_secrets(text, values.iter().copied());
    let sought: Vec<String> = values
        .iter()
        .filter(|value| value.len() >= MIN_REDACTABLE_SECRET)
        .map(|value| folded(value))
        .collect();
    let holds_a_value = |text: &str| {
        let text = folded(text);
        sought.iter().any(|value| text.contains(value))
    };
    let shown = redact(words);
    let is_certain = [shown.clone(), redact(printed[0]), redact(printed[1])]
        .into_iter()
        .all(|text| is_free_of(text, holds_a_value));
    is_certain.then_some(shown)
}

/// Whether `value` may be an address with a secret in a part of it: a query, a
/// fragment, or somebody signing in. An `@` alone is none of these, since a
/// model's name can have one: `claude-opus-4-1@20250805`.
pub(super) fn has_secret_parts(value: &str) -> bool {
    value.contains(['?', '#']) || (value.contains('@') && value.contains([':', '/']))
}

/// The token of a value that is a whole HTTP header, `Name: token`, as
/// `ANTHROPIC_CUSTOM_HEADERS` holds one. A scheme before it (`Bearer`) is left
/// to [`credential_variants`].
fn header_token(value: &str) -> Option<&str> {
    let (name, token) = value.split_once(':')?;
    let is_name = !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    (is_name && !token.starts_with("//")).then(|| token.trim())
}

/// `text` without what can change when it is quoted: upper and lower case, and
/// white space, which a URL may write as `+`.
fn folded(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && *c != '+')
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether `holds_a_value` is false for `text` and for everything it reads as
/// with its escapes undone. False too for a text that has escapes left after
/// [`LAYERS`] of them, because nobody knows what is below.
///
/// JSON's escapes and a URL's are undone apart from each other, in either order:
/// a value may itself hold what looks like the other kind.
fn is_free_of(text: String, mut holds_a_value: impl FnMut(&str) -> bool) -> bool {
    let mut readings = vec![text];
    for _ in 0..=LAYERS {
        if readings.iter().any(|text| holds_a_value(text)) {
            return false;
        }
        let mut below: Vec<String> = Vec::new();
        for text in &readings {
            let url = percent_decode_str(text).decode_utf8_lossy().into_owned();
            for plain in [json_unescaped(text), url] {
                if plain != *text && !below.contains(&plain) {
                    below.push(plain);
                }
            }
        }
        if below.is_empty() {
            return true;
        }
        readings = below;
    }
    false
}

/// `text` with one layer of JSON's string escapes undone. What only looks like
/// an escape stays.
fn json_unescaped(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        plain.push_str(&rest[..at]);
        // The longest an escape gets is a surrogate pair, `\ud83d\ude00`.
        let escape = [2, 6, 12]
            .into_iter()
            .filter_map(|len| rest.get(at..at + len))
            .find_map(|escape| Some((escape, serde_json::from_str::<String>(&format!("\"{escape}\"")).ok()?)));
        let taken = match &escape {
            Some((escape, character)) => {
                plain.push_str(character);
                escape.len()
            }
            None => {
                plain.push('\\');
                1
            }
        };
        rest = &rest[at + taken..];
    }
    plain.push_str(rest);
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is shown of `text`, all that a CLI started with `value` printed.
    fn shown(value: &str, text: &str) -> Option<String> {
        quotable(text, ["", text], &[value])
    }

    #[test]
    fn only_an_address_with_secret_parts_rules_out_a_quote() {
        for value in [
            "https://user:1234/pass@gw.example.com/",
            "http://me@proxy.example.com",
            "me:pass@proxy.example.com:3128",
            "https://gw.example.com/v1?k=1234",
            "https://gw.example.com/v1#k",
        ] {
            assert!(has_secret_parts(value), "{value}");
            assert_eq!(shown(value, "Connection refused"), None, "{value}");
        }
        for value in ["https://gw.example.com:8443/v1", "claude-opus-4-1@20250805", "gateway-issued-0001"] {
            assert!(!has_secret_parts(value), "{value}");
        }
    }

    /// A gateway repeats the token it was sent, not the header around it.
    #[test]
    fn a_token_is_taken_out_without_the_header_around_it() {
        for value in [
            "Bearer gateway-issued-0001",
            "Authorization: Bearer gateway-issued-0001",
            "X-Api-Key: gateway-issued-0001",
        ] {
            let text = shown(value, "key gateway-issued-0001 revoked");
            assert_eq!(text.as_deref(), Some("key [redacted] revoked"), "{value}");
            assert_eq!(shown(value, "key GATEWAY-ISSUED-0001 revoked"), None, "{value}");
        }
    }

    /// A key that is there in another shape than it was typed in, whichever way
    /// it was escaped, and in an answer quoted inside another one.
    #[test]
    fn words_that_still_hold_a_value_are_not_shown() {
        let key = r#"ab+/cd"ef\gh%2F=é"#;
        for text in [
            r#"{"error":"bad key ab+/cd\"ef\\gh%2F=é"}"#,
            r#"{"error":"bad key ab\u002B\/cd\u0022ef\\gh%2f=\u00E9"}"#,
            r#"{"raw":"{\"error\":\"bad key ab+\\/cd\\\"ef\\\\gh%2F=\\u00e9\"}"}"#,
            "/v1/ab%2B%2Fcd%22ef%5Cgh%252F%3D%C3%A9/messages",
            "/v1/ab+%2Fcd%22ef%5Cgh%252F%3D%C3%A9/messages",
            r#"AB+/CD"EF\GH%2F=É"#,
            "ab+/cd\"ef\\\n  gh%2F=é",
        ] {
            assert_eq!(shown(key, text), None, "{text}");
        }
        let half = quotable("bad key gateway-", ["", "bad key gateway-\nissued-0001"], &["gateway-issued-0001"]);
        assert_eq!(half, None, "the line that is quoted holds the first half");
    }

    /// Undoing escapes is for finding a value. Words without one come back as
    /// they were, whatever they look like.
    #[test]
    fn words_without_a_value_are_shown_as_they_are() {
        for text in [
            r#"400 {"error":"no such model \"opus\"\n"}"#,
            r"cannot open C:\new\table\users",
            r"a lone \ud83d and a tail \",
            "Can't reach gw.example.com/a%20b, 100% of the time",
            "",
        ] {
            assert_eq!(shown("gateway-issued-0001", text).as_deref(), Some(text));
        }
    }

    /// Every layer is read once and the search ends at the last, however deep
    /// the escapes go. What is below stays unknown, so the text is not shown.
    #[test]
    fn a_text_is_searched_only_so_many_layers_deep() {
        let search = |text: String| {
            let mut read = 0;
            let is_free = is_free_of(text, |_| {
                read += 1;
                false
            });
            (is_free, read)
        };
        let nested = |layers: usize| format!("%{}", "25".repeat(layers)) + "41";
        assert_eq!(search("plain".into()), (true, 1));
        assert_eq!(search(nested(LAYERS - 1)), (true, LAYERS + 1));
        assert_eq!(search(nested(LAYERS)), (false, LAYERS + 1));
        assert_eq!(search(nested(50_000)), (false, LAYERS + 1));
        // Both kinds at every layer: no more readings than there are orders.
        let (is_free, read) = search(format!("{} {}", nested(50_000), "\\".repeat(50_000)));
        assert!(!is_free && read < 1 << (LAYERS + 1), "{read} readings");
    }

    #[test]
    fn json_escapes_are_undone_one_layer_at_a_time() {
        assert_eq!(json_unescaped(r#"\"\\\/\u002B\ud83d\ude00"#), "\"\\/+\u{1f600}");
        assert_eq!(json_unescaped(r#"\\\"a\\\""#), r#"\"a\""#);
        assert_eq!(json_unescaped(r"\x \u12 é\"), r"\x \u12 é\");
    }
}
