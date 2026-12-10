//! The command line: one clap tree for every command this binary answers to.
//!
//! `main` parses it once, before any runtime is built. clap answers `--help`
//! and usage errors itself (usage errors exit 2); `--version` is the one answer
//! printed here, bare (see [`Cli::parse_invoked`]).

pub mod agent;

use clap::error::ErrorKind;
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};

use crate::app::RemoteHandApp;
use droppen_base::program::Name;
use crate::{GotchaError, GotchaResult};

/// The top-level command line. No command means `serve`.
#[derive(Debug, PartialEq, Parser)]
#[command(name = "droppen-server", version = droppen_http::SERVER_VERSION, disable_help_subcommand = true)]
pub struct Cli {
    /// The command to run.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Every command. `preflight` takes a raw tail it ignores and has no `--help`
/// of its own. `up` hands the rest of its arguments to the server it starts,
/// once [`UpArgs::check`] finds they start one.
#[derive(Debug, PartialEq, Subcommand)]
pub enum Command {
    /// Run the server (the default with no command).
    ///
    /// It takes no arguments. Its configuration is read from
    /// configurations/application.toml in the working directory, then
    /// configurations/application_$GOTCHA_ACTIVE_PROFILE.toml when that
    /// variable is set, then PORT and HOST, then APP_ variables such as
    /// APP_SERVER__PORT=9000; each overrides the ones before it.
    Serve,
    /// Supervise a server: restart it, back off a bad binary, reap orphans.
    Up(UpArgs),
    /// Manage the local accounts of one instance.
    User(droppen_auth::cli::UserArgs),
    /// Show the one-time code of an instance that has no account yet.
    SetupCode(droppen_auth::cli::SetupCodeArgs),
    /// Open an instance's page in this device's browser.
    Open(droppen_auth::cli::OpenArgs),
    /// Manage the plugins installed in one instance.
    Plugin(droppen_plugins::cli::PluginArgs),
    /// Join, run, inspect or leave the cloud agent.
    Agent(agent::AgentArgs),
    /// Send a push notification from a session.
    #[command(hide = true, override_usage = droppen_notify::notify::cli::USAGE_LINE)]
    Notify(droppen_notify::notify::cli::NotifyArgs),
    /// Write the served OpenAPI spec to a file.
    ExportOpenapi(crate::export::ExportOpenapiArgs),
    /// Check that this build loads its configuration, then print its version.
    #[command(hide = true, disable_help_flag = true)]
    Preflight(RawTail),
    /// Resident pty owned by a terminal (started by the server).
    #[command(hide = true)]
    PtyShim(droppen_pty::child::PtyShimArgs),
    /// Resident pipe owned by an AI session (started by the server).
    #[command(hide = true)]
    SessionShim(droppen_provider::shim::SessionShimArgs),
    /// Stdio MCP bridge exposing Droppen's local cross-session agent bus.
    #[command(hide = true)]
    McpAgents(McpAgentsArgs),
    /// Stdio-to-Streamable-HTTP bridge for extra MCP servers via `/api/mcp-proxy/{id}`.
    #[command(hide = true)]
    McpBridge(McpBridgeArgs),
}

/// `mcp-agents`'s command line: configuration travels in `DROPPEN_AGENTS_*`
/// environment variables rather than flags so tokens never appear in `ps`.
#[derive(Debug, Default, PartialEq, Eq, Args)]
pub struct McpAgentsArgs;

impl McpAgentsArgs {
    /// Run the stdio MCP bridge until EOF on stdin.
    pub async fn run(self) -> Result<(), String> {
        droppen_drive::agents::mcp::run().await
    }
}

/// `mcp-bridge`'s command line: configuration travels strictly in
/// `DROPPEN_MCP_URL` and `DROPPEN_MCP_TOKEN` environment variables rather than
/// flags so tokens never appear in `argv`/`ps`, and real upstream credentials
/// stay inside the Droppen server process.
#[derive(Debug, Default, PartialEq, Eq, Args)]
pub struct McpBridgeArgs;

impl McpBridgeArgs {
    /// Run the stdio ↔ Streamable HTTP MCP bridge until EOF on stdin.
    pub async fn run(self) -> Result<(), String> {
        droppen_drive::mcp::bridge::run().await
    }
}

/// Arguments a command takes and ignores.
#[derive(Debug, Default, PartialEq, Eq, Args)]
pub struct RawTail {
    /// The arguments, ignored.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0.., hide = true)]
    pub args: Vec<String>,
}

/// `up`'s arguments: the command line of the server it supervises.
#[derive(Debug, PartialEq, Eq, Args)]
pub struct UpArgs {
    /// The supervised server's command line (`serve` when none is given).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0.., hide = true, default_value = "serve")]
    pub child: Vec<String>,
}

impl UpArgs {
    /// Answer, before anything is started or installed, a server command line
    /// that would not start a server.
    ///
    /// `up` restarts a server that exits zero at once, and counts one that
    /// fails against its binary, moving it aside after three. A command line
    /// its server answers and leaves — help, a version, a usage error, any
    /// command but `serve` — would be run again and again, or roll a good
    /// binary back. The server parses the line with this same tree, so here it
    /// is parsed once first, and only a `serve` is supervised. The rest is
    /// answered once, here: the help or version the line asks for (exit 0),
    /// `serve`'s own refusal of its arguments, or else `up`'s (exit 2).
    pub fn check(&self, name: Name) -> Result<(), clap::Error> {
        self.check_in(Cli::command_as(name), name)
    }

