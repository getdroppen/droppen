//! Download chips for files an assistant message points at.
//!
//! Port of the former TypeScript server's `mentions.ts`. A file the agent
//! produced or referenced should be one click away instead of a hunt through
//! the file browser, so path-like tokens in assistant prose are resolved and —
//! when they name a file that actually exists under `$HOME` — attached to the
//! item.
//!
//! Existence-gating is what keeps precision high; the two caps
//! ([`MAX_FILES_PER_ITEM`], [`MAX_STATS_PER_TRANSCRIPT`]) are what keeps the
//! `stat` cost of a very long transcript bounded.
//!
//! The chips are the filesystem's state when the transcript was parsed, not
//! the transcript's, so they stay out of its fingerprint chain
//! ([`TranscriptItem::as_transcribed`]).

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use super::item_log::ItemLog;
use super::util::{FileRef, ItemKind, Role, TranscriptItem};

/// How many chips one message may carry.
pub const MAX_FILES_PER_ITEM: usize = 6;
/// How many `stat` calls one transcript may cost.
pub const MAX_STATS_PER_TRANSCRIPT: usize = 600;

/// A file a message names in its CLI's own markup rather than in prose: where
/// the reference sits in the text, and the path it names.
pub struct FileCitation {
    /// Where the reference sits in the message's text: what its chip's label replaces.
    pub range: Range<usize>,
    /// The path it names, as written.
    pub path: String,
}

/// How a CLI marks the files its messages name, if it has a way: its reader's
/// to say, as the crate knows no CLI's markup.
pub type FileCitations = fn(&str) -> Vec<FileCitation>;

/// A CLI with no markup of its own: every file is found in the prose.
pub fn no_citations(_text: &str) -> Vec<FileCitation> {
    Vec::new()
}

impl TranscriptItem {
    /// The item as its transcript wrote it, before [`annotate_mentioned_files`]
    /// gave it chips or turned its citations into their labels: what the
    /// fingerprint chain hashes. The item itself unless the annotation changed
    /// it.
    ///
    /// Whether a mentioned file exists is the filesystem's answer at parse
    /// time, and so is which mentions the `stat` budget reached: both move
    /// while the transcript stays as it was. A fingerprint over them moved too,
    /// for every later prefix, and refused each history page and resume
    /// anchored past the item as a changed transcript.
    pub fn as_transcribed(&self) -> &TranscriptItem {
        self.transcribed.as_deref().unwrap_or(self)
    }

    /// Whether [`annotate_mentioned_files`] changed the item, so that it is
    /// served otherwise than it is fingerprinted.
    pub fn is_annotated(&self) -> bool {
        self.transcribed.is_some()
    }

    /// Whether the annotation looks at the item for files: an assistant's
    /// text, and not an empty one.
    pub(crate) fn is_annotatable(&self) -> bool {
        self.role == Role::Assistant && self.kind == ItemKind::Text && !self.text.is_empty()
    }

    /// Keep the item as it is, before the annotation's first change to it.
    fn keep_transcribed(&mut self) {
        if self.transcribed.is_none() {
            self.transcribed = Some(Box::new(self.clone()));
        }
    }
}

fn clean_token(token: &str) -> &str {
    token
        .trim_start_matches(['(', '\'', '"', '`', '['])
        .trim_end_matches([')', '\'', '"', '`', ']', '.', ',', ';', ':', '!', '?'])
        .trim()
}

/// A token worth resolving: has a path separator, or is a bare `filename.ext`.
fn looks_pathy(token: &str) -> bool {
    static BARE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    // `\w` is ASCII-only in JavaScript, so it is spelled that way here too.
    let bare = BARE.get_or_init(|| regex::Regex::new(r"^(?-u:[\w.\-])+\.[A-Za-z0-9]{1,8}$").expect("valid bare-filename pattern"));
    if token.is_empty() || token.len() > 400 || token.chars().any(char::is_whitespace) {
        return false;
    }
    token.contains('/') || bare.is_match(token)
}

