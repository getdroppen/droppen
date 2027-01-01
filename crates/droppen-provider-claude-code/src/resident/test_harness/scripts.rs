//! Fake `claude` CLI scripts, process recipes, and adoption/witness
//! fixtures for the resident test harness.

use std::path::Path;
use std::time::Duration;

use droppen_base::process_env::Env;
use droppen_provider::children;

#[cfg(doc)]
use super::super::{ClaudeCodeRuns, Driver, TRANSCRIPT_SETTLES_AFTER};
use super::super::{Fingerprint, Hold, Queued, Recipe, BOOT_RETIRE_CONCURRENCY, CLOSE_GRACE, DEFAULT_STALE_ARCHIVED, RETIRE_TERM_GRACE};
use super::SESSION;
#[cfg(doc)]
use super::{until, Harness, NEVER_SETTLES};

/// The bounded wait every fake CLI in here uses to sit on `$GO`, prepended
/// to every script [`Harness::build`] writes.
///
/// A stub that outlives its test is not a slow test, it is a fork bomb. The
/// harness' `tempdir` goes with the panic, `$GO` can then never appear, and
/// a reparented `sh` polls a path that no longer exists at fifty spawns a
/// second for as long as the machine stays up. Enough of them and the box
/// stops resolving user names. So the wait is bounded twice over:
///
/// * it gives up the instant the directory holding `$GO` is gone, which is
///   the leak exactly — the release file cannot arrive from a `tempdir`
///   that has been removed, so there is nothing left to wait for; and
/// * it gives up after thirty seconds regardless, which covers the case
///   [`Drop`] cannot — a test binary killed outright never unwinds, so the
///   directory survives and the anchor above never fires.
///
/// `await_file` waits the same way, bounded the same way, on a file the test
/// drops in that directory ([`Harness::nudge`]).
///
/// Thirty seconds for both: `$GO` gates a whole turn, and a fake that
/// watches for a nudge from the background starts with the process, so it
/// waits through every step the test takes before the nudge. [`until`]
/// allows each of those ten seconds, which a loaded machine uses, and a cap
/// near them would race them for which failure gets reported. Giving up
/// *exits* rather than falling through, and with a code no test expects, so
/// a genuine hang still fails loudly instead of passing quietly.
pub(in crate::resident) const WAIT_GUARD: &str = r#"
GO_DIR=$(dirname "$GO")
await_go() {
  n=0
  while [ ! -f "$GO" ]; do
[ -d "$GO_DIR" ] || exit 97
[ "$n" -lt 1500 ] || exit 97
sleep 0.02
n=$((n + 1))
  done
}
await_file() {
  n=0
  while [ ! -f "$GO_DIR/$1" ]; do
[ -d "$GO_DIR" ] || exit 97
[ "$n" -lt 1500 ] || exit 97
sleep 0.02
n=$((n + 1))
  done
}
"#;

/// The lines a real claude writes before it will take anything.
///
/// Two of the three are the point. `hook_started` comes *before* `init`, so
/// a driver that took the first line as the handshake would already be
/// wrong; and the junk line proves the tolerant parse, since a reader that
/// refused it would never reach the init behind it.
pub(in crate::resident) fn preamble() -> String {
    [
        r#"printf '%s\n' '{"type":"system","subtype":"hook_started"}'"#.to_string(),
        r#"printf '%s\n' 'this line is not json'"#.to_string(),
        format!(r#"printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{SESSION}"}}'"#),
    ]
    .join("\n")
}

/// The ordinary body: log every message, hold the turn until released.
pub(in crate::resident) fn hold_until_released() -> &'static str {
    r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  case "$line" in
*control_request*) : ;;
*) await_go
   rm -f "$GO"
   printf '%s\n' '{"type":"assistant","message":{}}'
   printf '%s\n' '{"type":"result","subtype":"success","is_error":false}' ;;
  esac
done
"#
}

