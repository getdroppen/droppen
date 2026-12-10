use clap::error::ErrorKind;

use super::agent::{AgentArgs, AgentCommand};
use super::*;
use droppen_auth::cli::{UserArgs, UserCommand};

/// `argv` (everything after the program name) as this binary parses it.
pub(crate) fn parse(argv: &[&str]) -> Result<Command, clap::Error> {
    Cli::try_parse_from(std::iter::once("remote-hand-server").chain(argv.iter().copied()))
        .and_then(|cli| cli.check(Name::Legacy))
        .map(Cli::into_command)
}

/// `command` followed by `words`, as this binary parses it.
pub(crate) fn parse_words(command: &str, words: &[String]) -> Result<Command, clap::Error> {
    let argv: Vec<&str> = std::iter::once(command).chain(words.iter().map(String::as_str)).collect();
    parse(&argv)
}

/// `--version` and `preflight` print the HTTP kit's version, which has to
/// be this binary's build and not the kit crate's own `0.1.0`, and in a git
/// checkout it names the commit, which self-update tells builds apart by.
/// The plain version the crates name the release by is this binary's too.
#[test]
fn the_version_printed_is_the_servers_own() {
    assert_eq!(droppen_http::PACKAGE_VERSION, env!("CARGO_PKG_VERSION"));
    assert_eq!(droppen_http::RUNTIME_VERSION, concat!("rust/", env!("CARGO_PKG_VERSION")));
    let rev = droppen_http::SERVER_VERSION
        .strip_prefix(env!("CARGO_PKG_VERSION"))
        .expect("the server's version first");
    // The build script asks git from this same checkout. A tree with no
    // commit to name (a source tarball, a copy without `.git`) has no rev.
    let checkout = std::process::Command::new("git")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .is_ok_and(|out| out.status.success() && !out.stdout.trim_ascii().is_empty());
    if checkout {
        assert!(
            rev.starts_with("+g") && rev.len() > "+g".len(),
            "a build in a git checkout names its commit: {rev:?}"
        );
    } else {
        assert!(rev.is_empty() || rev.starts_with("+g"), "{rev:?}");
    }
}

fn kind(argv: &[&str]) -> ErrorKind {
    match parse(argv) {
        Ok(command) => panic!("{argv:?} must be refused, got {command:?}"),
        Err(error) => error.kind(),
    }
}

/// `words` as the owned strings a command's own parse takes.
pub(crate) fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_string()).collect()
}

fn tail(words: &[&str]) -> RawTail {
    RawTail { args: args(words) }
}

/// Every command, with the raw tails exactly as clap leaves them.
#[test]
fn the_tree_recognizes_every_command() {
    for (argv, expected) in [
        (vec![], Command::Serve),
        (vec!["--"], Command::Serve),
        (vec!["serve"], Command::Serve),
        (vec!["serve", "--"], Command::Serve),
        (vec!["preflight", "--help"], Command::Preflight(tail(&["--help"]))),
        (vec!["preflight", "junk"], Command::Preflight(tail(&["junk"]))),
        (vec!["up", "--"], Command::Up(UpArgs { child: args(&["serve"]) })),
    ] {
        assert_eq!(parse(&argv).expect("parses"), expected, "{argv:?}");
    }
    for (argv, name) in [
        (vec!["user", "list"], "user"),
        (vec!["setup-code"], "setup-code"),
        (vec!["open", "--print"], "open"),
        (vec!["plugin", "list"], "plugin"),
        (vec!["agent", "status"], "agent"),
        (vec!["notify", "title"], "notify"),
        (vec!["export-openapi", "--out", "x"], "export-openapi"),
        (vec!["pty-shim", "--socket", "s", "--exit-file", "e", "--", "sh"], "pty-shim"),
        (
            vec!["session-shim", "--socket", "s", "--stderr-file", "r", "--exit-file", "e", "--", "claude"],
            "session-shim",
        ),
    ] {
        let parsed = parse(&argv).expect("parses");
        let matched = match (&parsed, name) {
            (Command::User(_), "user")
            | (Command::SetupCode(_), "setup-code")
            | (Command::Open(_), "open")
            | (Command::Plugin(_), "plugin")
            | (Command::Agent(_), "agent")
            | (Command::Notify(_), "notify")
            | (Command::ExportOpenapi(_), "export-openapi")
            | (Command::PtyShim(_), "pty-shim")
            | (Command::SessionShim(_), "session-shim") => true,
            _ => false,
        };
        assert!(matched, "{argv:?} parsed as {parsed:?}");
    }
}

