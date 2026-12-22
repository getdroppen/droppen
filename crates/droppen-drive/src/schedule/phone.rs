//! What of a schedule reaches a person's phone.
//!
//! A lock screen shows it to whoever is near, and a session may have chosen the
//! schedule's name. So a notification says fixed words and the name, made plain
//! ([`shown_name`]): not what the schedule asks for, where it runs or with which
//! permission.

use std::sync::Arc;
use std::time::Instant;

use droppen_base::text::clip;
use droppen_instance::paths::Paths;
use icu_normalizer::ComposingNormalizerBorrowed;

use super::runner::Budget;
use super::store::Stored;
use crate::agents::bus::{combining_mark, ignorable};

/// How much of a name a notification shows, in characters.
const MAX_SHOWN: usize = 40;

/// The notices that a schedule waits, counted on their own: a schedule that
/// fails every minute takes none of them, and a session that sets up one
/// schedule after another takes none of the alerts about those that fail.
static ASKED: Budget = Budget::new();

/// NFC, from the data compiled into `icu_normalizer`.
static NFC: ComposingNormalizerBorrowed<'static> = ComposingNormalizerBorrowed::new_nfc();

/// `name` as a notification shows it: on one line, with a space for whatever
/// does not draw or turns the text around, no quote that would end the one it
/// stands in, and cut to [`MAX_SHOWN`]. An accent is part of its letter; marks
/// beyond that, which can be piled up over the words around them, are left out.
pub(super) fn shown_name(name: &str) -> String {
    let plain: String = NFC
        .normalize(name)
        .chars()
        .filter(|c| !combining_mark(*c))
        .map(|c| match c {
            c if is_unseen(c) => ' ',
            '"' | '\u{ff02}' | '\u{ab}' | '\u{bb}' | '\u{201c}'..='\u{201f}' | '\u{300c}'..='\u{300f}' | '\u{301d}'..='\u{301f}' => '\'',
            c => c,
        })
        .collect();
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    match plain.is_empty() {
        true => "unnamed".to_string(),
        false => clip(&plain, MAX_SHOWN),
    }
}

/// Whether `c` is a control character, a line break, or one that draws nothing
/// or changes the direction of what is around it.
fn is_unseen(c: char) -> bool {
    c.is_control() || ignorable(c) || matches!(c, '\u{2800}' | '\u{fff9}'..='\u{fffb}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0080}'..='\u{e0fff}')
}

/// Ask for approval of `stored`, which has just begun to wait for it.
pub(super) fn ask_to_approve(paths: &Arc<Paths>, stored: &Stored) {
    let name = stored.body.as_ref().map(|body| body.name.as_str()).unwrap_or_default();
    if !ASKED.take(Instant::now()) {
        tracing::warn!(schedule = %name, "a schedule waits for approval, but the notices for this window are spent");
        return;
    }
    droppen_notify::push::notify_schedule_approval(Arc::clone(paths), stored.id().to_string(), shown_name(name));
}

#[cfg(test)]
mod tests;
