use clap::error::ErrorKind;

use super::*;

/// `pty-shim` followed by `words`, parsed the way the server's command line
/// mounts it: a hidden subcommand under a top level with no help
/// subcommand. The server's own tests pin its real command line (the
/// spawn forms, and the paths and separator this one needs).
fn parse(words: &[String]) -> Result<PtyShimArgs, clap::Error> {
    use clap::Parser;

    #[derive(Debug, clap::Parser)]
    #[command(name = "remote-hand-server", disable_help_subcommand = true)]
    struct Cli {
        #[command(subcommand)]
        command: Option<Command>,
    }

    #[derive(Debug, clap::Subcommand)]
    enum Command {
        #[command(hide = true)]
        PtyShim(PtyShimArgs),
    }

    let argv = ["remote-hand-server", "pty-shim"].into_iter().chain(words.iter().map(String::as_str));
    match Cli::try_parse_from(argv)?.command {
        Some(Command::PtyShim(parsed)) => Ok(parsed),
        None => panic!("{words:?} parsed as no command"),
    }
}

#[test]
fn the_socket_is_only_unlinked_when_the_path_still_names_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("terminal.sock");
    std::fs::write(&path, b"stand-in for a socket").expect("write");
    let identity = path_identity(&path).expect("identity");

    // A successor replaced the file: the shim must leave it alone. The
    // pause spans Linux's coarse file-time granularity (1-4 ms), the way
    // the 15 s linger does in production; without it ext4 can recreate the
    // file with the recycled inode *and* the same ctime tick.
    std::fs::remove_file(&path).expect("remove");
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&path, b"a successor's socket").expect("write");
    unlink_if_ours(&path, Some(identity));
    assert!(path.exists(), "a replaced socket belongs to whoever bound it");

    // The file this shim bound is removed.
    let identity = path_identity(&path).expect("identity");
    unlink_if_ours(&path, Some(identity));
    assert!(!path.exists());

    // And a shim that never bound anything removes nothing.
    std::fs::write(&path, b"someone else's").expect("write");
    unlink_if_ours(&path, None);
    assert!(path.exists());
}

/// Only the exact fallback folder name is taken with the last socket. A
/// scratch directory that merely starts with the prefix belongs to
/// somebody else, and removing it from here would be the shim reaching
/// outside its own business.
#[test]
fn only_the_exact_fallback_folder_name_is_taken_with_the_socket() {
    for (path, ours) in [
        ("/tmp/droppen-501-0123456789ab", true),
        ("/tmp/remote-hand-501-0123456789ab", true),
        ("/tmp/droppen-e2e.abc", false),
        ("/tmp/droppen-e2e-501-0123456789ab", false),
        ("/tmp/droppen-501-0123456789AB", false),
        ("/tmp/droppen-501-0123456789a", false),
        ("/tmp/droppen-501-0123456789abc", false),
        ("/tmp/droppen--0123456789ab", false),
        ("/tmp/other-501-0123456789ab", false),
        ("/var/tmp/droppen-501-0123456789ab", false),
        ("/tmp/droppen-501-0123456789ab/extra", false),
    ] {
        assert_eq!(is_fallback_socket_dir(Path::new(path)), ours, "{path}");
    }
}