/// Help and version are clap's; `--version` is printed bare by
/// [`Cli::parse_invoked`] because self-upgrade reads all of stdout.
#[test]
fn help_and_version_are_claps() {
    for argv in [
        vec!["--help"],
        vec!["-h"],
        vec!["--help", "extra"],
        vec!["-hV"],
        vec!["-h", "--bogus"],
        vec!["--help", "--version"],
    ] {
        assert_eq!(kind(&argv), ErrorKind::DisplayHelp, "{argv:?}");
    }
    for argv in [
        vec!["--version"],
        vec!["-V"],
        vec!["--version", "extra"],
        vec!["-Vh"],
        vec!["-V", "--bogus"],
        vec!["--version", "--help"],
    ] {
        assert_eq!(kind(&argv), ErrorKind::DisplayVersion, "{argv:?}");
    }
    for (argv, expected) in [
        (vec!["--help=1"], ErrorKind::TooManyValues),
        (vec!["--version=1"], ErrorKind::TooManyValues),
        (vec!["bogus"], ErrorKind::InvalidSubcommand),
        (vec!["help"], ErrorKind::InvalidSubcommand),
        (vec!["--bogus"], ErrorKind::UnknownArgument),
        (vec!["-x"], ErrorKind::UnknownArgument),
        (vec!["--", "serve"], ErrorKind::UnknownArgument),
    ] {
        assert_eq!(kind(&argv), expected, "{argv:?}");
    }
}

/// `up`'s own `--help` is clap's, and what follows `up` has to start a
/// server: a line its server would answer and leave is answered here
/// instead, before a supervisor exists to restart it in a loop.
#[test]
fn up_has_its_own_help_and_supervises_only_serve() {
    for argv in [
        vec!["up", "--help"],
        vec!["up", "-h"],
        vec!["up", "-h", "--bogus"],
        vec!["up", "--help", "serve"],
    ] {
        assert_eq!(kind(&argv), ErrorKind::DisplayHelp, "{argv:?}");
    }
    // The help or version the server's line asks for, as the server
    // would print it.
    for argv in [vec!["up", "--", "--help"], vec!["up", "--", "-h"], vec!["up", "--", "user", "--help"]] {
        assert_eq!(kind(&argv), ErrorKind::DisplayHelp, "{argv:?}");
    }
    for argv in [vec!["up", "--version"], vec!["up", "-V"], vec!["up", "--", "--version"]] {
        assert_eq!(kind(&argv), ErrorKind::DisplayVersion, "{argv:?}");
    }
    for argv in [
        vec!["up", "--bogus"],
        vec!["up", "-x"],
        vec!["up", "bogus"],
        vec!["up", "--port", "9000"],
        vec!["up", "--bogus", "serve"],
        vec!["up", "user", "list"],
        vec!["up", "--", "user", "list"],
        vec!["up", "--", "preflight"],
        vec!["up", "--", "up"],
    ] {
        assert_eq!(kind(&argv), ErrorKind::InvalidValue, "{argv:?}");
    }
    // The refusal is `up`'s, under the name it was run as.
    let refused = Cli::try_parse_from(["droppen", "up", "--bogus"])
        .and_then(|cli| cli.check(Name::Droppen))
        .expect_err("refused")
        .to_string();
    assert!(
        refused.contains("`up` supervises a server, and `--bogus` does not start one"),
        "{refused}"
    );
    assert!(refused.contains("Usage: droppen up [--] [serve]"), "{refused}");
}

/// `up` answers what `serve` answers: its `--help`, printed once, and its
/// refusal of any argument, said once, with nothing supervised.
#[test]
fn up_answers_what_serve_answers() {
    let up = |child: &[&str]| UpArgs { child: args(child) };
    assert_eq!(up(&["serve"]).check(Name::Droppen).map_err(|error| error.kind()), Ok(()));
    for child in [&["serve", "--help"][..], &["serve", "-h"]] {
        let help = up(child).check(Name::Droppen).expect_err("help");
        assert_eq!(help.kind(), ErrorKind::DisplayHelp, "{child:?}");
        assert!(
            help.to_string().contains("Usage: droppen serve"),
            "{child:?} prints `serve`'s help: {help}"
        );
    }
    for child in [&["serve", "--bogus"][..], &["serve", "--flag"], &["serve", "--", "x"]] {
        let refused = up(child).check(Name::Droppen).expect_err("refused");
        assert_eq!(refused.kind(), ErrorKind::UnknownArgument, "{child:?}");
        assert!(refused.to_string().contains("Usage: droppen serve"), "{refused}");
    }
}

