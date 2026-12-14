//! Turn submission framing and disconnected-process watch loop for
//! [`super::driver::Driver`].

use std::time::Duration;

use droppen_base::procs;
use droppen_provider::common::QueueOutcome;
use droppen_provider::{InjectError, PermissionOutcome};

use super::approval::resolve_turn_approval_policy;
use super::driver::Driver;
use super::protocol::{write, Request, StoredParams, TurnStartOnThread, TurnSteerParams};
use super::Cmd;

impl Driver {
    /// Write a `turn/start` or `turn/steer` request to Codex, resolving
    /// `approvalPolicy` and `approvalsReviewer` against
    /// `self.state.granular_supported` and the turn's effective sandbox policy.
    pub(super) async fn write_turn_submission(
        &mut self,
        index: usize,
        steer: bool,
        id: &str,
    ) -> Result<(), InjectError> {
        let message = &self.state.queue[index];
        let thread_id = self.record.session_id.as_str();
        if steer {
            let request = Request {
                id,
                method: "turn/steer",
                params: TurnSteerParams {
                    thread_id,
                    expected_turn_id: self.state.active.as_deref(),
                    input: &message.params["input"],
                    client_user_message_id: &message.id,
                },
            };
            write(&mut self.link, &request).await
        } else {
            let approval_policy =
                resolve_turn_approval_policy(self.state.granular_supported, &message.params, &self.state.settings);
            let approvals_reviewer = self.state.granular_supported.then_some("user");
            let request = Request {
                id,
                method: "turn/start",
                params: TurnStartOnThread {
                    params: StoredParams(&message.params),
                    approval_policy,
                    approvals_reviewer,
                    thread_id,
                    client_user_message_id: &message.id,
                },
            };
            write(&mut self.link, &request).await
        }
    }

    /// Keep the session claim while a disconnected Codex process is still alive
    /// so no replacement spawns beside an orphan, answering incoming commands
    /// honestly while waiting.
    pub(super) async fn wait_disconnected_process(&mut self) {
        while procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) {
            match tokio::time::timeout(Duration::from_secs(2), self.rx.recv()).await {
                Ok(Some(Cmd::Interrupt(_))) => self.link.kill_claude(libc::SIGTERM),
                Ok(Some(Cmd::Deliver(_, _, reply))) => {
                    let _ = reply.send(Err(InjectError::message(
                        "Codex connection lost; restart the server to reattach",
                    )));
                }
                Ok(Some(Cmd::Archive(reply))) => {
                    let _ = reply.send(Err(InjectError::message(
                        "Codex connection lost; restart the server to reattach before archiving",
                    )));
                }
                Ok(Some(Cmd::Queue { reply, .. })) => {
                    let _ = reply.send(QueueOutcome::Unreachable);
                }
                Ok(Some(Cmd::Retire(reply))) => {
                    let _ = reply.send(Err(InjectError::message(
                        "Codex connection lost; restart the server to reattach",
                    )));
                }
                Ok(Some(Cmd::RefreshMcp)) => {}
                Ok(Some(Cmd::RespondPermission { respond, .. })) => {
                    let _ = respond.send(PermissionOutcome::Unreachable);
                }
                Ok(None) => break,
                Err(_) => {}
            }
        }
    }
}
