//! The shapes a credential comes back in.
//!
//! A check takes every value its CLI was started with out of the words it
//! quotes. Those words are often not the CLI's own but a gateway's answer or an
//! error about an address, and they repeat a value in another shape than it was
//! typed in: an address with a path put behind it, a token without the `Bearer`
//! before it, a key escaped inside JSON or a URL.
//!
//! The shapes are worked out from the values themselves, not guessed at in the
//! text, so words that only look like a credential stay as they are.

use droppen_base::process_env::redact_values_and_secrets;
use percent_encoding::percent_decode_str;

/// The values one check has to keep out of what it says, in every shape they
/// may come back in.
pub(super) struct Echoes {
    forms: Vec<String>,
}

impl Echoes {
    /// The shapes of `values`: what the CLI under check was started with.
    pub(super) fn of(values: &[&str]) -> Self {
        let mut forms = Vec::new();
        for value in values {
            forms.push((*value).to_owned());
            forms.extend(header_token(value).map(str::to_owned));
            forms.extend(address_secrets(value));
        }
        Self { forms }
    }

    /// `text` with none of the values in it, nor anything else that is
    /// recognizably a key.
    ///
    /// A value written with the escapes of JSON or of a URL is found by undoing
    /// them, whichever characters the writer chose to escape. That is shown only
    /// where it uncovered something; other text comes back as it was. An answer
    /// quoted inside another's is escaped more than once, so the escapes are
    /// undone until there is nothing left to undo.
    pub(super) fn take_out(&self, text: &str) -> String {
        let mut shown = self.redact(text);
        let mut read = shown.clone();
        loop {
            let unescaped = percent_decode_str(&json_unescaped(&read)).decode_utf8_lossy().into_owned();
            if unescaped == read {
                return shown;
            }
            read = self.redact(&unescaped);
            if read != unescaped {
                shown.clone_from(&read);
            }
        }
    }

    fn redact(&self, text: &str) -> String {
        redact_values_and_secrets(text, self.forms.iter().map(String::as_str))
    }
}

/// The token of a value that is a whole HTTP header, `Name: token`, as
/// `ANTHROPIC_CUSTOM_HEADERS` holds one. A scheme before it (`Bearer`) is left
/// to [`redact_values_and_secrets`], which looks for the token without it too.
fn header_token(value: &str) -> Option<&str> {
    let (name, token) = value.split_once(':')?;
    let is_name = !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    (is_name && !token.starts_with("//")).then(|| token.trim())
}

/// What is not to be shown of a value that is an address: who signs in with it,
/// and what its query says. Empty for a value that has neither.
///
/// Each part is listed by itself, and once more with the punctuation it stands
/// between: a password or a key of a few characters is too short to be looked
/// for alone ([`redact_values_and_secrets`]) and would otherwise stay.
fn address_secrets(value: &str) -> Vec<String> {
    let value = value.trim();
    let mut secrets = Vec::new();
    let (scheme, rest) = value.split_at(value.find("://").map_or(0, |at| at + 3));
    if let Some(sign_in) = sign_in(rest) {
        let (user, password) = sign_in.split_once(':').unwrap_or((sign_in, ""));
        secrets.extend([format!("{scheme}{sign_in}@"), user.to_owned(), password.to_owned()]);
    }
    for parameter in rest.split_once('?').map_or("", |(_, query)| query).split('&') {
        let value = parameter.split_once('=').map_or(parameter, |(_, value)| value);
        // A query may write a space as `+`, so either can stand for the other.
        for parameter in [parameter.to_owned(), parameter.replace('+', " "), parameter.replace(' ', "+")] {
            secrets.push(parameter[parameter.len() - value.len()..].to_owned());
            secrets.extend(['?', '&'].map(|before| format!("{before}{parameter}")));
        }
    }
    // As it reads once its escapes are undone, which is how a server repeats it.
    let unescaped: Vec<String> = secrets
        .iter()
        .map(|part| percent_decode_str(part).decode_utf8_lossy().into_owned())
        .collect();
    secrets.extend(unescaped);
    secrets
}

