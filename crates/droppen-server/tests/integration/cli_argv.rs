//! The command lines the server answers to, run against the real binary.
//!
//! Program-to-program argv is pinned byte-for-byte: `scripts/install.sh`'s `agent enroll - --hub … --instance …`
//! and the two shims the server spawns. Every other command keeps the meaning and exit code of what it
//! accepted before, but clap may now take more spellings (`--x=v`, `-xv`) and owns `--help`/`--version`.
//! `serve` no longer ignores what follows it: it takes no arguments, so its `--help` is help and any
//! other word is refused before a server starts.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use droppen_http::SERVER_VERSION;

use crate::common;

/// How long a command that answers and exits is given to exit.
const ANSWER_WITHIN: Duration = Duration::from_secs(20);

struct Invocation {
    home: tempfile::TempDir,
}

impl Invocation {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(home.path().join("data")).expect("data");
        std::fs::create_dir_all(home.path().join("config")).expect("config");
        Self { home }
    }

    fn run(&self, argv: &[&str]) -> Output {
        self.run_with_stdin(argv, b"")
    }

    fn run_with_stdin(&self, argv: &[&str], stdin: &[u8]) -> Output {
        self.run_command(Command::new(env!("CARGO_BIN_EXE_droppen-server")), argv, stdin)
    }

    /// `argv` run with `name` as the program's `argv[0]`, as a link of that name would run it.
    #[cfg(unix)]
    fn run_as(&self, name: &str, argv: &[&str]) -> Output {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new(env!("CARGO_BIN_EXE_droppen-server"));
        command.arg0(name);
        self.run_command(command, argv, b"")
    }

    fn run_command(&self, command: Command, argv: &[&str], stdin: &[u8]) -> Output {
        let mut child = self
            .prepare(command, argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn the server binary");
        child.stdin.as_mut().expect("stdin").write_all(stdin).expect("write stdin");
        child.wait_with_output().expect("wait")
    }

    /// `command` with `argv`, in this invocation's home.
    fn prepare(&self, mut command: Command, argv: &[&str]) -> Command {
        command
            .args(argv)
            .env("HOME", self.home.path())
            .env("DROPPEN_DATA_DIR", self.data())
            .env("DROPPEN_CONFIG_DIR", self.home.path().join("config"))
            .env("APP_INSTANCE", "probe")
            .env("APP_SERVER__PORT", "0")
            .env("APP_SERVER__HOST", "127.0.0.1")
            .env_remove("APP_AUTH__ENABLED")
            .env_remove("DROPPEN_NOTIFY_URL")
            .env_remove("DROPPEN_NOTIFY_TOKEN");
        command
    }

    /// `argv` run as `name`, as [`Self::run_as`] runs it, but given only until [`ANSWER_WITHIN`] to
    /// end by itself, in a process group of its own. The port a server would listen on is held
    /// here, so a run that got as far as binding fails there. One still running at the deadline
    /// fails the test, and is ended with its group.
    #[cfg(unix)]
    fn run_bounded_as(&self, name: &str, argv: &[&str]) -> Output {
        use std::os::unix::process::CommandExt;
        let held = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
        let port = held.local_addr().expect("the held port").port().to_string();
        // Files rather than pipes, so nothing the child leaves running can keep this waiting for
        // the end of its output; outside the home, which stays as the child left it.
        let output = tempfile::tempdir().expect("tempdir");
        let (out, err) = (output.path().join("stdout"), output.path().join("stderr"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_droppen-server"));
        command.arg0(name).process_group(0);
        let mut command = self.prepare(command, argv);
        command
            .env("APP_SERVER__PORT", &port)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&out).expect("stdout file"))
            .stderr(std::fs::File::create(&err).expect("stderr file"));
        let mut group = Group::new(command.spawn().expect("spawn the server binary"));
        let _reaper = common::Reaper::watch(Some(group.child.id()), self.home.path(), "probe");
        let deadline = Instant::now() + ANSWER_WITHIN;
        let status = loop {
            if let Some(status) = group.child.try_wait().expect("wait") {
                break status;
            }
            assert!(Instant::now() < deadline, "`{name} {}` was still running after {ANSWER_WITHIN:?}", argv.join(" "));
            std::thread::sleep(Duration::from_millis(20));
        };
        drop(held);
        let read = |path: &Path| std::fs::read(path).expect("an output file");
        Output {
            status,
            stdout: read(&out),
            stderr: read(&err),
        }
    }

    /// Everything under the home but the empty `data` and `config` directories it started with.
    fn left_behind(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut dirs = vec![self.home.path().to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).expect("read the home") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    dirs.push(path.clone());
                }
                if path != self.data() && path != self.home.path().join("config") {
                    found.push(path);
                }
            }
        }
        found
    }

    fn data(&self) -> std::path::PathBuf {
        self.home.path().join("data")
    }

    /// `argv` run to its end within [`ANSWER_WITHIN`], or stopped and failed: for a command that
    /// answers and exits, which a regression could keep running forever. Its output goes to files,
    /// so a loop cannot block on a full pipe either, and it stays in this test's process group, so
    /// a runner that ends the test ends it too. A server an `up` run here started takes a group of
    /// its own, so at the deadline [`stop_supervisor`] ends it along with `up`.
    fn run_bounded(&self, argv: &[&str]) -> (i32, String, String) {
        let (out, err) = (self.home.path().join("bounded.out"), self.home.path().join("bounded.err"));
        let mut child = self
            .prepare(Command::new(env!("CARGO_BIN_EXE_droppen-server")), argv)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&out).expect("stdout file"))
            .stderr(std::fs::File::create(&err).expect("stderr file"))
            .spawn()
            .expect("spawn the server binary");
        let deadline = Instant::now() + ANSWER_WITHIN;
        let status = loop {
            if let Some(status) = child.try_wait().expect("try_wait") {
                break status;
            }
            if Instant::now() > deadline {
                stop_supervisor(&mut child, self.home.path());
                panic!("{argv:?} was still running after {ANSWER_WITHIN:?}: {}", std::fs::read_to_string(&err).unwrap_or_default());
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let read = |path| std::fs::read_to_string(path).expect("output file");
        (status.code().expect("a normal exit, not a signal"), read(&out), read(&err))
    }
}

