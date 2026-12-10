//! The only commands the guide will ever run for the user, word for word.
//!
//! A client picks from this list by `(tool, kind, method)`; it never sends a
//! command string. The string here is what `GET /api/setup/commands` shows the
//! user before they press "Run here" and what the terminal then runs, so what
//! the user read is what runs — and the same string is what "Copy command"
//! copies, for anyone who would rather paste it into their own terminal.
//!
//! Availability: the official installers are recommended (no Node, no
//! administrator password, installed into the user's own home — which is also
//! why they survive a Mac shared with a Homebrew owned by somebody else);
//! Homebrew only shows up where `brew` is installed, npm only where Node is;
//! Claude's own installer needs macOS 13.
//!
//! # The official installers
//!
//! The vendors document `curl -fsSL <url> | bash`. Run like that, the line
//! exits with *bash's* status: with no network, curl fails, bash reads an
//! empty script and exits 0, and the install would read as a success. So the
//! script is downloaded to a file first and run only once the download
//! worked — the exit status is then curl's or the installer's, and a script
//! cut off halfway is never run either. The file is a fresh `mktemp`, removed
//! whichever way the run ends — an exit trap, and `exit` on Ctrl-C, a closed
//! terminal or a kill, so the trap runs then too. curl is held to HTTPS
//! (`--proto =https --tlsv1.2`), so no redirect can hand it a script over
//! plain HTTP.
//!
//! That takes POSIX syntax (`t=…`, `$(…)`, `&&`, `trap`), and the line is run
//! by — and pasted into — the user's own shell, which may be fish, nushell or
//! csh, none of which takes it. So the whole line is `/bin/sh -c '<POSIX
//! line>'`: one program and two arguments, which every shell runs as it is.
//! The POSIX line holds no single quote and no `\\` or `\'`, the only escapes
//! fish reads inside single quotes, so the quoting cannot break anywhere; and
//! all of it runs inside that `sh`, so pasting it into a terminal closes
//! nothing.
//!
//! Codex is updated the same way: by its installer, which installs the newest
//! release over the old one. Not `codex update` — a codex older than that
//! subcommand reads `update` as a prompt and starts an agent in the home
//! folder. The installer only replaces a copy it made, so this update is
//! offered only for a codex the official installer put there.

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use super::detect::Detection;
use super::{GitState, InstallMethod, TaskKind, ToolId};
use droppen_http::openapi_ext::Nullable;

/// What a command is for: one of the two CLIs, or git.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum CommandTool {
    /// Claude Code.
    Claude,
    /// Codex.
    Codex,
    /// git, through Apple's command line tools.
    Git,
}

impl From<ToolId> for CommandTool {
    fn from(tool: ToolId) -> Self {
        match tool {
            ToolId::Claude => CommandTool::Claude,
            ToolId::Codex => CommandTool::Codex,
        }
    }
}

/// One whitelisted command, as the guide shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub struct SetupCommand {
    /// What it is for.
    pub tool: CommandTool,
    /// What it does.
    pub kind: TaskKind,
    /// `native`, `brew` or `npm` to install or update (git: `apple`); to sign
    /// in, claude's `claudeai`, `console` or `sso`, codex's `chatgpt`,
    /// `device` or `apikey`.
    pub method: String,
    /// Exactly what runs, shown verbatim.
    pub command: String,
    /// Whether it can run on this device now.
    pub available: bool,
    /// Why not, when it cannot: `macos_too_old`, `no_brew`, `no_node`,
    /// `not_native` (codex's update, for a copy its installer did not make),
    /// `not_macos`, or `already_installed` (git).
    pub reason: Nullable<String>,
    /// The one to offer first.
    pub recommended: bool,
    /// The vendor's own instructions.
    pub docs: String,
}

/// `GET /api/setup/commands`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct SetupCommandList {
    /// Every command the guide can run, available or not.
    pub commands: Vec<SetupCommand>,
}

/// One row of the whitelist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    /// What it is for.
    pub tool: CommandTool,
    /// What it does.
    pub kind: TaskKind,
    /// Its method name.
    pub method: &'static str,
    /// The command, verbatim.
    pub command: &'static str,
}

const fn entry(tool: CommandTool, kind: TaskKind, method: &'static str, command: &'static str) -> Entry {
    Entry { tool, kind, method, command }
}

/// Claude Code's official installer, downloaded first, then run, under
/// `/bin/sh` whatever the user's shell is (see the module docs).
const CLAUDE_INSTALLER: &str = r#"/bin/sh -c 't="$(mktemp)" && trap "rm -f \"\$t\"" 0 && trap "exit 1" 1 2 15 && curl --proto =https --tlsv1.2 -fsSLo "$t" https://claude.ai/install.sh && bash "$t"'"#;
/// Codex's official installer, the same way.
const CODEX_INSTALLER: &str = r#"/bin/sh -c 't="$(mktemp)" && trap "rm -f \"\$t\"" 0 && trap "exit 1" 1 2 15 && curl --proto =https --tlsv1.2 -fsSLo "$t" https://chatgpt.com/codex/install.sh && sh "$t"'"#;