/// The CLI that runs a turn of its own when a background task finishes.
///
/// The production sequence, one step per file the test touches: a subagent's
/// stream is forwarded while the session sits between turns, then the
/// notification wakes the main agent and it runs a whole turn — `init`, an
/// assistant message of its own, `result` — with nothing on stdin to have
/// started it. See [`Driver::on_speech`].
///
/// Written as a subshell beside the ordinary read loop because that is
/// exactly what the real thing is: output arriving when nothing has been
/// asked for. The two never print at the same time — the loop only answers a
/// prompt, and no prompt can be delivered until the woken turn's `result`
/// has gone out — so the interleaving one shared pipe would allow cannot
/// happen here.
///
/// Each step ends with a `background_tasks_changed` the driver visibly acts
/// on, so a test can wait for "everything up to here has been read" instead
/// of sleeping and hoping. Every wait is bounded: a test that fails halfway
/// leaves no subshell polling a `tempdir` that has gone.
pub(in crate::resident) fn wakes_itself_for_a_finished_task() -> String {
    format!(
        r#"
dir=$(dirname "$GO")
await() {{ n=0; while [ ! -f "$dir/$1" ] && [ "$n" -lt 400 ]; do [ -d "$dir" ] || exit 97; sleep 0.02; n=$((n + 1)); done; }}
(
  await subagent
  printf '%s\n' '{{"type":"system","subtype":"task_progress","task_id":"t1"}}'
  printf '%s\n' '{{"type":"assistant","parent_tool_use_id":"toolu_child","message":{{"model":"claude-opus-5"}}}}'
  printf '%s\n' '{{"type":"user","parent_tool_use_id":"toolu_child","message":{{}}}}'
  printf '%s\n' '{{"type":"system","subtype":"background_tasks_changed","tasks":[{{"task_id":"t1"}}]}}'
  await wake
  printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{SESSION}"}}'
  printf '%s\n' '{{"type":"system","subtype":"background_tasks_changed","tasks":[]}}'
  await speak
  printf '%s\n' '{{"type":"assistant","message":{{"model":"claude-fable-5"}}}}'
  await finish
  printf '%s\n' '{{"type":"result","subtype":"success","is_error":false}}'
) &
{}
"#,
        hold_until_released()
    )
}

/// Put a `claude` in `bin` that a real spawn will find and run.
pub(in crate::resident) fn write_claude(bin: &Path, body: &str) {
    let path = bin.join("claude");
    std::fs::write(&path, body).expect("fake claude");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
}

/// A recipe whose environment can actually start the `claude` in `bin`, with
/// the auto-compact window its fingerprint names in it, as an account's
/// launch puts it there on the send path.
pub(in crate::resident) fn recipe(bin: &Path, spawns: &Path, after: &Path, fingerprint: Fingerprint) -> Recipe {
    let mut env = Env::new();
    env.insert("PATH".into(), format!("{}:/bin:/usr/bin", bin.display()));
    env.insert("SPAWNS".into(), spawns.to_string_lossy().into_owned());
    env.insert("AFTER".into(), after.to_string_lossy().into_owned());
    env.insert("REFUSE".into(), bin.join("refuse").to_string_lossy().into_owned());
    if let Some(window) = fingerprint.compact_window {
        env.insert(droppen_accounts::store::CLAUDE_AUTO_COMPACT_WINDOW_ENV.into(), window.to_string());
    }
    Recipe {
        args: vec![],
        env,
        workdir: Some(bin.to_path_buf()),
        fingerprint,
    }
}

/// The `claude` a respawn finds on the recipe's `PATH`, by default.
///
/// The same handshake as [`preamble`] and the same one-result-per-line body,
/// plus the two things a recovery test has to be able to see: which argv the
/// driver chose — `--resume`, or `--resume --fork-session` — and which id the
/// replacement answered under. A `--fork-session` announces a *different* id,
/// because that is exactly what the real CLI does and what makes the second
/// rung worth having.
pub(in crate::resident) fn replacement_claude(session: &str, forked: &str) -> String {
    format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$SPAWNS"
[ -f "$REFUSE" ] && exit 91
answer='{session}'
case "$*" in *--fork-session*) answer='{forked}' ;; esac
printf '%s\n' '{{"type":"system","subtype":"hook_started"}}'
printf '{{"type":"system","subtype":"init","session_id":"%s"}}\n' "$answer"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$AFTER"
  case "$line" in
