//! Each subsystem's sub-state, made from [`AppState`].
//!
//! A subsystem's routes take only the services they use, as a state of their
//! own, so they never name `AppState` and cannot reach a service they did not
//! declare. These impls are the one place that knows which of `AppState`'s
//! fields each sub-state is made of.

use std::sync::Arc;

use gotcha::axum::extract::FromRef;

use super::AppState;
use droppen_accounts::quota::QuotaState;
use droppen_provider_claude_code::setup_token::TokenWizardState;
use droppen_provider_claude_code::usage_login::UsageLoginState;
use droppen_accounts::AccountsState;
use droppen_provider_acp::agents::AcpAgentState;
use droppen_http::app_window::{AppWindow, ListenPort};
use droppen_provider::models::ModelsState;
use droppen_workbench::apps::AppsState;
use droppen_sessions::attention::routes::AttentionState;
use droppen_auth::AuthState;
use droppen_drive::chats::ChatsState;
use droppen_drive::mcp::McpState;
use droppen_cloud::CloudState;
use droppen_drive::DriveState;
use droppen_drive::feed::global::{ClaudeDirs, EventsState};
use droppen_files::FilesState;
use droppen_notify::notify::NotifyState;
use droppen_plugins::routes::PluginsState;
use droppen_workbench::prefs::PrefsState;
use droppen_notify::push::PushState;
use droppen_drive::schedule::ScheduleState;
use droppen_workbench::screens::ScreensState;
use droppen_supervisor::selfupdate::SelfUpdateState;
use droppen_setup::SetupState;
use droppen_sessions::stats::StatsState;
use droppen_workbench::terminals::TerminalsState;

impl AppState {
    /// The desktop app's window as this server knows it: the port cell
    /// [`AppState::listen_port`], shared rather than copied, and
    /// `desktop_app`, read now.
    ///
    /// The guide's routes and the setup-token wizard both get their window
    /// here, so the two cannot drift.
    pub fn window(&self) -> AppWindow {
        AppWindow::new(ListenPort::new(self.listen_port.clone()), self.desktop_app)
    }
}

impl FromRef<AppState> for PluginsState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            plugins: state.plugins.clone(),
        }
    }
}

impl FromRef<AppState> for StatsState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            paths: state.paths.clone(),
            transcripts: state.drive.transcripts.clone(),
        }
    }
}

impl FromRef<AppState> for PushState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            paths: state.paths.clone(),
        }
    }
}

impl FromRef<AppState> for NotifyState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            paths: state.paths.clone(),
            instance: state.instance.clone(),
            transcripts: state.drive.transcripts.clone(),
        }
    }
}

impl FromRef<AppState> for AppsState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            apps: state.apps.clone(),
        }
    }
}

impl FromRef<AppState> for FilesState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            paths: state.paths.clone(),
        }
    }
}

impl FromRef<AppState> for SelfUpdateState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            desktop_app: state.desktop_app,
            lock: state.lock.clone(),
            paths: state.paths.clone(),
            cancel: state.cancel.clone(),
        }
    }
}

impl FromRef<AppState> for PrefsState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            paths: state.paths.clone(),
            refresh: state.refresh.clone(),
        }
    }
}

impl FromRef<AppState> for ScreensState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            paths: state.paths.clone(),
            refresh: state.refresh.clone(),
        }
    }
}

impl FromRef<AppState> for AttentionState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            paths: state.paths.clone(),
            refresh: state.refresh.clone(),
        }
    }
}

impl FromRef<AppState> for ScheduleState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            paths: state.paths.clone(),
            drive: state.drive.clone(),
            global: state.global.clone(),
            cancel: state.cancel.clone(),
        }
    }
}

impl FromRef<AppState> for SetupState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            setup: state.setup.clone(),
            terminals: state.terminals.clone(),
            accounts: state.drive.accounts.clone(),
            paths: state.drive.paths.clone(),
            transcripts: state.drive.transcripts.clone(),
            desktop_app: state.desktop_app,
            app_window: state.window(),
        }
    }
}

impl FromRef<AppState> for ModelsState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            providers: state.drive.providers.clone(),
        }
    }
}

