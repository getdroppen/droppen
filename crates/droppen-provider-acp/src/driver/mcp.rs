//! An ACP session's extra MCP servers given anew between turns
//! ([`Driver::renew_mcp`]): its process ended, or started anew with its
//! session reloaded.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use droppen_acp::launch::StartedAcp;
use droppen_provider::InjectError;
use droppen_sessions::Source;

use super::{current_mode, Cmd, Driver, Handle, Record, Unset};

impl Handle {
    /// Give the process its extra MCP servers anew, a change of them being
    /// all it needs: with nothing to do and no terminal of its running, it
    /// ends now, and the next message starts one; otherwise it is started anew
    /// before its next turn, its session reloaded (`session/load`). The turn
    /// running and the messages queued go on, and new ones are taken
    /// meanwhile. It needs the agent to reload a session: one that cannot, or
    /// fails to, ends the process with an error, as a changed agent does.
    pub(crate) fn refresh_mcp(&self) {
        self.mcp_refresh.store(true, Ordering::Release);
        let _ = self.tx.send(Cmd::Woken);
    }

    /// The flag [`Handle::refresh_mcp`] sets, for the driver.
    pub(crate) fn mcp_refresh(&self) -> Arc<AtomicBool> {
        self.mcp_refresh.clone()
    }
}

impl Driver {
    /// Its extra MCP servers are to be given anew: their set changed, or the
    /// bridges' tokens expired. Never a turn cut short for it. With nothing to
    /// do, it ends as an idle process does, and the next message starts one
    /// with them; a message that comes as it goes is taken by the next
    /// process, or keeps this one ([`Driver::leave_if_idle`]). Not while a
    /// terminal it started runs (a dev server, a watcher): then, as with
    /// messages queued, it is started anew before the next turn
    /// ([`Driver::respawn`]). A process that is retiring is not restarted: its
    /// replacement is given them. `false` once the process is gone.
    pub(super) async fn renew_mcp(&mut self, idle_since: &mut Instant) -> bool {
        if self.idle() && self.mcp_due() && !self.client.has_running_terminals() && self.leave_if_idle() {
            self.exit().await;
            self.runs.host.announce(Source::Acp, &self.id);
            return false;
        }
        while !self.state.active && self.mcp_due() && !self.state.queue.is_empty() {
            if self.retire.load(Ordering::Acquire) {
                break;
            }
            if let Err(error) = self.respawn().await {
                self.died(&error.to_string()).await;
                return false;
            }
            *idle_since = Instant::now();
        }
        true
    }

    /// Restart the session's process for its extra MCP servers, reopen the
    /// session in it (`session/load`), and set the agent's mode back to the
    /// one the session ran in. Only between turns; a restart stops whatever
    /// the agent ran in the background, and closes its open prompts.
    ///
    /// Under the spawn gate, against the agent as configured now: one that
    /// changed meanwhile retires this process instead, and the next message
    /// starts a new one as configured. One that will not start at all is the
    /// `Err`, and the session's process is gone.
    async fn respawn(&mut self) -> Result<(), InjectError> {
        // Taken now: a change that comes while this runs asks for another.
        self.mcp_refresh.store(false, Ordering::Release);
        let gate = self.runs.host.spawn_gate();
        let mut permit = match &gate {
            Some(gate) => Some(gate.permit().await),
            None => None,
        };
        let current = crate::agents::AcpAgentRegistry::of(&self.runs.host.paths).get(&self.agent.id);
        if self.retire.load(Ordering::Acquire) || !current.is_some_and(|current| current.launches_like(&self.agent)) {
            self.retire.store(true, Ordering::Release);
            return Ok(());
        }
        let mode = current_mode(&self.state.options, self.state.modes.as_ref());
        // Said before the gate is let go: a removal or a reconfiguration that
        // looks now sees the session busy, not idle.
        self.state.preparing = true;
        self.publish();
        // Nothing else may start this session's process meanwhile: its
        // handle is alive, so a send queues here; the gate is for removals.
        if let Some(permit) = permit.as_mut() {
            permit.ungate();
        }
        self.cancel_permissions();
        self.client.kill_all();
        self.conn.close().await;
        self.process.end(Duration::from_secs(10)).await;
        // Its bridges are gone with it, and so are their tokens.
        self.mcp_lease = None;
        let reopened = self.reopen(permit.as_ref()).await;
        drop(permit);
        let (started, opened) = match reopened {
            Ok(reopened) => reopened,
            Err(error) => {
                self.state.preparing = false;
                return Err(error);
            }
        };
        let StartedAcp { process, stderr, client, conn } = started;
        let (perm_tx, perm_rx) = mpsc::unbounded_channel();
        client.attach_permissions(perm_tx);
        self.process = process;
        self.idle_guard.reset_for_respawn();
        self.stderr = stderr;
        self.client = client;
        self.conn = conn;
        self.perm_rx = perm_rx;
        self.state.options = opened.options;
        self.state.modes = opened.modes;
        self.state.available_models = opened.available_models;
        self.mcp_lease = opened.lease;
        let mut records = self.translator.flush();
        for notice in self.runs.mcp_notices(&self.id, &opened.dropped, &opened.unsupported) {
            records.push(Record::McpNotice(&notice).stamped());
        }
        self.transcript.append(&records).await;
        // The agent's own mode, which a reloaded session may have lost.
        if let Some(mode) = mode {
            let name = self.agent.name.clone();
            match self.set_permission_mode(&name, &mode).await {
                Ok(()) => {}
                Err(Unset::Refused(reason)) => {
                    let said = self.redact(&reason);
                    self.transcript.append(&[Record::Error { message: &said }.stamped()]).await;
                }
                Err(Unset::Silent(reason)) => {
                    self.state.preparing = false;
                    return Err(InjectError::message(reason));
                }
            }
        }
        self.record_choice().await;
        self.state.preparing = false;
        self.publish();
        self.runs.host.announce(Source::Acp, &self.id);
        Ok(())
    }

    /// Whether the process is to be started anew for its extra MCP servers
    /// before the next turn: their set changed ([`Handle::refresh_mcp`]), or
    /// the tokens its bridges hold expired (a sleep past their renewal).
    fn mcp_due(&self) -> bool {
        self.mcp_refresh.load(Ordering::Acquire) || self.mcp_lease.as_ref().is_some_and(|lease| lease.expired())
    }

    /// The session's agent, started anew, and the session reopened in it.
    async fn reopen(&self, permit: Option<&droppen_provider::SpawnPermit<'_>>) -> Result<(StartedAcp, droppen_acp::conn::Opened), InjectError> {
        let paths = &self.runs.host.paths;
        let launch = || async move {
            match permit {
                Some(permit) => crate::spawn::start(&self.agent, &self.workdir, paths, permit).await,
                None => crate::spawn::launch(&self.agent, &self.workdir, paths).await,
            }
        };
        let started = launch().await?;
        let mcp_servers = self.runs.decoration.mcp_servers(Source::Acp, &self.id).await;
        let extra = self.runs.extra_mcp_servers(&self.id, &self.agent).await;
        self.runs
            .open_in(started, &self.agent, &self.workdir, Some(&self.agent_session), mcp_servers, extra, launch)
            .await
    }
}