*control_request*) : ;;
*) printf '%s\n' '{{"type":"result","subtype":"success","is_error":false}}' ;;
  esac
done
"#
    )
}

/// What a harness' driver is told it inherited.
///
/// One argument rather than three because [`Harness::build`] already takes
/// as many as anything should, and because the three only ever vary
/// together: they are the whole of what [`ClaudeCodeRuns::attached`]
/// reconstructs from a journal record.
/// What a replayed background task has left on disk to be believed by.
///
/// The distinction the last three draw is the whole point of reading a
/// directory's *entries*: claude creates a transcript when a background
/// agent starts and then streams into it for as long as the agent runs, so
/// a directory whose mtime is minutes old routinely holds a file written a
/// second ago. A probe that reads only the directory calls that quiet.
#[derive(Clone, Copy)]
pub(in crate::resident) enum Witness {
    /// Nothing was written anywhere: the task is a ghost.
    None,
    /// A transcript written now, in a directory created now — a task that
    /// started moments before the attach.
    Fresh,
    /// A transcript written now, in a directory last touched long ago — a
    /// task that started minutes ago and is still streaming. The live case
    /// this harness exists to pin down.
    StreamingIntoAnOldDirectory,
    /// A transcript and a directory both long untouched: the agent is gone.
    Stale,
    /// No transcript at all, and a task output file written now — a
    /// background *command*, which writes nothing under `subagents/`.
    TaskOutputOnly,
}

impl Witness {
    /// The shell that leaves this witness, run by the fake claude before it
    /// writes its history.
    ///
    /// `touch -t` backdates rather than sleeps: the quiet window is thirty
    /// seconds and no test may wait that long. Backdating the directory
    /// *after* the file is created is what makes the two differ at all —
    /// creating an entry is precisely what moves a directory's mtime, so the
    /// order is the test.
    pub(in crate::resident) fn script(self, subagents: &Path, tasks: &Path) -> String {
        const LONG_AGO: &str = "202001010000";
        let (dir, file) = (subagents.display(), "agent-ghost.jsonl");
        match self {
            Witness::None => String::new(),
            Witness::Fresh => format!("mkdir -p {dir} && printf '{{}}\\n' > {dir}/{file}\n"),
            Witness::StreamingIntoAnOldDirectory => format!("mkdir -p {dir} && printf '{{}}\\n' > {dir}/{file} && touch -t {LONG_AGO} {dir}\n"),
            Witness::Stale => format!(
                "mkdir -p {dir} && printf '{{}}\\n' > {dir}/{file} \
                 && touch -t {LONG_AGO} {dir}/{file} && touch -t {LONG_AGO} {dir}\n"
            ),
            Witness::TaskOutputOnly => {
                format!("mkdir -p {0} && printf 'working\\n' > {0}/ghost.output\n", tasks.display())
            }
        }
    }
}

