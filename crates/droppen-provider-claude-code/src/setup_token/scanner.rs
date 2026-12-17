//! Pure byte-stream scanner for `claude setup-token` PTY output (tokens and OAuth URLs).

use droppen_base::text::strip_ansi;

/// The wizard prints a screen or two, not a build log.
pub(super) const SCAN_CAP: usize = 64 * 1024;

// ------------------------------------------------------------------ scanning

/// The credential prefix `claude setup-token` mints.
const TOKEN_PREFIX: &str = "sk-ant-oat01-";
/// The shortest body that could be a whole token.
const MIN_TOKEN_BODY: usize = 60;
/// The longest one worth believing. A join that runs past this has swallowed
/// something that is not token.
const MAX_TOKEN_BODY: usize = 400;
/// How many terminal line wraps one value may be spread over.
///
/// Six covers a token or an authorization URL on a phone-width pane; beyond that
/// the run being followed is prose, not a wrapped value.
const MAX_WRAPS: usize = 6;

/// A character a token body is made of.
fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// A character a printed URL is made of.
fn is_url_char(c: char) -> bool {
    c.is_ascii_graphic()
}

/// What a terminal line wrap is allowed to be made of.
///
/// Carriage returns come in pairs on a pty (`\r\r\n`), and an escape stripped to
/// a space sits on either side of the break, so the break is "whitespace with
/// exactly one newline in it" rather than a bare `\n`.
fn is_gap_char(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// The run of `matches` characters `text` starts with.
fn run_of(text: &str, matches: fn(char) -> bool) -> &str {
    let end = text.find(|c: char| !matches(c)).unwrap_or(text.len());
    &text[..end]
}

/// How long the line wrap at the start of `text` is, or `None` if there is none.
///
/// A *blank* line is not a wrap: a second newline ends the run, which is what
/// keeps a paragraph of prose after the value from being joined onto it.
fn wrap_gap(text: &str) -> Option<usize> {
    let mut used = 0;
    let mut newline = false;
    for c in text.chars() {
        match c {
            '\n' if !newline => {
                newline = true;
                used += 1;
            }
            c if is_gap_char(c) && c != '\n' => used += c.len_utf8(),
            _ => break,
        }
    }
    newline.then_some(used)
}

/// Whether everything left is whitespace — i.e. whether a continuation could
/// still be on its way.
fn only_gap(text: &str) -> bool {
    text.chars().all(is_gap_char)
}

/// What one value looks like when the terminal has wrapped it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Segments<'a> {
    /// The runs the value is spread over, first one first.
    Runs(Vec<&'a str>),
    /// The stream stopped mid-value; nothing can be concluded yet.
    Incomplete,
}

/// Read a token body out of `text` at `at`, following it across line wraps.
///
/// `settled` says the stream is over, so a run that reaches the end of the text
/// is whole rather than still arriving.
///
/// A break followed by more token characters is *taken* as a wrap, even though
/// prose on the next line joins identically. That guess is only safe because it
/// is never acted on alone: both readings come back from [`readings`] and
/// [`super::choose_reading`] makes Anthropic decide. Nothing else in this module may
/// join a wrap on the same terms — see [`printed_auth_url`].
pub(super) fn wrapped_segments(text: &str, at: usize, settled: bool) -> Segments<'_> {
    let mut cursor = at;
    let mut runs = Vec::new();
    loop {
        let run = run_of(&text[cursor..], is_token_char);
        cursor += run.len();
        if !run.is_empty() {
            runs.push(run);
        }
        // Anything still arriving would extend this run, or be its continuation.
        if !settled && only_gap(&text[cursor..]) {
            return Segments::Incomplete;
        }
        if runs.len() > MAX_WRAPS {
            break;
        }
        let Some(gap) = wrap_gap(&text[cursor..]) else { break };
        let after = cursor + gap;
        if run_of(&text[after..], is_token_char).is_empty() {
            break;
        }
        cursor = after;
    }
    Segments::Runs(runs)
}

/// One captured token, as every reading of it the stream allows.
///
/// Two readings, when a line break falls inside the run: the line the token
/// started on, and the run rejoined across the break. They cannot be told apart
/// from the bytes alone — a hint printed at column 0 on the next line joins
/// exactly as a wrapped continuation would — so both are offered, in the order
/// "what the screen literally says" first, and the live check in
/// [`droppen_accounts::verify`] decides between them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenMatch {
    readings: Vec<String>,
}

impl TokenMatch {
    /// Every reading, likeliest first.
    pub fn candidates(&self) -> &[String] {
        &self.readings
    }

    /// What the screen literally showed: the token on the line it started on.
    ///
    /// Not a recommendation, and deliberately not called one. When the terminal
    /// wrapped the token this is the *truncated* reading, and storing it is the
    /// 401 this module exists to prevent — which is why the only thing allowed
    /// to pick between readings is [`super::choose_reading`].
    pub fn printed(&self) -> &str {
        self.readings.first().map(String::as_str).unwrap_or_default()
    }
}

/// Accumulates raw pty output and reports what the wizard has printed.
///
/// Raw, not pre-cleaned: an escape sequence split across two chunks would leave
/// garbage in a per-chunk strip, and that garbage could land inside the token.
#[derive(Debug, Default)]
pub struct TokenScanner {
    pub(super) buffer: String,
}