/// A repaint of a large enough window does not fit in one frame, and a frame
/// that does not fit is refused by the reader rather than the writer — so
/// the attach fails, and fails again on every retry, for as long as the
/// window is that size. The split is what makes it arrive at all; the
/// character boundaries are what make it arrive intact.
#[tokio::test]
async fn a_repaint_too_large_for_one_frame_is_split_and_reassembles_byte_for_byte() {
    // Multi-byte characters all the way through, and of three different
    // widths, so a cut at any fixed offset lands inside one of them.
    let cell = "░ 漢 é ";
    let snapshot = cell.repeat(proto::MAX_PAYLOAD / cell.len() + 1024).into_bytes();
    assert!(snapshot.len() > proto::MAX_PAYLOAD, "the case is a repaint that does not fit");

    let frames = snapshot_frames(&snapshot, MAX_SNAPSHOT_FRAME);
    assert!(frames.len() > 1, "one frame is what the protocol cannot carry");
    let mut wire = Vec::new();
    for frame in &frames {
        wire.extend_from_slice(&frame.encode());
    }

    // Read it back the way the server does: whole frames off the wire, each
    // payload decoded on its own and appended. A frame over the limit fails
    // here, and a cut through a character shows up as a replacement one.
    let mut wire = wire.as_slice();
    let mut repainted = Vec::new();
    while let Some(frame) = proto::read_frame(&mut wire).await.expect("every frame is within the protocol's limit") {
        assert_eq!(frame.kind, proto::SNAPSHOT);
        repainted.extend_from_slice(String::from_utf8_lossy(&frame.payload).as_bytes());
    }
    assert_eq!(repainted, snapshot, "the repaint the client applies is the repaint the shim took");

    // The everyday repaint is unchanged: one frame, the same bytes in it.
    let small = b"\x1b[?1049l\x1b[H\x1b[Jhello".to_vec();
    let frames = snapshot_frames(&small, MAX_SNAPSHOT_FRAME);
    assert_eq!(frames, vec![Frame::raw(proto::SNAPSHOT, small)]);
    // And an empty one is still a frame, because the server is waiting for
    // one before it will show the terminal at all.
    assert_eq!(snapshot_frames(&[], MAX_SNAPSHOT_FRAME).len(), 1);
}

/// A loop that went down with nothing noticing — while the shim awaits an
/// idle shell that will never exit — would leave a socket nobody accepts
/// on. A loop that ends must be seen to end and be put back.
#[tokio::test]
async fn an_accept_loop_that_goes_down_is_restarted_rather_than_abandoned() {
    let (exited_tx, exited_rx) = tokio::sync::oneshot::channel::<i32>();
    let (restarted_tx, mut restarted_rx) = mpsc::unbounded_channel::<()>();
    let restarts = Arc::new(AtomicUsize::new(0));
    let counter = restarts.clone();

    // The first loop panics, which is the one way the real one can stop;
    // every loop after it stays up, the way a healthy one does.
    let mut accepting = tokio::spawn(async { panic!("deliberate: an accept loop going down") });
    let respawn = move || {
        counter.fetch_add(1, Ordering::SeqCst);
        let _ = restarted_tx.send(());
        tokio::spawn(std::future::pending::<()>())
    };
    // The shell exits only once the restart has happened, so this is the
    // order the bug had: a loop that dies long before the shell does.
    tokio::spawn(async move {
        restarted_rx.recv().await;
        let _ = exited_tx.send(7);
    });

    let post_mortem = PostMortem::new("t-restart");
    let mut reader = parked_reader();
    let ending = keep_serving(
        exited_rx,
        &mut accepting,
        respawn,
        &mut reader,
        no_reader_restart(),
        &post_mortem.faults,
        "t-restart",
    )
    .await;
    assert!(matches!(ending, Ending::Shell(7)), "the shell's own exit still ends the shim");
    assert_eq!(restarts.load(Ordering::SeqCst), 1, "the dead loop was noticed exactly once");
    assert!(!accepting.is_finished(), "the shim is left holding a loop that is accepting");
    assert!(
        post_mortem.read().contains("the accept loop ended"),
        "the one durable trace a shim with no stdio can leave: {:?}",
        post_mortem.read()
    );
}

