//! Web terminals: PTYs the browser drives over a websocket.
//!
//! The engine lives here; the websocket and the four REST routes live in
//! [`routes`].
//!
//! # Where the pty lives
//!
//! Not here. Each terminal is a detached [`droppen_pty`] process that owns
//! the pty and the shell; this module owns a unix-socket link to it, a byte
//! offset into its output, and the browser-facing replay buffer. That is the
//! whole of "restart survival": the server can die and come back, and the only
//! thing it has to rebuild is state it can read off the instance directory.
//!
//! The wire the browser speaks is bare text frames of output out and
//! `{"type":"input"|"resize"}` JSON in, plus the four REST routes; the shim is
//! invisible on that wire except in two deliberate places: where output was
//! genuinely lost the client sees a counted [`droppen_pty::gap_note`]
//! rather than a seamless-looking splice, and where the link to a shim is down
//! it is told so rather than being left typing into a screen frozen at whenever
//! that link last worked.
//!
//! # Shape
//!
//! * one tokio task per terminal (`LinkTask::run`) owning the link, the 16 ms output
//!   coalescing, the exit note and the reaping timer;
//! * everything touched from more than one place ([`Replay`], the listener set,
//!   the title) sits behind its own small mutex;
//! * keystrokes and resizes go out as frames on an unbounded channel, so a
//!   handler never waits on a socket.
//!
//! Fan-out is a `Vec` of unbounded senders rather than a `tokio::sync::broadcast`,
//! deliberately: a broadcast drops frames for a client that falls behind, and a
//! terminal stream cannot be re-derived from a later frame the way the session
//! feed's can.

mod entry;
mod link;
mod registry;
mod routes;

use std::collections::BTreeMap;
#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
#[cfg(test)]
use std::sync::{Mutex, Weak};
use std::time::Duration;

use gotcha::Schematic;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use tokio::sync::{mpsc, watch};
#[cfg(test)]
use tokio::time::Instant;
#[cfg(test)]
use tokio_util::sync::CancellationToken;

use droppen_http::openapi_ext::Optional;
#[cfg(test)]
use droppen_instance::instance::InstanceDirs;
#[cfg(test)]
use droppen_instance::paths::Paths;
#[cfg(test)]
use droppen_pty as shim;
#[cfg(test)]
use droppen_pty::client;
#[cfg(test)]
use droppen_pty::proto::{self, Frame};
#[cfg(test)]
use droppen_pty::sidecar::Sidecars;

pub use entry::Attachment;
#[cfg(any(test, doc))]
use entry::Replay;
#[cfg(test)]
use entry::{Entry, Listeners, ReplayTextExt, Utf8CarryExt};
#[cfg(doc)]
use link::reap_killed;
#[cfg(test)]
use link::{start_link, Ingested, LinkTask};
pub use registry::Registry;
#[cfg(test)]
use registry::{default_title, terminal_env};
pub use routes::TerminalsState;

/// How much output a (re)connecting client is repainted with.
const BUFFER_CAP: usize = 200 * 1024;
/// The pty emits many tiny chunks under load; coalescing them into one websocket
/// frame per interval keeps fast scrollers from flooding the client. The
/// interval throttles rather than delays: output after a quiet interval goes
/// out at once (a keystroke's echo does not wait 16 ms — on a direct path that
/// wait would be most of the echo time), and only what follows within the
/// interval is held for the next frame.
const FLUSH_INTERVAL: Duration = Duration::from_millis(16);
/// Past this much buffered output, flush immediately instead of waiting.
const FLUSH_CAP: usize = 64 * 1024;
/// How long an exited terminal stays attachable so clients see the exit note.
const REAP_AFTER: Duration = Duration::from_secs(10);
/// What every client sees when the process is gone.
const EXIT_NOTE: &str = "\r\n[process exited]\r\n";
/// What replaces the replay buffer when a wizard scrubs it.
const CLEARED_NOTE: &str = "\r\n[scrollback cleared: it held a credential]\r\n";
/// The terminal type every shell is told it is talking to.
const TERM: &str = "xterm-256color";
/// How much output may sit in one client's queue before it is disconnected.
///
/// The fan-out never *drops* a chunk — a terminal stream cannot be re-derived
/// from a later frame the way the session feed's can — so the only way to stop
/// a browser tab that has stopped reading from growing the server's heap without
/// bound is to stop serving it.
const LISTENER_QUEUE_CAP: usize = 4 * 1024 * 1024;
/// What a client that could not keep up sees before its socket closes.
pub const SLOW_NOTE: &str = "\r\n[client too slow]\r\n";
/// How many terminals may exist at once, exited-but-unreaped ones included.
///
/// Each one costs a pty, a shim process and up to [`BUFFER_CAP`] of replay, so a
/// client that loops on `POST /api/terminals` should hit a refusal rather than
/// the fd limit.
///
/// Public so the tests can pin the cap the create path and [`Registry::readopt_all`]
/// share, rather than restating the number and drifting from it.
pub const MAX_TERMINALS: usize = 64;
/// How long a freshly spawned shim is given to bind its socket.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long adoption waits for the repaint it asked for before listing the
/// terminal anyway.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long boot waits for the whole instance directory to be re-adopted.
///
/// One budget for all of them rather than one each, because this runs before the
/// listener is bound. A shim that has wedged costs a handshake timeout and then
/// a snapshot timeout before adoption gives up on it, so ten of them, one after
/// another, was minutes of a server that had not started answering yet.
const READOPT_BUDGET: Duration = Duration::from_secs(10);
/// The first and last delays of the reconnect backoff.
const RECONNECT_MIN: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(10);
/// How long a killed terminal's tombstone is waited for before the sidecars are
/// swept anyway.
const TOMBSTONE_GRACE: Duration = Duration::from_secs(3);
/// How long a killed terminal's link task is given, once the tombstone is
/// there, to receive the shim's exit frame before [`reap_killed`] stops it.
///
/// The shim allows its reader half a second to drain the pty between the two
/// (`droppen_pty::child::DRAIN_GRACE`); this leaves room for a busy machine on
/// top of that.
const EXIT_FRAME_GRACE: Duration = Duration::from_secs(2);

