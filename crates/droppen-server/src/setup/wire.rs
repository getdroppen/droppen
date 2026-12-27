//! Wire types for the setup guide's tool and git endpoints: [`ToolsReport`]
//! and its nested detection, login, helper, and task shapes, plus the
//! request and response bodies for rescan, install/update, sign-in, adopt,
//! and git install.

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_http::openapi_ext::{Nullable, Optional};

/// How the most recent read of the login shell went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum PathRead {
    /// The shell answered in time.
    Ok,
    /// The shell's start-up files took longer than the read was allowed.
    Timeout,
    /// The shell would not start, or exited without answering.
    Failed,
    /// Nobody has read it: not run by the desktop app, and no rescan yet.
    #[default]
    Unknown,
}

impl PathRead {
    /// The desktop app's spelling, from `DROPPEN_DESKTOP_SHELL_READ`.
    pub fn from_app(value: Option<&str>) -> Option<Self> {
        match value.map(|value| value.trim().to_ascii_lowercase()).as_deref() {
            Some("ok") => Some(PathRead::Ok),
            Some("timeout") => Some(PathRead::Timeout),
            Some("failed") => Some(PathRead::Failed),
            _ => None,
        }
    }
}

/// One of the two AI CLIs the guide sets up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum ToolId {
    /// Anthropic's Claude Code (`claude`).
    Claude,
    /// OpenAI's Codex CLI (`codex`).
    Codex,
}

impl ToolId {
    /// Both, in the order the report lists them.
    pub const ALL: [ToolId; 2] = [ToolId::Claude, ToolId::Codex];

    /// The executable's name.
    pub fn binary(self) -> &'static str {
        match self {
            ToolId::Claude => "claude",
            ToolId::Codex => "codex",
        }
    }

    /// The Droppen accounts that drive this CLI.
    pub fn provider(self) -> droppen_accounts::store::AccountProvider {
        match self {
            ToolId::Claude => droppen_accounts::store::AccountProvider::Claude,
            ToolId::Codex => droppen_accounts::store::AccountProvider::Codex,
        }
    }

    /// `claude` / `codex` from a path segment.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "claude" => Some(ToolId::Claude),
            "codex" => Some(ToolId::Codex),
            _ => None,
        }
    }
}

/// How a CLI was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum FoundVia {
    /// On the `PATH` the server's children get.
    Path,
    /// Not on the `PATH`, but in a place installers and version managers use;
    /// the guide offers to adopt its directory.
    Fallback,
    /// In a directory the user adopted.
    Picked,
}

/// How a CLI was installed, read off where its binary really lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum InstallMethod {
    /// The vendor's own installer (`~/.local/share/claude/versions/`,
    /// `~/.codex/packages/standalone/`).
    Native,
    /// Homebrew (a Cellar or Caskroom).
    Brew,
    /// npm (a `node_modules`).
    Npm,
    /// None of those.
    Unknown,
}

/// What the CLI's own status command says about its login.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "kebab-case")]
pub enum LoginState {
    /// It says it is signed in.
    SignedIn,
    /// It says it is not.
    SignedOut,
    /// It could not be asked, or its answer was not understood.
    Unknown,
}

/// Whether git is there to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum GitState {
    /// Installed. On a Mac: `xcode-select -p` succeeded.
    Ready,
    /// Not installed. On a Mac the first `git` a session runs would open
    /// Apple's install dialog in the middle of it.
    Missing,
    /// Could not be told.
    Unknown,
}

/// Where a CLI is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub struct ToolFound {
    /// The executable, as found (not resolved through symlinks).
    pub path: String,
    /// How it was found.
    pub via: FoundVia,
    /// How it was installed.
    pub method: InstallMethod,
}

/// Who a CLI is signed in as, by its own account. The address is shown on
/// this device only and never logged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub struct ToolLogin {
    /// Signed in, signed out, or unknown.
    pub state: LoginState,
    /// How: claude's `authMethod` (`claude.ai`, `console`, `oauth_token`,
    /// `api_key`, `api_key_helper`, `third_party`) or codex's `chatgpt` /
    /// `apiKey`.
    pub method: Nullable<String>,
    /// The plan, as a label only (`Max 20x`, `Pro`, `plus`).
    pub plan: Nullable<String>,
    /// The account's address.
    pub email: Nullable<String>,
    /// `false` when the plan does not include the tool (best effort: claude's
    /// `subscriptionType: "free"`); `null` when that cannot be told.
    pub usable: Nullable<bool>,
}

/// The Droppen accounts stored for one CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct DroppenAccounts {
    /// How many. Each was verified when it was saved.
    pub total: u32,
    /// The label of the one new sessions follow, if one is the default.
    pub default_label: Nullable<String>,
}