/// And a loop that will not stay up is not a spin and not a shim that sits
/// on an unserved socket: it is a tombstone and a shutdown, which is what
/// makes the next boot sweep the terminal instead of adopting it.
#[tokio::test]
async fn an_accept_loop_that_will_not_stay_up_ends_the_shim() {
    // Held, not dropped: a dropped sender is a shell whose status was lost,
    // and this test is about the shell still running.
    let (_exited_tx, exited_rx) = tokio::sync::oneshot::channel::<i32>();
    let restarts = Arc::new(AtomicUsize::new(0));
    let counter = restarts.clone();

    let mut accepting = tokio::spawn(async {});
    let respawn = move || {
        counter.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(async {})
    };

    let post_mortem = PostMortem::new("t-spin");
    let mut reader = parked_reader();
    let ending = keep_serving(
        exited_rx,
        &mut accepting,
        respawn,
        &mut reader,
        no_reader_restart(),
        &post_mortem.faults,
        "t-spin",
    )
    .await;
    assert!(matches!(ending, Ending::Deaf), "a shim that cannot accept does not stay up");
    assert_eq!(restarts.load(Ordering::SeqCst), ACCEPT_RESTARTS as usize, "the restarts are bounded");
}

/// A terminal's fault file and the directory it lives in, kept together so
/// the directory outlives the notes written into it.
struct PostMortem {
    _dir: tempfile::TempDir,
    path: PathBuf,
    faults: Faults,
}

impl PostMortem {
    fn new(id: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let exit_file = dir.path().join(format!("{id}.exit"));
        let faults = Faults::beside(&exit_file);
        Self {
            path: dir.path().join(format!("{id}.fault")),
            _dir: dir,
            faults,
        }
    }

    /// Everything noted so far, or an empty string if nothing was.
    fn read(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap_or_default()
    }
}

/// A reader that stays put: it blocks until the wake pipe is written to or
/// its writing end is dropped, which is what [`read_pty`]'s `poll` does.
fn parked_reader() -> Reader {
    start_reader(|wake| {
        let mut byte = [0u8; 1];
        // SAFETY: `wake` is owned and open for the call, and one byte is
        // read into a buffer that holds one.
        let _ = unsafe { libc::read(wake.as_raw_fd(), byte.as_mut_ptr().cast(), 1) };
        ReaderEnd::Closed
    })
    .expect("start a reader")
}

/// The reader half of [`keep_serving`] for the tests that are not about it:
/// a restart here would be a supervisor inventing a failure.
fn no_reader_restart() -> impl FnMut() -> Result<Reader, String> {
    || panic!("the reader was healthy; nothing should have restarted it")
}

/// A reader thread that dies must not be left dead: around a shell that is
/// perfectly alive, the recorder would never grow again, the browser would
/// keep the snapshot from its last adoption, and every keystroke would go
/// into a terminal nothing is reading.
#[tokio::test]
async fn a_reader_thread_that_dies_while_the_shell_lives_is_restarted() {
    let (exited_tx, exited_rx) = tokio::sync::oneshot::channel::<i32>();
    let (restarted_tx, mut restarted_rx) = mpsc::unbounded_channel::<()>();
    let restarts = Arc::new(AtomicUsize::new(0));
    let counter = restarts.clone();

    // A panic is how the real one vanished, and the report has to come out
    // of the unwind itself: the thread never reaches a line of its own
    // after this.
    let mut reader = start_reader(|_| panic!("deliberate: a reader that does not come back")).expect("start a reader");
    let respawn = move || -> Result<Reader, String> {
        counter.fetch_add(1, Ordering::SeqCst);
        let _ = restarted_tx.send(());
        Ok(parked_reader())
    };
    // The shell exits only after the restart, so this is the order the bug
    // had: a reader that dies long before the shell does.
    tokio::spawn(async move {
        restarted_rx.recv().await;
        let _ = exited_tx.send(7);
    });

    let post_mortem = PostMortem::new("t-reader");
    let mut accepting = tokio::spawn(std::future::pending::<()>());
    let ending = keep_serving(
        exited_rx,
        &mut accepting,
        || tokio::spawn(std::future::pending::<()>()),
        &mut reader,
        respawn,
        &post_mortem.faults,
        "t-reader",
    )
    .await;

    assert!(matches!(ending, Ending::Shell(7)), "the shell's own exit still ends the shim");
    assert_eq!(restarts.load(Ordering::SeqCst), 1, "the dead reader was noticed exactly once");
    let noted = post_mortem.read();
    assert!(
        noted.contains("the pty reader ended"),
        "and written down where a post-mortem can find it: {noted:?}"
    );
}

