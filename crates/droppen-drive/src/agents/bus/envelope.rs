//! Formatting for `<cross-session-message>` envelopes, XML attribute escaping,
//! and neutralization of lookalike envelope and status-receipt tags in bodies.

use crate::agents::store::{AgentAccount, LOCAL_LOGIN_MARKER};

pub(in crate::agents) fn escape_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' | '\n' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

/// Neutralize every `<cross-session-message` and `</cross-session-message`
/// inside a peer body — opening tags as well as closing ones — so a message can
/// neither break out of the outer XML envelope nor open a lookalike of its own:
/// one that says `from="droppen"`, say, and would read as Droppen's status
/// receipt. A status receipt's own `<status-receipt>` is neutralized the same
/// way, so no body carries a lookalike of one ([`ENVELOPE_TAGS`]). The name
/// predates the opening half.
///
/// A tag is matched the way a reader sees it, not byte for byte. It may open
/// with any `<`-like character ([`opener`]); whitespace and invisible format
/// characters may stand anywhere up to the end of the name, in any number
/// ([`ignorable`]); and every other character is read through NFKD without its
/// combining marks and then [`fold_char`] ([`read_text_as`]), so fullwidth,
/// mathematical and compatibility letters, accented letters, dotless `ı`, small
/// capitals, Cyrillic, Greek and Armenian lookalikes, and `_` for `-` all read
/// as the ASCII they pass for. A match becomes `&lt;` and the plain name,
/// whatever it was written with, and whatever follows the name: an opener and
/// the name are enough. That also rewrites an identifier that only starts
/// with one of the names (`x < status_receipt_max_depth` becomes
/// `x &lt;status-receipt_max_depth`), the cost of leaving no spelling of an
/// envelope tag through. Everything else — code, and text
/// in any script — is left exactly as it was. What this does not cover, the
/// residual limit: a lookalike outside NFKD and that table (letters of other
/// scripts that happen to look Latin), and anything only a renderer would make
/// of the text (entities, markup). The outer envelope's `from` is the
/// authority on who sent a message, and no session's is `droppen`.
pub(super) fn neutralize_closing_tags(raw: &str) -> String {
    neutralize(raw, &[])
}

/// [`neutralize_closing_tags`] for text a session wrote that goes inside a
/// status receipt's body, where the receipt's own child elements
/// ([`RECEIPT_CHILD_TAGS`]) are neutralized as well. Their ASCII forms never
/// get here — the receipt escapes `<` first. A lookalike closing one is
/// neutralized whatever follows its name, so no field can be closed early. An
/// opening one is neutralized when its name ends ([`boundary_at`]) or
/// attributes follow it ([`attributes_follow`]), and a guillemet opens none,
/// so `«note»` and `＜notes＞` in prose stay as they were written.
pub(in crate::agents) fn neutralize_receipt_text(raw: &str) -> String {
    neutralize(raw, &RECEIPT_CHILD_TAGS)
}

