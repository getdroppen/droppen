use super::*;

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

/// Directories whose writes stall between creating the file they write and
/// putting its bytes in, for how long, and what is told when one does: the
/// window a busy disk opens, held open long enough for a test to stand in it.
/// Keyed by directory so tests running side by side stall only their own.
static STALLED: std::sync::Mutex<Vec<(PathBuf, Duration, Arc<Notify>)>> = std::sync::Mutex::new(Vec::new());

/// Stall every write into `dir` for `how_long`; the returned [`Notify`] is
/// told each time one starts to.
fn stall_writes_in(dir: &Path, how_long: Duration) -> Arc<Notify> {
    let stalling = Arc::new(Notify::new());
    STALLED.lock().expect("stalled").push((dir.to_path_buf(), how_long, stalling.clone()));
    stalling
}

pub(super) async fn stall(path: &Path) {
    let stalled = STALLED
        .lock()
        .expect("stalled")
        .iter()
        .find(|(dir, ..)| Some(dir.as_path()) == path.parent())
        .map(|(_, how_long, stalling)| (*how_long, stalling.clone()));
    if let Some((how_long, stalling)) = stalled {
        stalling.notify_one();
        tokio::time::sleep(how_long).await;
    }
}

/// The names in `dir` that end in `.tmp`.
fn temps(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .expect("read_dir")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect()
}

/// Every session of an instance runs the one script, and every spawn writes
/// it again: an agent that runs it while another session is being started
/// must get a whole script, the old one or the new one, never an empty file
/// (which `sh` runs as nothing, and the notification is lost) or half of one.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_script_rewritten_while_it_runs_is_always_whole() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let dir = tempfile::tempdir().expect("tempdir");
    let mut versions = Vec::new();
    for name in ["one", "two"] {
        let binary = dir.path().join(format!("fake-{name}"));
        std::fs::write(&binary, format!("#!/bin/sh\nprintf '{name} %s\\n' \"$1\"\n")).expect("fake");
        std::fs::set_permissions(&binary, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
        versions.push(program_text(&binary));
    }
    let script = dir.path().join(cli::NAME);
    write_executable(&script, versions[0].as_bytes()).await.expect("first write");
    stall_writes_in(dir.path(), Duration::from_millis(5));

    let stop = Arc::new(AtomicBool::new(false));
    let runs = Arc::new(AtomicUsize::new(0));
    let agents: Vec<_> = (0..2)
        .map(|_| {
            let (script, stop, runs) = (script.clone(), stop.clone(), runs.clone());
            // `sh <script>` is what the kernel runs for a `#!/bin/sh`
            // file, and what is read is what this asserts on. Run by name,
            // it would also meet the window `replace_file` leaves: a child
            // forked while a temp was open still holds it for writing,
            // after the rename, until the child execs (ETXTBSY). The
            // server forks its spawns the same way, so the window is there
            // too, only far narrower than the in-place write was; here two
            // threads fork without pause, which would hit it on purpose.
            std::thread::spawn(move || {
                let mut wrong = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let out = std::process::Command::new("/bin/sh").arg(&script).arg("x").output().expect("run");
                    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
                    if !out.status.success() || !(stdout == "one notify\n" || stdout == "two notify\n") {
                        wrong.push(format!("{:?} {stdout:?} {:?}", out.status, String::from_utf8_lossy(&out.stderr)));
                    }
                    runs.fetch_add(1, Ordering::Relaxed);
                }
                wrong
            })
        })
        .collect();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut writes = 0;
    while (writes < 50 || runs.load(Ordering::Relaxed) < 200) && std::time::Instant::now() < deadline {
        writes += 1;
        write_executable(&script, versions[writes % 2].as_bytes()).await.expect("rewrite");
    }
    stop.store(true, Ordering::Relaxed);
    let wrong: Vec<String> = agents.into_iter().flat_map(|agent| agent.join().expect("agent")).collect();
    let runs = runs.load(Ordering::Relaxed);
    assert!(writes >= 50 && runs >= 200, "only {runs} runs in {writes} writes");
    assert!(
        wrong.is_empty(),
        "{} of {runs} runs during {writes} writes saw a broken script: {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(5)]
    );
    assert_eq!(temps(dir.path()), Vec::<String>::new(), "every temp was renamed");
}