/// How long a supervisor that is asked to stop gets to stop its server and exit.
const STOP_WITHIN: Duration = Duration::from_secs(10);

/// Stop `up` and the server it supervises, which sits in a process group of its own. First a
/// SIGTERM, which `up` passes on to its server, waiting for it before it exits; given
/// [`STOP_WITHIN`]. Then a SIGKILL, to `up` and to the group of every child it still has, taken
/// before `up` goes, wherever the server was started from. Last, any server binary still running
/// from a path under `home` ([`common::kill_shims_serving`]).
fn stop_supervisor(up: &mut std::process::Child, home: &Path) {
    // SAFETY: a signal to the child this test started and has not reaped, so its pid is still its
    // own.
    unsafe { libc::kill(up.id() as libc::pid_t, libc::SIGTERM) };
    let deadline = Instant::now() + STOP_WITHIN;
    while up.try_wait().ok().flatten().is_none() {
        if Instant::now() > deadline {
            let children: Vec<_> = children_of(up.id()).into_iter().map(|pid| (pid, droppen_base::procs::start_token(pid))).collect();
            let _ = up.kill();
            let _ = up.wait();
            for (pid, token) in children {
                common::kill_group_of(pid, token.as_deref());
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    common::kill_shims_serving(home);
}

/// The pids whose parent is `pid`, as `ps` lists them now.
fn children_of(pid: u32) -> Vec<u32> {
    let Ok(output) = Command::new("/bin/ps").args(["-A", "-o", "pid=,ppid="]).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace().map(|word| word.parse::<u32>().ok());
            match (words.next().flatten(), words.next().flatten()) {
                (Some(child), Some(parent)) if parent == pid => Some(child),
                _ => None,
            }
        })
        .collect()
}

/// A child that leads a process group of its own, ended with its group when this is dropped: when
/// the test is done with it, and on a failed assertion too, which a [`common::Reaper`] lets
/// go of as the test unwinds.
struct Group {
    child: std::process::Child,
    /// When the child started, so that a pid the system has given to another process since is
    /// never signalled ([`common::kill_group_of`]).
    token: Option<String>,
}

impl Group {
    fn new(child: std::process::Child) -> Self {
        let token = droppen_base::procs::start_token(child.id());
        Self { child, token }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        common::kill_group_of(self.child.id(), self.token.as_deref());
        let _ = self.child.wait();
    }
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("a normal exit, not a signal")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Help is clap's, on stdout, exit 0. `-h` is the short form.
#[test]
fn help_is_stdout_and_success() {
    let invocation = Invocation::new();
    for argv in [
        vec!["--help"],
        vec!["-h"],
        vec!["--help", "extra"],
        vec!["-h", "--bogus"],
        vec!["-hV"],
        vec!["--help", "--version"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 0, "{argv:?}: {}", stderr(&output));
        assert!(stderr(&output).is_empty(), "{argv:?}");
        let text = stdout(&output);
        assert!(text.contains("Usage:"), "{argv:?} prints help: {text}");
        assert!(text.contains("droppen-server"), "{argv:?} names the binary it was run as: {text}");
    }
}

/// `--version` and `-V` print the bare version to stdout — the self-upgrade check reads all of stdout.
#[test]
fn version_is_the_bare_string_on_stdout() {
    let invocation = Invocation::new();
    for argv in [
        vec!["--version"],
        vec!["-V"],
        vec!["--version", "extra"],
        vec!["-V", "--bogus"],
        vec!["-Vh"],
        vec!["--version", "--help"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 0, "{argv:?}: {}", stderr(&output));
        assert!(stderr(&output).is_empty(), "{argv:?}");
        assert_eq!(stdout(&output), format!("{SERVER_VERSION}\n"), "{argv:?}");
    }
}

/// Unknown commands and malformed flags are clap's usage errors: stderr, exit 2.
#[test]
fn unknown_commands_are_stderr_and_failure() {
    let invocation = Invocation::new();
    for argv in [
        vec!["bogus"],
        vec!["help"],
        vec!["--bogus"],
        vec!["-x"],
        vec!["--help=1"],
        vec!["--version=1"],
        vec!["--", "serve"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(stdout(&output).is_empty(), "{argv:?} writes nothing to stdout");
        assert!(!stderr(&output).is_empty(), "{argv:?} says why on stderr");
    }
}

/// Every command's `--help` is clap's.
#[test]
fn subcommand_help_is_claps() {
    let invocation = Invocation::new();
    for argv in [
        vec!["user", "--help"],
        vec!["user", "-h"],
        vec!["plugin", "--help"],
        vec!["notify", "--help"],
        vec!["replay", "--help"],
        vec!["agent", "--help"],
        vec!["agent", "-h"],
        vec!["open", "--help"],
        vec!["setup-code", "--help"],
        vec!["export-openapi", "--help"],
        vec!["pty-shim", "--help"],
        vec!["session-shim", "--help"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 0, "{argv:?}: {}", stderr(&output));
        assert!(stderr(&output).is_empty(), "{argv:?}");
        assert!(!stdout(&output).is_empty(), "{argv:?} prints help");
    }
}

/// `serve --help` and `-h` print `serve`'s help under the name the binary was run as and end with
/// exit 0, having started nothing: no port, no instance lock, no state, not a file under the home.
#[cfg(unix)]
#[test]
fn serve_help_prints_help_and_starts_nothing() {
    for name in ["droppen", "droppen-server", "remote-hand-server"] {
        for argv in [vec!["serve", "--help"], vec!["serve", "-h"], vec!["serve", "--help", "junk"], vec!["serve", "-h", "--bogus"]] {
            let invocation = Invocation::new();
            let output = invocation.run_bounded_as(name, &argv);
            assert_eq!(code(&output), 0, "{name} {argv:?}: {}", stderr(&output));
            assert!(stderr(&output).is_empty(), "{name} {argv:?}: {}", stderr(&output));
            let text = stdout(&output);
            assert!(text.contains(&format!("Usage: {name} serve")), "{name} {argv:?} prints serve's help: {text}");
            assert_eq!(invocation.left_behind(), Vec::<PathBuf>::new(), "{name} {argv:?} wrote nothing");
        }
    }
}

/// Any other word after `serve` is a usage error, `--version` included: said on stderr with exit 2,
/// before anything starts.
#[cfg(unix)]
#[test]
fn serve_refuses_any_argument_before_starting() {
    for argv in [
        vec!["serve", "--version"],
        vec!["serve", "-V"],
        vec!["serve", "--bogus"],
        vec!["serve", "-x"],
        vec!["serve", "junk"],
        vec!["serve", "--", "--help"],
        vec!["serve", "--help=1"],
    ] {
        let invocation = Invocation::new();
        let output = invocation.run_bounded_as("droppen", &argv);
        assert_eq!(code(&output), 2, "{argv:?}: {}", stderr(&output));
        assert!(stdout(&output).is_empty(), "{argv:?} writes nothing to stdout: {}", stdout(&output));
        assert!(stderr(&output).contains("Usage: droppen serve"), "{argv:?} says why: {}", stderr(&output));
        assert_eq!(invocation.left_behind(), Vec::<PathBuf>::new(), "{argv:?} wrote nothing");
    }
}

/// With no arguments `serve` still starts a server, as the service files, the desktop app and a
/// person run it (`up -- serve` is `env_names` and `self_update`'s): it takes its instance and
/// listens.
#[cfg(unix)]
#[test]
fn a_plain_serve_still_starts() {
    use std::os::unix::process::CommandExt;
    for argv in [vec!["serve"], vec!["serve", "--"], vec![]] {
        let invocation = Invocation::new();
        let logs = tempfile::tempdir().expect("tempdir");
        let log = logs.path().join("serve.log");
        let file = std::fs::File::create(&log).expect("serve.log");
        let mut command = Command::new(env!("CARGO_BIN_EXE_droppen-server"));
        command.process_group(0);
        let spawned = invocation
            .prepare(command, &argv)
            .stdin(Stdio::null())
            .stdout(file.try_clone().expect("log"))
            .stderr(file)
            .spawn()
            .expect("spawn the server binary");
        // Ends the server however this case ends.
        let mut group = Group::new(spawned);
        let _reaper = common::Reaper::watch(Some(group.child.id()), invocation.home.path(), "probe");
        let said = || std::fs::read_to_string(&log).unwrap_or_default();
        let instance = invocation.data().join("instances/probe");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let port = std::fs::read_to_string(instance.join("server.port")).ok().and_then(|text| text.trim().parse::<u16>().ok());
            if port.is_some_and(|port| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()) {
                break;
            }
            if let Some(status) = group.child.try_wait().expect("wait") {
                panic!("{argv:?} exited ({status}) before listening: {}", said());
            }
            assert!(Instant::now() < deadline, "{argv:?} never listened: {}", said());
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(instance.join("lock").exists(), "{argv:?} holds its instance");
    }
}

/// The accepted `agent` shapes, including `--hub`/`--instance` before the subcommand, and the exact
/// `scripts/install.sh` invocation. The refusals run before any network or file work.
#[test]
fn agent_argv_keeps_its_shape() {
    let invocation = Invocation::new();

    for argv in [
        vec!["agent", "status"],
        vec!["agent", "--instance", "probe", "status"],
        vec!["agent", "status", "--instance=probe"],
        vec!["agent", "--instance=probe", "status"],
        vec!["agent", "status", "--instance", "--"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 0, "{argv:?}: {}", stderr(&output));
        let expected = if argv.contains(&"--") { "instance --" } else { "instance probe" };
        assert!(stdout(&output).contains(expected), "{argv:?}: {}", stdout(&output));
    }

    // `--hub` before the subcommand and both spellings reach the same check; this is the installer's form.
    for argv in [
        vec!["agent", "enroll", "-", "--hub", "wss://hub.example"],
        vec!["agent", "enroll", "-", "--hub", "wss://hub.example", "--instance", "probe"],
        vec!["agent", "enroll", "--hub=wss://hub.example", "-"],
        vec!["agent", "--hub", "wss://hub.example", "enroll", "-"],
        vec!["agent", "--hub", "wss://hub.example", "--instance", "probe", "enroll", "-"],
        vec!["agent", "--instance", "probe", "enroll", "-", "--hub", "wss://hub.example"],
        vec!["agent", "enroll", "-", "--hub", "wss://a.example", "--hub", "wss://b.example"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 1, "{argv:?}");
        assert!(
            stderr(&output).contains("no local account"),
            "{argv:?} parses and reaches the enrolment refusal: {}",
            stderr(&output)
        );
    }

    // A bad code is refused; `--` is clap's terminator, so `--hub` after it is an extra word.
    for (argv, expected, says) in [
        (vec!["agent", "enroll", "nonsense", "--hub", "wss://hub.example"], 1, "an enrollment code looks like"),
        (vec!["agent", "enroll", "--", "-", "--hub", "wss://hub.example"], 2, "Usage:"),
        (vec!["agent", "enroll", "-", "--", "--hub", "wss://hub.example"], 2, "Usage:"),
        (vec!["agent", "enroll", "--", "-"], 1, "enroll needs the hub"),
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), expected, "{argv:?}");
        assert!(stdout(&output).is_empty(), "{argv:?}");
        assert!(stderr(&output).contains(says), "{argv:?}: {}", stderr(&output));
    }

    // Every --instance is validated, and `--hub --instance …` is now refused (--hub takes --instance as
    // its value; no caller uses that form).
    for argv in [
        vec!["agent", "status", "--instance", "Bad", "--instance", "probe"],
        vec!["agent", "status", "--instance=Bad", "--instance=probe"],
        vec!["agent", "--instance", "Bad", "--instance", "probe", "status"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(stdout(&output).is_empty(), "{argv:?}: {}", stdout(&output));
        assert!(stderr(&output).contains("must be 1-32 characters"), "{argv:?}: {}", stderr(&output));
    }
    for argv in [
        vec!["agent", "enroll", "-", "--hub", "--instance", "probe", "wss://hub.example"],
        vec!["agent", "enroll", "-", "--hub", "--instance=probe", "wss://hub.example"],
        vec!["agent", "--hub", "--instance", "probe", "wss://hub.example", "enroll", "-"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(stderr(&output).contains("error:"), "{argv:?}: {}", stderr(&output));
    }

    // The reason the hub is checked even for a bad code: the URL is validated first.
    let output = invocation.run(&["agent", "enroll", "nonsense", "--hub", "ftp://hub.example"]);
    assert_eq!(code(&output), 1);
    assert!(stderr(&output).contains("wss://"), "{}", stderr(&output));

    // --hub is only for enroll.
    for argv in [
        vec!["agent", "status", "--hub", "wss://hub.example"],
        vec!["agent", "run", "--hub=wss://hub.example"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 1, "{argv:?}");
        assert!(stderr(&output).contains("--hub is only for enroll"), "{argv:?}: {}", stderr(&output));
    }

    // The shapes with no action at all.
    for argv in [vec!["agent"], vec!["agent", "enroll"], vec!["agent", "bogus"], vec!["agent", "status", "extra"]] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(stdout(&output).is_empty(), "{argv:?}");
        assert!(!stderr(&output).is_empty(), "{argv:?}");
    }
}

/// `user`, `setup-code` and `open`: the accepted shapes, the flags each action refuses, and the
/// every-`--instance`-is-validated rule. Named hyphens work; `--help` is clap's.
#[test]
fn auth_argv_keeps_its_shape() {
    let invocation = Invocation::new();

    for argv in [
        vec!["user", "list"],
        vec!["user", "list", "--app"],
        vec!["user", "--instance", "probe", "list"],
        vec!["user", "list", "--instance=probe"],
        vec!["user", "--app", "list"],
        vec!["user", "list", "--app", "--app"],
        vec!["user", "list", "--instance", "--x"],
        vec!["user", "--instance", "--", "list"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 0, "{argv:?}: {}", stderr(&output));
    }

    // A word that looks like a flag is a user name: `--help` here is not help, and with no
    // password on stdin no account is made.
    let output = invocation.run(&["user", "add", "--help"]);
    assert_eq!(code(&output), 1, "{}", stderr(&output));
    assert!(stderr(&output).contains("at least 12 characters"), "{}", stderr(&output));
    let listed = invocation.run(&["user", "list"]);
    assert_eq!(code(&listed), 0, "{}", stderr(&listed));
    assert!(!stdout(&listed).contains("--help"), "no account was made: {}", stdout(&listed));

    // Flags are still only meaningful to the actions that read them.
    for (argv, expected) in [
        (vec!["user", "add", "ada", "--yes"], 1),
        (vec!["user", "passwd", "ada", "--app"], 1),
        (vec!["user", "rm", "ada", "--app"], 1),
        (vec!["user", "mark-app", "ada", "--yes"], 1),
        (vec!["user", "--instance", "Bad Name", "list"], 2),
        (vec!["user", "--", "list"], 2),
        // A name of exactly `--` ends clap's options in these forms.
        (vec!["user", "add", "--", "--instance", "probe"], 2),
        (vec!["user", "rm", "--", "--yes", "--instance", "probe"], 2),
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), expected, "{argv:?}");
        assert!(stdout(&output).is_empty(), "{argv:?}: {}", stdout(&output));
        assert!(!stderr(&output).is_empty(), "{argv:?}");
    }

    // Every --instance is validated; an invalid earlier name is refused even when a good one follows,
    // and nothing is created for the good one.
    let fresh = Invocation::new();
    for argv in [
        vec!["user", "list", "--instance", "Bad", "--instance", "probe"],
        vec!["user", "list", "--instance=Bad", "--instance=probe"],
        vec!["setup-code", "--instance", "Bad", "--instance", "probe"],
        vec!["setup-code", "--instance=Bad", "--instance=probe"],
        vec!["open", "--print", "--instance", "Bad", "--instance", "probe"],
        vec!["open", "--instance", "Bad", "--instance", "probe"],
    ] {
        let output = fresh.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(stdout(&output).is_empty(), "{argv:?}: {}", stdout(&output));
        assert!(stderr(&output).contains("must be 1-32 characters"), "{argv:?}: {}", stderr(&output));
    }
    assert!(!fresh.home.path().join("data/instances/probe/state.db").exists(), "no files for the good name");

    // `setup-code --` is now clap's terminator (an accepted spelling) and runs the command.
    let output = invocation.run(&["setup-code", "--"]);
    assert_eq!(code(&output), 1);
    assert!(stderr(&output).contains("no setup code"), "{}", stderr(&output));

    for (argv, expected) in [
        (vec!["setup-code", "junk"], 2),
        (vec!["setup-code", "--", "x"], 2),
        (vec!["open", "--print", "--print"], 1),
        (vec!["open", "--print", "extra"], 2),
        (vec!["open", "--", "--print"], 2),
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), expected, "{argv:?}");
        assert!(stdout(&output).is_empty(), "{argv:?}: {}", stdout(&output));
        assert!(!stderr(&output).is_empty(), "{argv:?}");
    }
    // `open --` is an accepted spelling (it opens the page; with no server here it refuses at runtime).
    let output = invocation.run(&["open", "--"]);
    assert_eq!(code(&output), 1);
    assert!(!stderr(&output).is_empty(), "{}", stderr(&output));
}