    /// [`UpArgs::check`], with `tree` as the grammar the server parses its
    /// command line with.
    fn check_in(&self, mut tree: clap::Command, name: Name) -> Result<(), clap::Error> {
        let argv = std::iter::once(name.command()).chain(self.child.iter().map(String::as_str));
        let refused = match tree.try_get_matches_from_mut(argv).and_then(|matches| Cli::from_arg_matches(&matches)) {
            Ok(Cli { command: None | Some(Command::Serve) }) => return Ok(()),
            Ok(_) => None,
            Err(error) => Some(error),
        };
        match refused {
            // What the line asks for, printed once, as its server would.
            Some(error) if matches!(error.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) => Err(error),
            // `serve`'s own refusal says what is wrong with its arguments.
            Some(error) if self.child.first().is_some_and(|word| word == "serve") => Err(error),
            _ => {
                tree.build();
                let up = tree.find_subcommand_mut("up").expect("`up` is a command");
                Err(up.error(ErrorKind::InvalidValue, format!("`up` supervises a server, and `{}` does not start one", self.child.join(" "))))
            }
        }
    }

    /// Supervise the server, and answer with the exit status `up` ends with.
    ///
    /// Plain blocking code, run before any tokio runtime exists: a supervisor's
    /// one hard requirement is reaping *every* orphan with `waitpid(-1)`, and
    /// tokio's process driver reaps its own children through the same call —
    /// the two would race over each other's statuses.
    pub fn run(self) -> Result<i32, String> {
        // The child's command line is protocol: the launchd agent, the systemd
        // unit and the manual start `scripts/install.sh` writes run
        // `up -- serve`, a person types `up`, and each must supervise exactly
        // `serve`. clap gives that: it takes the leading `--` itself, and
        // `child` defaults to `serve`.
        crate::supervisor::run(self.child)
    }
}

impl Cli {
    /// The tree as this binary shows it: under the name it was run as, with
    /// each command's long prose after the options clap lists.
    pub fn command_as(name: Name) -> clap::Command {
        let mut prose = name.rewrite(USAGE).into_owned();
        if name != Name::Legacy {
            // The continuation lines line up under the old name's arguments.
            let shift = Name::Legacy.command().len() - name.command().len();
            let (wide, narrow) = (format!("\n{:30}", ""), format!("\n{:1$}", "", 30 - shift));
            prose = prose.replace(&wide, &narrow);
        }
        let long = |text: &str| name.rewrite(text).into_owned();
        Self::command()
            .bin_name(name.command())
            .about(match name {
                Name::Droppen => "Droppen server: `droppen` (the installed service runs it as `remote-hand-server`).",
                Name::Server => "Droppen server: `droppen-server` (the build output; an install runs `remote-hand-server`).",
                Name::Legacy => "Droppen server: `remote-hand-server` (`droppen` is the command to type).",
            })
            .after_long_help(prose)
            .mut_subcommand("up", |command| command.override_usage(long(UP_USAGE_LINE)).after_long_help(long(UP_USAGE)))
            .mut_subcommand("user", |command| command.after_long_help(long(droppen_auth::cli::USAGE)))
            .mut_subcommand("setup-code", |command| command.after_long_help(long(droppen_auth::cli::SETUP_CODE_USAGE)))
            .mut_subcommand("open", |command| command.after_long_help(long(droppen_auth::cli::OPEN_USAGE)))
            .mut_subcommand("plugin", |command| command.after_long_help(long(droppen_plugins::cli::USAGE)))
            .mut_subcommand("agent", |command| command.after_long_help(long(agent::USAGE)))
    }