/// A spawn dropped in the middle of writing the program (its request gone,
/// say) takes its temp with it and leaves the program as it was.
#[tokio::test]
async fn a_write_dropped_halfway_leaves_no_temp_behind() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join(cli::NAME);
    write_executable(&script, b"#!/bin/sh\nexit 1\n").await.expect("first");
    let stalling = stall_writes_in(dir.path(), Duration::from_secs(60));

    let mut write = Box::pin(write_executable(&script, b"#!/bin/sh\nexit 2\n"));
    tokio::select! {
        _ = &mut write => panic!("the write was meant to stall"),
        () = stalling.notified() => {}
    }
    assert_eq!(temps(dir.path()).len(), 1, "the temp is there while the write is in progress");
    drop(write);
    assert_eq!(temps(dir.path()), Vec::<String>::new(), "and gone with the write");
    assert_eq!(std::fs::read(&script).expect("read"), b"#!/bin/sh\nexit 1\n");
}

/// A temp no guard could take away (a spawn dropped while the temp was
/// still being created, a server killed) is swept by a later call, even one
/// with nothing to write, once it is old enough that no write in progress
/// can own it. A young one, and anything not named as this file's temp, is
/// left alone.
#[tokio::test]
async fn stale_temps_of_the_file_are_swept_and_nothing_else_is() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join(cli::NAME);
    write_executable(&script, b"#!/bin/sh\n").await.expect("first");

    let old = STALE_TEMP + Duration::from_secs(60);
    let made = |name: String, age: Duration| {
        let file = std::fs::File::create(dir.path().join(&name)).expect("create");
        file.set_modified(std::time::SystemTime::now() - age).expect("age");
        name
    };
    let stale = made(format!(".{}.{}.tmp", cli::NAME, uuid::Uuid::new_v4()), old);
    let young = made(format!(".{}.{}.tmp", cli::NAME, uuid::Uuid::new_v4()), Duration::ZERO);
    let not_ours = [
        made(format!(".SKILL.md.{}.tmp", uuid::Uuid::new_v4()), old),
        made(format!(".{}.not-a-uuid.tmp", cli::NAME), old),
        made(format!("{}.{}.tmp", cli::NAME, uuid::Uuid::new_v4()), old),
    ];

    write_executable(&script, b"#!/bin/sh\n").await.expect("unchanged");
    let left = temps(dir.path());
    assert!(!left.contains(&stale), "{left:?}");
    assert!(left.contains(&young), "a write in progress keeps its temp: {left:?}");
    for name in not_ours {
        assert!(left.contains(&name), "{name} is not this file's temp: {left:?}");
    }
}

/// A spawn that finds the program already as this build means it leaves it
/// alone; one that finds other bytes, or the right bytes at the wrong mode,
/// replaces it.
#[cfg(unix)]
#[tokio::test]
async fn the_program_is_replaced_only_when_it_differs() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join(cli::NAME);
    let inode = || std::fs::metadata(&script).expect("stat").ino();
    let mode = || std::fs::metadata(&script).expect("stat").permissions().mode() & 0o7777;

    write_executable(&script, b"#!/bin/sh\nexit 1\n").await.expect("first");
    let first = inode();
    write_executable(&script, b"#!/bin/sh\nexit 1\n").await.expect("same");
    assert_eq!(inode(), first, "the same bytes are not written again");

    write_executable(&script, b"#!/bin/sh\nexit 2\n").await.expect("other");
    assert_ne!(inode(), first, "other bytes are a new file, renamed over the old one");
    assert_eq!(std::fs::read(&script).expect("read"), b"#!/bin/sh\nexit 2\n");
    assert_eq!(mode(), 0o755);

    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let unrunnable = inode();
    write_executable(&script, b"#!/bin/sh\nexit 2\n").await.expect("mode");
    assert_ne!(inode(), unrunnable, "a file an agent cannot run is not left as it is");
    assert_eq!(mode(), 0o755);
}

