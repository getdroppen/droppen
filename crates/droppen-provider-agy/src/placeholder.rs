//! Placeholder handle held in [`AgyRuns::handles`] while an Antigravity
//! session starts or reopens.

use std::sync::{Arc, Mutex};

use droppen_sessions::delivery::ReceiptStatus;
use droppen_sessions::Source;
use tokio::sync::mpsc;

use crate::driver::{Cmd, Handle, State};
use crate::AgyRuns;

/// The place of a session being reopened, in [`AgyRuns::handles`] while its
/// agent starts: the session reads as starting, the message that reopens it
/// is first in line, one sent meanwhile waits behind it, an archive finds it
/// busy, and no second start begins for it. Its driver takes it over
/// ([`AgyRuns::spawn_driver`]). Dropped before then — the open failed, or was
/// given up on — it goes, and the messages that waited on it with it, each
/// then sent again as it would have been.
pub(crate) struct Placeholder {
    pub(crate) runs: Arc<AgyRuns>,
    pub(crate) id: String,
    pub(crate) handle: Handle,
    pub(crate) state: Arc<Mutex<State>>,
    pub(crate) cmds: Option<mpsc::UnboundedReceiver<Cmd>>,
    pub(crate) cold_qid: Option<String>,
}

impl Drop for Placeholder {
    fn drop(&mut self) {
        if self.cmds.is_none() {
            return;
        }
        let mut handles = self.runs.handles.lock().unwrap_or_else(|e| e.into_inner());
        if handles.get(&self.id).is_some_and(|handle| handle.shares(&self.state)) {
            handles.remove(&self.id);
            drop(handles);
            self.runs.host.announce(Source::Agy, &self.id);
        }
        // Fail the cold-start pending row when a caller aborts mid-load on a
        // live server. Spawning onto the current runtime leaves the row intact
        // during server shutdown, when Tokio drops newly spawned tasks without
        // polling them so startup recovery reports the lost message.
        if let Some(qid) = self.cold_qid.take() {
            let (runs, id) = (self.runs.clone(), self.id.clone());
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    runs.host.note_receipt(Source::Agy, &id, &qid, ReceiptStatus::Failed);
                });
            }
        }
    }
}