/// The whitelist. Nothing else is ever run for the user.
pub const WHITELIST: [Entry; 19] = {
    use CommandTool::{Claude, Codex, Git};
    use TaskKind::{Install, Login, Update};
    [
        entry(Claude, Install, "native", CLAUDE_INSTALLER),
        entry(Claude, Install, "brew", "brew install --cask claude-code"),
        entry(Claude, Install, "npm", "npm install -g @anthropic-ai/claude-code"),
        entry(Claude, Update, "native", "claude update"),
        entry(Claude, Update, "brew", "brew upgrade claude-code"),
        entry(Claude, Update, "npm", "npm install -g @anthropic-ai/claude-code@latest"),
        entry(Codex, Install, "native", CODEX_INSTALLER),
        entry(Codex, Install, "brew", "brew install --cask codex"),
        entry(Codex, Install, "npm", "npm install -g @openai/codex"),
        entry(Codex, Update, "native", CODEX_INSTALLER),
        entry(Codex, Update, "brew", "brew upgrade --cask codex"),
        entry(Codex, Update, "npm", "npm install -g @openai/codex@latest"),
        entry(Git, Install, "apple", "xcode-select --install"),
        entry(Claude, Login, "claudeai", "claude auth login"),
        entry(Claude, Login, "console", "claude auth login --console"),
        entry(Claude, Login, "sso", "claude auth login --sso"),
        entry(Codex, Login, "chatgpt", "codex login"),
        entry(Codex, Login, "device", "codex login --device-auth"),
        entry(Codex, Login, "apikey", "codex login --with-api-key"),
    ]
};

/// The whitelisted command for `(tool, kind, method)`, if there is one.
pub fn find(tool: CommandTool, kind: TaskKind, method: &str) -> Option<&'static Entry> {
    WHITELIST
        .iter()
        .find(|entry| entry.tool == tool && entry.kind == kind && entry.method == method)
}

/// The arguments a sign-in runs the CLI with: the whitelisted string minus
/// the CLI's own name, which is replaced by the path the guide found.
pub fn login_args(entry: &Entry) -> Vec<String> {
    entry.command.split_whitespace().skip(1).map(str::to_string).collect()
}

/// The vendor's instructions for one command.
fn docs(tool: CommandTool, kind: TaskKind) -> &'static str {
    match (tool, kind) {
        (CommandTool::Claude, TaskKind::Login) => "https://code.claude.com/docs/en/authentication",
        (CommandTool::Claude, _) => "https://code.claude.com/docs/en/setup",
        (CommandTool::Codex, TaskKind::Login) => "https://learn.chatgpt.com/docs/auth",
        (CommandTool::Codex, _) => "https://github.com/openai/codex",
        (CommandTool::Git, _) => "https://developer.apple.com/xcode/resources/",
    }
}

/// The major version of a `15.3`-style macOS version.
fn macos_major(detection: &Detection) -> Option<u32> {
    detection.os.macos.0.as_deref()?.split('.').next()?.parse().ok()
}

/// Whether the official installer put `tool` where detection found it.
fn installed_natively(detection: &Detection, tool: ToolId) -> bool {
    detection
        .tools
        .iter()
        .any(|probe| probe.id == tool && probe.found.as_ref().is_some_and(|found| found.method == InstallMethod::Native))
}

/// Whether `entry` can run on this device, and the reason when it cannot.
pub fn availability(entry: &Entry, detection: &Detection) -> Result<(), &'static str> {
    let mac = detection.os.platform == "darwin";
    match (entry.tool, entry.kind, entry.method) {
        (CommandTool::Git, _, _) if !mac => Err("not_macos"),
        (CommandTool::Git, _, _) if detection.helpers.git == GitState::Ready => Err("already_installed"),
        (CommandTool::Claude, TaskKind::Install | TaskKind::Update, "native") if mac && macos_major(detection).is_some_and(|major| major < 13) => {
            Err("macos_too_old")
        }
        // Codex's update is its installer (module docs): only over a copy the
        // installer made, never as a second one beside Homebrew's or npm's.
        (CommandTool::Codex, TaskKind::Update, "native") if !installed_natively(detection, ToolId::Codex) => Err("not_native"),
        (_, _, "brew") if !detection.helpers.brew => Err("no_brew"),
        (_, _, "npm") if detection.helpers.node.0.is_none() => Err("no_node"),
        _ => Ok(()),
    }
}

/// Every command, as `GET /api/setup/commands` lists them.
pub fn list(detection: &Detection) -> SetupCommandList {
    SetupCommandList {
        commands: WHITELIST
            .iter()
            .map(|entry| {
                let available = availability(entry, detection);
                SetupCommand {
                    tool: entry.tool,
                    kind: entry.kind,
                    method: entry.method.to_string(),
                    command: entry.command.to_string(),
                    available: available.is_ok(),
                    reason: Nullable(available.err().map(str::to_string)),
                    recommended: matches!(entry.method, "native" | "claudeai" | "chatgpt" | "apple"),
                    docs: docs(entry.tool, entry.kind).to_string(),
                }
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests;
