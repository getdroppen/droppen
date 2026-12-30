//! What a server's test sets up of the ACP agents that production code
//! writes only through the agents' routes: an agent's configuration, which
//! they change under the spawn gate, and its last check. Only built for tests
//! and with the `test-support` feature.

use std::path::Path;

use droppen_instance::paths::Paths;

use crate::agents::{AcpAgent, AcpAgentRegistry, AcpAgentUpdate, AcpCheck};
use crate::Acp;

/// Synchronization control returned by [`pause_next_unarchive_after_hard_link`].
pub struct HardLinkMovePause {
    /// Fires once the blocking move thread has created the destination hard link
    /// and paused right before unlinking the archived source path.
    pub entered: tokio::sync::oneshot::Receiver<()>,
    /// Unblocks the paused blocking thread so it finishes unlinking the source path.
    pub release: std::sync::mpsc::Sender<()>,
}

pub(crate) struct HardLinkMoveGate {
    entered: tokio::sync::oneshot::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

impl HardLinkMoveGate {
    pub(crate) fn pair() -> (Self, HardLinkMovePause) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        (
            Self {
                entered: entered_tx,
                release: release_rx,
            },
            HardLinkMovePause {
                entered: entered_rx,
                release: release_tx,
            },
        )
    }

    /// Execute the fallback `hard_link` + source-unlink move on a blocking
    /// thread, pausing deterministically between creating `to` and unlinking
    /// `from` so tests can abort the outer request future while the OS thread
    /// is still in flight.
    pub(crate) async fn run(self, from: &Path, to: &Path) -> std::io::Result<()> {
        let from = from.to_path_buf();
        let to = to.to_path_buf();
        tokio::task::spawn_blocking(move || {
            std::fs::hard_link(&from, &to)?;
            let _ = self.entered.send(());
            let _ = self.release.recv();
            match std::fs::remove_file(&from) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        })
        .await
        .map_err(|error| std::io::Error::other(format!("rename task failed: {error}")))?
    }
}

/// Arm a one-shot blocking pause between `hard_link` and source `remove_file`
/// for the next ACP unarchive on `provider`.
pub fn pause_next_unarchive_after_hard_link(provider: &Acp) -> HardLinkMovePause {
    provider.runs().arm_unarchive_move_pause()
}

/// Configure the agent `id` under `paths` as `patch` says, as the routes do
/// under the gate: for a test that needs an agent on file before anything
/// runs.
pub fn configure(paths: &Paths, id: &str, patch: &AcpAgentUpdate) -> Result<AcpAgent, String> {
    AcpAgentRegistry::of(paths).update(id, patch)
}

/// Keep `check` as the agent `id`'s last check under `paths`, as the check
/// route does: for a test that needs one on file. `false` when there is no
/// such agent, or the check was not kept.
pub fn record_check(paths: &Paths, id: &str, check: &AcpCheck) -> bool {
    let agents = AcpAgentRegistry::of(paths);
    agents.get(id).is_some_and(|agent| agent.record_check(&agents, check))
}
