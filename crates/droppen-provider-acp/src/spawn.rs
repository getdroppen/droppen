//! Starting an ACP agent's process ([`launch`]): for a session under a
//! permit ([`start`]), or in a scratch directory to ask it something
//! ([`start_scratch`]).

use std::path::Path;

use droppen_acp::client::FsGuard;
use droppen_acp::launch::{launch_acp, LaunchSpec, StartedAcp};
use droppen_acp::acp_base_env;
use droppen_base::process_env::clean_env_bare;
use droppen_instance::paths::Paths;
use droppen_provider::{InjectError, SpawnPermit};

use crate::agents::AcpAgent;
use crate::ScratchDir;

/// What to do when an agent cannot be started, said after the reason.
const INSTALL_HINT: &str = "Check its executable and arguments in Settings";

/// Start `agent` in `workdir` for a session, and connect to it: only under a
/// permit, which a start takes under the spawn gate.
pub(crate) async fn start(agent: &AcpAgent, workdir: &Path, paths: &Paths, _permit: &SpawnPermit<'_>) -> Result<StartedAcp, InjectError> {
    launch(agent, workdir, paths).await
}

/// Start `agent` in a scratch directory, to ask it something: no session, so
/// no permit and no gate.
pub(crate) async fn start_scratch(agent: &AcpAgent, scratch: &ScratchDir, paths: &Paths) -> Result<StartedAcp, InjectError> {
    launch(agent, scratch.path(), paths).await
}

/// Start `agent` in `workdir` and connect to it: its command line, over stdio,
/// with its variables laid over the server's clean environment, in a process
/// group of its own ([`droppen_acp::runtime::Process`]).
pub(crate) async fn launch(agent: &AcpAgent, workdir: &Path, paths: &Paths) -> Result<StartedAcp, InjectError> {
    launch_acp(LaunchSpec {
        label: &agent.name,
        program: &agent.command,
        args: &agent.args,
        workdir,
        base_env: agent.environment(clean_env_bare()),
        fallback_env: Some(agent.environment(acp_base_env(&paths.home))),
        not_found_error: None,
        install_hint: Some(INSTALL_HINT),
        guard: FsGuard::of(paths),
    })
    .await
}