/// `serve` takes no arguments. Its `--help` is clap's, and anything else
/// is a usage error — `--version` too, which only the top level answers —
/// so no word after `serve` starts a server.
#[test]
fn serve_takes_no_arguments() {
    for argv in [
        vec!["serve", "--help"],
        vec!["serve", "-h"],
        vec!["serve", "--help", "junk"],
        vec!["serve", "-h", "--bogus"],
    ] {
        assert_eq!(kind(&argv), ErrorKind::DisplayHelp, "{argv:?}");
    }
    for (argv, expected) in [
        (vec!["serve", "--version"], ErrorKind::UnknownArgument),
        (vec!["serve", "-V"], ErrorKind::UnknownArgument),
        (vec!["serve", "--bogus"], ErrorKind::UnknownArgument),
        (vec!["serve", "-x"], ErrorKind::UnknownArgument),
        (vec!["serve", "junk"], ErrorKind::UnknownArgument),
        (vec!["serve", "junk", "--x"], ErrorKind::UnknownArgument),
        (vec!["serve", "--", "--help"], ErrorKind::UnknownArgument),
        (vec!["serve", "--help=1"], ErrorKind::TooManyValues),
        (vec!["serve", "help"], ErrorKind::UnknownArgument),
    ] {
        assert_eq!(kind(&argv), expected, "{argv:?}");
    }
}

/// `export-openapi --out <path>`; without it the spec goes to stdout.
#[test]
fn export_openapi_takes_one_out() {
    let out = |path: Option<&str>| Command::ExportOpenapi(crate::export::ExportOpenapiArgs { out: path.map(Into::into) });
    for (argv, expected) in [
        (vec!["export-openapi"], out(None)),
        (vec!["export-openapi", "--out", "a.json"], out(Some("a.json"))),
        (vec!["export-openapi", "--out=a.json"], out(Some("a.json"))),
        (vec!["export-openapi", "--out", "--"], out(Some("--"))),
        (vec!["export-openapi", "--out", "a.json", "--out", "b.json"], out(Some("b.json"))),
    ] {
        assert_eq!(parse(&argv).expect("parses"), expected, "{argv:?}");
    }
    for (argv, expected) in [
        (vec!["export-openapi", "--out"], ErrorKind::InvalidValue),
        (vec!["export-openapi", "junk"], ErrorKind::UnknownArgument),
        (vec!["export-openapi", "--out", "a.json", "junk"], ErrorKind::UnknownArgument),
    ] {
        assert_eq!(kind(&argv), expected, "{argv:?}");
    }
}

fn user(app: u8, yes: u8, command: UserCommand) -> Command {
    Command::User(UserArgs {
        instance: args(&["probe"]),
        app,
        yes,
        command,
    })
}

