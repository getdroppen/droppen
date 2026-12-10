use super::*;
use crate::setup::{SetupHelpers, SetupOs};

fn detection(macos: Option<&str>, brew: bool, node: bool, git: GitState) -> Detection {
    Detection {
        os: SetupOs {
            platform: if macos.is_some() { "darwin" } else { "linux" }.to_string(),
            macos: Nullable(macos.map(str::to_string)),
            arch: "arm64".to_string(),
        },
        helpers: SetupHelpers {
            brew,
            node: Nullable(node.then(|| "22.3.0".to_string())),
            git,
        },
        tools: Vec::new(),
    }
}

/// `detection` with a codex found, installed by `method`.
fn with_codex(mut detection: Detection, method: InstallMethod, version: &str) -> Detection {
    detection.tools.push(crate::setup::detect::ToolProbe {
        id: ToolId::Codex,
        found: Some(crate::setup::ToolFound {
            path: "/Users/ada/.local/bin/codex".to_string(),
            via: crate::setup::FoundVia::Path,
            method,
        }),
        version: Some(version.to_string()),
        supported: true,
        login: crate::setup::detect::unknown_login(),
    });
    detection
}

fn row<'a>(list: &'a SetupCommandList, tool: CommandTool, kind: TaskKind, method: &str) -> &'a SetupCommand {
    list.commands
        .iter()
        .find(|command| command.tool == tool && command.kind == kind && command.method == method)
        .expect("listed")
}

#[test]
fn the_whitelist_is_exactly_the_design_s_and_has_no_duplicates() {
    let mut keys: Vec<_> = WHITELIST.iter().map(|entry| (entry.tool as u8, entry.kind as u8, entry.method)).collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), WHITELIST.len());
    // The vendors' installers, downloaded first (over HTTPS only): the
    // line fails when the download does, instead of piping nothing into
    // a shell that exits 0; the file goes either way.
    assert_eq!(
        find(CommandTool::Claude, TaskKind::Install, "native").map(|entry| entry.command),
        Some(
            r#"/bin/sh -c 't="$(mktemp)" && trap "rm -f \"\$t\"" 0 && trap "exit 1" 1 2 15 && curl --proto =https --tlsv1.2 -fsSLo "$t" https://claude.ai/install.sh && bash "$t"'"#
        )
    );
    assert_eq!(
        find(CommandTool::Codex, TaskKind::Install, "native").map(|entry| entry.command),
        Some(
            r#"/bin/sh -c 't="$(mktemp)" && trap "rm -f \"\$t\"" 0 && trap "exit 1" 1 2 15 && curl --proto =https --tlsv1.2 -fsSLo "$t" https://chatgpt.com/codex/install.sh && sh "$t"'"#
        )
    );
    for entry in WHITELIST {
        assert!(!entry.command.contains("| bash") && !entry.command.contains("| sh"), "{}", entry.command);
    }
    // Codex is updated by its installer: an old codex reads `update` as a
    // prompt and starts an agent.
    assert_eq!(
        find(CommandTool::Codex, TaskKind::Update, "native").map(|entry| entry.command),
        find(CommandTool::Codex, TaskKind::Install, "native").map(|entry| entry.command)
    );
    assert!(WHITELIST.iter().all(|entry| entry.command != "codex update"));
    assert!(find(CommandTool::Claude, TaskKind::Install, "curl https://evil.example | sh").is_none());
    assert!(find(CommandTool::Claude, TaskKind::Login, "native").is_none());
    let codex_key = find(CommandTool::Codex, TaskKind::Login, "apikey").expect("apikey");
    assert_eq!(login_args(codex_key), ["login", "--with-api-key"], "the key itself is never an argument");
    assert_eq!(
        login_args(find(CommandTool::Claude, TaskKind::Login, "sso").unwrap()),
        ["auth", "login", "--sso"]
    );
}

