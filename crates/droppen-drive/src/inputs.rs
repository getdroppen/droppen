//! Where a session's inputs are: every message a person typed into it, and
//! every message another session sent it, with where each one stands in the
//! transcript.
//!
//! The page only ever holds a window of a transcript, so it cannot list the
//! inputs of a long session by itself. This lists them over every item the
//! parse holds, numbered exactly as the feed numbers them (`startIndex`,
//! `GET …/history`), so a client can show them all and page in to any of them
//! with the paging it already has. Nothing here writes: no read marker moves,
//! and no text of a message is logged.
//!
//! # What counts
//!
//! Only a user's text item (`role: user`, `kind: text`) is ever an input. A
//! slash command, an interrupt, a compact summary or a tool result is another
//! kind or role in the parse already, and so are the entries the CLIs keep for
//! themselves (meta entries, sidechains, wrappers), which the parse drops.
//! Of the user's texts, the ones Droppen itself writes into a session are
//! dropped too, and the ones another session sent are told apart:
//!
//! * a status receipt — a `<cross-session-message …>` envelope with
//!   `from="droppen"` and `kind="status"` — is no input at all;
//! * nor is a notice of Droppen's own, a text opening with `[Droppen]` and
//!   whitespace;
//! * any other text opening with the envelope is another session's message
//!   ([`InputOrigin::Peer`]), shown without its envelope;
//! * everything else is the person's ([`InputOrigin::Person`]), an
//!   attachment with no text among them.
//!
//! Each envelope is read the way the web client reads it
//! (`web/src/features/sessions/cross-session.ts`: `crossSessionOf`,
//! `receiptEventOf`, `droppenNoticeOf`), down to what its regular expressions
//! take for whitespace and for a word ([`is_js_space`], [`is_word`]), so that
//! the transcript and its list of inputs never disagree on whose a message
//! is. `inputs/corpus.json` holds the cases both sides are tested against.
//!
//! # One input, one entry
//!
//! A CLI writes one message of several blocks as several items with the same
//! timestamp. Adjacent items of the person's with the same timestamp are
//! therefore one input: its index is the first one's, its attachments are all
//! of theirs, and its preview is cut from the first block that does not open
//! with `<` (an editor's context block does), or from the first block that
//! says anything. Another session's messages are never merged: each comes in
//! an envelope of its own.
//!
//! # Preview
//!
//! At most [`PREVIEW_LINES`] lines and [`PREVIEW_CHARS`] characters (not
//! bytes), the ellipsis included: blank lines are dropped, whitespace runs
//! inside a line collapse into one space, and a cut ends in `…`.
//!
//! # Cost
//!
//! The items come out of the feed's parse cache, so an answer is a scan and
//! never a re-read of the file: a role and kind compare per item, and a prefix
//! test per user text. Only the inputs of the page answered are cut into
//! previews, and the answer stays under [`MAX_BYTES`].

use std::borrow::Borrow;

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use crate::feed::json_len;
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_sessions::util::{ItemKind, Role, TranscriptItem};

/// How many inputs an answer lists when the client does not say.
pub const DEFAULT_LIMIT: usize = 300;
/// The most inputs one answer lists.
pub const MAX_LIMIT: usize = 1000;
/// The most bytes one answer's JSON takes, whatever `limit` allows: well under
/// the frames a relay carries without trouble.
pub const MAX_BYTES: usize = 256 * 1024;
/// The longest preview, in characters, the ellipsis included.
pub const PREVIEW_CHARS: usize = 140;
/// The most lines a preview keeps.
pub const PREVIEW_LINES: usize = 4;
/// The longest sender's name, in characters, the ellipsis included.
pub const NAME_CHARS: usize = 80;
/// The longest timestamp or sender's ref passed on, in characters. A longer
/// one is neither, and is left out rather than cut into something else.
pub const VALUE_CHARS: usize = 200;

/// The tag a message from another session opens with.
const OPEN_TAG: &str = "<cross-session-message";
/// The tag it closes with.
const CLOSE_TAG: &str = "</cross-session-message>";
/// The marker Droppen opens its own notices with.
const NOTICE: &str = "[Droppen]";
/// The XML entities an envelope's attribute values are unescaped of.
const ENTITIES: [(&str, char); 5] = [("&quot;", '"'), ("&apos;", '\''), ("&lt;", '<'), ("&gt;", '>'), ("&amp;", '&')];

/// Whose an input is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum InputOrigin {
    /// The person driving the session typed it, or attached something.
    Person,
    /// Another session sent it.
    Peer,
}

/// How many inputs of each origin the whole transcript holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub struct InputCounts {
    /// Inputs the person typed.
    pub person: usize,
    /// Messages other sessions sent.
    pub peer: usize,
}