/// The argv other programs pass, pinned to what each must mean: the
/// desktop app's `user` calls (`desktop/core/src/accounts.rs`, always
/// ending `--instance I`), `scripts/install.sh`'s `user add`, `agent
/// status` and `agent enroll -`, and the supervisor's, the service files'
/// and self-upgrade's `up`, `serve`, `--version` and `preflight`.
#[test]
fn the_argv_other_programs_pass_is_pinned() {
    for (argv, expected) in [
        (vec!["user", "list", "--instance", "probe"], user(0, 0, UserCommand::List)),
        (vec!["user", "list", "--app", "--instance", "probe"], user(1, 0, UserCommand::List)),
        (
            vec!["agent", "status", "--instance", "probe"],
            Command::Agent(AgentArgs {
                hub: None,
                instance: args(&["probe"]),
                command: AgentCommand::Status,
            }),
        ),
        (
            vec!["agent", "enroll", "-", "--hub", "ws://127.0.0.1:1", "--instance", "probe"],
            Command::Agent(AgentArgs {
                hub: Some("ws://127.0.0.1:1".to_string()),
                instance: args(&["probe"]),
                command: AgentCommand::Enroll { code: "-".to_string() },
            }),
        ),
        (vec!["serve"], Command::Serve),
        (vec![], Command::Serve),
        (vec!["preflight"], Command::Preflight(tail(&[]))),
    ] {
        let parsed = parse(&argv).expect("parses");
        if let Command::User(args) = &parsed {
            assert!(args.flags_fit(), "{argv:?} runs");
        }
        assert_eq!(parsed, expected, "{argv:?}");
    }
    assert_eq!(kind(&["--version"]), ErrorKind::DisplayVersion);

    // What `up` supervises, by the way it is started. The launchd agent,
    // the systemd unit and the manual start in `scripts/install.sh`, and
    // the INSTALL texts, run `up -- serve`; `up` and `up serve` are typed
    // by hand. What follows the server's command is the server's own.
    for (argv, child) in [
        (vec!["up"], vec!["serve"]),
        (vec!["up", "--"], vec!["serve"]),
        (vec!["up", "serve"], vec!["serve"]),
        (vec!["up", "--", "serve"], vec!["serve"]),
    ] {
        let Command::Up(up) = parse(&argv).expect("parses") else {
            panic!("{argv:?} is `up`")
        };
        assert_eq!(up.child, args(&child), "{argv:?} supervises {child:?}");
    }

    // A user name may be anything `^[a-z0-9._-]{1,32}$` allows, so in the
    // name position a hyphen-led word is a name, never a flag.
    for name in ["droppen-app", "ada", "me", "--help", "-h", "-x", "-", "--x", "-hh", "--version", "-V"] {
        let named = |command: fn(String) -> UserCommand| command(name.to_string());
        for (argv, expected) in [
            (
                vec!["user", "add", name, "--app", "--instance", "probe"],
                user(1, 0, named(|name| UserCommand::Add { name })),
            ),
            (
                vec!["user", "passwd", name, "--instance", "probe"],
                user(0, 0, named(|name| UserCommand::Passwd { name })),
            ),
            (
                vec!["user", "mark-app", name, "--instance", "probe"],
                user(0, 0, named(|name| UserCommand::MarkApp { name })),
            ),
            (
                vec!["user", "rm", name, "--yes", "--instance", "probe"],
                user(0, 1, named(|name| UserCommand::Rm { name })),
            ),
            (
                vec!["user", "add", name, "--instance", "probe"],
                user(0, 0, named(|name| UserCommand::Add { name })),
            ),
        ] {
            let parsed = parse(&argv).expect("parses");
            let Command::User(args) = &parsed else { panic!("{argv:?}: {parsed:?}") };
            assert!(args.flags_fit(), "{argv:?} runs");
            assert_eq!(parsed, expected, "{argv:?}");
        }
    }

    // The one name clap cannot take: `--` ends the options, so a name of
    // exactly `--` is refused in these forms. Such an account is still
    // managed in the web settings.
    for (argv, expected) in [
        (vec!["user", "add", "--", "--app", "--instance", "probe"], ErrorKind::UnknownArgument),
        (vec!["user", "passwd", "--", "--instance", "probe"], ErrorKind::UnknownArgument),
        (vec!["user", "mark-app", "--", "--instance", "probe"], ErrorKind::UnknownArgument),
        (vec!["user", "rm", "--", "--yes", "--instance", "probe"], ErrorKind::UnknownArgument),
        (vec!["user", "add", "--", "--instance", "probe"], ErrorKind::UnknownArgument),
        (vec!["user", "add", "--instance", "probe", "--"], ErrorKind::MissingRequiredArgument),
    ] {
        assert_eq!(kind(&argv), expected, "{argv:?}");
    }
}