/// The end of the pty is not a fault. Restarting there would spend the
/// budget on EOFs a fresh reader would meet just as fast, and turn an
/// ordinary `exit` into a shim that reports `-1` and a terminal the next
/// boot sweeps.
#[tokio::test]
async fn a_reader_that_reaches_the_end_of_the_pty_is_not_restarted() {
    let (exited_tx, exited_rx) = tokio::sync::oneshot::channel::<i32>();
    let mut reader = start_reader(|_| ReaderEnd::Closed).expect("start a reader");
    // The shell's status follows the EOF here, the usual order of a real
    // exit. It can also come first; that is `announce_exit`'s to handle.
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = exited_tx.send(3);
    });

    let post_mortem = PostMortem::new("t-eof");
    let mut accepting = tokio::spawn(std::future::pending::<()>());
    let ending = keep_serving(
        exited_rx,
        &mut accepting,
        || tokio::spawn(std::future::pending::<()>()),
        &mut reader,
        no_reader_restart(),
        &post_mortem.faults,
        "t-eof",
    )
    .await;

    assert!(matches!(ending, Ending::Shell(3)), "the shell's status is what ends the shim");
    assert_eq!(post_mortem.read(), "", "an ordinary end is not a fault and leaves no note");
}

/// And a reader that will not stay up is not a spin and not a terminal
/// frozen behind a socket that still answers: it is a tombstone and a
/// shutdown, so the next boot sweeps the terminal instead of adopting it.
#[tokio::test]
async fn a_reader_that_will_not_stay_up_ends_the_shim() {
    // Held, not dropped: a dropped sender is a shell whose status was lost,
    // and this test is about the shell still running.
    let (_exited_tx, exited_rx) = tokio::sync::oneshot::channel::<i32>();
    let restarts = Arc::new(AtomicUsize::new(0));
    let counter = restarts.clone();

    let mut reader = start_reader(|_| ReaderEnd::Fault).expect("start a reader");
    let respawn = move || -> Result<Reader, String> {
        counter.fetch_add(1, Ordering::SeqCst);
        start_reader(|_| ReaderEnd::Fault)
    };

    let post_mortem = PostMortem::new("t-blind");
    let mut accepting = tokio::spawn(std::future::pending::<()>());
    let ending = keep_serving(
        exited_rx,
        &mut accepting,
        || tokio::spawn(std::future::pending::<()>()),
        &mut reader,
        respawn,
        &post_mortem.faults,
        "t-blind",
    )
    .await;

    assert!(matches!(ending, Ending::Blind), "a shim that cannot read its pty does not stay up");
    assert_eq!(restarts.load(Ordering::SeqCst), ACCEPT_RESTARTS as usize, "the restarts are bounded");
    let noted = post_mortem.read();
    assert!(noted.contains("the pty reader will not stay up"), "the shutdown says why: {noted:?}");
}

