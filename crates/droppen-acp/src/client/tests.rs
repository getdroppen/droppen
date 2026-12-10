use super::*;
use serde_json::json;

fn client(dir: &Path) -> Arc<Client> {
    Client::new(dir.to_path_buf(), droppen_base::process_env::clean_env_bare(), FsGuard::default())
}

#[tokio::test]
async fn the_file_tools_never_reach_droppens_own_state() {
    let home = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
    let work = home.path().join("work");
    let state = paths.instance_dir();
    let uploads = paths.uploads_dir().join("one");
    for dir in [&work, &state, &uploads, &paths.config_dir()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(state.join("state.db"), "example-state-aaaaaaaa").unwrap();
    std::fs::write(paths.config_dir().join("state.db"), "example-config-bbbbbbbb").unwrap();
    std::fs::write(uploads.join("notes.txt"), "an upload").unwrap();
    std::os::unix::fs::symlink(&state, work.join("link")).unwrap();
    let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths));
    let read = |path: PathBuf| {
        let client = client.clone();
        async move { client.handle("fs/read_text_file", json!({"sessionId": "s", "path": path})).await }
    };

    for path in [
        state.join("state.db"),
        paths.config_dir().join("state.db"),
        work.join("link").join("state.db"),
        work.join("nope").join("..").join("link").join("state.db"),
        work.join("..").join(state.strip_prefix(home.path()).unwrap()).join("state.db"),
    ] {
        let refused = read(path.clone()).await.expect_err("refused");
        assert_eq!(refused.code, INVALID_PARAMS, "{}", path.display());
        assert!(!refused.message.contains("aaaaaaaa"));
    }
    // A link to something not there yet in the state directory: where a
    // write through it would land.
    std::os::unix::fs::symlink(paths.config_dir().join("planted.txt"), work.join("dangling")).unwrap();
    for path in [
        state.join("planted.txt"),
        work.join("link").join("planted.txt"),
        work.join("new").join("..").join("link").join("x"),
        work.join("dangling"),
    ] {
        let refused = client
            .handle("fs/write_text_file", json!({"sessionId": "s", "path": path, "content": "x"}))
            .await
            .expect_err("refused");
        assert_eq!(refused.code, INVALID_PARAMS, "{}", path.display());
    }
    assert!(!state.join("planted.txt").exists());
    assert!(!paths.config_dir().join("planted.txt").exists());
    assert!(!work.join("new").exists(), "nothing was created on the way to a refusal");

    // The session's own directory and the uploads stay reachable.
    assert_eq!(read(uploads.join("notes.txt")).await.expect("upload")["content"], "an upload");
    client
        .handle(
            "fs/write_text_file",
            json!({"sessionId": "s", "path": work.join("out.txt"), "content": "fine"}),
        )
        .await
        .expect("own directory");
    assert_eq!(std::fs::read_to_string(work.join("out.txt")).unwrap(), "fine");
}

/// r1 H1: another name for a state directory, one the resolver leaves as
/// it is (as macOS's `realpath` leaves a firmlink under
/// `/System/Volumes/Data`), is the same directory; and a device or process
/// file, a name for one of this server's own descriptors among them, is
/// refused.
#[tokio::test]
async fn another_name_for_a_state_directory_or_a_descriptor_is_refused() {
    use std::os::fd::AsRawFd;
    let home = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
    let work = home.path().join("work");
    let state = paths.instance_dir();
    for dir in [&work, &state] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(state.join("state.db"), "example-state-aaaaaaaa").unwrap();
    let guard = FsGuard::of(&paths);
    let alias = home.path().join("alias");
    std::os::unix::fs::symlink(paths.data_dir(), &alias).unwrap();
    let named = alias.join(state.strip_prefix(paths.data_dir()).unwrap()).join("state.db");
    assert!(guard.judge(&named, &named).is_err(), "judged by device and inode, not by name");
    assert!(guard.judge(&work.join("x"), &work.join("x")).is_ok());

    let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), guard);
    let held = std::fs::File::open(state.join("state.db")).unwrap();
    let fd = held.as_raw_fd();
    for path in [format!("/dev/fd/{fd}"), format!("/proc/self/fd/{fd}"), "/dev/null".to_string()] {
        let refused = client
            .handle("fs/read_text_file", json!({"sessionId": "s", "path": path}))
            .await
            .expect_err("refused");
        assert_eq!(refused.code, INVALID_PARAMS, "{path}");
        assert!(!refused.message.contains("aaaaaaaa"));
        let refused = client
            .handle("fs/write_text_file", json!({"sessionId": "s", "path": path, "content": "x"}))
            .await
            .expect_err("refused");
        assert_eq!(refused.code, INVALID_PARAMS, "{path}");
    }
    assert_eq!(
        std::fs::read_to_string(state.join("state.db")).unwrap(),
        "example-state-aaaaaaaa",
        "never written"
    );
}