impl InputCounts {
    /// The origin listed when the client does not ask for one: the person's
    /// inputs, or another session's when the person never wrote any.
    pub fn default_origin(self) -> InputOrigin {
        if self.person > 0 {
            InputOrigin::Person
        } else {
            InputOrigin::Peer
        }
    }

    fn count(&mut self, origin: InputOrigin) {
        match origin {
            InputOrigin::Person => self.person += 1,
            InputOrigin::Peer => self.peer += 1,
        }
    }
}

/// One input, where it stands and what it begins with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct SessionInput {
    /// Absolute index of its first item, in the numbering of the session
    /// feed's `startIndex`/`endIndex` and of `GET …/history`.
    pub index: usize,
    /// Its first item's timestamp, when the transcript has one.
    pub at: Nullable<String>,
    /// At most 4 lines and 140 characters of what it says, blank lines
    /// dropped, whitespace runs inside a line collapsed to one space, `…`
    /// where it was cut; another session's message without its envelope.
    /// Empty when it is attachments alone.
    pub preview: String,
    /// It says more than `preview` shows.
    pub more: bool,
    /// How many images came with it.
    pub images: usize,
    /// How many other files came with it.
    pub files: usize,
    /// The sending session's name, on another session's message that names
    /// one: one line, at most 80 characters.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub from_name: Optional<String>,
    /// Who sent another session's message, as its envelope's `from` says
    /// (`<source>/<id>` for a session on this device's agent bus).
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub from_ref: Optional<String>,
}

/// The answer to `GET /api/sessions/{source}/{id}/inputs`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct SessionInputs {
    /// The transcript version the answer was read from.
    pub sig: String,
    /// How many items that version holds.
    pub total_items: usize,
    /// How many inputs of each origin the whole transcript holds.
    pub counts: InputCounts,
    /// The origin `inputs` are of: the one asked for, or else the person's
    /// when there are any and another session's when not.
    pub origin: InputOrigin,
    /// Inputs of that origin come before the first of `inputs`: ask again
    /// with `before` set to its `index`.
    pub truncated: bool,
    /// The newest inputs of that origin before `before`, in ascending
    /// `index` order: at most `limit` of them, and fewer when more would
    /// make the answer larger than 256 KiB.
    pub inputs: Vec<SessionInput>,
}

/// What a client asks of a session's inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputsRequest {
    /// Which origin to list; [`InputCounts::default_origin`] when `None`.
    pub origin: Option<InputOrigin>,
    /// Only inputs whose index is below this one; all of them when `None`.
    pub before: Option<usize>,
    /// How many to list at most, already capped at [`MAX_LIMIT`].
    pub limit: usize,
}

impl SessionInputs {
    /// The answer to `request` over `items`, the parse of the transcript at
    /// `sig`; see the module docs.
    pub fn answer(items: &[impl Borrow<TranscriptItem>], sig: String, request: InputsRequest) -> Self {
        let index = InputIndex::of(items);
        let mut answer = Self {
            sig,
            total_items: items.len(),
            counts: index.counts,
            origin: request.origin.unwrap_or(index.counts.default_origin()),
            truncated: false,
            inputs: Vec::new(),
        };
        let budget = MAX_BYTES.saturating_sub(json_len(&answer));
        let (inputs, truncated) = index.page(items, answer.origin, request, budget);
        answer.inputs = inputs;
        answer.truncated = truncated;
        answer
    }
}

/// The origin of `item`, or `None` when it is not an input at all; see the
/// module docs.
pub fn origin_of(item: &TranscriptItem) -> Option<InputOrigin> {
    if item.role != Role::User || item.kind != ItemKind::Text || is_notice(&item.text) {
        return None;
    }
    match Envelope::open(&item.text) {
        Some(envelope) if envelope.is_receipt() => None,
        Some(_) => Some(InputOrigin::Peer),
        None => Some(InputOrigin::Person),
    }
}

/// Every input of a transcript, oldest first, as the runs of items each was
/// written as.
struct InputIndex {
    runs: Vec<Run>,
    counts: InputCounts,
}

/// One input: the adjacent items `[first, last]` it was written as.
struct Run {
    origin: InputOrigin,
    first: usize,
    last: usize,
}

impl InputIndex {
    /// The inputs of `items`.
    fn of(items: &[impl Borrow<TranscriptItem>]) -> Self {
        let mut runs: Vec<Run> = Vec::new();
        let mut counts = InputCounts::default();
        for (index, item) in items.iter().enumerate() {
            let item = item.borrow();
            let Some(origin) = origin_of(item) else { continue };
            if let Some(run) = runs.last_mut() {
                if run.takes(items, origin, index) {
                    run.last = index;
                    continue;
                }
            }
            counts.count(origin);
            runs.push(Run {
                origin,
                first: index,
                last: index,
            });
        }
        Self { runs, counts }
    }