/// `plugin` and `notify`: clap parses their options now (`--out=…`, `-lactive`, repeats), while the
/// grammar's refusals (an action that does not take a flag, a missing option value) remain.
#[test]
fn plugin_and_notify_argv_keep_their_shape() {
    let invocation = Invocation::new();

    let output = invocation.run(&["plugin", "list"]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    let output = invocation.run(&["plugin", "list", "--instance", "--hub"]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));

    // Every --instance is validated before anything else.
    let fresh = Invocation::new();
    for argv in [
        vec!["plugin", "list", "--instance", "Bad", "--instance", "probe"],
        vec!["plugin", "list", "--instance=Bad", "--instance=probe"],
    ] {
        let output = fresh.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(stderr(&output).contains("must be 1-32 characters"), "{argv:?}: {}", stderr(&output));
    }
    assert!(!fresh.home.path().join("data/instances/probe/state.db").exists());

    // A bare `--` is clap's terminator: `plugin -- list` has no positional at the root, so it is refused;
    // `install -- file` and `uninstall -- tasks` are accepted.
    for argv in [vec!["plugin", "--", "list"], vec!["plugin", "purge", "--", "tasks", "--yes"], vec!["plugin", "export", "tasks", "--", "--out", "f"]] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(stdout(&output).is_empty(), "{argv:?}");
        assert!(!stderr(&output).is_empty(), "{argv:?}");
    }
    for argv in [vec!["plugin", "install", "--", "file"], vec!["plugin", "uninstall", "--", "tasks"]] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 1, "{argv:?}, which reaches the store and fails there");
        assert!(!stderr(&output).is_empty(), "{argv:?}");
    }

    // A bare `--` is an `--out` value, and reaches the store (which does not exist here).
    let output = invocation.run(&["plugin", "export", "tasks", "--out", "--"]);
    assert_eq!(code(&output), 1);
    assert!(stderr(&output).contains("no store"), "{}", stderr(&output));

    // New spellings clap accepts, with the same meaning.
    for argv in [
        vec!["plugin", "export", "tasks", "--out=x"],
        vec!["plugin", "export", "--out=x", "tasks"],
        vec!["plugin", "import", "tasks", "--replace", "f.json"],
        vec!["plugin", "import", "--replace", "tasks", "f.json"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 1, "{argv:?}");
        assert!(!stderr(&output).contains("Usage:"), "{argv:?} parsed: {}", stderr(&output));
    }
    let output = invocation.run(&["plugin", "purge", "tasks", "--yes", "--yes"]);
    assert_eq!(code(&output), 0, "repeated --yes counts: {}", stderr(&output));
    let output = invocation.run(&["plugin", "purge", "--yes", "tasks"]);
    assert_eq!(code(&output), 0, "--yes before the id: {}", stderr(&output));

    for argv in [
        vec!["plugin", "export", "tasks", "--out"],
        vec!["plugin", "import", "tasks", "--replace"],
        vec!["plugin", "list", "extra"],
        vec!["plugin", "purge", "tasks", "--yes=x"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(!stderr(&output).is_empty(), "{argv:?}");
    }
    let output = invocation.run(&["plugin", "purge", "tasks"]);
    assert_eq!(code(&output), 1);
    assert!(stderr(&output).contains("--yes"), "{}", stderr(&output));

    // notify reaches the missing channel only when the argv parsed.
    for argv in [
        vec!["notify", "T"],
        vec!["notify", "T", "--level", "active"],
        vec!["notify", "T", "--level=active"],
        vec!["notify", "T", "-lpassive"],
        vec!["notify", "--level=active", "T", "B"],
        vec!["notify", "--", "--level=active"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 1, "{argv:?}");
        assert!(stderr(&output).contains("no channel was configured"), "{argv:?}: {}", stderr(&output));
    }
    // The token after a value-taking flag is its value, even when it looks like help.
    let output = invocation.run(&["notify", "T", "--level", "--help"]);
    assert_eq!(code(&output), 1);
    assert!(stderr(&output).contains("unknown level"), "{}", stderr(&output));

    for argv in [vec!["notify", "T", "--nope"], vec!["notify", "T", "--level"], vec!["notify", "-x"]] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(!stderr(&output).contains("no channel"), "{argv:?} was parsed: {}", stderr(&output));
    }
}