pub(in crate::resident) struct Adoption {
    /// `Some(witness)` for a driver that finds history waiting for it,
    /// `None` for a fresh spawn; see [`Harness::start_attached`].
    pub(in crate::resident) attach: Option<Witness>,
    /// What the record says the running process was started with. `None` is
    /// a record from before the journal held a fingerprint.
    pub(in crate::resident) live: Option<Fingerprint>,
    /// The backlog the record was holding, as the journal kept it: no
    /// recipe, because a journal cannot carry an environment.
    pub(in crate::resident) queued: Vec<Queued>,
    /// The fingerprint of the recipe the driver holds, when it is not the
    /// default: a process started under an account, for the rotation tests.
    pub(in crate::resident) recipe: Option<Fingerprint>,
    /// The command-line settings of the recipe the driver holds: what a
    /// recovery respawn passes before the session selector's flags.
    pub(in crate::resident) recipe_args: Vec<String>,
    /// A queue the record says was held after a limit, as a server that
    /// restarted mid-hold finds it.
    pub(in crate::resident) hold: Option<Hold>,
    /// The shim's replay ring, when a test needs one small enough to lose
    /// the start of the history; `None` is the production size.
    pub(in crate::resident) ring: Option<usize>,
    /// What the session's transcript says when the driver attaches, written
    /// and backdated past [`TRANSCRIPT_SETTLES_AFTER`] — so the transcript is
    /// a witness the replay's settle really asks. Attach only.
    pub transcript: Option<String>,
    /// How often the driver reads the transcript for folded steers. Short
    /// by default, so a test watching for one sees it inside its own wait;
    /// [`NEVER_SETTLES`] for a test that has to show the feed's nudge alone
    /// is enough.
    pub(in crate::resident) absorb_poll: Duration,
    /// Idle grace period for this harness (`None` by default so unrelated tests
    /// stay resident indefinitely).
    pub(in crate::resident) resident_idle: Option<Duration>,
    /// Graceful stdin-EOF wait before escalating to `SIGTERM`.
    pub(in crate::resident) close_grace: Duration,
    /// Graceful `SIGTERM` wait before timing out and releasing the boot permit.
    pub(in crate::resident) retire_term_grace: Duration,
    /// Stale threshold for archived sessions stuck in turn/question.
    pub(in crate::resident) stale_archived_after: Duration,
    /// Boot retirement concurrency cap.
    pub(in crate::resident) boot_retire_concurrency: usize,
    /// Optional custom process table cache (for testing H1 fail-closed).
    pub(in crate::resident) process_cache: Option<children::ProcessTableCache>,
    /// Mark `SESSION` archived before the driver starts (simulating boot adoption
    /// of an already-archived session).
    pub(in crate::resident) archived: bool,
    /// Journal `turn_at` mark inherited by an adopted driver.
    pub(in crate::resident) pending_turn: Option<u64>,
    /// Optional crash-recovery backoff ladder override.
    pub(in crate::resident) recovery_backoff: Option<[Duration; 3]>,
}

impl Default for Adoption {
    /// A fresh spawn, whose settings are known because this driver chose
    /// them. Hand-written rather than derived precisely because the derived
    /// `None` would mean "unknown", which is a different test.
    fn default() -> Self {
        Adoption {
            attach: None,
            live: Some(Fingerprint::default()),
            queued: Vec::new(),
            recipe: None,
            recipe_args: Vec::new(),
            hold: None,
            ring: None,
            transcript: None,
            absorb_poll: Duration::from_millis(50),
            resident_idle: None,
            close_grace: CLOSE_GRACE,
            retire_term_grace: RETIRE_TERM_GRACE,
            stale_archived_after: DEFAULT_STALE_ARCHIVED,
            boot_retire_concurrency: BOOT_RETIRE_CONCURRENCY,
            process_cache: None,
            archived: false,
            pending_turn: None,
            recovery_backoff: None,
        }
    }
}

/// A CLI that thinks for as long as the test holds it: a count on stdout
/// and a subagent's line beside it, then — on `$GO` — the finished text,
/// its entry in the transcript and the `result`.
pub fn thinks_until_released() -> String {
    let said = r#"{"type":"assistant","uuid":"u-early","message":{"id":"msg_early","role":"assistant","content":[{"type":"text","text":"said once the think was done"}]}}"#;
    let entry = format!(
        r#"{{"type":"assistant","uuid":"u-early","message":{{"id":"msg_early","role":"assistant","content":[{{"type":"text","text":"said once the think was done"}}]}},"timestamp":"2026-10-10T00:00:02.000Z","cwd":"/tmp","sessionId":"{SESSION}"}}"#
    );
    format!(
        r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  case "$line" in
*control_request*) : ;;
*) printf '%s\n' '{{"type":"system","subtype":"thinking_tokens","estimated_tokens":40,"estimated_tokens_delta":40}}'
   printf '%s\n' '{{"type":"assistant","parent_tool_use_id":"toolu_child","uuid":"u-child","message":{{"content":[{{"type":"text","text":"a subagent"}}]}}}}'
   printf '%s\n' '{{"type":"system","subtype":"thinking_tokens","estimated_tokens":42,"estimated_tokens_delta":2}}'
   await_go
   rm -f "$GO"
   printf '%s\n' '{said}'
   printf '%s\n' '{entry}' >> "$TRANSCRIPT"
   printf '%s\n' '{{"type":"result","subtype":"success","is_error":false}}' ;;
  esac
done
"#
    )
}