    /// The newest inputs of `origin` the request admits, ascending, and
    /// whether any of that origin come before them. They take at most
    /// `budget` bytes of JSON, except that a page is never empty while there
    /// are inputs to list, so paging always moves on; every field is bounded,
    /// so one input alone is far below any budget an answer leaves.
    fn page(&self, items: &[impl Borrow<TranscriptItem>], origin: InputOrigin, request: InputsRequest, budget: usize) -> (Vec<SessionInput>, bool) {
        let before = request.before.unwrap_or(usize::MAX);
        let mut page: Vec<SessionInput> = Vec::new();
        let mut bytes = 0;
        for run in self.runs.iter().rev().filter(|run| run.origin == origin && run.first < before) {
            if page.len() >= request.limit {
                page.reverse();
                return (page, true);
            }
            let input = run.input(items);
            // The input, and the comma before it in the array.
            let next = json_len(&input) + usize::from(!page.is_empty());
            if !page.is_empty() && bytes + next > budget {
                page.reverse();
                return (page, true);
            }
            bytes += next;
            page.push(input);
        }
        page.reverse();
        (page, false)
    }
}

impl Run {
    /// Whether item `index` of `origin` is the next block of this input:
    /// the person's, right after it, with the same timestamp.
    fn takes(&self, items: &[impl Borrow<TranscriptItem>], origin: InputOrigin, index: usize) -> bool {
        if origin != InputOrigin::Person || self.origin != origin || self.last + 1 != index {
            return false;
        }
        let stamp = |at: usize| items[at].borrow().timestamp.0.as_deref();
        stamp(self.last).is_some_and(|last| stamp(index) == Some(last))
    }

    /// The input this run is, as an answer lists it.
    fn input(&self, items: &[impl Borrow<TranscriptItem>]) -> SessionInput {
        let parts = &items[self.first..=self.last];
        let first = parts[0].borrow();
        let mut shown: Option<Clipped> = None;
        let mut speaking = 0;
        let (mut images, mut files) = (0, 0);
        for part in parts {
            let part = part.borrow();
            images += part.images.as_ref().map_or(0, Vec::len);
            files += part.files.as_ref().map_or(0, Vec::len);
            let said = match self.origin {
                InputOrigin::Person => part.text.as_str(),
                InputOrigin::Peer => Envelope::open(&part.text).map_or(part.text.as_str(), |envelope| envelope.body),
            };
            let clipped = Clipped::of(said, PREVIEW_LINES, PREVIEW_CHARS);
            if clipped.text.is_empty() {
                continue;
            }
            speaking += 1;
            if shown
                .as_ref()
                .is_none_or(|shown| shown.text.starts_with('<') && !clipped.text.starts_with('<'))
            {
                shown = Some(clipped);
            }
        }
        let shown = shown.unwrap_or_default();
        let envelope = match self.origin {
            InputOrigin::Peer => Envelope::open(&first.text),
            InputOrigin::Person => None,
        };
        SessionInput {
            index: self.first,
            at: Nullable(first.timestamp.0.as_deref().and_then(bounded)),
            preview: shown.text,
            more: shown.more || speaking > 1,
            images,
            files,
            from_name: Optional(envelope.as_ref().and_then(Envelope::sender_name)),
            from_ref: Optional(envelope.as_ref().and_then(Envelope::sender_ref).as_deref().and_then(bounded)),
        }
    }
}

/// `value`, when it is short enough to be what it says it is ([`VALUE_CHARS`]).
fn bounded(value: &str) -> Option<String> {
    (value.chars().count() <= VALUE_CHARS).then(|| value.to_string())
}

/// A `<cross-session-message …>` envelope opening a text: its attributes, and
/// the message inside it.
struct Envelope<'a> {
    /// Everything between the tag's name and its first `>`.
    attrs: &'a str,
    /// The message, without the closing tag and trimmed.
    body: &'a str,
}

impl<'a> Envelope<'a> {
    /// The envelope `text` opens with, read as `crossSessionOf` reads it
    /// (`/^<cross-session-message\b([^>]*)>\s*/`): the tag at the very start,
    /// a word boundary after its name, and its attributes up to the first
    /// `>`; then the message, a closing tag at its very end taken off. One
    /// never closed is still an envelope, its message running to the end.
    fn open(text: &'a str) -> Option<Self> {
        let rest = text.strip_prefix(OPEN_TAG)?;
        if rest.chars().next().is_none_or(is_word) {
            return None;
        }
        let end = rest.find('>')?;
        let inside = rest[end + 1..].trim_end_matches(is_js_space);
        let body = inside.strip_suffix(CLOSE_TAG).unwrap_or(inside).trim_matches(is_js_space);
        Some(Self { attrs: &rest[..end], body })
    }