/// `replay` takes clap spellings now; the shims keep the mandatory separator and the values that look
/// like flags (they are spawned by the server).
#[test]
fn replay_and_the_shims_keep_their_grammar() {
    let invocation = Invocation::new();

    // These parse and reach the file/spawn work (which fails in this empty home).
    for argv in [
        vec!["replay", "--log", "/nonexistent/a.ndjson", "--home", "/tmp/probe-replay-home"],
        vec!["replay", "--home", "/tmp/probe-replay-home", "--log", "--"],
        vec!["replay", "--log", "/nonexistent/a.ndjson", "--home", "/tmp/probe-replay-home", "--speed", "4", "--instant"],
        vec!["replay", "--log=/nonexistent/a.ndjson", "--home", "/tmp/probe-replay-home"],
        vec!["replay", "--log", "/nonexistent/a.ndjson", "--home", "/tmp/probe-replay-home", "--"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 1, "{argv:?}");
        assert!(!stderr(&output).to_lowercase().contains("usage"), "{argv:?} was parsed: {}", stderr(&output));
    }
    for argv in [
        vec!["replay", "--log", "a", "--home", "b", "--nope"],
        vec!["replay", "--log", "a", "--home", "b", "extra"],
        vec!["replay", "--log", "a", "--home", "b", "--speed", "0"],
        vec!["replay", "--log"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(stdout(&output).is_empty(), "{argv:?}");
        assert!(!stderr(&output).is_empty(), "{argv:?}");
    }

    // A value may be `--`, and the command after the separator is never parsed as a flag.
    for argv in [
        vec!["pty-shim", "--socket", "/tmp/s", "--exit-file", "/tmp/e", "--cols", "x", "--rows", "y", "--", "/nonexistent-cmd"],
        vec!["pty-shim", "--socket", "--", "--exit-file", "/tmp/e", "--", "/nonexistent-cmd", "--socket", "-c"],
        vec!["session-shim", "--socket", "/tmp/s", "--stderr-file", "/tmp/err", "--exit-file", "/tmp/e", "--buffer-bytes", "x", "--", "/nonexistent-cmd"],
        vec!["pty-shim", "--socket=/tmp/s", "--exit-file", "/tmp/e", "--", "/nonexistent-cmd"],
        vec!["session-shim", "--socket", "/tmp/s", "--stderr-file=/tmp/err", "--exit-file", "/tmp/e", "--", "/nonexistent-cmd"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 1, "{argv:?}");
        assert!(stderr(&output).contains("cannot spawn"), "{argv:?} was parsed: {}", stderr(&output));
    }
    for argv in [
        vec!["pty-shim", "--socket", "/tmp/s", "--exit-file", "/tmp/e", "/bin/true"],
        vec!["pty-shim", "--socket", "/tmp/s", "--exit-file", "/tmp/e", "--"],
        vec!["session-shim", "--socket", "/tmp/s", "--stderr-file", "/tmp/err", "--exit-file", "/tmp/e"],
    ] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(stdout(&output).is_empty(), "{argv:?}");
        assert!(!stderr(&output).is_empty(), "{argv:?}");
    }
}