    /// This process' command line. clap prints help and usage errors and exits
    /// on its own.
    pub fn parse_invoked() -> Self {
        let name = Name::invoked();
        Self::command_as(name)
            .try_get_matches()
            .and_then(|matches| Self::from_arg_matches(&matches))
            .and_then(|cli| cli.check(name))
            .unwrap_or_else(|error| {
                if error.kind() == ErrorKind::DisplayVersion {
                    // Printed bare, with no logging and no side effects, because
                    // `POST /api/server/self-upgrade` runs exactly this on a binary
                    // it is deciding whether to install and reads the whole of
                    // stdout as the answer; clap's would put the name in front.
                    println!("{}", droppen_http::SERVER_VERSION);
                    std::process::exit(0);
                }
                error.exit()
            })
    }

    /// The command line as parsed, or what clap's grammar cannot say by itself:
    /// the answer to an `up` whose server command line would not start a
    /// server ([`UpArgs::check`]).
    pub fn check(self, name: Name) -> Result<Self, clap::Error> {
        if let Some(Command::Up(up)) = &self.command {
            up.check(name)?;
        }
        Ok(self)
    }

    /// The command to run: `serve` when none was named.
    pub fn into_command(self) -> Command {
        self.command.unwrap_or(Command::Serve)
    }
}

impl Command {
    /// Run every command but `up`, which [`UpArgs::run`] runs outside the
    /// runtime.
    pub async fn run(self) -> GotchaResult<()> {
        match self {
            // `serve` is the default. It takes no arguments, so clap has
            // already answered its `--help` and refused anything else, before
            // the instance is locked or a port bound.
            Command::Serve => RemoteHandApp::default().run_server().await,
            Command::ExportOpenapi(args) => args.run().await,
            // Local accounts. Outside the server on purpose: the first account has
            // to exist before anyone can log in to create one, and the trust anchor
            // for that is the operating system — whoever can run this binary already
            // has everything the API could hand them. See `droppen_auth::cli`.
            Command::User(args) => args.run().await.map_err(GotchaError::message),
            // The one-time code a server in its setup state printed when it
            // started, read back from the file it wrote — for whoever missed the
            // banner, or started the server as a service.
            Command::SetupCode(args) => args.run().await.map_err(GotchaError::message),
            // The page, opened in this device's browser — signed in as the
            // device's owner while the instance has no account. The proof is the
            // operating system's: only this user can reach the running server's
            // control socket (`droppen_auth::local_open`).
            Command::Open(args) => args.run().await.map_err(GotchaError::message),
            // The plugins installed in an instance: install, uninstall, switches,
            // and each one's document store. Outside the server for the reason
            // `user` is, and safe beside a running one (`droppen_plugins::cli`).
            Command::Plugin(args) => args.run().await.map_err(GotchaError::message),
            // The cloud agent. Outside `serve` entirely, so an instance nobody
            // enrolls is unchanged.
            Command::Agent(args) => args.run().await.map_err(GotchaError::message),
            // The other half of the self-upgrade health check: prove this build
            // can load the configuration it is about to be started with, which
            // `--version` alone says nothing about. Hidden from the usage string
            // for the same reason `pty-shim` is — it exists for one caller, and
            // that caller is us.
            Command::Preflight(_) => {
                let config = droppen_http::config::load(std::env::var("GOTCHA_ACTIVE_PROFILE").ok())?;
                println!("{} ok (instance {})", droppen_http::SERVER_VERSION, config.app.instance());
                Ok(())
            }
            // Hidden on purpose: nothing but the server itself should ever run
            // this, and it is documented where it is spawned rather than in a usage
            // string a user might act on.
            Command::PtyShim(args) => args.run().await.map_err(GotchaError::message),
            // Hidden for the same reason, and the same shape: the shim that holds a
            // resident claude's pipes so a server upgrade does not kill the session.
            Command::SessionShim(args) => args.run().await.map_err(GotchaError::message),
            // Hidden for the same reason `pty-shim` is, and with the same kind of
            // caller: the `droppen-notify` on a session's PATH is one line of shell
            // that `exec`s this. It is useless without the environment that spawn was
            // given, so a usage string offering it to a person would be offering
            // them a command that always answers "no channel configured".
            Command::Notify(args) => args.run().await.map_err(GotchaError::message),
            // Hidden: launched by ACP/Claude/Codex as their `droppen-agents` stdio MCP server.
            Command::McpAgents(args) => args.run().await.map_err(GotchaError::message),
            // Hidden: launched by ACP agents as a stdio bridge to `/api/mcp-proxy/{id}`.
            Command::McpBridge(args) => args.run().await.map_err(GotchaError::message),
            Command::Up(_) => unreachable!("`up` never reaches the async dispatcher"),
        }
    }
}

/// Said under the old name; [`Cli::command_as`] shows it as `droppen` when that
/// is the name it was run as, after the command list clap generates.
const USAGE: &str = "\
USAGE:
    remote-hand-server [serve]
    remote-hand-server up [--] [serve]
    remote-hand-server user add|list|passwd|rm [<name>] [--instance <name>]
    remote-hand-server open [--print] [--instance <name>]
    remote-hand-server setup-code [--instance <name>]
    remote-hand-server agent enroll <code>|- --hub <url> | run | status [--instance <name>]
    remote-hand-server plugin list | enable <id> | disable <id> | verify <id>
                              | export <id> [--out <file>]
                              | import <id> [<file>] [--replace]
                              | purge <id> --yes          [--instance <name>]
    remote-hand-server export-openapi [--out <path>]
    remote-hand-server --version

`user` manages the local accounts of **one instance**, in
~/.local/share/remote-hand/instances/<instance>/users.json — the instance
$APP_INSTANCE names, or the one --instance says. Every request to a server needs
a session; nobody is let in for connecting from this device. Once an instance
has an account, that means logging in (POST /api/auth/login). **An instance with
no account is in its setup state**: `open` opens its page in this device's
browser signed in as the device's owner (the running server hands this
operating-system user — and nobody else — a one-time link), and from anywhere
else the first account is made on the page with the one-time setup code the
server keeps in <data>/instances/<instance>/setup-code (`setup-code` shows it;
it is printed only to a terminal). `user add` makes it here, with no code:
whoever can run this binary already has the operating-system account the
server runs as. Accounts belong to one instance: another instance on the same
machine has its own. `APP_AUTH__ENABLED=false` switches authentication off — every
route then answers anyone who can reach the port; for development and tests
only.

