//! Sync checkpoint plan builders, CLI version probing, and time/id formatting helpers.

use std::collections::BTreeMap;
use std::time::Duration;

use droppen_base::time::now_ms_u64;
use droppen_proto::record::{StreamId, FMT_FEED_V1, FMT_INDEX_V1, FMT_STATUS_V1};

use super::content::{self, SessionCursor};
use super::retention;
use super::source::{Fingerprints, Items, Transcript};
use super::store::{PageRef, Row};
use super::writer::{PageSpec, Plan, Step};

/// How [`session_plan`] handles the stream's link and prior manifest pages.
/// A fresh link (`Rebase`) never reuses pages from the previous manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionPlanMode {
    /// Keep the existing link and reuse unchanged pages from the last manifest.
    Compact,
    /// Keep the existing link and upload all pages fresh without reusing prior ones.
    CompactFresh,
    /// Mint a fresh link and upload all pages fresh without reusing prior ones.
    Rebase,
}

impl SessionPlanMode {
    fn fresh_link(self) -> bool {
        matches!(self, Self::Rebase)
    }

    fn reuse_pages(self) -> bool {
        matches!(self, Self::Compact)
    }
}

/// Parameters for [`session_plan`].
#[derive(Debug, Clone, Copy)]
pub(super) struct SessionPlanRequest<'a> {
    pub(super) sig: &'a str,
    pub(super) start: usize,
    pub(super) upto: u64,
    pub(super) mode: SessionPlanMode,
    pub(super) cutoff: Option<u64>,
    pub(super) epoch: Option<u32>,
}

/// The pages of a session's copy, standing at `req.upto`: its items from
/// `req.start` on — or from later, past the entries older than `req.cutoff` (the
/// retention window), after a window-start page
/// ([`content::window_body`]) — reusing the last manifest's unchanged
/// pages when `req.mode` is [`SessionPlanMode::Compact`]. A page all of whose
/// entries the window leaves out is dropped from the head; every later one is
/// kept as it is (pages are content-addressed: nothing is uploaded again), so
/// the copy may start a little before `req.cutoff`. Also: the item the copy now
/// starts at. `req.epoch`: the machine key new pages are sealed under (pages of
/// another are not reused).
pub(super) fn session_plan(row: &Row, transcript: &dyn Transcript, req: SessionPlanRequest<'_>) -> (Plan, usize) {
    let fresh_link = req.mode.fresh_link();
    let reuse = req.mode.reuse_pages();
    let chain = transcript.chain();
    let items = transcript.items();
    let len = transcript.len();
    let times = content::item_times(items);
    let k = req.cutoff.map_or(0, |c| retention::window_start(&times, c)).max(req.start).min(len);
    let same_epoch = req.epoch == Some(row.epoch);
    let old: Vec<&PageRef> = if reuse && same_epoch {
        row.pages.iter().filter(|p| !p.window).collect()
    } else {
        Vec::new()
    };
    let first = retention::first_kept(&old, k);
    let base = match old.get(first) {
        Some(p) if p.from >= req.start && p.from <= k => p.from,
        _ => k,
    };
    let mut pages = Vec::new();
    let mut state_bytes = 0i64;
    if base > content::session_start(len) {
        // The retention window, not the item cap, says where the copy
        // starts: the window-start page goes first.
        let fp = chain.at(base).unwrap_or_default();
        match row.pages.iter().find(|p| p.window) {
            Some(p) if reuse && same_epoch && p.from == base && p.fp == fp => pages.push(PageSpec::Reuse(p.clone())),
            _ => {
                let body = content::window_body(base, retention::newest(&times[..base]), chain);
                state_bytes += body.len() as i64;
                pages.push(PageSpec::New {
                    body,
                    from: base,
                    to: base,
                    fp,
                    last_ms: None,
                    window: true,
                });
            }
        }
    }
    let mut at = base;
    for page in &old[first..] {
        let unchanged = page.from == at && page.to <= len && page.to > page.from && chain.at(page.to).is_some_and(|fp| fp == page.fp);
        if !unchanged {
            break;
        }
        pages.push(PageSpec::Reuse((*page).clone()));
        at = page.to;
    }
    let mut from = at;
    for (to, body) in content::session_bodies(items, at, len, chain) {
        state_bytes += body.len() as i64;
        pages.push(PageSpec::New {
            body,
            from,
            to,
            fp: chain.at(to).unwrap_or_default(),
            last_ms: retention::newest(&times[from.min(to)..to]),
            window: false,
        });
        from = to;
    }
    let plan = Plan {
        fmt: FMT_FEED_V1,
        pages,
        upto: req.upto,
        fresh_link,
        cursor: SessionCursor::at(base, len, chain, req.sig).encode(),
        state_bytes,
        rows: None,
    };
    (plan, base)
}

pub(super) fn session_steps(transcript: &dyn Transcript, start: usize, from: usize, len: usize, chain: &dyn Fingerprints, sig: &str) -> Vec<Step> {
    content::session_bodies(transcript.items(), from, len, chain)
        .into_iter()
        .map(|(end, body)| Step {
            fmt: FMT_FEED_V1,
            body,
            cursor: SessionCursor::at(start, end, chain, sig).encode(),
            diff: None,
        })
        .collect()
}

pub(super) fn index_plan(rows: &BTreeMap<String, String>, upto: u64, fresh_link: bool) -> Plan {
    let all: Vec<(String, String)> = rows.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let bodies = content::index_bodies(&all, &[], true, now_ms_u64());
    let state_bytes = bodies.iter().map(|(b, ..)| b.len() as i64).sum();
    Plan {
        fmt: FMT_INDEX_V1,
        pages: bodies.into_iter().map(|(body, ..)| PageSpec::body(body)).collect(),
        upto,
        fresh_link,
        cursor: String::new(),
        state_bytes,
        rows: Some(all),
    }
}

pub(super) fn status_plan(body: &[u8], upto: u64, fresh_link: bool) -> Plan {
    Plan {
        fmt: FMT_STATUS_V1,
        pages: if body.is_empty() {
            Vec::new()
        } else {
            vec![PageSpec::body(body.to_vec())]
        },
        upto,
        fresh_link,
        cursor: String::from_utf8_lossy(body).into_owned(),
        state_bytes: body.len() as i64,
        rows: None,
    }
}

/// `<cli> --version`, first line, if it answers within a few seconds.
pub(super) async fn cli_version(cli: &str) -> Option<String> {
    let run = tokio::process::Command::new(cli)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(5), run).await.ok()?.ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next()?.trim();
    (!line.is_empty() && line.len() < 100).then(|| line.to_string())
}

/// Where a session's copy starts: past the newest [`content::MAX_ITEMS`],
/// and past the entries older than `cutoff` (the retention window) — and
/// whether it is the window that says so.
pub(super) fn copy_start(items: &dyn Items, cutoff: Option<u64>) -> (usize, bool) {
    let cap = content::session_start(items.len());
    let k = cutoff.map_or(0, |c| retention::window_start(&content::item_times(items), c));
    (cap.max(k), k > cap)
}

/// An ISO-8601 time as ms since the epoch.
pub(super) fn iso_ms(stamp: &str) -> Option<u64> {
    droppen_base::time::parse_iso(stamp)
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
}

pub(super) fn ms_iso(ms: u64) -> String {
    droppen_base::time::iso8601(std::time::UNIX_EPOCH + Duration::from_millis(ms))
}

pub(super) fn short(stream: &StreamId) -> String {
    droppen_base::text::hex(&stream.0[..4])
}