fn mkfifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: makes a FIFO at a path in the calling test's own directory.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo {}", path.display());
}

/// r2 N1: a FIFO is refused at once, read or written, and holds no
/// thread waiting for the other end; one that only turns out to be a FIFO
/// once it is opened too.
#[tokio::test]
async fn a_fifo_is_refused_without_waiting_for_its_other_end() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("pipe");
    mkfifo(&fifo);
    let client = client(dir.path());
    for (method, params) in [
        ("fs/read_text_file", json!({"path": fifo})),
        ("fs/write_text_file", json!({"path": fifo, "content": "x"})),
    ] {
        let answer = tokio::time::timeout(Duration::from_secs(5), client.handle(method, params))
            .await
            .expect("answered at once");
        assert_eq!(answer.expect_err("refused").code, INVALID_PARAMS, "{method}");
    }
    let plain = dir.path().join("plain");
    std::fs::write(&plain, "x").unwrap();
    let swapped = plain.clone();
    let read = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            FsGuard::default()
                .open_to_read_with(&swapped, || {
                    std::fs::remove_file(&swapped).unwrap();
                    mkfifo(&swapped);
                })
                .map(|_| ())
        }),
    )
    .await
    .expect("not waiting for a writer")
    .expect("joined");
    assert_eq!(read.expect_err("refused").code, INVALID_PARAMS);
}