/// The files `citations` finds, followed by backtick spans and prose paths.
pub fn candidate_paths(text: &str, citations: FileCitations) -> Vec<String> {
    candidate_paths_with_citations(text, &citations(text))
}

fn candidate_paths_with_citations(text: &str, citations: &[FileCitation]) -> Vec<String> {
    static SPAN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static BARE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let span = SPAN.get_or_init(|| regex::Regex::new(r"`([^`\n]{1,240})`").expect("valid code-span pattern"));
    let bare = BARE.get_or_init(|| regex::Regex::new(r"(?-u:(?:~/|\.{1,2}/|/)[\w@./+\-]*[\w@+\-])").expect("valid path pattern"));

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for citation in citations {
        if seen.insert(citation.path.clone()) {
            out.push(citation.path.clone());
        }
    }
    // Never rediscover fragments of a quoted citation as unrelated files.
    let in_citation = |start, end| citations.iter().any(|c| start < c.range.end && end > c.range.start);
    let mut push = |token: &str| {
        let token = clean_token(token);
        if looks_pathy(token) && seen.insert(token.to_string()) {
            out.push(token.to_string());
        }
    };
    for caps in span.captures_iter(text) {
        let found = caps.get(0).expect("whole span");
        if !in_citation(found.start(), found.end()) {
            push(&caps[1]);
        }
    }
    for found in bare.find_iter(text) {
        if !in_citation(found.start(), found.end()) {
            push(found.as_str());
        }
    }
    out
}