/// A write that cannot land takes its temp file with it.
#[tokio::test]
async fn a_failed_replace_leaves_no_temp_behind() {
    let dir = tempfile::tempdir().expect("tempdir");
    // A directory with something in it cannot be renamed over.
    let blocked = dir.path().join(cli::NAME);
    std::fs::create_dir_all(blocked.join("inside")).expect("mkdir");

    write_executable(&blocked, b"#!/bin/sh\n")
        .await
        .expect_err("nothing replaces a directory");
    assert_eq!(temps(dir.path()), Vec::<String>::new(), "the temp was removed");
}

#[test]
fn the_program_quotes_its_binary_and_passes_the_arguments_through() {
    let text = program_text(Path::new("/usr/local/bin/remote-hand-server"));
    assert!(text.starts_with("#!/bin/sh\n"));
    assert!(text.contains("# usage: droppen-notify <title>"), "{text}");
    assert!(text.contains("for p in '/usr/local/bin/remote-hand-server'"), "{text}");
    assert!(text.contains("exec \"$p\" notify \"$@\""), "{text}");

    // A home directory with a quote in it is a home directory.
    let text = program_text(Path::new("/Users/o'brien/bin/remote-hand-server"));
    assert!(text.contains(r"'/Users/o'\''brien/bin/remote-hand-server'"), "{text}");
    // Whatever the path, the arguments are passed through untouched.
    assert!(text.contains("\"$@\""), "re-splitting the arguments is the bug this exists to avoid");
}

#[cfg(unix)]
#[tokio::test]
async fn the_script_falls_back_to_the_sidecar_name_beside_a_replaced_binary() {
    let dir = tempfile::tempdir().expect("tempdir");
    let old = dir.path().join("remote-hand-server");
    let new = dir.path().join(droppen_base::program::DROPPEN_SERVER);
    std::fs::write(&new, "#!/bin/sh\nprintf '%s|%s\\n' \"$1\" \"$2\"\n").expect("fake");
    std::fs::set_permissions(&new, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
    let script = dir.path().join(cli::NAME);
    write_executable(&script, program_text(&old).as_bytes()).await.expect("write");
    let out = std::process::Command::new("/bin/sh")
        .arg(&script)
        .arg("after an update")
        .output()
        .expect("run");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "notify|after an update\n");
}

#[cfg(unix)]
#[tokio::test]
async fn the_script_runs_and_passes_its_arguments_through() {
    let dir = tempfile::tempdir().expect("tempdir");
    // A stand-in for the server binary: prints the arguments it was given.
    let binary = dir.path().join("fake-server");
    std::fs::write(&binary, "#!/bin/sh\nprintf '%s|%s\\n' \"$1\" \"$2\"\n").expect("fake");
    std::fs::set_permissions(&binary, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
    let script = dir.path().join(cli::NAME);
    write_executable(&script, program_text(&binary).as_bytes()).await.expect("write");
    let out = std::process::Command::new("/bin/sh")
        .arg(&script)
        .arg("a title with $HOME and `ticks`")
        .output()
        .expect("run");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "notify|a title with $HOME and `ticks`\n");
}

#[test]
fn the_skill_only_goes_into_a_root_this_server_owns() {
    let mut env = Env::new();
    assert_eq!(skill_root(&env), None, "a session on the user's own ~/.claude is left alone");

    env.insert("CLAUDE_CONFIG_DIR".into(), String::new());
    assert_eq!(skill_root(&env), None, "and so is an empty override");

    env.insert("CLAUDE_CONFIG_DIR".into(), "/data/instances/default/claude".into());
    assert_eq!(
        skill_root(&env),
        Some(PathBuf::from("/data/instances/default/claude/skills/droppen-notify"))
    );
}