/// r2 R9/R10: a directory swapped for a link into a state directory
/// between judging a name and opening it is caught once it is open: a
/// read gets nothing; a write leaves no new file there and truncates no
/// file that was.
#[test]
fn a_swap_between_judging_and_opening_is_caught_once_open() {
    let home = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
    let work = home.path().join("work");
    let state = paths.instance_dir();
    for dir in [work.join("flip"), state.clone()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(state.join("secret.txt"), "example-state-aaaaaaaa").unwrap();
    std::fs::write(state.join("keep.txt"), "kept").unwrap();
    for name in ["secret.txt", "keep.txt"] {
        std::fs::write(work.join("flip").join(name), "harmless").unwrap();
    }
    let guard = FsGuard::of(&paths);
    let swap = || {
        std::fs::rename(work.join("flip"), work.join("flip.real")).unwrap();
        std::os::unix::fs::symlink(&state, work.join("flip")).unwrap();
    };
    let unswap = || {
        std::fs::remove_file(work.join("flip")).unwrap();
        std::fs::rename(work.join("flip.real"), work.join("flip")).unwrap();
    };

    assert!(guard.open_to_read_with(&work.join("flip").join("secret.txt"), swap).is_err(), "read");
    unswap();
    assert!(guard.open_to_write_with(&work.join("flip").join("new.txt"), swap).is_err(), "write anew");
    assert!(!state.join("new.txt").exists(), "the file made is taken back");
    unswap();
    assert!(guard.open_to_write_with(&work.join("flip").join("keep.txt"), swap).is_err(), "write over");
    assert_eq!(std::fs::read_to_string(state.join("keep.txt")).unwrap(), "kept", "nothing truncated");
}

/// r2 N2, r3 L-a: a session working in a state directory itself, the data
/// directory or this instance's, reaches the uploads there and nothing
/// else: not the databases or their sidecars, the machine key, an
/// account's credentials, a setup token, the cloud link, nor a file of its
/// own made there. A hard link to one of them, made where a session works
/// or among the uploads, is refused, read or written.
#[tokio::test]
async fn only_the_uploads_are_reached_even_from_a_state_directory_itself() {
    let home = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
    let state = paths.instance_dir();
    let other = state.with_file_name("other");
    let account = paths.data_dir().join("accounts").join("example-account");
    let capture = paths.data_dir().join("setup-token").join("example-capture");
    let upload = paths.uploads_dir().join("one");
    let work = home.path().join("work");
    for dir in [
        state.join("agent"),
        other.clone(),
        account.clone(),
        capture.clone(),
        upload.clone(),
        paths.config_dir(),
        work.clone(),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let key = state.join("agent").join("machine-key.json");
    let secrets = [
        (paths.instance_db(), "example-state-aaaaaaaa"),
        (PathBuf::from(format!("{}-wal", paths.instance_db().display())), "example-wal-bbbbbbbb"),
        (other.join("state.db"), "example-other-cccccccc"),
        (paths.config_db(), "example-config-dddddddd"),
        (key.clone(), "example-key-eeeeeeee"),
        (account.join(".credentials.json"), "example-oauth-ffffffff"),
        (capture.join("token"), "example-setup-gggggggg"),
        (state.join("cloud.json"), "example-cloud-hhhhhhhh"),
    ];
    for (file, content) in &secrets {
        std::fs::write(file, content).unwrap();
    }
    std::fs::write(upload.join("notes.txt"), "an upload").unwrap();
    let read = |client: &Arc<Client>, path: &Path| {
        let (client, path) = (client.clone(), path.to_path_buf());
        async move { client.handle("fs/read_text_file", json!({"sessionId": "s", "path": path})).await }
    };
    let write = |client: &Arc<Client>, path: &Path| {
        let (client, path) = (client.clone(), path.to_path_buf());
        async move {
            client
                .handle("fs/write_text_file", json!({"sessionId": "s", "path": path, "content": "x"}))
                .await
        }
    };

    for workdir in [paths.data_dir(), state.clone()] {
        let client = Client::new(workdir.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths));
        for (file, content) in &secrets {
            let refused = read(&client, file).await.expect_err("refused");
            assert_eq!(refused.code, INVALID_PARAMS, "{} from {}", file.display(), workdir.display());
            assert!(!refused.message.contains(&content[content.len() - 8..]));
            assert_eq!(
                write(&client, file).await.expect_err("refused").code,
                INVALID_PARAMS,
                "{}",
                file.display()
            );
        }
        assert_eq!(write(&client, &workdir.join("mine.txt")).await.expect_err("refused").code, INVALID_PARAMS);
        assert!(!workdir.join("mine.txt").exists());
        assert_eq!(read(&client, &upload.join("notes.txt")).await.expect("an upload")["content"], "an upload");
    }

    let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths));
    for link in [work.join("key.json"), upload.join("key.json")] {
        std::fs::hard_link(&key, &link).unwrap();
        let refused = read(&client, &link).await.expect_err("refused");
        assert_eq!(refused.code, INVALID_PARAMS, "{}", link.display());
        assert!(!refused.message.contains("eeeeeeee"));
        assert_eq!(
            write(&client, &link).await.expect_err("refused").code,
            INVALID_PARAMS,
            "{}",
            link.display()
        );
    }
    for (file, content) in &secrets {
        assert_eq!(std::fs::read_to_string(file).unwrap(), *content, "never written: {}", file.display());
    }
    // A file of the session's own with a second name of its own is not one.
    std::fs::write(work.join("mine.txt"), "mine").unwrap();
    std::fs::hard_link(work.join("mine.txt"), work.join("also-mine.txt")).unwrap();
    assert_eq!(read(&client, &work.join("also-mine.txt")).await.expect("its own")["content"], "mine");
}

/// r4 R4-1, R4-2: a state file made after the state directories were
/// looked through, reached by a hard link made then too, is refused at
/// once, read or written: the link changed the file since the look.
#[tokio::test]
async fn a_state_file_made_after_the_look_is_refused_through_a_new_link_at_once() {
    let home = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
    let work = home.path().join("work");
    for dir in [paths.instance_dir().join("agent"), paths.config_dir(), work.clone()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths));
    let read = |path: PathBuf| {
        let client = client.clone();
        async move { client.handle("fs/read_text_file", json!({"sessionId": "s", "path": path})).await }
    };
    // A file of the session's own with two names: the directories are
    // looked through for it, and it is none of theirs.
    std::fs::write(work.join("mine.txt"), "mine").unwrap();
    std::fs::hard_link(work.join("mine.txt"), work.join("also-mine.txt")).unwrap();
    assert_eq!(read(work.join("also-mine.txt")).await.expect("its own")["content"], "mine");

    let key = paths.instance_dir().join("agent").join("new-key.json");
    std::fs::write(&key, "example-key-ffffffff").unwrap();
    std::fs::hard_link(&key, work.join("new-key.json")).unwrap();
    let refused = read(work.join("new-key.json")).await.expect_err("refused");
    assert_eq!(refused.code, INVALID_PARAMS);
    assert!(!refused.message.contains("ffffffff"));
    let refused = client
        .handle(
            "fs/write_text_file",
            json!({"sessionId": "s", "path": work.join("new-key.json"), "content": "x"}),
        )
        .await
        .expect_err("refused");
    assert_eq!(refused.code, INVALID_PARAMS);
    assert_eq!(std::fs::read_to_string(&key).unwrap(), "example-key-ffffffff");
}