`agent` is the cloud agent: `agent enroll` joins this instance to a Droppen
account (it needs a local account first, because a linked device's page reaches
other devices), `agent status` says where it stands, `agent unenroll` leaves.
`remote-hand-server agent` alone prints the details. An instance that is never
enrolled serves exactly as before.

`plugin` manages the plugins installed in one instance: `install <file.tgz>`
unpacks and checks a package under <data>/instances/<instance>/plugin-packages/
and switches it on, `uninstall` removes the code (documents and the switch
stay), `list` shows each one's build, and `enable`/`disable` switch one (the
settings page does the same; `[plugins] enable`/`disable` in the configuration,
or APP_PLUGINS__ENABLE/DISABLE, pin it). Each plugin's document store lives
under <data>/instances/<instance>/plugins/<id>/ — export it as JSON, import such
a file back, check it, or move it aside once the plugin is off.
`remote-hand-server plugin` alone prints the details.

`up` supervises a server: it restarts one on a clean exit (which is how
`POST /api/server/self-upgrade` restarts into a new binary), backs off and rolls
back a binary that will not stay up, and reaps orphaned processes — so it is what
should be pid 1 in a container. A server that exits 75 (EX_TEMPFAIL) because
another one already owns its instance is not a bad binary: `up` keeps retrying
until that one is gone, and rolls nothing back.

Configuration comes from configurations/application.toml and the APP_ prefix,
e.g. APP_SERVER__PORT=9000, APP_HOME_DIR=/tmp/fake-home.";

/// `up`'s usage line, said under the old name like [`USAGE`].
const UP_USAGE_LINE: &str = "remote-hand-server up [--] [serve]";

/// `up --help`'s prose, said under the old name like [`USAGE`].
const UP_USAGE: &str = "\
What follows `up` is the command line of the server it supervises, `serve`
when there is none: `remote-hand-server up`, `remote-hand-server up serve` and
`remote-hand-server up -- serve` (what the installed service runs) are the same.
A command line that would not start a server is answered before anything
starts: the help or version it asks for is printed, and anything else (an
unknown flag, another command) is refused.

The server is restarted on a clean exit (which is how
`POST /api/server/self-upgrade` restarts into a new binary); a binary that will
not stay up is backed off and rolled back; orphaned processes are reaped, so
`up` is what should be pid 1 in a container. `SIGTERM` or `SIGINT` stops the
server and then `up`.";


#[cfg(test)]
pub(crate) mod tests;