/// A shim with a pty and no shell under it: enough for the parts of
/// [`Shim::mix`] that only need a recorder and one client.
fn test_shim(dir: &Path) -> Arc<Shim> {
    let PtyPair { master, slave } = native_pty_system()
        .openpty(PtySize {
            rows: DEFAULT_ROWS,
            cols: DEFAULT_COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");
    drop(slave);
    let (input, _) = std::sync::mpsc::channel::<Vec<u8>>();
    let (total, _) = watch::channel(0u64);
    Arc::new(Shim {
        recorder: Arc::new(Mutex::new(Recorder::new(DEFAULT_ROWS, DEFAULT_COLS))),
        master: Arc::new(Mutex::new(master)),
        input,
        shell_pid: 0,
        total,
        clients: Arc::new(Mutex::new(Vec::new())),
        live: Arc::new(AtomicUsize::new(0)),
        attached: Arc::new(AtomicBool::new(false)),
        exit_code: Arc::new(AtomicI64::new(NOT_EXITED)),
        faults: Faults::beside(&dir.join("t-hello.exit")),
    })
}

/// A panic that killed the reader would poison the recorder's lock; from
/// then on the `HELLO` arm would take that lock one line before it sends
/// its reply, so every client that dialled would have its task killed
/// before a byte went out and none would get past the handshake. A
/// poisoned lock must cost nothing but the panic that poisoned it.
#[tokio::test]
async fn a_poisoned_recorder_still_lets_a_client_finish_the_handshake() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shim = test_shim(dir.path());
    assert_eq!(shim.recorder().append(b"before the panic"), Parsed::Screen);

    // Poisoned the way a panicking reader does it: a panic with the lock
    // held, through the same `expect` that thread uses.
    let poisoning = shim.clone();
    let _ = std::thread::spawn(move || {
        let _held = poisoning.recorder.lock().expect("the lock is clean until this panics");
        panic!("deliberate: a panic with the recorder locked");
    })
    .join();
    assert!(shim.recorder.is_poisoned(), "the case is a poisoned lock");

    let (commands, command_rx) = mpsc::unbounded_channel::<Command>();
    let (frames, mut frame_rx) = mpsc::unbounded_channel::<Option<Frame>>();
    tokio::spawn(shim.clone().mix(command_rx, frames));
    commands
        .send(Command::Frame(Frame::json(proto::HELLO, &Hello { cursor: 0 })))
        .expect("the mixer is listening");

    let reply = frame_rx
        .recv()
        .await
        .expect("the mixer answers at all")
        .expect("a frame, not a half-close");
    assert_eq!(reply.kind, proto::HELLO, "the handshake completes");
    let hello2 = reply.parse::<Hello2>().expect("a hello the server can read");
    assert_eq!(hello2.total, 16, "and it carries the offsets the recorder really holds");

    // And the backlog follows it, which is what the browser sat without.
    let output = frame_rx.recv().await.expect("output follows the hello").expect("a frame");
    assert_eq!(output.kind, proto::OUTPUT);
    assert_eq!(output.payload, b"before the panic");
}

/// A client of `shim` that has said hello, and the frames it is sent.
async fn attached_client(shim: &Arc<Shim>) -> mpsc::UnboundedReceiver<Option<Frame>> {
    let (commands, command_rx) = mpsc::unbounded_channel::<Command>();
    let (frames, mut frame_rx) = mpsc::unbounded_channel::<Option<Frame>>();
    // Registered the way `serve_client` registers it, so a broadcast reaches it.
    shim.clients.lock().expect("clients").push(commands.clone());
    tokio::spawn(shim.clone().mix(command_rx, frames));
    commands
        .send(Command::Frame(Frame::json(proto::HELLO, &Hello { cursor: 0 })))
        .expect("the mixer is listening");
    let hello = frame_rx.recv().await.expect("the mixer answers").expect("a frame");
    assert_eq!(hello.kind, proto::HELLO);
    frame_rx
}

/// Everything a client is sent until the shim half-closes it.
async fn until_half_closed(frame_rx: &mut mpsc::UnboundedReceiver<Option<Frame>>) -> Vec<Frame> {
    let mut frames = Vec::new();
    while let Some(Some(frame)) = frame_rx.recv().await {
        frames.push(frame);
    }
    frames
}

/// `claude setup-token` prints the token and exits at once, and the shell's
/// status can reach the shim before the reader has read the token off the
/// master. Announced then, the exit frame goes out first, the mixer stops
/// there, and the wizard is told the CLI exited without printing a token.
/// The exit must wait for the reader.
#[tokio::test]
async fn the_exit_is_announced_only_after_the_shells_last_output() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shim = test_shim(dir.path());
    let mut frame_rx = attached_client(&shim).await;

    // A reader that is behind the shell: it records the last write only
    // when told to, the way a reader thread not yet scheduled would.
    let (release, released) = std::sync::mpsc::channel::<()>();
    let recording = shim.clone();
    let mut reader = start_reader(move |_| {
        let _ = released.recv();
        let total = {
            let mut recorder = recording.recorder();
            let _ = recorder.append(b"sk-ant-oat01-last-write");
            recorder.ring().total()
        };
        let _ = recording.total.send(total);
        ReaderEnd::Closed
    })
    .expect("start a reader");

    // The status is in and the reader is not. A grace far longer than this
    // test takes, so it is the reader that ends the wait and not the clock.
    let announcing = tokio::spawn({
        let shim = shim.clone();
        async move {
            shim.announce_exit(&mut reader, 0, Duration::from_secs(30)).await;
            reader
        }
    });
    let early = tokio::time::timeout(Duration::from_millis(100), frame_rx.recv()).await;
    assert!(early.is_err(), "nothing may reach the client while the reader is behind: {early:?}");

    release.send(()).expect("the reader is waiting");
    let reader = announcing.await.expect("the announcement completes");
    tokio::task::spawn_blocking(move || reader.stop()).await.expect("the reader stops");

    let frames = until_half_closed(&mut frame_rx).await;
    let kinds: Vec<u8> = frames.iter().map(|frame| frame.kind).collect();
    assert_eq!(kinds, vec![proto::OUTPUT, proto::EXIT], "the last output, then the exit: {frames:?}");
    assert_eq!(frames[0].payload, b"sk-ant-oat01-last-write");
    assert_eq!(frames[1].parse::<Exit>().expect("an exit frame").code, 0);
    assert_eq!(shim.exit_code.load(Ordering::SeqCst), 0, "and a late client is told the same");
}