impl FromRef<AppState> for AccountsState {
    fn from_ref(state: &AppState) -> Self {
        let providers = state.drive.providers.clone();
        Self {
            accounts: state.drive.accounts.clone(),
            quota: state.drive.quota.clone(),
            paths: state.drive.paths.clone(),
            model_ids: providers.clone(),
            recheck_holds: Arc::new(move || providers.recheck_holds()),
        }
    }
}

impl FromRef<AppState> for QuotaState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            quota: state.drive.quota.clone(),
            accounts: state.drive.accounts.clone(),
        }
    }
}

impl FromRef<AppState> for TokenWizardState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            paths: state.drive.paths.clone(),
            accounts: state.drive.accounts.clone(),
            wizards: state.wizards.clone(),
            terminals: state.terminals.clone(),
            app_window: state.window(),
        }
    }
}

impl FromRef<AppState> for UsageLoginState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            accounts: state.drive.accounts.clone(),
            quota: state.drive.quota.clone(),
            terminals: state.terminals.clone(),
            logins: state.usage_logins.clone(),
        }
    }
}

impl FromRef<AppState> for droppen_provider_agy::auth_login::AgyLoginState {
    fn from_ref(state: &AppState) -> Self {
        let providers = state.drive.providers.clone();
        Self {
            accounts: state.drive.accounts.clone(),
            quota: state.drive.quota.clone(),
            terminals: state.terminals.clone(),
            paths: state.paths.clone(),
            recheck_holds: Arc::new(move || providers.recheck_holds()),
        }
    }
}

impl FromRef<AppState> for DriveState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            drive: state.drive.clone(),
            paths: state.paths.clone(),
            global: state.global.clone(),
            refresh: state.refresh.clone(),
        }
    }
}

impl FromRef<AppState> for ChatsState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            chats: state.chats.clone(),
            paths: state.paths.clone(),
            drive: state.drive.clone(),
            global: state.global.clone(),
        }
    }
}

impl FromRef<AppState> for AcpAgentState {
    fn from_ref(state: &AppState) -> Self {
        state.acp_agents.clone()
    }
}

impl FromRef<AppState> for McpState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            drive: state.drive.clone(),
        }
    }
}

impl FromRef<AppState> for AuthState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            auth: state.drive.auth.clone(),
            paths: state.paths.clone(),
            desktop_app: state.desktop_app,
            link: state.cloud.clone(),
        }
    }
}

impl FromRef<AppState> for EventsState {
    fn from_ref(state: &AppState) -> Self {
        // Read as the socket opens, the way `/api/settings` reads them.
        let roots = droppen_provider_claude_code::claude_roots::ClaudeRoots::of(&state.drive.paths);
        Self {
            send_limit: state.send_limit,
            cancel: state.cancel.clone(),
            plugins: Arc::new(crate::app::PluginHost(state.plugins.clone())),
            global: state.global.clone(),
            drive: state.drive.clone(),
            instance: state.instance.clone(),
            started_at: state.started_at.clone(),
            claude_dirs: ClaudeDirs {
                local: roots.local_projects().to_string_lossy().into_owned(),
                managed: roots.managed_projects().to_string_lossy().into_owned(),
            },
            feeds: state.feeds.clone(),
        }
    }
}

impl FromRef<AppState> for TerminalsState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            terminals: state.terminals.clone(),
            auth: state.drive.auth.clone(),
            send_limit: state.send_limit,
            cancel: state.cancel.clone(),
        }
    }
}

impl FromRef<AppState> for CloudState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            cloud: state.cloud.clone(),
            auth: state.drive.auth.clone(),
            desktop_app: state.desktop_app,
            cancel: state.cancel.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The self-upgrade route refuses a server the desktop app runs by the
    /// switch its sub-state carries, so the sub-state carries the server's own.
    #[tokio::test]
    async fn the_self_upgrade_state_carries_the_desktop_app_switch() {
        let home = tempfile::tempdir().expect("tempdir");
        let mut state = crate::api::test_support::state(home.path()).await;
        assert!(!SelfUpdateState::from_ref(&state).desktop_app, "an ordinary server");
        state.desktop_app = true;
        let sub = SelfUpdateState::from_ref(&state);
        assert!(sub.desktop_app, "a server the desktop app runs");
        assert!(Arc::ptr_eq(&sub.paths, &state.paths) && Arc::ptr_eq(&sub.lock, &state.lock));
    }
}