impl TokenScanner {
    /// Feed a chunk; returns the token once it is whole, or `None` before that.
    pub fn push(&mut self, chunk: &str) -> Option<TokenMatch> {
        self.buffer.push_str(chunk);
        if self.buffer.len() > SCAN_CAP {
            // `String::slice(-SCAN_CAP)` in the TypeScript; here the cut has to
            // land on a character boundary, and erring towards keeping *more*
            // than the cap can never split a token that is still arriving.
            let mut cut = self.buffer.len() - SCAN_CAP;
            while cut > 0 && !self.buffer.is_char_boundary(cut) {
                cut -= 1;
            }
            self.buffer.drain(..cut);
        }
        self.scan(false)
    }

    /// Last look once the stream is over, for a token with nothing printed after it.
    pub fn flush(&mut self) -> Option<TokenMatch> {
        self.scan(true)
    }

    /// The authorization URL the CLI printed, once it has printed one.
    pub fn auth_url(&self) -> Option<String> {
        find_auth_url(&self.buffer)
    }

    fn scan(&self, stream_ended: bool) -> Option<TokenMatch> {
        let cleaned = strip_ansi(&self.buffer);
        for (start, _) in cleaned.match_indices(TOKEN_PREFIX) {
            let body = start + TOKEN_PREFIX.len();
            let runs = match wrapped_segments(&cleaned, body, stream_ended) {
                // The token is still being printed. Nothing later in the buffer
                // can be a *finished* token either, so the whole scan waits.
                Segments::Incomplete => return None,
                Segments::Runs(runs) => runs,
            };
            if let Some(found) = readings(&runs) {
                return Some(found);
            }
        }
        None
    }
}

/// Turn the runs a token was spread over into the readings worth keeping.
fn readings(runs: &[&str]) -> Option<TokenMatch> {
    let joined = runs.concat();
    let mut readings = Vec::new();
    let mut offer = |body: &str| {
        // A second `sk-ant-oat01-` inside the body means the join ran off the end
        // of one token and onto the next line's; that is never a token.
        if (MIN_TOKEN_BODY..=MAX_TOKEN_BODY).contains(&body.len()) && !body.contains(TOKEN_PREFIX) {
            let reading = format!("{TOKEN_PREFIX}{body}");
            if !readings.contains(&reading) {
                readings.push(reading);
            }
        }
    };
    offer(runs.first().copied().unwrap_or_default());
    if runs.len() > 1 {
        offer(&joined);
    }
    (!readings.is_empty()).then_some(TokenMatch { readings })
}

/// The OAuth URL the CLI printed, taken from the hyperlink it printed it as.
///
/// The visible text is wrapped to the terminal width, but a terminal hyperlink
/// (OSC 8) carries the whole URL in its parameter, unwrapped and delimited — so
/// that is read first, and the wrapped text is only rejoined when the CLI did
/// not emit a hyperlink at all.
pub fn find_auth_url(raw: &str) -> Option<String> {
    osc8_auth_url(raw).or_else(|| printed_auth_url(&strip_ansi(raw)))
}

/// The URL as it stands on one line of the screen, or nothing.
///
/// Deliberately unable to rejoin a wrap. The token scanner may guess and offer
/// both readings because a live check settles which is right; a URL has no such
/// arbiter — a wrong one is handed to the user as the thing to go and authorize.
/// And the guess would be wrong in the shape that actually occurs: the CLI
/// prints its "Paste code here if prompted" line directly under the URL, whose
/// first word joins across the break exactly as a continuation would.
///
/// So a run that is followed by more URL characters on the next line is reported
/// as nothing at all, rather than as either half of itself. In practice this
/// never fires: the CLI emits the whole URL inside a terminal hyperlink, and the
/// wizard's pty is pinned far wider ([`super::WIZARD_SIZE`]) than the URL is long.
fn printed_auth_url(cleaned: &str) -> Option<String> {
    for (start, _) in cleaned.match_indices("https://") {
        let run = run_of(&cleaned[start..], is_url_char);
        let rest = &cleaned[start + run.len()..];
        // Still arriving: the tail could be more URL.
        if only_gap(rest) {
            continue;
        }
        // Wrapped — or followed by prose that would join as if it were wrapped.
        // Either way this line is not a whole URL and cannot be made into one.
        if let Some(gap) = wrap_gap(rest) {
            if !run_of(&rest[gap..], is_url_char).is_empty() {
                continue;
            }
        }
        if is_auth_url(run) {
            return Some(run.to_string());
        }
    }
    None
}

/// `ESC ] 8 ; <params> ; <uri> BEL` — or `ST` instead of `BEL`.
fn osc8_auth_url(raw: &str) -> Option<String> {
    let mut rest = raw;
    while let Some(at) = rest.find("\u{1b}]8;") {
        let after = &rest[at + "\u{1b}]8;".len()..];
        let semicolon = after.find(';')?;
        let body = &after[semicolon + 1..];
        // Unterminated: the rest of the sequence has not arrived yet, and
        // half a URL is worse than none.
        let end = body.find('\u{7}').or_else(|| body.find("\u{1b}\\"))?;
        let url = &body[..end];
        if is_auth_url(url) {
            return Some(url.to_string());
        }
        rest = &body[end..];
    }
    None
}

/// Whether this is the URL the user is meant to authorize.
fn is_auth_url(url: &str) -> bool {
    url.starts_with("https://") && url.contains("/oauth/authorize")
}