/// r5 R5-2: a change is seen by a look begun the slack after it; one
/// past telling (before 1970, or the slack past the last time there is)
/// by none but a look begun after the question.
#[test]
fn a_change_past_telling_asks_for_a_look_of_its_own() {
    let now = std::time::SystemTime::now();
    let at = |time: std::time::SystemTime| {
        let since = time.duration_since(std::time::UNIX_EPOCH).unwrap();
        (i64::try_from(since.as_secs()).unwrap(), i64::from(since.subsec_nanos()))
    };
    let long_ago = now - Duration::from_secs(3600);
    let (secs, nanos) = at(long_ago);
    assert_eq!(seen_by_a_look_after(secs, nanos), Some(long_ago + STATE_FILES_SLACK));
    assert_eq!(seen_by_a_look_after(-5, 0), None, "before 1970");
    assert_eq!(seen_by_a_look_after(i64::MAX - 1, 0), None, "the slack past the last time there is");
}

/// r5 R5-1: questions that need a look at once share one, and while it
/// runs, a file seen unchanged since the last look is answered at once.
#[test]
fn questions_at_once_share_one_look_and_an_unchanged_file_does_not_wait_for_it() {
    let home = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
    let work = home.path().join("work");
    for dir in [paths.instance_dir().join("agent"), paths.config_dir(), work.clone()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    // A link of the session's own, unchanged since well before the first look.
    std::fs::write(work.join("old.txt"), "old").unwrap();
    std::fs::hard_link(work.join("old.txt"), work.join("old-link.txt")).unwrap();
    std::thread::sleep(STATE_FILES_SLACK + Duration::from_millis(100));
    let guard = FsGuard::of(&paths);
    assert!(guard.open_to_read(&work.join("old-link.txt")).is_ok());
    assert_eq!(guard.looks(), 1);

    // A state file made since, linked to from where the session works,
    // asked about once its change is older than the slack.
    let key = paths.instance_dir().join("agent").join("new-key.json");
    std::fs::write(&key, "example-key-gggggggg").unwrap();
    std::fs::hard_link(&key, work.join("new-key.json")).unwrap();
    std::thread::sleep(STATE_FILES_SLACK + Duration::from_millis(100));
    let slow = FsGuard {
        pause: Duration::from_millis(800),
        ..FsGuard::of(&paths)
    };
    let ready = Arc::new(std::sync::Barrier::new(5));
    let askers: Vec<_> = (0..4)
        .map(|_| {
            let (slow, ready, link) = (slow.clone(), Arc::clone(&ready), work.join("new-key.json"));
            std::thread::spawn(move || {
                ready.wait();
                slow.open_to_read(&link).is_err()
            })
        })
        .collect();
    ready.wait();
    std::thread::sleep(Duration::from_millis(200));
    let asked = std::time::Instant::now();
    assert!(guard.open_to_read(&work.join("old-link.txt")).is_ok(), "an unchanged link of its own");
    assert!(
        asked.elapsed() < Duration::from_millis(300),
        "not waiting for the look: {:?}",
        asked.elapsed()
    );
    for asker in askers {
        assert!(asker.join().unwrap(), "the new state file is refused through its link");
    }
    assert_eq!(guard.looks(), 2, "one look for the four");
}

/// A link of the session's own (`name` and `name-link`) in `work`.
fn linked(work: &Path, name: &str) -> PathBuf {
    std::fs::write(work.join(name), name).unwrap();
    std::fs::hard_link(work.join(name), work.join(format!("{name}-link"))).unwrap();
    work.join(format!("{name}-link"))
}

fn guard_home() -> (tempfile::TempDir, droppen_instance::paths::Paths, PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
    let work = home.path().join("work");
    for dir in [paths.instance_dir().join("agent"), paths.config_dir(), work.clone()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    (home, paths, work)
}

fn set_clock(guard: &FsGuard, by: i64) {
    guard.clock.store(by, std::sync::atomic::Ordering::SeqCst);
}

/// r6 R6-1: the clock set back while a question waits for a look costs
/// one more look, not one after another until the clock catches up.
#[test]
fn a_clock_set_back_costs_one_more_look_at_most() {
    let (_home, paths, work) = guard_home();
    let guard = FsGuard::of(&paths);
    let slow = FsGuard {
        pause: Duration::from_millis(600),
        ..guard.clone()
    };
    let link = linked(&work, "fresh");
    // A look under way, begun before the question.
    let first = {
        let (slow, link) = (slow.clone(), link.clone());
        std::thread::spawn(move || slow.open_to_read(&link).is_ok())
    };
    std::thread::sleep(Duration::from_millis(100));
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let (guard, link) = (guard.clone(), link.clone());
        std::thread::spawn(move || tx.send(guard.open_to_read(&link).is_ok()));
    }
    std::thread::sleep(Duration::from_millis(100));
    set_clock(&guard, -10_000_000_000);
    let answered = rx.recv_timeout(Duration::from_secs(3));
    set_clock(&guard, 0);
    assert_eq!(answered, Ok(true), "answered after one more look, not looking until the clock catches up");
    assert!(first.join().unwrap());
}

/// r6 R6-1: a look whose start reads later by the wall clock than it
/// was (the clock set back after it began) does not pass a link made
/// after it for one it saw.
#[test]
fn a_clock_set_back_does_not_pass_a_new_link_for_one_seen() {
    let (_home, paths, work) = guard_home();
    let guard = FsGuard::of(&paths);
    let own = linked(&work, "own");
    set_clock(&guard, 10_000_000_000);
    assert!(guard.open_to_read(&own).is_ok());
    set_clock(&guard, 0);
    let key = paths.instance_dir().join("agent").join("later-key.json");
    std::fs::write(&key, "example-key-hhhhhhhh").unwrap();
    std::fs::hard_link(&key, work.join("later-key.json")).unwrap();
    assert!(guard.open_to_read(&work.join("later-key.json")).is_err());
    assert_eq!(guard.looks(), 2);
}

/// r6 V3: a look counts from when it began: a state file made, and linked
/// to, while it ran, after it listed its directory, is looked for again.
#[test]
fn a_state_file_made_while_a_look_runs_is_looked_for_again() {
    let (_home, paths, work) = guard_home();
    let slow = FsGuard {
        pause: STATE_FILES_SLACK + Duration::from_millis(500),
        ..FsGuard::of(&paths)
    };
    // Unchanged since well before the look: it asks for none after it.
    let own = linked(&work, "own");
    std::thread::sleep(STATE_FILES_SLACK + Duration::from_millis(100));
    let looking = {
        let (slow, own) = (slow.clone(), own.clone());
        std::thread::spawn(move || slow.open_to_read(&own).is_ok())
    };
    std::thread::sleep(Duration::from_millis(200));
    let key = paths.instance_dir().join("agent").join("meanwhile-key.json");
    std::fs::write(&key, "example-key-iiiiiiii").unwrap();
    std::fs::hard_link(&key, work.join("meanwhile-key.json")).unwrap();
    assert!(looking.join().unwrap());
    assert!(FsGuard::of(&paths).open_to_read(&work.join("meanwhile-key.json")).is_err());
}

/// r6 R6-2, r7 R7-1: a directory of theirs that cannot be listed makes
/// every file with more than one name not found refused, the session's
/// own links included, saying why; for a while without looking again,
/// then looked through again: still not listed, refused for another
/// while after one look; listed, the session's own link is its own again.
/// A file with one name is not asked about.
#[test]
fn a_directory_of_theirs_that_cannot_be_listed_refuses_every_link_not_found_for_a_while() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        // Root lists every directory whatever its mode.
        return;
    }
    let (_home, paths, work) = guard_home();
    let locked = paths.instance_dir().join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("secret.json"), "example-secret-jjjjjjjj").unwrap();
    std::fs::hard_link(locked.join("secret.json"), work.join("secret.json")).unwrap();
    // Unchanged since well before the first look: only the look's not
    // listing a directory keeps it from being taken for the session's own.
    let own = linked(&work, "own");
    std::fs::write(work.join("single.txt"), "single").unwrap();
    std::thread::sleep(STATE_FILES_SLACK + Duration::from_millis(100));
    let held = Duration::from_millis(400);
    let guard = FsGuard {
        unlisted_for: held,
        ..FsGuard::of(&paths)
    };
    let mode = |mode: u32| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode)).unwrap();

    mode(0o111);
    let secret = guard.open_to_read(&work.join("secret.json"));
    let own_held = guard.open_to_read(&own);
    let single = guard.open_to_read(&work.join("single.txt"));
    let looks_held = guard.looks();
    std::thread::sleep(held + Duration::from_millis(100));
    let own_again = guard.open_to_read(&own);
    let looks_again = guard.looks();
    mode(0o755);
    let own_still_held = guard.open_to_read(&own);
    let looks_still = guard.looks();
    std::thread::sleep(held + Duration::from_millis(100));
    let own_listed = guard.open_to_read(&own);
    let secret_listed = guard.open_to_read(&work.join("secret.json"));

    let why = secret.expect_err("the link into the directory not listed");
    assert!(
        why.message.contains("could not be listed") && why.message.contains("own data directory"),
        "{}",
        why.message
    );
    assert!(!why.message.contains("locked"), "the directory not named");
    assert!(own_held.is_err(), "fail closed: every link not found");
    assert!(single.is_ok());
    assert_eq!(looks_held, 1, "no look again meanwhile");
    assert!(own_again.is_err(), "still not listed");
    assert_eq!(looks_again, 2, "one look once the while is over");
    assert!(own_still_held.is_err() && looks_still == 2, "listed now, but held for its while");
    assert!(own_listed.is_ok(), "listed: its own link is its own again");
    assert!(secret_listed.expect_err("found").message.contains("own state directory"));
}