/// The shims' argv as the server spawns it (`terminals::spawn_shim`,
/// `provider::shim::spawn_via_shim`): flags, `--`, then the command whole.
#[test]
fn the_shim_spawns_are_pinned() {
    use droppen_provider::shim::SessionShimArgs;
    use droppen_pty::child::PtyShimArgs;
    let pty = |cols: Option<&str>, rows: Option<&str>, command: &[&str]| {
        Command::PtyShim(PtyShimArgs {
            socket: "/run/t.sock".into(),
            exit_file: "/run/t.exit".into(),
            cols: cols.map(Into::into),
            rows: rows.map(Into::into),
            command: args(command),
        })
    };
    let session = |buffer_bytes: Option<&str>, command: &[&str]| {
        Command::SessionShim(SessionShimArgs {
            socket: "/run/s.sock".into(),
            stderr_file: "/run/s.err".into(),
            exit_file: "/run/s.exit".into(),
            buffer_bytes: buffer_bytes.map(Into::into),
            command: args(command),
        })
    };
    for (argv, expected) in [
        (
            vec![
                "pty-shim",
                "--socket",
                "/run/t.sock",
                "--exit-file",
                "/run/t.exit",
                "--",
                "/bin/zsh",
                "-l",
            ],
            pty(None, None, &["/bin/zsh", "-l"]),
        ),
        (
            vec![
                "pty-shim",
                "--socket",
                "/run/t.sock",
                "--exit-file",
                "/run/t.exit",
                "--cols",
                "120",
                "--rows",
                "40",
                "--",
                "claude",
                "--help",
                "--",
                "-x",
            ],
            pty(Some("120"), Some("40"), &["claude", "--help", "--", "-x"]),
        ),
        (
            vec![
                "session-shim",
                "--socket",
                "/run/s.sock",
                "--stderr-file",
                "/run/s.err",
                "--exit-file",
                "/run/s.exit",
                "--",
                "claude",
                "-p",
                "--verbose",
            ],
            session(None, &["claude", "-p", "--verbose"]),
        ),
        (
            vec![
                "session-shim",
                "--socket",
                "/run/s.sock",
                "--stderr-file",
                "/run/s.err",
                "--exit-file",
                "/run/s.exit",
                "--buffer-bytes",
                "1048576",
                "--",
                "claude",
                "--",
            ],
            session(Some("1048576"), &["claude", "--"]),
        ),
    ] {
        assert_eq!(parse(&argv).expect("parses"), expected, "{argv:?}");
    }
}

/// The `user`, `setup-code` and `open` command lines as this binary parses
/// them (`droppen_auth::cli`).
mod auth;

/// The `plugin` command line as this binary parses it
/// (`droppen_plugins::cli`).
mod plugins;

/// The `agent` command line as this binary parses and runs it
/// (`cli::agent`).
mod agent;

/// The `notify` command line as this binary parses it
/// (`droppen_notify::notify::cli`).
mod notify;

/// The `pty-shim` command line as this binary parses it.
mod pty_shim {
    use std::path::PathBuf;

    use clap::error::ErrorKind;

    use super::super::Command;
    use droppen_pty::child::PtyShimArgs;

    fn parse(words: &[String]) -> Result<PtyShimArgs, clap::Error> {
        match super::parse_words("pty-shim", words)? {
            Command::PtyShim(parsed) => Ok(parsed),
            other => panic!("{words:?} parsed as {other:?}"),
        }
    }

    #[test]
    fn the_command_line_needs_both_paths_and_a_separator() {
        let argv: Vec<String> = ["--socket", "/tmp/a.sock", "--exit-file", "/tmp/a.exit", "--", "/bin/sh", "-l"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let args = parse(&argv).expect("parse");
        assert_eq!(args.socket, PathBuf::from("/tmp/a.sock"));
        assert_eq!(args.exit_file, PathBuf::from("/tmp/a.exit"));
        assert_eq!(args.command, vec!["/bin/sh".to_string(), "-l".to_string()]);

        let missing_separator: Vec<String> = ["--socket", "/tmp/a.sock", "--exit-file", "/tmp/a.exit"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            parse(&missing_separator).unwrap_err().kind(),
            ErrorKind::MissingRequiredArgument,
            "the command must follow `--`"
        );

        let empty_command: Vec<String> = ["--socket", "/s", "--exit-file", "/e", "--"].iter().map(|s| s.to_string()).collect();
        assert_eq!(parse(&empty_command).unwrap_err().kind(), ErrorKind::MissingRequiredArgument);

        let no_socket: Vec<String> = ["--exit-file", "/e", "--", "/bin/sh"].iter().map(|s| s.to_string()).collect();
        assert_eq!(parse(&no_socket).unwrap_err().kind(), ErrorKind::MissingRequiredArgument);

        // An argument that looks like a flag is only a flag *before* the
        // separator; after it, it belongs to the shell.
        let after: Vec<String> = ["--socket", "/s", "--exit-file", "/e", "--", "/bin/sh", "--socket", "-c", "echo"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let parsed = parse(&after).expect("parse");
        assert_eq!(&parsed.command[1..], ["--socket", "-c", "echo"]);
    }
}
