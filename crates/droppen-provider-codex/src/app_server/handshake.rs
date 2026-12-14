//! Codex App Server handshake (`initialize` + `thread/start|resume`) with
//! automatic compatibility fallback for older CLIs that reject
//! `experimentalApi`, granular `approvalPolicy`, `approvalsReviewer`, or
//! `excludeTurns`.

use serde_json::Value;

use droppen_provider::{shim, InjectError};

use super::approval::approval_policy_for_permission;
use super::mcp::{CodexMcpSetup, CodexOpenArgs};
use super::protocol::{
    rpc_raw, write, ApprovalPolicy, ClientInfo, InitializeCapabilities, InitializeParams, NoParams, Notification,
    RpcFailure, ThreadParams,
};
use super::{CodexRuns, CHAT_SYSTEM_PROMPT};

/// Outcome of `initialize` + `thread/start|resume` handshake.
pub(super) struct HandshakeOutcome {
    pub(super) result: Value,
    pub(super) granular_supported: bool,
    pub(super) downgraded: bool,
}

fn client_info() -> ClientInfo {
    ClientInfo {
        name: "remote_hand",
        title: "remote-hand",
        version: droppen_http::PACKAGE_VERSION,
    }
}

fn split_failure(failure: RpcFailure) -> (InjectError, bool) {
    let is_mcp = failure.is_mcp_config_error();
    (failure.into_inject_error(), is_mcp)
}

impl CodexRuns {
    /// Perform `initialize` + `initialized`, retrying once without
    /// `capabilities` if an older Codex CLI rejects `experimentalApi`.
    async fn handshake_initialize(&self, link: &mut shim::Link) -> Result<(bool, bool), InjectError> {
        let mut granular_supported = true;
        let mut downgraded = false;
        match rpc_raw(
            self,
            link,
            "initialize",
            InitializeParams {
                client_info: client_info(),
                capabilities: Some(InitializeCapabilities { experimental_api: true }),
            },
        )
        .await
        {
            Ok(_) => {}
            Err(failure) if failure.is_initialize_capabilities_rejection() => {
                let (code, bytes) = failure.log_fields();
                tracing::warn!(
                    code,
                    bytes,
                    "Codex rejected experimentalApi capability on initialize; falling back to approvalPolicy never"
                );
                granular_supported = false;
                downgraded = true;
                rpc_raw(
                    self,
                    link,
                    "initialize",
                    InitializeParams {
                        client_info: client_info(),
                        capabilities: None,
                    },
                )
                .await
                .map_err(RpcFailure::into_inject_error)?;
            }
            Err(failure) => return Err(failure.into_inject_error()),
        }

        write(
            link,
            &Notification {
                method: "initialized",
                params: NoParams {},
            },
        )
        .await?;
        Ok((granular_supported, downgraded))
    }

    /// Perform `initialize` + `initialized` + `thread/start|resume` with
    /// single-shot compatibility fallbacks for legacy Codex CLIs.
    pub(super) async fn handshake_initialize_and_open_thread(
        &self,
        link: &mut shim::Link,
        req: &CodexOpenArgs<'_>,
        mcp_setup: &CodexMcpSetup,
    ) -> Result<HandshakeOutcome, (InjectError, bool)> {
        let (mut granular_supported, mut downgraded) = self
            .handshake_initialize(link)
            .await
            .map_err(|error| (error, false))?;

        let launch = req.account.map(|account| &account.launch);
        let mut params = ThreadParams {
            cwd: req.thread_cwd,
            approval_policy: approval_policy_for_permission(req.permission, req.chat, granular_supported),
            approvals_reviewer: granular_supported.then_some("user"),
            thread_id: req.id,
            exclude_turns: req.id.is_some(),
            model_provider: launch
                .is_some_and(|launch| !launch.extra_args.is_empty())
                .then_some(crate::login::CODEX_PROVIDER_ID),
            base_instructions: req.chat.then_some(CHAT_SYSTEM_PROMPT),
            config: mcp_setup.thread_config(),
        };

        let method = if req.id.is_some() { "thread/resume" } else { "thread/start" };
        loop {
            match rpc_raw(self, link, method, &params).await {
                Ok(result) => {
                    return Ok(HandshakeOutcome {
                        result,
                        granular_supported,
                        downgraded,
                    });
                }
                Err(failure) if params.exclude_turns && failure.is_exclude_turns_rejection() => {
                    let (code, bytes) = failure.log_fields();
                    tracing::warn!(
                        session = req.id.unwrap_or_default(),
                        code,
                        bytes,
                        "Codex rejected excludeTurns on thread/resume; retrying once without excludeTurns"
                    );
                    params.exclude_turns = false;
                }
                Err(failure)
                    if (params.approval_policy.is_granular() || params.approvals_reviewer.is_some())
                        && failure.is_granular_approval_rejection() =>
                {
                    let (code, bytes) = failure.log_fields();
                    tracing::warn!(
                        session = req.id.unwrap_or_default(),
                        method,
                        code,
                        bytes,
                        "Codex rejected granular approvalPolicy or approvalsReviewer; falling back to approvalPolicy never"
                    );
                    granular_supported = false;
                    downgraded = true;
                    params.approval_policy = ApprovalPolicy::Never;
                    params.approvals_reviewer = None;
                }
                Err(failure) => return Err(split_failure(failure)),
            }
        }
    }
}