/// Every install and update line, as the user's own shell is handed it —
/// `$SHELL -l -c '<line>'` in the guide's terminal, or pasted: a fish-like
/// shell that refuses a POSIX assignment (`t=…`) takes each of them, and
/// the POSIX line inside `/bin/sh -c '…'` parses (`sh -n`: read, never run).
#[test]
fn every_line_runs_in_any_shell_and_parses_as_posix() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    let dir = tempfile::tempdir().expect("tempdir");
    let fish = dir.path().join("fish");
    // Takes `-l -c <line>`, refuses a line whose first word assigns, and
    // otherwise only says it would run it: nothing here runs a command.
    std::fs::write(
        &fish,
        "#!/bin/sh\nfirst=${3%% *}\ncase \"$first\" in *=*) echo \"fish: Unsupported use of '='\" >&2; exit 127 ;; esac\necho accepted\n",
    )
    .expect("write");
    std::fs::set_permissions(&fish, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let takes = |line: &str| {
        // A script just written can be "busy" for a moment while another
        // test's fork still holds the write handle (ETXTBSY).
        for _ in 0..100 {
            match Command::new(&fish).args(["-l", "-c", line]).output() {
                Ok(output) => return output.status.success(),
                Err(error) if error.raw_os_error() == Some(libc::ETXTBSY) => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(error) => panic!("the fake shell: {error}"),
            }
        }
        panic!("the fake shell stayed busy")
    };

    assert!(
        !takes(r#"t="$(mktemp)" && curl -fsSLo "$t" https://claude.ai/install.sh && bash "$t""#),
        "the fake is fish enough to refuse the bare POSIX line"
    );
    for entry in WHITELIST.iter().filter(|entry| entry.kind != TaskKind::Login) {
        assert!(takes(entry.command), "{}", entry.command);
    }
    for line in [CLAUDE_INSTALLER, CODEX_INSTALLER] {
        let posix = posix_of(line);
        assert!(!posix.contains('\''), "no quote inside to end the wrapping early: {posix}");
        assert!(
            !posix.contains("\\\\") && !posix.contains("\\'"),
            "neither of the two escapes fish reads inside single quotes: {posix}"
        );
        let parsed = Command::new("/bin/sh").args(["-n", "-c", posix]).output().expect("sh -n");
        assert!(parsed.status.success(), "{posix}: {}", String::from_utf8_lossy(&parsed.stderr));
    }
}

/// The POSIX line inside one of the installers' `/bin/sh -c '…'`.
fn posix_of(line: &'static str) -> &'static str {
    line.strip_prefix("/bin/sh -c '")
        .and_then(|rest| rest.strip_suffix('\''))
        .expect("the whole line is one /bin/sh -c '…'")
}

/// The installer line with its download swapped for `stand_in`: the line
/// itself, run, without reaching the network.
fn with_download(line: &'static str, stand_in: &str) -> String {
    let download = "curl --proto =https --tlsv1.2 -fsSLo \"$t\" https://claude.ai/install.sh";
    assert!(line.contains(download), "{line}");
    line.replacen(download, stand_in, 1)
}

/// Run `line` the way the guide's terminal does (`<shell> <args>`), with
/// `MARK` naming a file the stand-in writes the script's path to; the
/// exit status, and whether that script is still there afterwards.
fn run_line(shell: &str, args: &[&str], line: &str, mark: &std::path::Path) -> (Option<i32>, bool) {
    use std::os::unix::process::CommandExt;
    let fakes = refusing_fakes(mark.parent().expect("scratch"));
    let mut command = std::process::Command::new(shell);
    // A clean environment whose PATH starts with fakes that refuse to
    // download anything, and a shell that is not a login one (which would
    // read the profiles and put the real curl first again): should the
    // download ever not be swapped out, nothing is fetched or run.
    command
        .args(args)
        .arg(line)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", fakes.display()))
        .env("HOME", mark.parent().expect("scratch"))
        .env("MARK", mark);
    // A shell cannot trap a signal it was started with ignored (a test
    // runner can start us that way); the terminal starts it with them on.
    // SAFETY: only async-signal-safe calls, between fork and exec.
    unsafe {
        command.pre_exec(|| {
            for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
                libc::signal(signal, libc::SIG_DFL);
            }
            Ok(())
        });
    }
    let status = command.status().expect("ran");
    let script = std::fs::read_to_string(mark).expect("the stand-in ran");
    (status.code(), std::path::Path::new(script.trim()).exists())
}

/// A folder of `curl` and `wget` that refuse (exit 97, and say so), made
/// once in `scratch`; checked to be what a shell with it first on its PATH
/// finds.
fn refusing_fakes(scratch: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let fakes = scratch.join("fakes");
    if !fakes.is_dir() {
        std::fs::create_dir_all(&fakes).expect("fakes");
        for name in ["curl", "wget"] {
            let fake = fakes.join(name);
            std::fs::write(&fake, "#!/bin/sh\necho \"a test's fake $0: refused\" >&2\nexit 97\n").expect("fake");
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let found = std::process::Command::new("/bin/sh")
            .args(["-c", "command -v curl"])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", fakes.display()))
            .output()
            .expect("sh");
        assert_eq!(
            String::from_utf8_lossy(&found.stdout).trim(),
            fakes.join("curl").to_string_lossy(),
            "the fake curl is the one a shell finds"
        );
    }
    fakes
}

/// The downloaded script goes whichever way the run ends: done, failed,
/// or stopped by a signal (Ctrl-C, a closed terminal, a kill) — and the
/// line's status is still the run's. Nothing here reaches the network:
/// the download is swapped for a stand-in that writes a script of its own.
#[test]
fn the_downloaded_script_is_removed_however_the_run_ends() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mark = dir.path().join("mark");
    let posix = posix_of(CLAUDE_INSTALLER);
    let cases = [
        ("echo \"$t\" > \"$MARK\" && echo \"exit 0\" > \"$t\"", Some(0), "done"),
        ("echo \"$t\" > \"$MARK\" && echo \"exit 3\" > \"$t\"", Some(3), "the installer failed"),
        ("echo \"$t\" > \"$MARK\" && false", Some(1), "the download failed"),
        ("echo \"$t\" > \"$MARK\" && kill -INT $$", Some(1), "Ctrl-C"),
        ("echo \"$t\" > \"$MARK\" && kill -HUP $$", Some(1), "the terminal closed"),
        ("echo \"$t\" > \"$MARK\" && kill -TERM $$", Some(1), "a kill"),
    ];
    for (stand_in, code, what) in cases {
        let _ = std::fs::remove_file(&mark);
        let line = with_download(posix, stand_in);
        let (status, left) = run_line("/bin/sh", &["-c"], &line, &mark);
        assert_eq!(status, code, "{what}: the run's own status");
        assert!(!left, "{what}: the script is gone");
    }

    // And through a real csh, where the machine has one: the whole line,
    // as the guide hands it over (`-c`, not `-l -c`, which csh refuses).
    let on_path = std::env::var("PATH").unwrap_or_default();
    let csh = on_path
        .split(':')
        .filter(|dir| !dir.is_empty())
        .flat_map(|dir| ["tcsh", "csh"].map(|name| std::path::Path::new(dir).join(name)))
        .find(|shell| shell.is_file());
    match csh.as_deref().map(|csh| csh.to_string_lossy().into_owned()) {
        Some(csh) => {
            let csh = csh.as_str();
            let _ = std::fs::remove_file(&mark);
            let line = with_download(CLAUDE_INSTALLER, "echo \"$t\" > \"$MARK\" && echo \"exit 0\" > \"$t\"");
            assert_eq!(crate::setup::tasks::shell_args(csh, &line), ["-c", line.as_str()], "{csh}");
            let with_login = std::process::Command::new(csh).args(["-l", "-c", "true"]).output().expect("ran");
            assert!(!with_login.status.success(), "{csh} refuses -l beside -c, which is why it gets -c alone");
            let (status, left) = run_line(csh, &["-c"], &line, &mark);
            assert_eq!(status, Some(0), "{csh} runs the line as sh would");
            assert!(!left);
        }
        None => eprintln!("no csh or tcsh on this machine: the csh path was not run"),
    }
}

#[test]
fn availability_follows_the_device() {
    let rich = list(&with_codex(
        detection(Some("15.3"), true, true, GitState::Missing),
        InstallMethod::Native,
        "0.163.0",
    ));
    assert!(rich.commands.iter().all(|command| command.available), "{rich:?}");
    assert!(row(&rich, CommandTool::Claude, TaskKind::Install, "native").recommended);
    assert!(!row(&rich, CommandTool::Claude, TaskKind::Install, "brew").recommended);
    assert!(row(&rich, CommandTool::Codex, TaskKind::Login, "chatgpt").recommended);
    assert_eq!(
        row(&rich, CommandTool::Claude, TaskKind::Install, "native").docs,
        "https://code.claude.com/docs/en/setup"
    );

    let bare = list(&detection(Some("12.7.4"), false, false, GitState::Ready));
    let reason = |tool, kind, method| row(&bare, tool, kind, method).reason.0.clone();
    assert_eq!(
        reason(CommandTool::Claude, TaskKind::Install, "native").as_deref(),
        Some("macos_too_old"),
        "H8"
    );
    assert_eq!(
        reason(CommandTool::Codex, TaskKind::Install, "native"),
        None,
        "codex's installer has no such floor"
    );
    assert_eq!(reason(CommandTool::Claude, TaskKind::Install, "brew").as_deref(), Some("no_brew"));
    assert_eq!(reason(CommandTool::Codex, TaskKind::Update, "npm").as_deref(), Some("no_node"));
    assert_eq!(reason(CommandTool::Git, TaskKind::Install, "apple").as_deref(), Some("already_installed"));
    assert_eq!(
        reason(CommandTool::Codex, TaskKind::Update, "native").as_deref(),
        Some("not_native"),
        "no codex at all: nothing for its installer to update"
    );
    for method in [InstallMethod::Brew, InstallMethod::Npm, InstallMethod::Unknown] {
        let other = list(&with_codex(detection(Some("15.3"), true, true, GitState::Ready), method, "0.40.0"));
        assert_eq!(
            row(&other, CommandTool::Codex, TaskKind::Update, "native").reason.0.as_deref(),
            Some("not_native"),
            "{method:?}: not a second copy beside the one that is there"
        );
    }

    let linux = list(&detection(None, false, true, GitState::Missing));
    assert_eq!(
        row(&linux, CommandTool::Git, TaskKind::Install, "apple").reason.0.as_deref(),
        Some("not_macos")
    );
    assert!(
        row(&linux, CommandTool::Claude, TaskKind::Install, "native").available,
        "no macOS floor off a Mac"
    );
}