/// Run as `droppen`, the command the installer puts beside the binary, every help text, usage error
/// and hint names the commands to type as `droppen …`. They are written under the old name and shown
/// in the name the binary was run as (`droppen_base::program::Name::rewrite`); the summary alone
/// names `remote-hand-server`, the file the installed service runs. Run under that old name, the
/// text keeps it.
#[cfg(unix)]
#[test]
fn run_as_droppen_the_text_names_droppen() {
    const ABOUT: &str = "Droppen server: `droppen` (the installed service runs it as `remote-hand-server`).";
    let invocation = Invocation::new();
    let text = |output: &Output| format!("{}{}", stdout(output), stderr(output));

    for argv in [
        vec!["--help"],
        vec!["-h"],
        vec!["bogus"],
        vec!["agent", "--help"],
        vec!["agent"],
        vec!["agent", "enroll", "--help"],
        vec!["agent", "run"],
        vec!["agent", "enroll", "-", "--hub", "wss://hub.example"],
        vec!["user", "--help"],
        vec!["user"],
        vec!["user", "list"],
        vec!["setup-code", "--help"],
        vec!["setup-code"],
        vec!["open", "--help"],
        vec!["open", "--print", "--print"],
        vec!["plugin", "--help"],
        vec!["plugin"],
        vec!["replay", "--help"],
        vec!["export-openapi", "--help"],
    ] {
        let said = text(&invocation.run_as("droppen", &argv));
        let old: Vec<&str> = said.lines().filter(|line| line.contains("remote-hand-server") && line.trim() != ABOUT).collect();
        assert!(old.is_empty(), "{argv:?} names the old command: {old:?}");
    }

    for (argv, says) in [
        (vec!["--help"], "droppen user add"),
        (vec!["agent", "--help"], "droppen agent enroll <code> --hub <wss-url>"),
        (vec!["agent", "run"], "run `droppen agent enroll <code> --hub <url>` first"),
        (vec!["agent", "enroll", "-", "--hub", "wss://hub.example"], "droppen user add <name> --instance probe"),
        (vec!["user", "list"], "`droppen user add <name>`"),
        (vec!["open", "--print", "--print"], "usage: droppen open [--print]"),
    ] {
        let said = text(&invocation.run_as("droppen", &argv));
        assert!(said.contains(says), "{argv:?} says {says:?}: {said}");
    }

    let said = text(&invocation.run_as("remote-hand-server", &["agent", "--help"]));
    assert!(said.contains("remote-hand-server agent enroll <code>"), "the old name keeps its text: {said}");
}

