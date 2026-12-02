//! The names this binary answers to: `droppen`, `droppen-server` (the build
//! output), and `remote-hand-server` (the name it is installed under).
//!
//! One binary, one behaviour. A release ships it as `droppen` and
//! `remote-hand-server` in the tarball (one file), the installer puts it at
//! `<data>/bin/remote-hand-server` and adds `<data>/bin/droppen` beside it, and
//! the build output is `droppen-server`. Nothing here changes what a command
//! *does*: `argv[0]` only picks the words a person reads — the usage, the
//! commands an error suggests, and the prefix on stderr.
//!
//! * Run as `droppen` (any path whose last part is `droppen`): the usage and the
//!   suggested commands say `droppen`, and errors start with `droppen:`.
//! * Run as `droppen-server`: the usage and suggestions say `droppen-server`,
//!   and errors still start with `droppen:`.
//! * Run under the old name — `remote-hand-server`, the supervisor's child of
//!   an old unit, a test binary: the usage says `remote-hand-server`, and
//!   errors start with `remote-hand:`, which scripts that grep for it keep
//!   relying on.
//!
//! The managed binary stays `<data>/bin/remote-hand-server`; the launchd jobs,
//! systemd units, the `up` supervisor, self-upgrade and the `.prev`/`.bad`
//! rollback ladder all keep that name. `droppen` there is only a link to it.
//! So the server `droppen up` starts runs under the old name, and `up` says
//! which name it was run as in [`RUN_AS_ENV`] instead.
//!
//! [`droppen_path`] is the other half: the path a person on this device types
//! to run this server, which the web app shows in the commands it asks people
//! to type (`/api/auth/status`'s `droppenPath`).

use std::borrow::Cow;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The new name, and the one file name that selects it.
pub const DROPPEN: &str = "droppen";
/// The build output's name.
pub const DROPPEN_SERVER: &str = "droppen-server";
/// The name the installer and supervisor manage.
pub const LEGACY_COMMAND: &str = "remote-hand-server";

/// What `up` sets on the server it starts when it was run as `droppen` or
/// `droppen-server`: that server runs from `<data>/bin/remote-hand-server`, so
/// its own `argv[0]` is the old name whatever a person typed. Read only under
/// that name ([`Name::from_argv0_and_run_as`]), and never handed on to what
/// the server starts ([`crate::process_env::clean_env`]).
pub const RUN_AS_ENV: &str = "DROPPEN_RUN_AS";

/// Which name this process was started under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Name {
    /// `droppen`.
    Droppen,
    /// `droppen-server`.
    Server,
    /// `remote-hand-server`, or anything else.
    Legacy,
}

impl Name {
    /// The name `argv[0]` selects: `droppen` when its last path component is
    /// `droppen` (in any case — macOS file names are case-insensitive), the old
    /// name otherwise.
    pub fn from_argv0(argv0: Option<&OsStr>) -> Self {
        let base = argv0.and_then(|arg| Path::new(arg).file_name()).and_then(OsStr::to_str);
        match base {
            Some(base) if base.eq_ignore_ascii_case(DROPPEN) => Self::Droppen,
            Some(base) if base.eq_ignore_ascii_case(DROPPEN_SERVER) => Self::Server,
            _ => Self::Legacy,
        }
    }

    /// [`Name::from_argv0`], unless `argv[0]` is the old name itself and
    /// `run_as` ([`RUN_AS_ENV`]) names `droppen` or `droppen-server`: then that
    /// one. Any other `run_as` is ignored.
    pub fn from_argv0_and_run_as(argv0: Option<&OsStr>, run_as: Option<&str>) -> Self {
        let base = argv0.and_then(|arg| Path::new(arg).file_name()).and_then(OsStr::to_str);
        let legacy = base.is_some_and(|base| base.eq_ignore_ascii_case(LEGACY_COMMAND));
        match run_as {
            Some(DROPPEN) if legacy => Self::Droppen,
            Some(DROPPEN_SERVER) if legacy => Self::Server,
            _ => Self::from_argv0(argv0),
        }
    }

    /// This process's name, read from `argv[0]` (and [`RUN_AS_ENV`]) once.
    pub fn invoked() -> Self {
        static NAME: OnceLock<Name> = OnceLock::new();
        *NAME.get_or_init(|| {
            Self::from_argv0_and_run_as(std::env::args_os().next().as_deref(), crate::env::var(RUN_AS_ENV).as_deref())
        })
    }