/// r8 R8-2: a look that could not list a directory holds from when it
/// ended, so one that took longer than its while still holds after.
#[test]
fn a_look_longer_than_its_while_still_holds_after_it() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        // Root lists every directory whatever its mode.
        return;
    }
    let (_home, paths, work) = guard_home();
    let locked = paths.instance_dir().join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    let own = linked(&work, "own");
    let slow = FsGuard {
        pause: Duration::from_millis(600),
        unlisted_for: Duration::from_millis(300),
        ..FsGuard::of(&paths)
    };
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o111)).unwrap();
    let first = slow.open_to_read(&own);
    let second = slow.open_to_read(&own);
    let looks = slow.looks();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(first.is_err() && second.is_err());
    assert_eq!(looks, 1, "the second held by the first");
}

/// r1 H1: a file is judged where its descriptor says it is, which is
/// where it really is, whatever name opened it.
#[test]
fn an_open_file_says_where_it_really_is() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.txt");
    std::fs::write(&real, "x").unwrap();
    std::os::unix::fs::symlink(&real, dir.path().join("link")).unwrap();
    let file = std::fs::File::open(dir.path().join("link")).unwrap();
    assert_eq!(opened_at(&file), Some(real.canonicalize().unwrap()));
}

/// r1 H1 on macOS itself: the firmlink name of a state file, and
/// `/dev/fd/N` for this server's own descriptor of one, are refused.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_firmlink_or_a_descriptor_of_a_state_file_is_refused_on_macos() {
    use std::os::fd::AsRawFd;
    let home = tempfile::tempdir().unwrap();
    // `/var/folders/…` is `/private/var/folders/…`, on the data volume.
    let home_path = home.path().canonicalize().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(home_path.clone(), "default");
    let work = home_path.join("work");
    let state = paths.instance_dir();
    for dir in [&work, &state] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(state.join("state.db"), "example-state-aaaaaaaa").unwrap();
    let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths));
    let firmlink = Path::new("/System/Volumes/Data").join(state.join("state.db").strip_prefix("/").unwrap());
    assert!(firmlink.exists(), "{} is the same file", firmlink.display());
    let held = std::fs::File::open(state.join("state.db")).unwrap();
    for path in [firmlink.clone(), PathBuf::from(format!("/dev/fd/{}", held.as_raw_fd()))] {
        let refused = client
            .handle("fs/read_text_file", json!({"sessionId": "s", "path": path}))
            .await
            .expect_err("refused");
        assert_eq!(refused.code, INVALID_PARAMS, "{}", path.display());
        assert!(!refused.message.contains("aaaaaaaa"));
    }
    let refused = client
        .handle("fs/write_text_file", json!({"sessionId": "s", "path": firmlink, "content": "x"}))
        .await
        .expect_err("refused");
    assert_eq!(refused.code, INVALID_PARAMS);
    assert_eq!(std::fs::read_to_string(state.join("state.db")).unwrap(), "example-state-aaaaaaaa");
}