/// One AI CLI, as far as this device is concerned.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    /// Which CLI.
    pub id: ToolId,
    /// Where it is; `null` when it was found nowhere.
    pub found: Nullable<ToolFound>,
    /// What `--version` said (`2.1.211`, `0.163.0`).
    pub version: Nullable<String>,
    /// The oldest version this server works with.
    pub min_version: String,
    /// Found, its version read, and at least `minVersion`.
    pub supported: bool,
    /// Its own login.
    pub login: ToolLogin,
    /// The login shell sets `ANTHROPIC_API_KEY` (claude) / `OPENAI_API_KEY`
    /// (codex) — presence only; the value is never read.
    pub shell_key: bool,
    /// Droppen accounts stored for it.
    pub droppen_accounts: DroppenAccounts,
    /// `supported`, and signed in with a plan that includes it, or with at
    /// least one Droppen account.
    pub ready: bool,
    /// The install, update or sign-in running for it, or the last one that
    /// finished.
    pub task: Nullable<SetupTask>,
}

/// What a task does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum TaskKind {
    /// Install the tool.
    Install,
    /// Update it to the newest version.
    Update,
    /// Sign it in.
    Login,
}

/// Why a finished task failed, when its output said so plainly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum TaskFailure {
    /// It could not reach the network (`Could not resolve host`).
    Network,
    /// It was not allowed to write somewhere (`Permission denied`).
    Permission,
    /// The disk is full (`No space left`).
    Disk,
}

/// An install, update or sign-in the guide started for one tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct SetupTask {
    /// Which tool.
    pub tool: ToolId,
    /// What it does.
    pub kind: TaskKind,
    /// The whitelisted method (`native`, `brew`, `npm`, `claudeai`, …).
    pub method: String,
    /// Exactly what runs, as the guide showed it.
    pub command: String,
    /// The terminal it runs in; `null` for the API-key sign-in, which has none.
    pub terminal_id: Nullable<String>,
    /// When it started, ISO-8601.
    pub started_at: String,
    /// Still running.
    pub running: bool,
    /// How it exited: `-1` when it was stopped; `null` while running, and for
    /// a task whose terminal was gone when the server came back.
    pub exit_code: Nullable<i32>,
    /// It finished without doing its job: it exited non-zero (or could not
    /// run), or an install exited 0 and the tool is still not found (an
    /// update: still older than `minVersion`).
    pub failed: bool,
    /// Why it failed, when the output said so plainly.
    pub failure: Nullable<TaskFailure>,
    /// The last lines of its output (at most 20, secrets redacted), only once
    /// it has finished and failed.
    pub tail: Vec<String>,
}

/// The operating system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub struct SetupOs {
    /// Node's spelling: `darwin`, `linux`, …
    pub platform: String,
    /// The macOS version (`15.3`); `null` off a Mac.
    pub macos: Nullable<String>,
    /// `arm64` or `x86_64`.
    pub arch: String,
}

/// What the install commands need.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub struct SetupHelpers {
    /// `brew` is on the `PATH`.
    pub brew: bool,
    /// Node's version (`22.3.0`), when `node` is on the `PATH`.
    pub node: Nullable<String>,
    /// git.
    pub git: GitState,
}

/// `GET /api/setup/tools`: which AI tools this device has, and how ready each is.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ToolsReport {
    /// How the read of the login shell whose `PATH` the server's children use
    /// went: the desktop app's at launch, or the server's own after a rescan.
    pub path_read: PathRead,
    /// The operating system.
    pub os: SetupOs,
    /// Homebrew, Node and git.
    pub helpers: SetupHelpers,
    /// Whether this caller may install, sign in and look again from here: only
    /// the desktop app's own window, signed in, on this device, and not on
    /// behalf of a device linked through Droppen (`AppWindow::app_caller`).
    pub can_install: bool,
    /// Always two: claude, then codex.
    pub tools: Vec<Tool>,
}

/// `POST /api/setup/tools/rescan` body.
#[derive(Debug, Clone, Default, Serialize, Deserialize, Schematic)]
pub struct RescanRequest {
    /// Give the login shell 20 s instead of 5 ("look again, slowly").
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub patient: Optional<bool>,
}

/// `POST /api/setup/tools/{tool}/install` and `…/update` body.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct ToolMethodRequest {
    /// `native`, `brew` or `npm` (see `GET /api/setup/commands`).
    pub method: String,
}

/// `POST /api/setup/tools/{tool}/login` body.
#[derive(Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ToolLoginRequest {
    /// claude: `claudeai`, `console` or `sso`; codex: `chatgpt`, `device` or
    /// `apikey`.
    pub mode: String,
    /// The OpenAI API key, for codex's `apikey` mode only. Handed to the CLI on
    /// standard input; never stored, logged or returned.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub api_key: Optional<String>,
}

/// Never the key.
impl std::fmt::Debug for ToolLoginRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolLoginRequest")
            .field("mode", &self.mode)
            .field("api_key", &self.api_key.0.as_ref().map(|_| "…"))
            .finish()
    }
}

/// `POST /api/setup/tools/{tool}/use` body.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct ToolUseRequest {
    /// The executable to adopt: absolute, and named `claude` / `codex`.
    pub path: String,
}

/// `POST /api/setup/git/install` response.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct GitInstallStarted {
    /// Apple's installer window was asked for. It runs on its own from there;
    /// `GET /api/setup/tools` says when git is ready.
    pub started: bool,
}