    /// What `up` run under this name sets as [`RUN_AS_ENV`] on its server:
    /// nothing under the old name, whose server says it as it always did.
    pub fn run_as(self) -> Option<&'static str> {
        match self {
            Self::Legacy => None,
            name => Some(name.command()),
        }
    }

    /// The command a person types: `droppen` or `remote-hand-server`.
    pub fn command(self) -> &'static str {
        match self {
            Self::Droppen => DROPPEN,
            Self::Server => DROPPEN_SERVER,
            Self::Legacy => LEGACY_COMMAND,
        }
    }

    /// What starts an error on stderr: `droppen`, or `remote-hand` under the
    /// old name, which scripts grep for.
    pub fn error_prefix(self) -> &'static str {
        match self {
            Self::Droppen | Self::Server => DROPPEN,
            Self::Legacy => "remote-hand",
        }
    }

    /// `text` with every command `remote-hand-server` in it said as this name.
    ///
    /// Only the command word is rewritten, not a path or a file that contains
    /// it: `remote-hand-server user add` and `` `remote-hand-server up` ``
    /// become `droppen …` (or `droppen-server …`), while
    /// `<data>/bin/remote-hand-server`, `remote-hand-server.prev` and
    /// `remote-hand-server-x` stay as they are — those name files on disk.
    /// Under the old name `text` comes back untouched.
    pub fn rewrite(self, text: &str) -> Cow<'_, str> {
        if self == Self::Legacy || !text.contains(LEGACY_COMMAND) {
            return Cow::Borrowed(text);
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find(LEGACY_COMMAND) {
            let (before, from) = rest.split_at(at);
            let after = &from[LEGACY_COMMAND.len()..];
            let previous = before.chars().last().or_else(|| out.chars().last());
            let starts_a_word = !previous.is_some_and(|c| c == '/' || is_name_char(c));
            let mut next = after.chars();
            let ends_a_word = match next.next() {
                None => true,
                // `remote-hand-server.prev` is a file; `… remote-hand-server.` ends a sentence.
                Some('.') => !next.next().is_some_and(|c| c.is_ascii_alphanumeric()),
                Some(c) => !is_name_char(c),
            };
            out.push_str(before);
            out.push_str(if starts_a_word && ends_a_word { self.command() } else { LEGACY_COMMAND });
            rest = after;
        }
        out.push_str(rest);
        Cow::Owned(out)
    }
}

/// Characters that continue a command or file name.
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'
}

/// The path a person on this device types to run this server's binary, with
/// the home directory as `~`.
///
/// The `droppen` link beside the running binary when there is one (the
/// installer's `<data>/bin/droppen`, a release tarball's `droppen`), else the
/// running binary itself. Shown before anyone signs in (the login page's
/// "create an account" hint), hence `~` rather than a path with the account's
/// name in it.
pub fn droppen_path() -> String {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(DROPPEN_SERVER));
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from);
    droppen_path_for(&exe, home.as_deref())
}

/// [`droppen_path`], with the executable and the home directory supplied.
pub fn droppen_path_for(exe: &Path, home: Option<&Path>) -> String {
    // Linux names a binary replaced while it runs (an upgrade before the
    // restart) `<path> (deleted)`; the path is still the one to type.
    let exe = match exe.to_str().and_then(|text| text.strip_suffix(" (deleted)")) {
        Some(stripped) => PathBuf::from(stripped),
        None => exe.to_path_buf(),
    };
    let chosen = if Name::from_argv0(exe.file_name()) == Name::Droppen {
        exe
    } else {
        match exe.parent().map(|dir| dir.join(DROPPEN)) {
            Some(link) if same_file(&link, &exe) => link,
            _ => exe,
        }
    };
    abbreviate_home(&chosen, home)
}

/// Whether two paths are one file once links are followed.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
    }
}

/// `text` as one word of a POSIX shell: as it is when nothing in it is
/// special, else in single quotes — after a leading `~/`, which expands only
/// unquoted. The web app's `shellWord` (`web/src/lib/droppen-command.ts`).
pub fn shell_word(text: &str) -> String {
    let plain = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '~' | '-'))
    };
    if plain(text) {
        return text.to_string();
    }
    let quote = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    match text.strip_prefix("~/") {
        Some(rest) => format!("~/{}", quote(rest)),
        None => quote(text),
    }
}