/// A shell that exits as it starts, and a server that dials in the same
/// instant: the exit is announced to the new client before its hello has
/// been read. The client is owed its hello first (the server's handshake
/// reads nothing else), then the backlog, then the exit. With the exit sent
/// in the hello's place the handshake failed, the shim saw a client come
/// and go and unlinked its socket, and the terminal was never created.
#[tokio::test]
async fn an_exit_announced_before_the_clients_hello_does_not_take_its_place() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shim = test_shim(dir.path());
    assert_eq!(shim.recorder().append(b"scanned\r\n"), Parsed::Screen);

    let (commands, command_rx) = mpsc::unbounded_channel::<Command>();
    let (frames, mut frame_rx) = mpsc::unbounded_channel::<Option<Frame>>();
    // Registered the way `serve_client` registers it, before its hello has
    // been read, so the announcement reaches it first.
    shim.clients.lock().expect("clients").push(commands.clone());
    let mut reader = parked_reader();
    shim.announce_exit(&mut reader, 7, Duration::from_millis(20)).await;
    tokio::task::spawn_blocking(move || reader.stop()).await.expect("the reader stops");

    tokio::spawn(shim.clone().mix(command_rx, frames));
    commands
        .send(Command::Frame(Frame::json(proto::HELLO, &Hello { cursor: 0 })))
        .expect("the mixer is listening");

    let frames = until_half_closed(&mut frame_rx).await;
    let kinds: Vec<u8> = frames.iter().map(|frame| frame.kind).collect();
    assert_eq!(kinds, vec![proto::HELLO, proto::OUTPUT, proto::EXIT], "the hello comes first: {frames:?}");
    assert_eq!(frames[1].payload, b"scanned\r\n");
    assert_eq!(frames[2].parse::<Exit>().expect("an exit frame").code, 7);
}