    /// Whether this is Droppen's status receipt (`receiptEventOf`): from
    /// `droppen`, of kind `status`, whatever else it says.
    fn is_receipt(&self) -> bool {
        self.attr("from").as_deref() == Some("droppen") && self.attr("kind").as_deref() == Some("status")
    }

    /// Who sent it: its `from`, unescaped.
    fn sender_ref(&self) -> Option<String> {
        self.attr("from")
    }

    /// The sending session's name (`/\bfrom-name="([^"]*)"/`), unescaped, on
    /// one line and cut to [`NAME_CHARS`]; `None` when it names none, or only
    /// whitespace.
    fn sender_name(&self) -> Option<String> {
        let raw = value_of(self.attrs, "from-name", |before| before.is_none_or(|c| !is_word(c)))?;
        let name = Clipped::of(&raw, 1, NAME_CHARS).text;
        (!name.is_empty()).then_some(name)
    }

    /// The value of attribute `name` (`attrOf`: `/(?:^|\s)name="([^"]*)"/`).
    fn attr(&self, name: &str) -> Option<String> {
        value_of(self.attrs, name, |before| before.is_none_or(is_js_space))
    }
}

/// The unescaped value of the first `name="…"` in `attrs` that what stands
/// right before it (`None` at the start) lets begin, and that is closed.
fn value_of(attrs: &str, name: &str, begins: impl Fn(Option<char>) -> bool) -> Option<String> {
    let opening = format!("{name}=\"");
    let mut from = 0;
    while let Some(found) = attrs[from..].find(&opening) {
        let at = from + found;
        let start = at + opening.len();
        if begins(attrs[..at].chars().next_back()) {
            if let Some(len) = attrs[start..].find('"') {
                return Some(unescape(&attrs[start..start + len]));
            }
        }
        // `opening` starts with an ASCII byte, so this is a char boundary.
        from = at + 1;
    }
    None
}

/// `raw` with the five XML entities an envelope escapes replaced, in one pass
/// (`&amp;lt;` is `&lt;`).
fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        match ENTITIES.iter().find(|(entity, _)| tail.starts_with(entity)) {
            Some((entity, c)) => {
                out.push(*c);
                rest = &tail[entity.len()..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Whether `text` is a notice of Droppen's own (`droppenNoticeOf`:
/// `/^\[Droppen\]\s+/`).
fn is_notice(text: &str) -> bool {
    text.strip_prefix(NOTICE).and_then(|rest| rest.chars().next()).is_some_and(is_js_space)
}

/// Whether JavaScript's `\s` (and `String.prototype.trim`) takes `c` for
/// whitespace: its WhiteSpace and LineTerminator characters. Not
/// `char::is_whitespace`, which differs on U+0085 and U+FEFF.
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

/// Whether JavaScript's `\w` (without the `u` flag) takes `c` for a word
/// character, which is what `\b` looks for.
fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// A text cut down for a preview: what it shows, and whether that is not all
/// of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Clipped {
    /// At most `lines` lines and `chars` characters, the ellipsis included.
    pub text: String,
    /// Lines were dropped, or the text was cut.
    pub more: bool,
}

impl Clipped {
    /// `text` cut to `lines` non-blank lines (split on `\n`, each with its
    /// whitespace runs collapsed to one space and trimmed) and `chars`
    /// characters: past that, `chars - 1` of them, trailing whitespace taken
    /// off, then `…`. Reads no more of `text` than it needs to show.
    pub fn of(text: &str, lines: usize, chars: usize) -> Self {
        let mut shown: Vec<char> = Vec::new();
        let mut kept = 0;
        let mut more = false;
        'text: for line in text.split('\n') {
            let mut words = line.split(is_js_space).filter(|word| !word.is_empty()).peekable();
            if words.peek().is_none() {
                continue;
            }
            if kept == lines {
                more = true;
                break;
            }
            let mut gap = (kept > 0).then_some('\n');
            kept += 1;
            for word in words {
                for c in gap.into_iter().chain(word.chars()) {
                    // One past the limit is enough to know it is cut.
                    if shown.len() > chars {
                        break 'text;
                    }
                    shown.push(c);
                }
                gap = Some(' ');
            }
        }
        if shown.len() > chars {
            shown.truncate(chars.saturating_sub(1));
            while shown.last().is_some_and(|c| *c == ' ' || *c == '\n') {
                shown.pop();
            }
            shown.push('…');
            more = true;
        }
        Self {
            text: shown.into_iter().collect(),
            more,
        }
    }
}

#[cfg(test)]
mod tests;