#[test]
fn the_bin_directory_goes_in_front_and_never_leaves_an_empty_entry() {
    let dir = Path::new("/data/instances/default/session-bin");
    assert_eq!(path_with(dir, Some("/usr/bin:/bin")), "/data/instances/default/session-bin:/usr/bin:/bin");
    assert_eq!(
        path_with(dir, None),
        "/data/instances/default/session-bin",
        "a trailing colon on PATH means the current directory"
    );
    assert_eq!(path_with(dir, Some("")), "/data/instances/default/session-bin");
}

#[tokio::test]
async fn a_skill_is_installed_and_then_taken_away_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("claude/skills/droppen-notify");

    set_skill(&root, false).await.expect("removing what was never there is not a failure");
    set_skill(&root, true).await.expect("install");
    let body = std::fs::read_to_string(root.join("SKILL.md")).expect("skill");
    assert!(body.starts_with("---\nname: droppen-notify\n"), "the CLI reads the frontmatter first");

    set_skill(&root, false).await.expect("remove");
    assert!(!root.exists(), "a channel that is off must stop advertising a tool that can only refuse");
}

/// A Claude session gets its own channel under the `DROPPEN_*` names, and
/// nothing of a channel this server inherited.
#[tokio::test]
async fn a_decorated_env_carries_its_own_channel_and_no_inherited_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::for_instance(dir.path().to_path_buf(), "notifytest");
    let instance = InstanceDirs::new(&paths.data_dir(), "notifytest").expect("instance");
    instance.create().expect("create");
    let live = store::StoredNotify {
        enabled: true,
        endpoint: "https://bark.invalid/key".into(),
        ..Default::default()
    };
    store::write(&paths, &live).await.expect("store");
    std::fs::write(instance.port_file(), "4321").expect("port");

    let inherited = [cli::URL_ENV, cli::TOKEN_ENV]
        .into_iter()
        .map(|name| (name.to_string(), "outer".to_string()));
    let mut env = droppen_base::process_env::clean_env_from(inherited, std::iter::empty::<(String, String)>());
    decorate(&paths, &instance, Source::Claude, "s1", &mut env).await;

    assert_eq!(
        env.get(cli::URL_ENV),
        Some(&format!("http://127.0.0.1:4321{}", super::super::NOTIFY_PATH))
    );
    assert!(env.get(cli::TOKEN_ENV).is_some_and(|token| token != "outer"), "its own token");
}

/// With notify off, a Claude session is not decorated, and the channel this
/// server inherited does not stand in for one: the session has none.
#[tokio::test]
async fn with_notify_off_a_session_has_no_channel_at_all() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::for_instance(dir.path().to_path_buf(), "notifyoff");
    let instance = InstanceDirs::new(&paths.data_dir(), "notifyoff").expect("instance");
    instance.create().expect("create");
    std::fs::write(instance.port_file(), "4321").expect("port");

    let inherited = [cli::URL_ENV, cli::TOKEN_ENV]
        .into_iter()
        .map(|name| (name.to_string(), "outer".to_string()));
    let mut env = droppen_base::process_env::clean_env_from(inherited, std::iter::empty::<(String, String)>());
    decorate(&paths, &instance, Source::Claude, "s1", &mut env).await;

    for name in [cli::URL_ENV, cli::TOKEN_ENV] {
        assert!(!env.contains_key(name), "{name}: another session's");
    }
}

/// The frontmatter is a contract with the CLI, not prose: a skill whose
/// `name` does not match its directory, or whose `description` is missing,
/// is a skill the model never hears about.
#[test]
fn the_skill_carries_the_frontmatter_the_cli_requires() {
    let mut lines = SKILL.lines();
    assert_eq!(lines.next(), Some("---"));
    let front: Vec<&str> = lines.by_ref().take_while(|line| *line != "---").collect();
    let front = front.join("\n");
    assert!(front.contains(&format!("name: {SKILL_NAME}")), "{front}");
    assert!(front.contains("description:"), "{front}");
    assert!(SKILL.contains("droppen-notify"), "the skill has to name the command it is about");
}