/// And the wait is bounded: a reader that never reaches EOF, because a
/// backgrounded grandchild still holds the tty, does not keep the exit from
/// being announced.
#[tokio::test]
async fn the_exit_is_announced_after_the_grace_when_the_pty_never_ends() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shim = test_shim(dir.path());
    let mut frame_rx = attached_client(&shim).await;
    let mut reader = parked_reader();

    shim.announce_exit(&mut reader, 3, Duration::from_millis(20)).await;
    let frames = until_half_closed(&mut frame_rx).await;
    tokio::task::spawn_blocking(move || reader.stop()).await.expect("the reader stops");

    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(frames[0].kind, proto::EXIT);
    assert_eq!(frames[0].parse::<Exit>().expect("an exit frame").code, 3);
}
/// The shim command lines, pinned so the hand parser and clap answer alike.
/// A value-taking flag consumes the next token (even `--`), repeats take the
/// last, a bad number is ignored, and the separator is mandatory.
#[test]
fn the_pty_shim_argument_table() {
    let words = |line: &[&str]| -> Vec<String> { line.iter().map(|word| (*word).to_string()).collect() };
    let accepted: Vec<Vec<String>> = [
        &["--socket", "/s", "--exit-file", "/e", "--", "/bin/sh"][..],
        &["--exit-file", "/e", "--socket", "/s", "--", "/bin/sh", "-l"],
        &["--socket", "/s", "--socket", "/s2", "--exit-file", "/e", "--", "/bin/sh"],
        &["--socket", "--", "--exit-file", "/e", "--", "/bin/sh"],
        &["--socket", "/s", "--exit-file", "/e", "--cols", "80", "--rows", "24", "--", "/bin/sh"],
        &["--socket", "/s", "--exit-file", "/e", "--cols", "80", "--", "/bin/sh"],
        &["--socket", "/s", "--exit-file", "/e", "--cols", "x", "--rows", "y", "--", "/bin/sh"],
        &[
            "--socket",
            "/s",
            "--exit-file",
            "/e",
            "--cols",
            "5",
            "--cols",
            "x",
            "--rows",
            "2",
            "--",
            "/bin/sh",
        ],
        &["--socket", "/s", "--exit-file", "/e", "--", "/bin/sh", "--socket", "-c", "echo"],
        &["--socket=/s", "--exit-file", "/e", "--", "/bin/sh"],
    ]
    .into_iter()
    .map(words)
    .collect();
    for argv in &accepted {
        assert!(parse(argv).is_ok(), "{argv:?} must parse: {:?}", parse(argv).err());
    }
    let parsed = parse(&words(&["--socket", "/s", "--socket", "/s2", "--exit-file", "/e", "--", "/bin/sh"])).expect("parsed");
    assert_eq!(parsed.socket, PathBuf::from("/s2"), "the last --socket wins");
    let parsed = parse(&words(&["--socket", "--", "--exit-file", "/e", "--", "/bin/sh"])).expect("parsed");
    assert_eq!(parsed.socket, PathBuf::from("--"), "a `--` value");
    assert_eq!(parsed.size(), None);
    let sized = parse(&words(&[
        "--socket",
        "/s",
        "--exit-file",
        "/e",
        "--cols",
        "80",
        "--rows",
        "24",
        "--",
        "/bin/sh",
    ]))
    .expect("parsed");
    assert_eq!(sized.size(), Some((80, 24)));
    let half = parse(&words(&["--socket", "/s", "--exit-file", "/e", "--cols", "80", "--", "/bin/sh"])).expect("parsed");
    assert_eq!(half.size(), None, "half a size is not a size");

    for (argv, expected) in [
        (&[][..], ErrorKind::MissingRequiredArgument),
        (&["--socket", "/s", "--exit-file", "/e"], ErrorKind::MissingRequiredArgument),
        (&["--socket", "/s", "--exit-file", "/e", "--"], ErrorKind::MissingRequiredArgument),
        // The command is only ever after the `--`.
        (&["--socket", "/s", "--exit-file", "/e", "/bin/sh"], ErrorKind::UnknownArgument),
        (&["--exit-file", "/e", "--", "/bin/sh"], ErrorKind::MissingRequiredArgument),
        (&["--socket", "/s", "--", "/bin/sh"], ErrorKind::MissingRequiredArgument),
    ] {
        assert_eq!(parse(&words(argv)).unwrap_err().kind(), expected, "{argv:?}");
    }
    assert_eq!(parse(&words(&["--help"])).unwrap_err().kind(), ErrorKind::DisplayHelp);
}