/// `path` with a leading home directory written `~`.
pub fn abbreviate_home(path: &Path, home: Option<&Path>) -> String {
    if let Some(rest) = home
        .filter(|home| home.is_absolute() && home != &Path::new("/"))
        .and_then(|home| path.strip_prefix(home).ok())
    {
        if !rest.as_os_str().is_empty() {
            return format!("~/{}", rest.to_string_lossy());
        }
    }
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv0_selects_the_name_the_binary_was_run_as() {
        for argv0 in ["droppen", "/Users/a/.local/share/remote-hand/bin/droppen", "./droppen", "Droppen"] {
            assert_eq!(Name::from_argv0(Some(OsStr::new(argv0))), Name::Droppen, "{argv0}");
        }
        for argv0 in ["droppen-server", "/w/target/debug/droppen-server", "Droppen-Server"] {
            assert_eq!(Name::from_argv0(Some(OsStr::new(argv0))), Name::Server, "{argv0}");
        }
        for argv0 in [
            "remote-hand-server",
            "/Users/a/.local/share/remote-hand/bin/remote-hand-server",
            "/w/target/debug/deps/droppen_server-1a2b",
            "droppen-relay",
            "/opt/droppen/bin/server",
            "",
        ] {
            assert_eq!(Name::from_argv0(Some(OsStr::new(argv0))), Name::Legacy, "{argv0}");
        }
        assert_eq!(Name::from_argv0(None), Name::Legacy);
    }

    /// The server `up` starts runs from `<data>/bin/remote-hand-server`: the
    /// name `up` was run as comes in `DROPPEN_RUN_AS`, honoured only under the
    /// old name, and only for the two names it can be.
    #[test]
    fn under_the_old_name_run_as_says_the_name_up_was_run_as() {
        let installed = Some(OsStr::new("/home/a/.local/share/remote-hand/bin/remote-hand-server"));
        assert_eq!(Name::from_argv0_and_run_as(installed, Some("droppen")), Name::Droppen);
        assert_eq!(Name::from_argv0_and_run_as(installed, Some("droppen-server")), Name::Server);
        for ignored in [None, Some(""), Some("remote-hand-server"), Some("Droppen"), Some("droppen up"), Some("sh")] {
            assert_eq!(Name::from_argv0_and_run_as(installed, ignored), Name::Legacy, "{ignored:?}");
        }
        // Only under the old name: argv[0] says it everywhere else.
        assert_eq!(Name::from_argv0_and_run_as(Some(OsStr::new("droppen")), Some("droppen-server")), Name::Droppen);
        assert_eq!(Name::from_argv0_and_run_as(Some(OsStr::new("droppen-server")), Some("droppen")), Name::Server);
        for argv0 in ["/w/target/debug/deps/droppen_server-1a2b", "remote-hand-server.prev", ""] {
            assert_eq!(Name::from_argv0_and_run_as(Some(OsStr::new(argv0)), Some("droppen")), Name::Legacy, "{argv0}");
        }
        assert_eq!(Name::from_argv0_and_run_as(None, Some("droppen")), Name::Legacy);
    }

    #[test]
    fn up_hands_on_the_new_names_only() {
        assert_eq!(Name::Droppen.run_as(), Some("droppen"));
        assert_eq!(Name::Server.run_as(), Some("droppen-server"));
        assert_eq!(Name::Legacy.run_as(), None, "under the old name its server is started as it always was");
    }

    #[test]
    fn each_name_has_its_command_and_error_prefix() {
        assert_eq!(Name::Droppen.command(), "droppen");
        assert_eq!(Name::Droppen.error_prefix(), "droppen");
        assert_eq!(Name::Server.command(), "droppen-server");
        assert_eq!(Name::Server.error_prefix(), "droppen");
        assert_eq!(Name::Legacy.command(), "remote-hand-server");
        assert_eq!(Name::Legacy.error_prefix(), "remote-hand", "scripts grep for `remote-hand:`");
    }

    #[test]
    fn the_new_name_rewrites_commands_and_leaves_files_alone() {
        let d = Name::Droppen;
        assert_eq!(d.rewrite("    remote-hand-server user add <name>"), "    droppen user add <name>");
        assert_eq!(
            d.rewrite("run `remote-hand-server agent unenroll` first"),
            "run `droppen agent unenroll` first"
        );
        assert_eq!(d.rewrite("(remote-hand-server plugin disable x)"), "(droppen plugin disable x)");
        assert_eq!(d.rewrite("APP_HOME_DIR=/x remote-hand-server serve"), "APP_HOME_DIR=/x droppen serve");
        assert_eq!(d.rewrite("start it with remote-hand-server."), "start it with droppen.");
        assert_eq!(d.rewrite("remote-hand-server"), "droppen");
        // Files and paths keep their names.
        for kept in [
            "~/.local/share/remote-hand/bin/remote-hand-server",
            "<data>/bin/remote-hand-server.prev",
            "remote-hand-server.bad",
            "remote-hand-server-aarch64",
            "my-remote-hand-server",
            "~/.local/share/remote-hand/instances",
        ] {
            assert_eq!(d.rewrite(kept), kept);
        }
        assert_eq!(
            d.rewrite("remote-hand-server up runs <data>/bin/remote-hand-server"),
            "droppen up runs <data>/bin/remote-hand-server"
        );
        assert!(matches!(d.rewrite("nothing to change"), Cow::Borrowed(_)));

        let s = Name::Server;
        assert_eq!(s.rewrite("    remote-hand-server user add <name>"), "    droppen-server user add <name>");
        assert_eq!(
            s.rewrite("run `remote-hand-server agent unenroll` first"),
            "run `droppen-server agent unenroll` first"
        );
        for kept in [
            "~/.local/share/remote-hand/bin/remote-hand-server",
            "<data>/bin/remote-hand-server.prev",
            "remote-hand-server.bad",
            "remote-hand-server-aarch64",
            "my-remote-hand-server",
        ] {
            assert_eq!(s.rewrite(kept), kept);
        }
    }

    #[test]
    fn a_value_is_quoted_only_where_a_shell_needs_it() {
        assert_eq!(shell_word("bob"), "bob");
        assert_eq!(shell_word("~/.local/share/bob-remote-hand"), "~/.local/share/bob-remote-hand");
        assert_eq!(shell_word("~/Library/Application Support/x"), "~/'Library/Application Support/x'", "`~` stays outside");
        assert_eq!(shell_word("/opt/o'brien"), r"'/opt/o'\''brien'");
        assert_eq!(shell_word("/opt/$x"), "'/opt/$x'");
        assert_eq!(shell_word(""), "''");
    }

    #[test]
    fn the_old_name_rewrites_nothing() {
        let text = "    remote-hand-server user add <name>";
        assert!(matches!(Name::Legacy.rewrite(text), Cow::Borrowed(t) if t == text));
    }

    #[cfg(unix)]
    #[test]
    fn the_command_path_is_the_droppen_link_beside_the_binary_or_else_the_binary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let bin = home.join(".local/share/remote-hand/bin");
        std::fs::create_dir_all(&bin).expect("bin");
        let server = bin.join("remote-hand-server");
        std::fs::write(&server, b"#!/bin/sh\n").expect("server");

        // No link: the binary itself, with the home directory as `~`.
        assert_eq!(droppen_path_for(&server, Some(home)), "~/.local/share/remote-hand/bin/remote-hand-server");
        assert_eq!(
            droppen_path_for(&server, None),
            server.to_string_lossy(),
            "without a home directory, the whole path"
        );

        // A `droppen` that is something else is not this server.
        std::fs::write(bin.join("droppen"), b"other").expect("other");
        assert_eq!(droppen_path_for(&server, Some(home)), "~/.local/share/remote-hand/bin/remote-hand-server");
        std::fs::remove_file(bin.join("droppen")).expect("rm");

        // The installer's link (relative, as it writes it).
        std::os::unix::fs::symlink("remote-hand-server", bin.join("droppen")).expect("link");
        assert_eq!(droppen_path_for(&server, Some(home)), "~/.local/share/remote-hand/bin/droppen");
        // A replaced binary, as Linux names it, still finds it.
        let deleted = PathBuf::from(format!("{} (deleted)", server.display()));
        assert_eq!(droppen_path_for(&deleted, Some(home)), "~/.local/share/remote-hand/bin/droppen");

        // A hard link, as in a release tarball.
        let unpacked = home.join("unpacked");
        std::fs::create_dir_all(&unpacked).expect("unpacked");
        std::fs::write(unpacked.join("droppen"), b"bin").expect("droppen");
        std::fs::hard_link(unpacked.join("droppen"), unpacked.join("remote-hand-server")).expect("hard link");
        assert_eq!(droppen_path_for(&unpacked.join("remote-hand-server"), Some(home)), "~/unpacked/droppen");

        // Run as `droppen`: that path.
        assert_eq!(droppen_path_for(&unpacked.join("droppen"), Some(home)), "~/unpacked/droppen");

        // Outside the home directory: the whole path.
        assert_eq!(
            droppen_path_for(Path::new("/usr/local/bin/remote-hand-server"), Some(home)),
            "/usr/local/bin/remote-hand-server"
        );
        // A home of `/` abbreviates nothing.
        assert_eq!(
            droppen_path_for(Path::new("/usr/local/bin/remote-hand-server"), Some(Path::new("/"))),
            "/usr/local/bin/remote-hand-server"
        );
    }
}