#[tokio::test]
async fn read_text_file_rejects_non_regular_files() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let err = client
        .handle("fs/read_text_file", json!({"path": dir.path()}))
        .await
        .expect_err("directory must be rejected");
    assert_eq!(err.code, INVALID_PARAMS);
}

#[tokio::test]
async fn files_are_read_by_line_and_written_whole() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sub/notes.txt");
    let client = client(dir.path());
    client
        .handle(
            "fs/write_text_file",
            json!({"sessionId": "s", "path": file, "content": "one\ntwo\nthree\n"}),
        )
        .await
        .expect("written");
    let all = client.handle("fs/read_text_file", json!({"path": file})).await.expect("read");
    assert_eq!(all["content"], "one\ntwo\nthree\n");
    let part = client
        .handle("fs/read_text_file", json!({"path": file, "line": 2, "limit": 1}))
        .await
        .expect("read");
    assert_eq!(part["content"], "two\n");
    assert_eq!(
        client
            .handle("fs/read_text_file", json!({"path": "relative.txt"}))
            .await
            .unwrap_err()
            .code,
        INVALID_PARAMS
    );
    assert_eq!(client.handle("fs/read_text_file", json!({})).await.unwrap_err().code, INVALID_PARAMS);
}

#[tokio::test]
async fn a_terminal_runs_reports_and_is_released() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let created = client
        .handle(
            "terminal/create",
            json!({"command": "bash", "args": ["-c", "echo out; echo err >&2; exit 3"]}),
        )
        .await
        .expect("created");
    let id = created["terminalId"].clone();
    let exit = client.handle("terminal/wait_for_exit", json!({"terminalId": id})).await.expect("exited");
    assert_eq!(exit["exitCode"], 3);
    let output = client.handle("terminal/output", json!({"terminalId": id})).await.expect("output");
    let text = output["output"].as_str().unwrap();
    assert!(text.contains("out") && text.contains("err"), "{text}");
    assert_eq!(output["exitStatus"]["exitCode"], 3);
    client.handle("terminal/release", json!({"terminalId": id})).await.expect("released");
    assert!(client.handle("terminal/output", json!({"terminalId": id})).await.is_err());
}