/// `export-openapi` writes to its `--out` (either spelling, the last one when repeated) and refuses
/// any other argument.
#[test]
fn export_openapi_takes_one_out() {
    let invocation = Invocation::new();
    let dir = tempfile::tempdir().expect("tempdir");
    let first = dir.path().join("first.json");
    let second = dir.path().join("second.json");
    let third = dir.path().join("third.json");
    let refused = dir.path().join("refused.json");

    let output = invocation.run(&["export-openapi", "--out", first.to_str().expect("utf8")]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    let spec = std::fs::read_to_string(&first).expect("the spec was written");
    assert!(spec.trim_start().starts_with('{'), "{}", &spec[..spec.len().min(80)]);

    let output = invocation.run(&["export-openapi", &format!("--out={}", second.display())]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(std::fs::read_to_string(&second).expect("the spec was written"), spec);

    let output = invocation.run(&["export-openapi", "--out", "/nonexistent/never.json", "--out", third.to_str().expect("utf8")]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert!(third.exists(), "the last --out wins");

    let output = invocation.run(&["export-openapi", "--out", refused.to_str().expect("utf8"), "junk"]);
    assert_eq!(code(&output), 2, "{}", stderr(&output));
    assert!(!refused.exists(), "a refused command line writes nothing");
}

/// `preflight` still ignores its tail; the ignored/forwarded tails are not clap grammars.
#[test]
fn the_legacy_tails_are_untouched() {
    let invocation = Invocation::new();

    for argv in [vec!["preflight", "junk"], vec!["preflight", "--help"], vec!["preflight", "junk", "--x"]] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 0, "{argv:?}: {}", stderr(&output));
        assert!(stdout(&output).contains("ok (instance probe)"), "{argv:?}: {}", stdout(&output));
    }

    // A bare `--` before a root's positional words is still not a command here.
    for argv in [vec!["user", "--", "list"], vec!["plugin", "--", "list"], vec!["replay", "--", "--log", "x"]] {
        let output = invocation.run(&argv);
        assert_eq!(code(&output), 2, "{argv:?}");
        assert!(stdout(&output).is_empty(), "{argv:?}");
        assert!(!stderr(&output).is_empty(), "{argv:?}");
    }
}

/// `up --help` and `-h` print `up`'s own help and exit 0. A command line after `up` that would not
/// start a server is answered once instead: the help or version it asks for (exit 0), or a usage
/// error (exit 2). None starts a supervisor or a server, or installs a binary. Each used to become
/// the server's command line: `up` restarted a server that printed and exited 0 every 200 ms,
/// forever, and held a usage error (exit 2) against the binary until it moved it aside as `.bad`.
#[test]
fn up_answers_its_help_and_refuses_what_would_not_serve_without_starting_anything() {
    let invocation = Invocation::new();
    let store = invocation.data().join("bin");
    for (argv, says) in [
        (vec!["up", "--help"], "Usage: droppen-server up [--] [serve]"),
        (vec!["up", "-h"], "Usage: droppen-server up [--] [serve]"),
        (vec!["up", "--", "--help"], "Usage: droppen-server [COMMAND]"),
        (vec!["up", "--", "serve", "--help"], "Usage: droppen-server serve"),
        (vec!["up", "serve", "-h"], "Usage: droppen-server serve"),
        (vec!["up", "--version"], SERVER_VERSION),
        (vec!["up", "-V"], SERVER_VERSION),
    ] {
        let (code, out, err) = invocation.run_bounded(&argv);
        assert_eq!(code, 0, "{argv:?}: {err}");
        assert!(out.contains(says), "{argv:?} prints {says:?}: {out}");
        assert!(err.is_empty(), "{argv:?}: {err}");
        assert!(!store.exists(), "{argv:?} installed nothing");
    }
    for argv in [
        vec!["up", "--bogus"],
        vec!["up", "bogus"],
        vec!["up", "--port", "9000"],
        vec!["up", "--", "user", "list"],
    ] {
        let (code, out, err) = invocation.run_bounded(&argv);
        assert_eq!(code, 2, "{argv:?}: {err}");
        assert!(out.is_empty(), "{argv:?}: {out}");
        assert!(err.contains("does not start one") && err.contains("Usage: droppen-server up [--] [serve]"), "{argv:?}: {err}");
        assert!(!err.contains("[rh-up]"), "{argv:?} started no supervisor: {err}");
        assert!(!store.exists(), "{argv:?} installed nothing");
    }
    // A word after `serve` is `serve`'s own usage error, said once.
    for argv in [vec!["up", "--", "serve", "--bogus"], vec!["up", "--", "serve", "--version"], vec!["up", "serve", "junk"]] {
        let (code, out, err) = invocation.run_bounded(&argv);
        assert_eq!(code, 2, "{argv:?}: {err}");
        assert!(out.is_empty(), "{argv:?}: {out}");
        assert!(err.contains("unexpected argument") && err.contains("Usage: droppen-server serve"), "{argv:?}: {err}");
        assert!(!err.contains("[rh-up]"), "{argv:?} started no supervisor: {err}");
        assert!(!store.exists(), "{argv:?} installed nothing");
    }
}

/// A usage error never touches an installed binary: with one in place, as a service has it, `up`
/// refuses the line and leaves the binary where it is, with no `.bad` beside it. The stand-in exits
/// 2 as a server refusing its arguments would, so a supervisor that ran it would move it aside
/// after three tries.
#[cfg(unix)]
#[test]
fn a_usage_error_moves_no_binary_aside() {
    use std::os::unix::fs::PermissionsExt;
    let invocation = Invocation::new();
    let store = invocation.data().join("bin");
    std::fs::create_dir_all(&store).expect("store");
    let installed = store.join("remote-hand-server");
    std::fs::write(&installed, "#!/bin/sh\nexit 2\n").expect("installed binary");
    std::fs::set_permissions(&installed, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    for argv in [vec!["up", "--port", "9000"], vec!["up", "bogus"], vec!["up", "--", "--bogus"], vec!["up", "--", "serve", "--bogus"]] {
        let (code, _, err) = invocation.run_bounded(&argv);
        assert_eq!(code, 2, "{argv:?}: {err}");
        assert!(!err.contains("[rh-up]"), "{argv:?} started no supervisor: {err}");
        assert_eq!(std::fs::read_to_string(&installed).expect("still installed"), "#!/bin/sh\nexit 2\n", "{argv:?}");
        let names: Vec<_> = std::fs::read_dir(&store).expect("store").map(|entry| entry.expect("entry").file_name()).collect();
        assert_eq!(names, ["remote-hand-server"], "{argv:?} moved nothing aside");
    }
}

/// `up -- serve`, the way the installed service runs it, still supervises a server: one start,
/// a port that answers, and a stop passed on to it.
#[cfg(unix)]
#[test]
fn up_still_supervises_serve() {
    use std::os::unix::process::CommandExt;
    let invocation = Invocation::new();
    let log = invocation.home.path().join("up.log");
    let file = std::fs::File::create(&log).expect("up.log");
    // A group of its own, which its reaper ends if the test process dies before it is stopped.
    let child = invocation
        .prepare(Command::new(env!("CARGO_BIN_EXE_droppen-server")), &["up", "--", "serve"])
        .stdin(Stdio::null())
        .stdout(file.try_clone().expect("log"))
        .stderr(file)
        .process_group(0)
        .spawn()
        .expect("start up");
    let _reaper = common::Reaper::watch(Some(child.id()), invocation.home.path(), "probe");
    // Declared after the reaper, so dropped before it: a failing assert below stops `up` and its
    // server here, which the reaper, released as the test unwinds, would not.
    let mut up = StopOnDrop { up: child, home: invocation.home.path().to_path_buf() };
    let port_file = invocation.data().join("instances/probe/server.port");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let port = std::fs::read_to_string(&port_file).ok().and_then(|text| text.trim().parse::<u16>().ok());
        if port.is_some_and(|port| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()) {
            break;
        }
        if let Ok(Some(status)) = up.up.try_wait() {
            panic!("up exited ({status}) before its server answered: {}", std::fs::read_to_string(&log).unwrap_or_default());
        }
        assert!(Instant::now() < deadline, "no server answered under up: {}", std::fs::read_to_string(&log).unwrap_or_default());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(up.stop(), "up did not stop on SIGTERM");
    let said = std::fs::read_to_string(&log).expect("up.log");
    assert_eq!(said.lines().filter(|line| line.starts_with("[rh-up] started ")).count(), 1, "{said}");
    assert!(said.contains("[rh-up] supervising `serve`"), "{said}");
}

/// A running `up` on `home`, stopped when it is dropped, with whatever server it leaves there.
struct StopOnDrop {
    up: std::process::Child,
    home: std::path::PathBuf,
}

impl StopOnDrop {
    /// SIGTERM, which `up` passes on to its server before it exits, and up to ten seconds for it
    /// to go; then a SIGKILL. Whether it went in time.
    fn stop(&mut self) -> bool {
        if self.up.try_wait().ok().flatten().is_some() {
            return true;
        }
        // SAFETY: a signal to the process this test started and has not reaped, so its pid is
        // still its own.
        unsafe { libc::kill(self.up.id() as libc::pid_t, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.up.try_wait().ok().flatten().is_none() {
            if Instant::now() > deadline {
                let _ = self.up.kill();
                let _ = self.up.wait();
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.stop();
        // A server leads a group of its own, so a SIGKILL to `up`, or an `up` that died before
        // passing a stop on, leaves it running: ended here by the binary it runs from, under
        // this home.
        common::kill_shims_serving(&self.home);
    }
}