/// Lexically resolve `path` against `base`, as Node's `path.resolve` does.
fn resolve_lexically(base: &Path, path: &Path) -> PathBuf {
    let mut resolved = if path.is_absolute() { PathBuf::new() } else { base.to_path_buf() };
    for component in path.components() {
        match component {
            std::path::Component::RootDir => resolved = PathBuf::from("/"),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved
}

/// Resolve a candidate (absolute, `~`, or relative to `cwd`) and keep it inside `$HOME`.
///
/// Shared with the transcript parser, which offers a tool result's image as a
/// thumbnail: the only thing that can serve one is `/api/fs/download`, and that
/// route refuses everything outside the home directory — so a path this returns
/// `None` for must not become a chip that could only ever 403.
pub fn resolve_within_home(home: &Path, candidate: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let raw = if candidate == "~" {
        home.to_path_buf()
    } else if let Some(rest) = candidate.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(candidate)
    };
    let absolute = if raw.is_absolute() {
        resolve_lexically(Path::new("/"), &raw)
    } else {
        resolve_lexically(cwd?, &raw)
    };
    (absolute == home || absolute.starts_with(home)).then_some(absolute)
}

/// Attach download chips for files an assistant message points at, the ones
/// its CLI's markup names (`citations`, from the reader) first.
///
/// The [`MAX_STATS_PER_TRANSCRIPT`] budget is spent newest-first so the latest
/// assistant messages in a long session always get their chips even when older
/// history mentions hundreds of paths.
///
/// Each item it changes keeps a copy of itself from before, for its
/// fingerprint ([`TranscriptItem::as_transcribed`]).
pub async fn annotate_mentioned_files(home: &Path, items: &mut [TranscriptItem], cwd: Option<&str>, citations_of: FileCitations) {
    let mut mentions = Mentions::new();
    for item in items.iter_mut().rev() {
        if let Some(change) = mentions.look(home, item, cwd, citations_of, None).await {
            change.apply(item);
        }
    }
}

/// What annotating a transcript's items has found out about the filesystem,
/// kept with a parse so that one going on from it annotates only what is new.
///
/// Whatever it keeps, [`Mentions::annotate`] leaves every item as
/// [`annotate_mentioned_files`] would leave it, walking all of them newest
/// first, now. So the order the [`MAX_STATS_PER_TRANSCRIPT`] budget is spent
/// in, and how a walk goes on, are this type's business alone: a parse only
/// carries it.
#[derive(Debug)]
pub struct Mentions {
    /// Every path looked at, and whether it was a file.
    exists: HashMap<PathBuf, bool>,
    /// How many paths may still be looked at.
    budget: usize,
    /// Whether any candidate path had to be skipped because `budget` hit zero.
    /// While `false`, every item up to `upto` had all of its candidates
    /// resolved regardless of walk order, so an append that also stays within
    /// budget needs to inspect only the new items.
    exhausted: bool,
    /// How many items, from the first, have been annotated.
    upto: usize,
    /// The directory relative paths were resolved against, which a
    /// transcript can name only after an item that mentions one.
    cwd: Option<String>,
}

impl Default for Mentions {
    fn default() -> Self {
        Self::new()
    }
}

impl Mentions {
    /// Nothing looked at: a fresh walk.
    pub fn new() -> Self {
        Self {
            exists: HashMap::new(),
            budget: MAX_STATS_PER_TRANSCRIPT,
            exhausted: false,
            upto: 0,
            cwd: None,
        }
    }

    /// Annotate the items of `log` so that every item is as a newest-first
    /// walk of all of them, now, would leave it.
    ///
    /// While the transcript stays within [`MAX_STATS_PER_TRANSCRIPT`], walk
    /// order makes no difference to any item, so an append only inspects the
    /// newly added items and leaves earlier `Arc`s untouched. Once the budget
    /// is exhausted and a new annotatable item arrives (or when a file's state
    /// changed, `cwd` changed, or an annotatable item moved), the walk runs
    /// newest-first across `log`, reusing the verified-fresh `exists` cache so
    /// already-checked paths pay no extra `stat` syscalls and mutating only
    /// items whose chips or labels actually changed.
    pub async fn annotate(&mut self, home: &Path, log: &mut ItemLog, cwd: Option<&str>, citations_of: FileCitations) {
        let mut over = false;
        if log.moved_from() < self.upto {
            match log.moved_annotatable() {
                true => over = true,
                false => self.upto = log.moved_from(),
            }
        }
        let answers_moved = self.answers_moved().await;
        let full_reset = over || self.upto > log.len() || self.cwd.as_deref() != cwd || answers_moved;

        if !full_reset && !self.exhausted {
            // Fast path: earlier items were never budget-capped, so try
            // annotating only the new suffix newest-first.
            for index in (self.upto..log.len()).rev() {
                let Some(item) = log.get(index) else { continue };
                if let Some(change) = self.look(home, item, cwd, citations_of, None).await {
                    change.apply(log.annotate_mut(index));
                }
            }
            if !self.exhausted || self.upto == 0 {
                self.upto = log.len();
                return;
            }
            // The new suffix crossed the budget ceiling: re-walk newest-first
            // across the whole log, reusing the fresh `exists` answers.
        } else if !full_reset && self.exhausted {
            let has_new_annotatable = (self.upto..log.len()).any(|i| log.get(i).is_some_and(TranscriptItem::is_annotatable));
            if !has_new_annotatable {
                self.upto = log.len();
                return;
            }
        }

        // Reuse the previous `exists` answers only when we just verified none
        // of them moved on disk.
        let cached = (!answers_moved).then(|| std::mem::take(&mut self.exists));
        *self = Self::new();
        self.cwd = cwd.map(str::to_owned);

        for index in (0..log.len()).rev() {
            let Some(current) = log.get(index) else { continue };
            let written = current.as_transcribed();
            if !written.is_annotatable() {
                continue;
            }
            let change = self.look(home, written, cwd, citations_of, cached.as_ref()).await;
            match change {
                Some(change) => {
                    let mut next = written.clone();
                    change.apply(&mut next);
                    if current.files != next.files || current.text != next.text || !current.is_annotated() {
                        *log.annotate_mut(index) = next;
                    }
                }
                None => {
                    if current.is_annotated() {
                        let written = written.clone();
                        *log.annotate_mut(index) = written;
                    }
                }
            }
        }
        self.upto = log.len();
    }

    /// Whether any path looked at is not what it was then: one `stat` each,
    /// all on one blocking thread.
    async fn answers_moved(&self) -> bool {
        if self.exists.is_empty() {
            return false;
        }
        let looked: Vec<(PathBuf, bool)> = self.exists.iter().map(|(path, was)| (path.clone(), *was)).collect();
        tokio::task::spawn_blocking(move || {
            looked
                .iter()
                .any(|(path, was)| std::fs::metadata(path).map(|meta| meta.is_file()).unwrap_or(false) != *was)
        })
        .await
        .unwrap_or(true)
    }

    /// The chips `item` gets, and the citations their labels replace, when it
    /// gets any. The paths it looks at are spent from the budget.
    async fn look(
        &mut self,
        home: &Path,
        item: &TranscriptItem,
        cwd: Option<&str>,
        citations_of: FileCitations,
        cached: Option<&HashMap<PathBuf, bool>>,
    ) -> Option<Change> {
        if !item.is_annotatable() {
            return None;
        }
        let cwd = cwd.map(Path::new);
        let citations = citations_of(&item.text);
        let candidates = candidate_paths_with_citations(&item.text, &citations);
        let mut seen: HashSet<PathBuf> = item.files.iter().flatten().map(|file| PathBuf::from(&file.path)).collect();
        let existing_count = seen.len();
        let mut found: Vec<FileRef> = Vec::new();
        for candidate in candidates {
            if existing_count + found.len() >= MAX_FILES_PER_ITEM {
                break;
            }
            let Some(absolute) = resolve_within_home(home, &candidate, cwd) else {
                continue;
            };
            if !seen.insert(absolute.clone()) {
                continue;
            }
            let is_file = match self.exists.get(&absolute) {
                Some(known) => *known,
                None => {
                    if self.budget == 0 {
                        self.exhausted = true;
                        continue;
                    }
                    self.budget -= 1;
                    let is_file = match cached.and_then(|map| map.get(&absolute)) {
                        Some(&known) => known,
                        None => tokio::fs::metadata(&absolute).await.map(|m| m.is_file()).unwrap_or(false),
                    };
                    self.exists.insert(absolute.clone(), is_file);
                    is_file
                }
            };
            if is_file {
                found.push(FileRef {
                    name: absolute.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    path: absolute.to_string_lossy().into_owned(),
                });
            }
        }
        // Only replace a directive once its real file has a chip. Missing,
        // out-of-home and over-budget references remain visible, not erased.
        let mut labels = Vec::new();
        for citation in citations.into_iter().rev() {
            let Some(absolute) = resolve_within_home(home, &citation.path, cwd) else {
                continue;
            };
            let Some(file) = item.files.iter().flatten().chain(&found).find(|file| Path::new(&file.path) == absolute) else {
                continue;
            };
            let mut label = String::new();
            for c in file.name.chars() {
                if c.is_ascii_punctuation() {
                    label.push('\\');
                }
                label.push(c);
            }
            labels.push((citation.range, label));
        }
        (!found.is_empty() || !labels.is_empty()).then_some(Change { found, labels })
    }
}

/// What the annotation does to one item: the chips it adds, and the citations
/// their labels replace, the last first.
struct Change {
    found: Vec<FileRef>,
    labels: Vec<(Range<usize>, String)>,
}

impl Change {
    fn apply(self, item: &mut TranscriptItem) {
        if !self.found.is_empty() {
            item.keep_transcribed();
            item.files.get_or_insert_with(Vec::new).extend(self.found);
        }
        for (range, label) in self.labels {
            item.keep_transcribed();
            item.text.replace_range(range, &label);
        }
    }
}

#[cfg(test)]
mod tests;