#[tokio::test]
async fn a_killed_terminal_takes_its_children_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let created = client
        .handle(
            "terminal/create",
            json!({"command": "bash", "args": ["-c", "sleep 30 & wait"], "cwd": dir.path()}),
        )
        .await
        .expect("created");
    let id = created["terminalId"].clone();
    client.handle("terminal/kill", json!({"terminalId": id})).await.expect("killed");
    let exit = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.handle("terminal/wait_for_exit", json!({"terminalId": id})),
    )
    .await
    .expect("the group died, so its pipes closed")
    .expect("exited");
    assert_eq!(exit["signal"], "SIGKILL");
}

/// A kill can land while the shell is still forking its children, and on
/// macOS one signal to the group then misses the child being forked, which
/// lives on holding the terminal's pipes (#430). Each round kills a shell
/// that starts eight children, at a delay that sweeps its first four
/// milliseconds, and every one must end with its pipes closed.
#[tokio::test]
async fn a_terminal_killed_while_its_shell_forks_takes_every_child() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    for round in 0..68u64 {
        let created = client
            .handle(
                "terminal/create",
                json!({"command": "bash", "args": ["-c", "for _ in 1 2 3 4 5 6 7 8; do sleep 30 & done; wait"], "cwd": dir.path()}),
            )
            .await
            .expect("created");
        let id = created["terminalId"].clone();
        // 0 to 4 ms in steps of 250 µs: across bash starting and forking.
        std::thread::sleep(std::time::Duration::from_micros(round % 17 * 250));
        client.handle("terminal/kill", json!({"terminalId": id})).await.expect("killed");
        let ended = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.handle("terminal/wait_for_exit", json!({"terminalId": id})),
        )
        .await;
        if ended.is_err() {
            // Signal what is left again, so a failed run leaves no child behind.
            client.kill_all();
        }
        assert!(ended.is_ok(), "round {round}: a child outlived the kill, holding the pipes");
        client.handle("terminal/release", json!({"terminalId": id})).await.expect("released");
    }
}