/// Neutralize the [`ENVELOPE_TAGS`] in `raw`, and the `children` too: opened
/// by an angle-bracket lookalike, or closed by any opener.
fn neutralize(raw: &str, children: &[&'static str]) -> String {
    let chars: Vec<(usize, char)> = raw.char_indices().collect();
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0;
    let mut i = 0;
    while i < chars.len() {
        if opener(chars[i].1) {
            let quoting = guillemet(chars[i].1);
            let found = tag_among(&chars, i, &ENVELOPE_TAGS, Match::Prefix)
                .or_else(|| tag_among(&chars, i, children, Match::Tag).filter(|(_, closing, _)| *closing || !quoting));
            if let Some((end, closing, tag)) = found {
                out.push_str(&raw[cursor..chars[i].0]);
                out.push_str(if closing { "&lt;/" } else { "&lt;" });
                out.push_str(tag);
                cursor = chars.get(end).map_or(raw.len(), |(at, _)| *at);
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&raw[cursor..]);
    out
}

/// The element names no body may carry: the envelope's, and that of the one
/// element a status receipt's body is.
const ENVELOPE_TAGS: [&str; 2] = ["cross-session-message", "status-receipt"];

/// The child elements of a status receipt's body.
pub(super) const RECEIPT_CHILD_TAGS: [&str; 8] = ["session", "state", "held", "waiting-on", "error", "note", "loop-limit", "last-line"];

/// A guillemet, which opens a quotation in many languages as often as it
/// stands for `<`.
fn guillemet(c: char) -> bool {
    matches!(c, '\u{00AB}' | '\u{2039}')
}

/// A character a reader would take for `<`.
fn opener(c: char) -> bool {
    matches!(
        c,
        '<' | '\u{FF1C}'
            | '\u{FE64}'
            | '\u{2039}'
            | '\u{2329}'
            | '\u{3008}'
            | '\u{27E8}'
            | '\u{276C}'
            | '\u{276E}'
            | '\u{29FC}'
            | '\u{02C2}'
            | '\u{1438}'
            | '\u{00AB}'
            | '\u{22D6}'
    )
}

/// How much of a tag an opener and a name must make to be neutralized.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Match {
    /// The name, whatever follows it: the envelope's tags.
    Prefix,
    /// A closing tag whatever follows its name; an opening one whose name ends
    /// or that attributes follow: a receipt's field tags.
    Tag,
}

/// Whether `chars[at]`, an opener, starts one of `tags`: where the name ends,
/// whether it closes the element, and which name it is.
fn tag_among(chars: &[(usize, char)], at: usize, tags: &[&'static str], how: Match) -> Option<(usize, bool, &'static str)> {
    tags.iter()
        .find_map(|tag| tag_at(chars, at, tag, how).map(|(end, closing)| (end, closing, *tag)))
}

/// Whether `chars[at]`, an opener, starts the tag `tag`, and where the name
/// ends and whether it closes one. The name is matched in visible characters:
/// ignorable ones are skipped however many there are, and the match ends at
/// the first visible character that does not fit, so no scan reaches past the
/// next one that is not part of the name. What has to follow the name is as
/// `how` says ([`Match`]).
fn tag_at(chars: &[(usize, char)], at: usize, tag: &str, how: Match) -> Option<(usize, bool)> {
    let mut name = tag.chars().peekable();
    let mut closing: Option<bool> = None;
    let mut j = at + 1;
    while j < chars.len() {
        let c = chars[j].1;
        j += 1;
        if ignorable(c) {
            continue;
        }
        let reads = read_as(c);
        for (k, read) in reads.iter().copied().enumerate() {
            if closing.is_none() {
                closing = Some(read == '/');
                if read == '/' {
                    continue;
                }
            }
            if name.next() != Some(read) {
                return None;
            }
            if name.peek().is_none() {
                let closing = closing == Some(true);
                // A character that reads as more than the name's last letter
                // goes on past it: the name does not end there.
                if how == Match::Prefix || closing {
                    return Some((j, closing));
                }
                let ends = k + 1 == reads.len() && boundary_at(chars, j);
                return (ends || attributes_follow(chars, j)).then_some((j, closing));
            }
        }
    }
    None
}

/// Whether a tag name ends just before `chars[at]`: unless what follows, past
/// any mark that attaches to its last letter, reads as more of an identifier
/// — a letter or a digit, or a run of `_`, `-`, `.` and `:` (and the dashes
/// that pass for `-`) going on into one — it does. Whitespace ends it, and so
/// does an invisible or blank character: a reader takes the one for a space
/// and does not see the other at all.
fn boundary_at(chars: &[(usize, char)], at: usize) -> bool {
    for &(_, c) in &chars[at..] {
        if c.is_whitespace() {
            return true;
        }
        if attaches(c) {
            continue;
        }
        if ignorable(c) {
            return true;
        }
        let Some(first) = read_as(c).first().copied() else { continue };
        if first.is_ascii_alphanumeric() {
            return false;
        }
        if !matches!(first, '-' | '.' | ':') {
            return true;
        }
        // A connector: the identifier goes on only if a letter or a digit does.
    }
    true
}

/// Whether attributes follow an opening tag's name that goes on from
/// `chars[at]`: the rest of the name, a separator (whitespace, or a blank or
/// invisible character), then an attribute's name and, past any separator,
/// `=` — as `＜error-2 kind=auth＞` has, and no code does.
fn attributes_follow(chars: &[(usize, char)], at: usize) -> bool {
    let identifier = |c: char| {
        attaches(c) || (!ignorable(c) && read_as(c).first().is_some_and(|r| r.is_ascii_alphanumeric() || matches!(r, '-' | '.' | ':')))
    };
    let separator = |c: char| ignorable(c) && !attaches(c);
    let mut i = at;
    while i < chars.len() && identifier(chars[i].1) {
        i += 1;
    }
    let spaced = i;
    while i < chars.len() && separator(chars[i].1) {
        i += 1;
    }
    let named = i;
    while i < chars.len() && identifier(chars[i].1) {
        i += 1;
    }
    if spaced == named || named == i {
        return false;
    }
    while i < chars.len() && separator(chars[i].1) {
        i += 1;
    }
    chars.get(i).is_some_and(|(_, c)| read_as(*c) == ['='])
}

/// A character drawn on the one before it: a combining mark, the combining
/// grapheme joiner, a variation selector.
fn attaches(c: char) -> bool {
    combining_mark(c) || matches!(c, '\u{034F}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

/// What `c` reads as, after NFKD, without combining marks, and through
/// [`fold_char`]: usually one character, several for a compatibility
/// ligature, none for a mark of its own.
fn read_as(c: char) -> Vec<char> {
    let mut buf = [0u8; 4];
    read_text_as(c.encode_utf8(&mut buf)).chars().collect()
}

/// NFKD, from the data compiled into `icu_normalizer`.
static NFKD: icu_normalizer::DecomposingNormalizerBorrowed<'static> = icu_normalizer::DecomposingNormalizerBorrowed::new_nfkd();

/// `text` as a reader takes it: NFKD — compatibility forms to their letters,
/// accented letters to letter and mark — with the combining marks dropped,
/// then [`fold_char`] on every character.
pub(in crate::agents) fn read_text_as(text: &str) -> String {
    NFKD.normalize(text).chars().filter(|c| !combining_mark(*c)).map(fold_char).collect()
}

/// The combining marks drawn over or under a letter.
pub(crate) fn combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}'
    )
}

/// Whitespace, and the Unicode format characters a reader does not see:
/// zero-width spaces and joiners, bidirectional marks and embeddings, the soft
/// hyphen, variation selectors and tag characters.
pub(crate) fn ignorable(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{17B4}'
                | '\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// `c` as the ASCII it passes for, lower-cased: the Cyrillic, Greek and
/// Armenian letters and the small capitals that look Latin, fullwidth forms,
/// and the dashes — and `_` — that pass for `-`.
/// Anything else is only lower-cased.
fn fold_char(c: char) -> char {
    let folded = match c {
        'а' | 'А' | 'α' | 'Α' | 'ᴀ' => 'a',
        'В' | 'Β' | 'ь' | 'ʙ' => 'b',
        'с' | 'С' | 'ϲ' | 'Ϲ' | 'ᴄ' => 'c',
        'ԁ' | 'ᴅ' => 'd',
        'е' | 'Е' | 'ε' | 'Ε' | 'ᴇ' => 'e',
        'ɡ' | 'ɢ' => 'g',
        'Н' | 'Η' | 'һ' | 'ʜ' => 'h',
        'і' | 'І' | 'ι' | 'Ι' | 'ӏ' | 'ı' | 'ɩ' | 'ɪ' => 'i',
        'ј' | 'Ј' | 'ϳ' | 'ᴊ' => 'j',
        'к' | 'К' | 'κ' | 'Κ' | 'ᴋ' => 'k',
        'ʟ' => 'l',
        'М' | 'Μ' | 'ᴍ' => 'm',
        'Ν' | 'ո' | 'ɴ' => 'n',
        'о' | 'О' | 'ο' | 'Ο' | 'σ' | 'օ' | 'ᴏ' => 'o',
        'р' | 'Р' | 'ρ' | 'Ρ' | 'ᴘ' => 'p',
        'ʀ' => 'r',
        'ѕ' | 'Ѕ' | 'ꜱ' => 's',
        'т' | 'Т' | 'τ' | 'Τ' | 'ᴛ' => 't',
        'υ' | 'ᴜ' => 'u',
        'ν' | 'ᴠ' => 'v',
        'ᴡ' => 'w',
        'х' | 'Х' | 'χ' | 'Χ' => 'x',
        'у' | 'У' | 'γ' | 'ʏ' => 'y',
        'Ζ' | 'ᴢ' => 'z',
        '‐' | '‑' | '‒' | '–' | '—' | '―' | '−' | '﹣' | '－' | '⁃' | '_' => '-',
        '⁄' | '∕' | '⧸' | '／' => '/',
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        other => other,
    };
    folded.to_ascii_lowercase()
}

/// Wrap `message` in the `<cross-session-message>` envelope that Droppen's
/// transcript title picker and web renderer already recognise.
pub fn wrap_cross_session_message(from_ref: &str, from_name: &str, hop: u32, message: &str) -> String {
    let from = escape_attr(from_ref);
    let name = escape_attr(from_name);
    let body = neutralize_closing_tags(message.trim());
    format!(
        "<cross-session-message from=\"{from}\" from-name=\"{name}\" hop=\"{hop}\">\n\n{body}\n</cross-session-message>",
    )
}

/// Wrap `start_session`'s `initialPrompt` in a `<cross-session-message>` envelope
/// carrying explicit `created-by`, `report-to`, optional `account` and
/// `permission`, and `permission-source` (`explicit` or `default`) provenance so
/// a spawned session is never mistaken for human-initiated input and clearly
/// records the login it was launched under and how its permission mode was
/// chosen.
pub fn wrap_initial_agent_prompt(
    from_ref: &str,
    from_name: &str,
    report_to: &str,
    account: Option<&AgentAccount>,
    permission: Option<&str>,
    permission_source: &str,
    message: &str,
) -> String {
    let from = escape_attr(from_ref);
    let name = escape_attr(from_name);
    let report = escape_attr(report_to);
    // A stored account always by its own label and id; the CLI's own login by
    // a marker no label is mistaken for.
    let account_attr = account
        .map(|account| match account.id.as_deref() {
            Some(id) => format!(" account=\"{}\" account-id=\"{}\"", escape_attr(&account.name), escape_attr(id)),
            None => format!(" account=\"{LOCAL_LOGIN_MARKER}\""),
        })
        .unwrap_or_default();
    let perm_attr = permission
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| format!(" permission=\"{}\"", escape_attr(p)))
        .unwrap_or_default();
    let perm_source_attr = format!(" permission-source=\"{}\"", escape_attr(permission_source));
    let body = neutralize_closing_tags(message.trim());
    format!(
        "<cross-session-message from=\"{from}\" from-name=\"{name}\" created-by=\"{from}\" report-to=\"{report}\"{account_attr}{perm_attr}{perm_source_attr} hop=\"1\">\n\n{body}\n</cross-session-message>",
    )
}