/// A live terminal, as the API describes it.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct TerminalInfo {
    /// Opaque id; also the websocket path segment.
    pub id: String,
    /// Display name, defaulted and renameable.
    pub title: String,
    /// Working directory the shell started in.
    pub cwd: String,
    /// When it was created, ISO-8601.
    pub created_at: String,
}

/// The `GET /api/terminals` response.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct TerminalList {
    /// Every terminal whose process is still running.
    pub terminals: Vec<TerminalInfo>,
}

/// The `POST /api/terminals` body.
#[derive(Debug, Clone, Default, Serialize, Deserialize, Schematic)]
pub struct TerminalCreate {
    /// Working directory; defaults to the home directory.
    #[serde(default)]
    pub cwd: Optional<String>,
    /// Display name; defaults to `terminal N`.
    #[serde(default)]
    pub title: Optional<String>,
}

/// The `PATCH /api/terminals/{id}` body.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct TerminalRename {
    /// The new display name.
    pub title: String,
}

/// A scanner watching a terminal's raw output.
pub type DataHook = Box<dyn Fn(&str) + Send + Sync>;

/// A one-shot notification that a terminal's process is gone.
pub type ExitHook = Box<dyn FnOnce(i32) + Send>;

/// Why a terminal could not be created.
#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    /// The requested working directory escapes the home directory.
    #[error("path is outside the home directory")]
    Path,
    /// The shim could not be spawned, or would not answer.
    #[error("cannot start terminal")]
    Spawn,
    /// [`MAX_TERMINALS`] are already registered.
    #[error("too many terminals")]
    TooMany,
}

/// A terminal running something other than the user's login shell.
///
/// Internal on purpose: the REST create endpoint stays `{cwd, title}` so no
/// client can ask the server to run an arbitrary command. The account wizards
/// use this to put a `claude` sub-command on screen, and the resulting terminal
/// is an ordinary one — it lists, attaches, resizes and survives a restart
/// exactly like a shell terminal.
pub struct CreateSpec {
    /// Program to run.
    pub command: String,
    /// Arguments, not including `argv[0]`.
    pub args: Vec<String>,
    /// The complete environment; defaults to the scrubbed shell environment.
    pub env: Option<BTreeMap<String, String>>,
    /// Working directory; defaults to the home directory.
    pub cwd: Option<String>,
    /// Display name; defaults to `terminal N`.
    pub title: Option<String>,
    /// Raw pty output, before the flush coalescing — for output scanners.
    pub on_data: Option<DataHook>,
    /// Fires exactly once, on a natural exit or on [`Registry::kill_terminal`].
    pub on_exit: Option<ExitHook>,
    /// A pty size the server picks and no client may change.
    ///
    /// A pty is normally exactly as wide as the browser pane attached to it,
    /// which is the right answer for a terminal a person is typing into. It is
    /// the wrong answer for one a *scanner* is reading: the CLIs hard-wrap at the
    /// terminal width, so a phone-sized pane cuts every long value the wizard
    /// prints — a token included — into lines, and a value read back off the
    /// screen is then a value with a line break in the middle of it.
    ///
    /// So the size goes to the shim, which passes it to `openpty` *before* the
    /// child is spawned, and resize requests from clients are ignored for as long
    /// as the terminal lives. Widening it afterwards would not do: a child reads
    /// its width at startup, and by the time a resize lands it has already
    /// wrapped whatever it printed first.
    pub size: Option<(u16, u16)>,
}

impl std::fmt::Debug for CreateSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateSpec")
            .field("command", &self.command)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

impl CreateSpec {
    /// A spec that runs `command` with no arguments and every default.
    pub fn new(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            command: command.into(),
            args,
            env: None,
            cwd: None,
            title: None,
            on_data: None,
            on_exit: None,
            size: None,
        }
    }
}

/// What arrives on one attached client's queue.
#[derive(Debug, Clone)]
pub enum Chunk {
    /// Output to paint.
    Data(Arc<str>),
    /// This client fell too far behind and is being disconnected.
    TooSlow,
}

#[cfg(test)]
mod tests;