#[tokio::test]
async fn output_keeps_the_newest_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let created = client
        .handle(
            "terminal/create",
            json!({"command": "bash", "args": ["-c", "printf 'abcdefghij'"], "outputByteLimit": 4}),
        )
        .await
        .expect("created");
    let id = created["terminalId"].clone();
    client.handle("terminal/wait_for_exit", json!({"terminalId": id})).await.expect("exited");
    let output = client.handle("terminal/output", json!({"terminalId": id})).await.expect("output");
    assert_eq!((output["output"].as_str(), output["truncated"].as_bool()), (Some("ghij"), Some(true)));
}

/// Each answer as the agent reads it, byte for byte: what is left out is
/// left out, not `null`.
#[tokio::test]
async fn each_answer_in_its_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    let client = client(dir.path());
    let ask = |method: &'static str, params: Value| {
        let client = client.clone();
        async move { client.handle(method, params).await.expect(method).to_string() }
    };
    let written = ask("fs/write_text_file", json!({"sessionId": "s", "path": file, "content": "one\ntwo\n"})).await;
    assert_eq!(written, "{}");
    let read = ask("fs/read_text_file", json!({"sessionId": "s", "path": file, "line": 2})).await;
    assert_eq!(read, r#"{"content":"two\n"}"#);
    let created = ask("terminal/create", json!({"command": "/bin/sh", "args": ["-c", "printf done; exit 3"]})).await;
    assert_eq!(created, r#"{"terminalId":"term-1"}"#);
    let exited = ask("terminal/wait_for_exit", json!({"terminalId": "term-1"})).await;
    assert_eq!(exited, r#"{"exitCode":3}"#);
    let output = ask("terminal/output", json!({"terminalId": "term-1"})).await;
    assert_eq!(output, r#"{"output":"done","truncated":false,"exitStatus":{"exitCode":3}}"#);
    assert_eq!(ask("terminal/kill", json!({"terminalId": "term-1"})).await, "{}");
    assert_eq!(ask("terminal/release", json!({"terminalId": "term-1"})).await, "{}");

    let running = ask("terminal/create", json!({"command": "/bin/sh", "args": ["-c", "sleep 30"]})).await;
    assert_eq!(running, r#"{"terminalId":"term-2"}"#);
    let early = ask("terminal/output", json!({"terminalId": "term-2"})).await;
    assert_eq!(early, r#"{"output":"","truncated":false}"#);
    assert_eq!(ask("terminal/kill", json!({"terminalId": "term-2"})).await, "{}");
    let killed = ask("terminal/wait_for_exit", json!({"terminalId": "term-2"})).await;
    assert_eq!(killed, r#"{"signal":"SIGKILL"}"#);

    let permission = ask("session/request_permission", json!({})).await;
    assert_eq!(permission, r#"{"outcome":{"outcome":"cancelled"}}"#);
    let refused = client.handle("nope", json!({})).await.unwrap_err();
    assert_eq!(
        (refused.code, refused.message.as_str()),
        (METHOD_NOT_FOUND, "nope is not supported by Droppen")
    );
}

/// An exit code the protocol cannot hold is left out, never wrapped; the
/// signal is kept.
#[test]
fn a_negative_exit_code_is_left_out_and_the_signal_kept() {
    let status = |code: Option<i32>, signal: Option<&str>| {
        let exit = Exit {
            code,
            signal: signal.map(str::to_owned),
        };
        serde_json::to_string(&exit.status()).unwrap()
    };
    assert_eq!(status(Some(-1), Some("SIGKILL")), r#"{"signal":"SIGKILL"}"#);
    assert_eq!(status(Some(-1), None), "{}");
    assert_eq!(status(Some(0), None), r#"{"exitCode":0}"#);
    assert_eq!(status(Some(i32::MAX), None), r#"{"exitCode":2147483647}"#);
}

#[tokio::test]
async fn permission_is_declined_and_the_unknown_refused() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let answer = client.handle("session/request_permission", json!({})).await.expect("answered");
    assert_eq!(answer["outcome"]["outcome"], "cancelled");
    assert_eq!(client.handle("nope", json!({})).await.unwrap_err().code, METHOD_NOT_FOUND);
}
