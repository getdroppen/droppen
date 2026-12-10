/// `unavailable`'s body, byte for byte.
#[test]
fn unavailable_is_a_code_and_a_reason() {
    let refused = super::unavailable("not_installed");
    assert_eq!(refused.status(), gotcha::axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(refused.body().to_string(), r#"{"error":"unavailable","reason":"not_installed"}"#);
}

use super::*;
use crate::setup::runner::fixture::Fixture;
use crate::setup::runner::RunOutput;
use crate::setup::testing::{guide, marker, setup_state};
use crate::setup::{LoginState, PathRead};

#[test]
fn the_tail_is_what_a_terminal_would_show() {
    let mut tail = Tail::default();
    tail.push("\x1b[32m==>\x1b[0m Downloading\r\n");
    tail.push("####      40%\r########  80%\r########## 100%\r\n");
    for n in 0..30 {
        tail.push(&format!("line {n}\n"));
    }
    tail.push("curl: (6) Could not resolve host: claude.ai\n\n");
    let lines = tail.lines();
    assert_eq!(lines.len(), TAIL_LINES);
    assert_eq!(lines.last().map(String::as_str), Some("curl: (6) Could not resolve host: claude.ai"));
    assert_eq!(lines[0], "line 11");

    let mut short = Tail::default();
    short.push("\x1b[32m==>\x1b[0m Downloading\r\n####      40%\r########## 100%\r\n");
    assert_eq!(
        short.lines(),
        [" ==>  Downloading", "########## 100%"],
        "escapes become spaces; the last redraw wins"
    );

    let mut big = Tail::default();
    big.push(&"é".repeat(TAIL_BYTES));
    assert!(big.text.len() <= TAIL_BYTES, "bounded, and cut on a character boundary");
}

#[test]
fn a_failure_is_named_by_the_last_line_that_names_one() {
    let lines = |text: &[&str]| text.iter().map(|line| line.to_string()).collect::<Vec<_>>();
    assert_eq!(
        classify(&lines(&["curl: (6) Could not resolve host: claude.ai"])),
        Some(TaskFailure::Network)
    );
    assert_eq!(classify(&lines(&["npm ERR! code EACCES"])), Some(TaskFailure::Permission));
    assert_eq!(
        classify(&lines(&["mkdir: /opt/homebrew/Cellar: Permission denied"])),
        Some(TaskFailure::Permission)
    );
    assert_eq!(classify(&lines(&["write error: No space left on device"])), Some(TaskFailure::Disk));
    assert_eq!(
        classify(&lines(&["Could not resolve host: x", "then: No space left on device"])),
        Some(TaskFailure::Disk),
        "the most recent cause"
    );
    assert_eq!(classify(&lines(&["something else went wrong"])), None);
}

#[test]
fn an_install_runs_in_the_login_shell_s_own_environment() {
    let clean: Env = [
        ("PATH", "/Users/ada/.local/bin:/opt/homebrew/bin:/usr/bin"),
        ("HOME", "/Users/ada"),
        ("https_proxy", "http://from-the-app:1"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let read = ShellSnapshot {
        status: PathRead::Ok,
        path: Some("/usr/local/bin:/usr/bin:/bin".to_string()),
        proxies: vec![("HTTPS_PROXY".to_string(), "http://proxy.corp:3128".to_string())],
        ..ShellSnapshot::default()
    };
    let env = install_env(&clean, Some(&read));
    assert_eq!(env["PATH"], "/usr/local/bin:/usr/bin:/bin", "the shell's PATH, not Droppen's (H5)");
    assert_eq!(env["HTTPS_PROXY"], "http://proxy.corp:3128", "the shell's proxy (H32)");
    assert!(!env.contains_key("https_proxy"), "and only the shell's");
    assert_eq!(env["HOME"], "/Users/ada");
    assert_eq!(env["TERM"], "xterm-256color");

    let unread = install_env(&clean, None);
    assert_eq!(unread["PATH"], shell::MINIMAL_PATH, "no read: launchd's PATH, which `-l` builds on");
    let timed_out = ShellSnapshot {
        status: PathRead::Timeout,
        ..ShellSnapshot::default()
    };
    assert_eq!(install_env(&clean, Some(&timed_out))["PATH"], shell::MINIMAL_PATH);

    let entry = commands::find(CommandTool::Codex, TaskKind::Install, "native").unwrap();
    let spec = install_spec("/bin/zsh", entry.command, Path::new("/Users/ada"), env, title(ToolId::Codex, entry.kind));
    assert_eq!(spec.command, "/bin/zsh");
    assert_eq!(spec.args, ["-l", "-c", entry.command], "the whitelisted line, verbatim");
    assert!(entry.command.starts_with("/bin/sh -c '"), "POSIX under /bin/sh, whatever the login shell");
    assert_eq!(
        install_spec("/usr/local/bin/fish", entry.command, Path::new("/Users/ada"), Env::new(), String::new()).args,
        ["-l", "-c", entry.command]
    );
    assert_eq!(
        install_spec("/bin/tcsh", entry.command, Path::new("/Users/ada"), Env::new(), String::new()).args,
        ["-c", entry.command],
        "tcsh takes -l only alone"
    );
    assert_eq!(spec.size, Some(TASK_SIZE));
    assert_eq!(spec.title.as_deref(), Some("Install Codex"));
    assert_eq!(spec.cwd.as_deref(), Some("/Users/ada"));
}

#[test]
fn a_sign_in_runs_the_cli_the_guide_found() {
    let entry = commands::find(CommandTool::Claude, TaskKind::Login, "console").unwrap();
    let env: Env = [("PATH".to_string(), "/children/path".to_string())].into_iter().collect();
    let spec = login_spec(
        Path::new("/Users/ada/.local/bin/claude"),
        commands::login_args(entry),
        Path::new("/Users/ada"),
        env,
        title(ToolId::Claude, TaskKind::Login),
    );
    assert_eq!(spec.command, "/Users/ada/.local/bin/claude");
    assert_eq!(spec.args, ["auth", "login", "--console"]);
    assert_eq!(
        spec.env.as_ref().and_then(|env| env.get("PATH")).map(String::as_str),
        Some("/children/path")
    );
    assert!(
        !spec.env.as_ref().unwrap().contains_key("BROWSER"),
        "nothing stops the CLI opening this device's browser"
    );
    assert_eq!(spec.title.as_deref(), Some("Sign in to Claude Code"));
}

/// A state whose guide only ever looks in a scratch home.
async fn scene(fixture: Arc<Fixture>) -> (tempfile::TempDir, SetupState) {
    let home = tempfile::tempdir().expect("tempdir");
    let state = setup_state(home.path(), guide(home.path(), fixture, Some(PathRead::Ok)));
    (home, state)
}

fn running(tool: ToolId, kind: TaskKind, method: &str) -> TaskRecord {
    let entry = commands::find(tool.into(), kind, method).expect("whitelisted");
    TaskRecord::new(tool, entry)
}

/// The exit is what updates detection: an install that put `claude` on the
/// PATH reads as found the moment it finishes.
#[tokio::test]
async fn an_exit_code_updates_the_task_and_detection() {
    let fixture = Fixture::new();
    fixture
        .answer("claude --version", RunOutput::exited(0, "2.1.300 (Claude Code)\n", ""))
        .answer("claude auth status --json", RunOutput::exited(1, "{}", ""));
    let (home, state) = scene(fixture.clone()).await;
    let setup = state.setup.clone();
    assert!(setup.report(&state, false).await.tools[0].found.0.is_none());

    let record = running(ToolId::Claude, TaskKind::Install, "native");
    let id = record.id.clone();
    setup.begin(record, &state.terminals).expect("free");
    let view = setup.task_view(ToolId::Claude, &state.terminals).expect("task");
    assert!(view.running);

    // The installer ran (here: a marker file appears where it would put
    // the binary) and exited 0.
    marker(&home.path().join("bin/claude"));
    setup.record_exit(ToolId::Claude, &id, Some(0), vec!["installed".to_string()]);
    let settling = setup.task_view(ToolId::Claude, &state.terminals).expect("task");
    assert!(settling.running && !settling.failed, "an exit of 0 is not yet a success");
    setup.after_exit(ToolId::Claude, &id).await;
    let report = setup.report(&state, false).await;
    let claude = &report.tools[0];
    assert!(claude.found.0.is_some(), "found after the install");
    assert_eq!(claude.version.0.as_deref(), Some("2.1.300"));
    let task = claude.task.0.as_ref().expect("the last task");
    assert!(!task.running);
    assert!(!task.failed);
    assert_eq!(task.exit_code.0, Some(0));
    assert!(task.tail.is_empty(), "a success keeps no tail");
}

/// An installer can end well without installing anything: exit 0 with the
/// tool still nowhere is a failure, its last lines kept. So is an update
/// that exited 0 and left the tool as old as it was.
#[tokio::test]
async fn an_exit_of_0_that_installed_nothing_failed() {
    let _guard = droppen_base::process_env::ChildPathGuard::take();
    let fixture = Fixture::new();
    fixture
        .answer("zsh -ilc", RunOutput::timeout())
        .answer("claude --version", RunOutput::exited(0, "2.1.1 (Claude Code)\n", ""))
        .answer("claude auth status --json", RunOutput::exited(1, "{}", ""));
    let (home, state) = scene(fixture.clone()).await;
    let setup = state.setup.clone();

    let record = running(ToolId::Codex, TaskKind::Install, "native");
    let id = record.id.clone();
    setup.begin(record, &state.terminals).expect("free");
    setup.record_exit(ToolId::Codex, &id, Some(0), vec!["Installation complete!".to_string()]);
    setup.after_exit(ToolId::Codex, &id).await;
    let task = setup.task_view(ToolId::Codex, &state.terminals).expect("task");
    assert!(!task.running && task.failed, "{task:?}");
    assert_eq!(task.exit_code.0, Some(0));
    assert_eq!(task.failure.0, None, "no cause in its words");
    assert_eq!(task.tail, ["Installation complete!"]);
    assert!(
        fixture.lines().iter().any(|line| line.starts_with("zsh -ilc")),
        "the login shell was asked where it went first"
    );

    marker(&home.path().join("bin/claude"));
    let record = running(ToolId::Claude, TaskKind::Update, "native");
    let id = record.id.clone();
    setup.begin(record, &state.terminals).expect("free");
    setup.record_exit(ToolId::Claude, &id, Some(0), vec!["Already up to date".to_string()]);
    setup.after_exit(ToolId::Claude, &id).await;
    let task = setup.task_view(ToolId::Claude, &state.terminals).expect("task");
    assert!(task.failed, "2.1.1 is still older than {}", crate::setup::detect::MIN_CLAUDE);
}

#[tokio::test]
async fn a_failed_task_says_why_and_keeps_its_tail_redacted() {
    let _guard = droppen_base::process_env::ChildPathGuard::take();
    let fixture = Fixture::new();
    fixture.answer("zsh -ilc", RunOutput::timeout());
    let (_home, state) = scene(fixture.clone()).await;
    let setup = state.setup.clone();
    let record = running(ToolId::Codex, TaskKind::Install, "native");
    let id = record.id.clone();
    setup.begin(record, &state.terminals).expect("free");

    // curl's own exit code: the installer is downloaded before it runs, so
    // a download that fails is the line's status (6: no such host).
    let mut tail = Tail::default();
    tail.push("Downloading codex…\r\nAuthorization: sk-ant-oat01-AbCdEfGhIjKlMnOp\r\ncurl: (6) Could not resolve host: chatgpt.com\r\n");
    setup.record_exit(ToolId::Codex, &id, Some(6), redact(tail.lines(), &state.accounts));
    let task = setup.task_view(ToolId::Codex, &state.terminals).expect("task");
    assert_eq!(task.exit_code.0, Some(6));
    assert!(task.failed && !task.running);
    assert_eq!(task.failure.0, Some(TaskFailure::Network));
    assert!(task.tail.iter().any(|line| line.contains("sk-ant-\u{2026}[redacted]")), "{:?}", task.tail);
    assert!(
        !serde_json::to_string(&task).unwrap().contains("AbCdEf"),
        "the token never reaches the report"
    );

    // Still not found, so the login shell is read again (and adopted).
    setup.after_exit(ToolId::Codex, &id).await;
    assert!(fixture.lines().iter().any(|line| line.starts_with("zsh -ilc")), "{:?}", fixture.lines());
    assert_eq!(setup.path_read(), PathRead::Timeout);

    // A later exit hook for the same run changes nothing.
    setup.record_exit(ToolId::Codex, &id, Some(0), Vec::new());
    assert_eq!(setup.task_view(ToolId::Codex, &state.terminals).unwrap().exit_code.0, Some(6));
}

#[tokio::test]
async fn a_running_task_holds_its_tool_and_a_vanished_terminal_lets_go() {
    let (_home, state) = scene(Fixture::new()).await;
    let setup = state.setup.clone();
    let mut record = running(ToolId::Claude, TaskKind::Login, "claudeai");
    record.terminal_id = Some("no-such-terminal".to_string());
    setup.begin(record, &state.terminals).expect("free");
    // The terminal is not in the registry — the server restarted and the
    // shim is gone — so the task reads as finished, exit unknown.
    let view = setup.task_view(ToolId::Claude, &state.terminals).expect("task");
    assert!(!view.running);
    assert_eq!(view.exit_code.0, None);
    assert!(setup
        .begin(running(ToolId::Claude, TaskKind::Install, "native"), &state.terminals)
        .is_ok());
    // The new one has no terminal yet (it is being started): busy.
    let refused = setup
        .begin(running(ToolId::Claude, TaskKind::Install, "brew"), &state.terminals)
        .expect_err("busy");
    assert_eq!(refused.status(), gotcha::axum::http::StatusCode::CONFLICT);
    assert_eq!(refused.body()["error"], "busy");
    assert!(
        setup.begin(running(ToolId::Codex, TaskKind::Install, "native"), &state.terminals).is_ok(),
        "per tool"
    );
}

#[tokio::test]
async fn the_api_key_goes_to_stdin_and_nowhere_else() {
    let key = "sk-proj-TESTKEY0123456789abcdefghijklmnop";
    let fixture = Fixture::new();
    fixture
        .answer(
            "codex login --with-api-key",
            RunOutput::exited(1, "", format!("Error: the key {key} was refused\n")),
        )
        .answer("codex --version", RunOutput::exited(0, "codex-cli 0.163.0\n", ""))
        .answer("codex login status", RunOutput::exited(1, "", "Not logged in\n"));
    let (home, state) = scene(fixture.clone()).await;
    marker(&home.path().join("bin/codex"));

    let task = login_with_api_key(&state, &format!("  {key}  ")).await.expect("ran");
    let login = fixture
        .asked()
        .into_iter()
        .find(|asked| asked.line().starts_with("codex login --with-api-key"))
        .expect("the sign-in ran");
    assert_eq!(login.args, ["login", "--with-api-key"], "never on the command line");
    assert_eq!(login.stdin.as_deref(), Some(format!("{key}\n").as_bytes()), "only on stdin");
    for asked in fixture.asked() {
        assert!(!asked.args.iter().any(|arg| arg.contains("TESTKEY")), "{}", asked.line());
    }
    assert_eq!(task.terminal_id.0, None, "no terminal for this one");
    assert!(!task.running && task.failed);
    assert_eq!(task.exit_code.0, Some(1));
    let serialized = serde_json::to_string(&task).unwrap();
    assert!(!serialized.contains("TESTKEY"), "the key is never echoed: {serialized}");
    assert!(task.tail.iter().any(|line| line.contains("[redacted]")), "{:?}", task.tail);
    assert!(login_with_api_key(&state, "has a space").await.is_err());
    assert!(login_with_api_key(&state, "").await.is_err());
}

/// The request that carried the key goes away (the window closed, the
/// connection dropped) while codex is still signing in: the sign-in runs
/// to its end anyway, and codex is free for the next task after it.
#[tokio::test]
async fn a_sign_in_whose_request_went_away_still_ends() {
    let fixture = Fixture::new();
    fixture
        .answer("codex login --with-api-key", RunOutput::exited(0, "Successfully logged in\n", ""))
        .answer("codex --version", RunOutput::exited(0, "codex-cli 0.163.0\n", ""))
        .answer(
            "codex login status",
            RunOutput::exited(0, "", "Logged in using an API key - sk-proj-***\n"),
        );
    let still_running = fixture.hold("codex login --with-api-key");
    let (home, state) = scene(fixture.clone()).await;
    marker(&home.path().join("bin/codex"));

    let request = tokio::spawn({
        let state = state.clone();
        async move { login_with_api_key(&state, "sk-proj-TESTKEY0123456789").await }
    });
    for _ in 0..200 {
        if fixture.lines().iter().any(|line| line.starts_with("codex login --with-api-key")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    request.abort();
    assert!(request.await.is_err(), "the request was dropped mid sign-in");
    assert!(state.setup.task_view(ToolId::Codex, &state.terminals).expect("task").running);

    still_running.notify_one();
    for _ in 0..200 {
        if !state.setup.task_view(ToolId::Codex, &state.terminals).expect("task").running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let task = state.setup.task_view(ToolId::Codex, &state.terminals).expect("task");
    assert!(!task.running && !task.failed, "{task:?}");
    assert_eq!(task.exit_code.0, Some(0));
    assert!(
        state
            .setup
            .begin(running(ToolId::Codex, TaskKind::Install, "native"), &state.terminals)
            .is_ok(),
        "not busy for ever"
    );
}

/// A run that never got to say how it ended (cancelled, or it panicked)
/// still ends its task.
#[tokio::test]
async fn a_sign_in_dropped_before_its_exit_is_over() {
    let (_home, state) = scene(Fixture::new()).await;
    let record = running(ToolId::Codex, TaskKind::Login, "apikey");
    let id = record.id.clone();
    state.setup.begin(record, &state.terminals).expect("free");
    drop(SignInGuard {
        setup: state.setup.clone(),
        id,
        done: false,
    });
    let task = state.setup.task_view(ToolId::Codex, &state.terminals).expect("task");
    assert!(!task.running && task.failed);
    assert_eq!(task.exit_code.0, None);
}

#[tokio::test]
async fn a_sign_in_poll_is_one_cheap_question_reused_briefly() {
    let fixture = Fixture::new();
    fixture.answer("codex login status", RunOutput::exited(0, "", "Logged in using ChatGPT\n"));
    let (home, state) = scene(fixture.clone()).await;
    assert_eq!(
        state.setup.poll_login(ToolId::Codex).await.state,
        LoginState::Unknown,
        "nothing to ask yet"
    );
    marker(&home.path().join("bin/codex"));
    state.setup.logins.lock().unwrap().clear();
    assert_eq!(state.setup.poll_login(ToolId::Codex).await.state, LoginState::SignedIn);
    assert_eq!(state.setup.poll_login(ToolId::Codex).await.state, LoginState::SignedIn);
    let asked = fixture.lines();
    assert_eq!(asked, ["codex login status"], "once, and no app server for a poll: {asked:?}");
}

#[tokio::test]
async fn only_an_executable_named_for_the_tool_is_adopted() {
    let _guard = droppen_base::process_env::ChildPathGuard::take();
    let (home, state) = scene(Fixture::new()).await;
    let scratch = crate::setup::tests::TrustRoot::at(home.path());
    let root = scratch.0.clone();
    let setup = state.setup.clone();
    let picked = root.join("opt/claude-somewhere/bin/claude");
    marker(&picked);
    std::fs::write(root.join("opt/plain"), "x").unwrap();
    for bad in [
        "relative/claude".to_string(),
        root.join("opt/plain").to_string_lossy().into_owned(),
        root.join("opt/claude-somewhere/bin").to_string_lossy().into_owned(),
        picked.to_string_lossy().replace("/claude", "/codex"),
    ] {
        assert_eq!(
            setup.adopt(ToolId::Claude, &bad).expect_err(&bad).body().to_string(),
            r#"{"error":"not_the_tool","hint":"an executable file named claude"}"#,
            "{bad}"
        );
    }
    assert!(setup.adopt(ToolId::Codex, &picked.to_string_lossy()).is_err(), "claude is not codex");

    // A folder others may write to (a shared one, another user's) could
    // have its `claude` swapped for anything; so could a link into one, a
    // CLI others may write to, and a folder anywhere above it open to all.
    use std::os::unix::fs::PermissionsExt;
    let chmod = |path: &Path, mode: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    let shared = root.join("shared/bin/claude");
    marker(&shared);
    chmod(shared.parent().unwrap(), 0o777);
    let link = root.join("links/claude");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&shared, &link).unwrap();
    let writable = root.join("loose/bin/claude");
    marker(&writable);
    chmod(&writable, 0o775);
    let under_open = root.join("open/deep/bin/claude");
    marker(&under_open);
    chmod(&root.join("open"), 0o777);
    for theirs in [&shared, &link, &writable, &under_open] {
        assert_eq!(
            setup
                .adopt(ToolId::Claude, &theirs.to_string_lossy())
                .expect_err("not adopted")
                .body()
                .to_string(),
            r#"{"error":"not_yours","hint":"the file and its folder must belong to you and be writable by nobody else"}"#,
            "{}",
            theirs.display()
        );
    }
    assert!(setup.overlay().is_empty());

    // Under a sticky folder open to all (`/tmp`) is not the user's either:
    // what is there can be cleaned away and made again by anybody.
    let in_sticky = root.join("sticky/mine/bin/claude");
    marker(&in_sticky);
    chmod(&root.join("sticky"), 0o1777);
    assert_eq!(
        setup.adopt(ToolId::Claude, &in_sticky.to_string_lossy()).expect_err("sticky").body()["error"],
        "not_yours",
        "under a sticky folder"
    );

    // A folder whose real path has a `:` ("Tools 24/25" in the Finder)
    // would split on the PATH into half a folder and a relative `25/bin`.
    let colon = root.join("Tools 24:25/bin/claude");
    marker(&colon);
    assert_eq!(
        setup
            .adopt(ToolId::Claude, &colon.to_string_lossy())
            .expect_err("colon")
            .body()
            .to_string(),
        r#"{"error":"colon_in_path","hint":"a folder whose path has a ':' cannot go on a PATH; move the CLI or link it from another folder"}"#
    );
    assert!(setup.overlay().is_empty());

    // A CLI that is a link is followed one link at a time: a link on the
    // way that somebody else could re-point (here, in a folder open to
    // all) makes it theirs, even though the chain ends at the user's own.
    let hop = root.join("hop");
    std::fs::create_dir_all(&hop).unwrap();
    std::os::unix::fs::symlink(&picked, hop.join("claude")).unwrap();
    let chained = root.join("chain/bin/claude");
    std::fs::create_dir_all(chained.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(hop.join("claude"), &chained).unwrap();
    chmod(&hop, 0o777);
    assert_eq!(
        setup
            .adopt(ToolId::Claude, &chained.to_string_lossy())
            .expect_err("a link others can re-point")
            .body()["error"],
        "not_yours"
    );
    chmod(&hop, 0o755);
    let first = setup.adopt(ToolId::Claude, &chained.to_string_lossy()).expect("every link the user's");
    assert_eq!(first, chained.parent().unwrap(), "the folder the link is in, not where it leads");

    // A link whose target only passes through somebody else's folder and
    // leaves it again by `..` (`…/bob/x/../../opt/…`): x could be swapped
    // for a link of bob's at any time, and `x/..` would lead elsewhere.
    let bob = root.join("bob");
    std::fs::create_dir_all(bob.join("x")).unwrap();
    chmod(&bob, 0o777);
    let through = root.join("through/bin/claude");
    std::fs::create_dir_all(through.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(bob.join("x/../../opt/claude-somewhere/bin/claude"), &through).unwrap();
    assert!(through.exists(), "the link does lead to the user's claude");
    assert_eq!(
        setup
            .adopt(ToolId::Claude, &through.to_string_lossy())
            .expect_err("through bob's folder")
            .body()["error"],
        "not_yours"
    );

    // Reached through a link to its folder, the folder kept is the real one.
    let via = root.join("via");
    std::os::unix::fs::symlink(picked.parent().unwrap(), &via).unwrap();
    let dir = setup.adopt(ToolId::Claude, &via.join("claude").to_string_lossy()).expect("adopted");
    assert_eq!(dir, picked.parent().unwrap(), "the real folder, not the link");
    assert_eq!(setup.overlay(), [first, dir.clone()]);
    assert!(process_env::child_path().split(':').any(|entry| Path::new(entry) == dir));
    setup.adopt(ToolId::Claude, &picked.to_string_lossy()).expect("again");
    assert_eq!(setup.overlay().len(), 2, "adopted once");
    // The folder a link on the way sits in is opened to others afterwards:
    // the chain drops off the stored overlay the next time it is read (a
    // rescan, a restart, the next search). The PATH children already have
    // keeps it until then; and only this user or root could have made
    // that change, since every step was theirs when it was adopted.
    chmod(&hop, 0o777);
    assert_eq!(setup.overlay(), [dir.clone()], "the chain is no longer the user's alone");
    chmod(&hop, 0o755);

    // Typed in another case on a disk that ignores case (a Mac's, by
    // default): the folder is kept as the disk spells it, so the later
    // checks, which compare with the disk's own spelling, still pass.
    let mixed = root.join("Mixed/bin/claude");
    marker(&mixed);
    let typed = root.join("mixed/bin/claude");
    if typed.exists() {
        let kept = setup
            .adopt(ToolId::Claude, &typed.to_string_lossy())
            .expect("the same folder, typed in lower case");
        assert_eq!(kept, mixed.parent().unwrap(), "the disk's spelling");
        assert!(setup.overlay().contains(&kept));
    } else {
        eprintln!("this disk tells case apart: the other-case spelling was not tried");
    }
    let claude = &setup.report(&state, false).await.tools[0];
    assert_eq!(claude.found.0.as_ref().map(|found| found.via), Some(super::super::FoundVia::Picked));
}

/// The server binary a build of the workspace left for these tests to run
/// the pty shim from, if there is one.
///
/// A guess at cargo's layout, which only a test may make: a unit test is
/// not given another package's binary (`CARGO_BIN_EXE_*` is for a package's
/// own integration tests). The server is in the profile directory
/// (`target/debug/`) and this test binary is somewhere under it, in `deps/`
/// before cargo 1.100 and `build/<package>/<hash>/out/` since, so the
/// nearest folder up that holds a `droppen-server` file is that directory.
/// A `build/droppen-server` on the way is the server's build folder, not a
/// file, and is passed over.
fn built_server() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join(droppen_base::program::DROPPEN_SERVER))
        .find(|candidate| candidate.is_file())
}

/// The request that started an install goes away while its terminal is
/// being opened: the terminal opens all the same, its exit is settled,
/// and the tool is free after. A real terminal (the server's own pty shim)
/// runs a stand-in login shell that takes `-l -c <line>` and exits at
/// once: nothing is installed, nothing is downloaded.
#[tokio::test]
async fn an_install_whose_request_went_away_while_its_terminal_opened_still_ends() {
    let Some(server) = built_server() else {
        eprintln!("no server binary built with the tests to run the pty shim (a `cargo test --lib` on its own): not run");
        return;
    };
    droppen_pty::testing::shims_run_from(server);
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().expect("tempdir");
    let shell = home.path().join("stand-in-shell");
    std::fs::write(&shell, "#!/bin/sh\nsleep 1\nexit 0\n").expect("write");
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    // Its terminals' folder made, as the instance's owner does at boot.
    let state = setup_state(
        home.path(),
        crate::setup::testing::guide_in_shell(home.path(), Fixture::new(), Some(PathRead::Ok), &shell.to_string_lossy()),
    );
    let entry = commands::find(CommandTool::Claude, TaskKind::Install, "native").expect("whitelisted");

    let request = tokio::spawn({
        let state = state.clone();
        async move { start_in_terminal(&state, ToolId::Claude, entry).await }
    });
    // Once the tool is claimed, the opening is under way: drop the request.
    for _ in 0..2000 {
        if state.setup.task_view(ToolId::Claude, &state.terminals).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    request.abort();
    let _ = request.await;

    let mut view = None;
    for _ in 0..1000 {
        let now = state.setup.task_view(ToolId::Claude, &state.terminals).expect("the task");
        if !now.running {
            view = Some(now);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let view = view.expect("the task ended");
    assert!(
        view.terminal_id.0.is_some(),
        "the terminal opened although nobody waited for it: {view:?}"
    );
    assert_eq!(view.exit_code.0, Some(0));
    assert!(view.failed, "exit 0 and still no claude: settled as failed, not left running");
    assert!(
        state
            .setup
            .begin(running(ToolId::Claude, TaskKind::Install, "brew"), &state.terminals)
            .is_ok(),
        "and the tool is free"
    );
}

/// A terminal that never opened (the opening failed, was dropped or
/// panicked) gives the tool back, with the task it replaced.
#[tokio::test]
async fn a_task_whose_terminal_never_opened_lets_go_of_its_tool() {
    let (_home, state) = scene(Fixture::new()).await;
    let setup = state.setup.clone();
    let mut done = running(ToolId::Claude, TaskKind::Install, "native");
    done.finished = true;
    done.exit_code = Some(0);
    setup.begin(done, &state.terminals).expect("free");
    let next = running(ToolId::Claude, TaskKind::Update, "native");
    let id = next.id.clone();
    let previous = setup.begin(next, &state.terminals).expect("free");
    assert!(
        setup.begin(running(ToolId::Claude, TaskKind::Install, "brew"), &state.terminals).is_err(),
        "claimed"
    );
    drop(StartGuard {
        setup: setup.clone(),
        tool: ToolId::Claude,
        id,
        previous: Some(previous),
    });
    let view = setup.task_view(ToolId::Claude, &state.terminals).expect("task");
    assert_eq!((view.kind, view.exit_code.0), (TaskKind::Install, Some(0)), "the earlier task is back");
    assert!(
        setup.begin(running(ToolId::Claude, TaskKind::Install, "brew"), &state.terminals).is_ok(),
        "and the tool is free"
    );
}