/// The `user:password` of an address without its scheme.
///
/// It stands before the host, which ends at the first `/`, `?` or `#`. A
/// password with one of those in it, which should have been escaped, makes that
/// end too early. It shows where a port should be a number and is not, and then
/// everything up to the last `@` is taken for the sign-in.
fn sign_in(address: &str) -> Option<&str> {
    let host = address.split(['/', '?', '#']).next().unwrap_or(address);
    let is_cut_short = !host.contains('@')
        && host
            .rsplit_once(':')
            .is_some_and(|(_, port)| port.bytes().any(|byte| !byte.is_ascii_digit()));
    let (sign_in, _) = if is_cut_short { address } else { host }.rsplit_once('@')?;
    Some(sign_in)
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

    /// What is shown of `text` by a check of a CLI started with `value`.
    fn shown(value: &str, text: &str) -> String {
        Echoes::of(&[value]).take_out(text)
    }

    /// The secrets of an address, wherever the CLI puts it back together: with a
    /// path behind it, with the default port, without the slash at its end.
    #[test]
    fn an_address_comes_back_without_who_signs_in_and_what_it_asks() {
        let address = "https://gw-user-01:hunter2-in-url@gw.example.com/v1/?key=hunter2-in-query&beta=1";
        for (echoed, wanted) in [
            (
                "https://gw-user-01:hunter2-in-url@gw.example.com/v1/messages",
                "[redacted]gw.example.com/v1/messages",
            ),
            (
                "https://gw.example.com:443/v1/?beta=1&key=hunter2-in-query/v1/messages",
                "https://gw.example.com:443/v1/?beta=1[redacted]/v1/messages",
            ),
            (
                "no user gw-user-01 with password hunter2-in-url",
                "no user [redacted] with password [redacted]",
            ),
            ("key hunter2-in-query is not known", "key [redacted] is not known"),
        ] {
            assert_eq!(shown(address, echoed), wanted);
        }
    }

    /// A CLI escapes what was typed plainly when it builds the address, each in
    /// its own way, and a server undoes what was typed with escapes.
    #[test]
    fn an_address_is_recognized_in_either_spelling() {
        let typed = "https://user:pass word^1@gw.example.com/?key=two words<1>";
        assert_eq!(
            shown(typed, "GET https://user:pass%20word%5E1@gw.example.com/x"),
            "GET [redacted]gw.example.com/x"
        );
        assert_eq!(shown(typed, "bad key two%20words%3C1%3E"), "bad key [redacted]");
        assert_eq!(shown(typed, "bad key two+words%3C1%3E"), "bad key [redacted]");

        let base64 = "https://gw.example.com/v1?key=ab+/cdef==";
        for echoed in [
            "/v1?key=ab+/cdef==/messages",
            "/v1?key=ab+%2Fcdef%3D%3D/messages",
            "/v1?key=ab%2B%2fcdef%3D%3D/messages",
            "/v1?key=ab /cdef==/messages",
        ] {
            assert_eq!(shown(base64, echoed), "/v1[redacted]/messages", "{echoed}");
        }

        let escaped = "https://user:pass%40word%2F1@gw.example.com/?key=two+words%2F1";
        assert_eq!(shown(escaped, "bad password pass@word/1"), "bad password [redacted]");
        assert_eq!(shown(escaped, "bad key two words/1"), "bad key [redacted]");
    }

    /// A few characters are a word by themselves, and a secret where the address
    /// has them.
    #[test]
    fn a_short_secret_is_taken_out_where_the_address_has_it() {
        let address = "http://me:pass@gw.example.com/v1?key=abc123";
        assert_eq!(
            shown(address, "http://me:pass@gw.example.com/v1/messages?key=abc123 did not pass"),
            "[redacted]gw.example.com/v1/messages[redacted] did not pass"
        );
    }

    /// An address the CLI cannot read is quoted back too: a password with a
    /// character that should have been escaped, and one without `https://`.
    #[test]
    fn an_address_that_does_not_parse_keeps_its_secrets_too() {
        assert_eq!(
            shown(
                "https://user:pa/ss?w0rd@gw.example.com/",
                "Invalid URL: https://user:pa/ss?w0rd@gw.example.com:443/"
            ),
            "Invalid URL: [redacted]gw.example.com:443/"
        );
        assert_eq!(
            shown(
                "gw.example.com/v1?key=hunter2-in-query",
                "Invalid URL: gw.example.com?key=hunter2-in-query"
            ),
            "Invalid URL: gw.example.com[redacted]"
        );
    }

    /// An address with no secret in it is worth reading, and an `@` in a path is
    /// nobody signing in.
    #[test]
    fn an_address_without_secrets_is_left_readable() {
        for address in ["https://gw.example.com/@scope/v1", "https://gw.example.com"] {
            let echoed = "Can't reach gw.example.com:443 (ENOTFOUND), scope";
            assert_eq!(shown(address, echoed), echoed, "{address}");
        }
    }

    /// A gateway repeats the token it was sent, not the header around it.
    #[test]
    fn a_token_is_recognized_without_the_header_around_it() {
        for value in [
            "Bearer gateway-issued-0001",
            "Authorization: Bearer gateway-issued-0001",
            "X-Api-Key: gateway-issued-0001",
        ] {
            assert_eq!(shown(value, "key gateway-issued-0001 revoked"), "key [redacted] revoked", "{value}");
        }
    }

    /// However a gateway's JSON encoder writes a key, and in an answer quoted
    /// inside another one.
    #[test]
    fn a_key_is_recognized_in_its_json_spellings() {
        let key = r#"ab+/cd"ef\gh=é"#;
        for echoed in [
            r#"{"error":"bad key ab+/cd\"ef\\gh=é"}"#,
            r#"{"error":"bad key ab+\/cd\"ef\\gh=\u00e9"}"#,
            r#"{"error":"bad key ab\u002B/cd\u0022ef\\gh=\u00E9"}"#,
            r#"{"raw":"{\"error\":\"bad key ab+\\/cd\\\"ef\\\\gh=\\u00e9\"}"}"#,
        ] {
            let shown = shown(key, echoed);
            assert!(shown.contains("bad key [redacted]"), "{echoed}: {shown}");
        }
    }

    /// Undoing escapes is for finding a key. Text without one is not rewritten.
    #[test]
    fn text_without_a_secret_in_it_comes_back_as_it_was() {
        for text in [
            r#"400 {"error":"no such model \"opus\"\n"}"#,
            r"cannot open C:\new\table\users",
            r"a lone \ud83d and a tail \",
            "Can't reach gw.example.com/a%20b, 100% of the time",
            "",
        ] {
            assert_eq!(shown("gateway-issued-0001", text), text);
        }
    }

    #[test]
    fn json_escapes_are_undone_one_layer_at_a_time() {
        assert_eq!(json_unescaped(r#"\"\\\/\u002B\ud83d\ude00"#), "\"\\/+\u{1f600}");
        assert_eq!(json_unescaped(r#"\\\"a\\\""#), r#"\"a\""#);
        assert_eq!(json_unescaped(r"\x \u12 é\"), r"\x \u12 é\");
    }
}
