use super::*;

/// A shim running in this process over a fake claude, and its files.
struct Harness {
    _dir: tempfile::TempDir,
    sidecars: Sidecars,
    shim: tokio::task::JoinHandle<Result<(), String>>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.shim.abort();
    }
}

impl Harness {
    /// Start a shim over `/bin/sh -c script`, with a ring of `buffer_bytes`.
    async fn start(script: &str, buffer_bytes: usize) -> Harness {
        let dir = tempfile::tempdir().expect("tempdir");
        let sidecars = Sidecars::new(dir.path(), "0123456789abcdef");
        sidecars.prepare().expect("prepare");
        let args = Args {
            socket: sidecars.socket().to_path_buf(),
            stderr_file: sidecars.stderr(),
            exit_file: sidecars.exit(),
            buffer_bytes,
            command: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
        };
        let shim = tokio::spawn(args.run());
        Harness { _dir: dir, sidecars, shim }
    }

    /// Connect, retrying while the shim gets its socket up.
    async fn link(&self) -> Link {
        connect(self.sidecars.socket(), Duration::from_secs(5)).await.expect("the shim answers")
    }

    /// Wait for the tombstone, which is written before the stream closes.
    async fn wait_for_tombstone(&self) -> Exit {
        for _ in 0..200 {
            if let Some(exit) = self.sidecars.read_tombstone() {
                return exit;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no tombstone after 5 seconds");
    }
}

/// A `session-shims` path long enough to force the `/tmp` fallback, with
/// both spellings of the folder swept before and after the test — whether
/// it passes, fails or panics on an early assertion.
struct FallbackCase {
    dir: PathBuf,
    sockets: [PathBuf; 2],
}

impl FallbackCase {
    fn new(tag: &str) -> FallbackCase {
        let dir = PathBuf::from(format!("/tmp/{}/{tag}", "d".repeat(90)));
        let sockets = Sidecars::new(&dir, "9f8e7d6c5b4a39281706").socket_candidates();
        for socket in &sockets {
            if let Some(folder) = socket.parent() {
                let _ = std::fs::remove_dir_all(folder);
                let _ = std::fs::remove_file(folder);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        FallbackCase { dir, sockets }
    }
}

impl Drop for FallbackCase {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        for socket in &self.sockets {
            if let Some(folder) = socket.parent() {
                let _ = std::fs::remove_dir_all(folder);
            }
        }
    }
}

/// The next line, or a panic rather than a test that hangs forever.
async fn next(link: &mut Link) -> Output {
    tokio::time::timeout(Duration::from_secs(5), link.recv())
        .await
        .expect("a line within five seconds")
        .expect("the link is still open")
}

// ------------------------------------------------------------ the parser

fn parse(words: &[String]) -> Result<SessionShimArgs, clap::Error> {
    parse_command_line(words)
}

#[test]
fn the_command_line_needs_three_paths_and_a_separator() {
    let args = parse(&[
        "--socket".into(),
        "/tmp/a.sock".into(),
        "--stderr-file".into(),
        "/tmp/a.stderr".into(),
        "--exit-file".into(),
        "/tmp/a.exit".into(),
        "--".into(),
        "claude".into(),
        "--verbose".into(),
    ])
    .expect("a complete command line");
    assert_eq!(args.socket, PathBuf::from("/tmp/a.sock"));
    assert_eq!(args.stderr_file, PathBuf::from("/tmp/a.stderr"));
    assert_eq!(args.exit_file, PathBuf::from("/tmp/a.exit"));
    assert_eq!(args.command, vec!["claude".to_string(), "--verbose".to_string()]);
    assert_eq!(args.buffer_bytes(), DEFAULT_BUFFER_BYTES, "the ring has a default");

    let missing = parse(&["--socket".into(), "/tmp/a.sock".into(), "--".into(), "claude".into()]);
    assert_eq!(
        missing.unwrap_err().kind(),
        clap::error::ErrorKind::MissingRequiredArgument,
        "every path is required"
    );

    let no_command = parse(&[
        "--socket".into(),
        "/tmp/a.sock".into(),
        "--stderr-file".into(),
        "/tmp/a.stderr".into(),
        "--exit-file".into(),
        "/tmp/a.exit".into(),
    ]);
    assert_eq!(
        no_command.unwrap_err().kind(),
        clap::error::ErrorKind::MissingRequiredArgument,
        "a shim with nothing to run is not a shim"
    );
}

// -------------------------------------------------------------- the ring

#[test]
fn an_overflowing_ring_drops_whole_lines_and_never_half_of_one() {
    let mut ring = Ring::new(16);
    ring.push(b"aaaa\nbbbb\ncccc\n");
    assert_eq!(ring.base, 0, "it still fits");

    // 20 bytes in a 16-byte ring: four over, and the trim runs on from there
    // to the end of the line it lands in rather than stopping at four.
    ring.push(b"dddd\n");
    assert_eq!(ring.base, 5, "the whole of the first line went");
    assert_eq!(ring.data.iter().copied().collect::<Vec<u8>>(), b"bbbb\ncccc\ndddd\n".to_vec());
    assert_eq!(ring.total, 20);

    // Every byte still in the ring is reachable, and the first one is the
    // start of a line.
    let Step::Bytes(bytes) = ring.step(ring.base, 1024) else {
        panic!("there are bytes to send")
    };
    assert_eq!(bytes, b"bbbb\ncccc\ndddd\n".to_vec());
}

#[test]
fn a_single_line_larger_than_the_whole_ring_is_discarded_outright() {
    let mut ring = Ring::new(8);
    ring.push(b"0123456789abcdef");
    assert!(ring.data.is_empty(), "a headless fragment is worth nothing to anybody");
    assert_eq!(ring.base, 16);
    assert_eq!(ring.total, 16);
}

#[test]
fn a_cursor_that_fell_out_of_the_ring_is_told_so_before_it_is_told_anything_else() {
    let mut ring = Ring::new(8);
    ring.push(b"aaaa\nbbbb\n");
    assert_eq!(ring.step(0, 1024), Step::Gap { from: 0, to: 5 });
    assert_eq!(ring.step(5, 1024), Step::Bytes(b"bbbb\n".to_vec()));
    assert_eq!(ring.step(10, 1024), Step::Idle, "caught up, and claude is still there");
    ring.done = true;
    assert_eq!(ring.step(10, 1024), Step::Done);
}

#[test]
fn the_ring_reads_across_the_seam_of_its_two_halves() {
    // Force a wrap: fill, drain, refill, so `as_slices` really is two.
    let mut ring = Ring::new(12);
    ring.push(b"aaaa\nbbbb\n");
    ring.push(b"cc\n");
    assert!(ring.base > 0, "something was trimmed");
    let Step::Bytes(bytes) = ring.step(ring.base, 1024) else {
        panic!("there are bytes to send")
    };
    assert_eq!(bytes.len(), (ring.total - ring.base) as usize);
    assert!(bytes.ends_with(b"cc\n"));
    // And a partial read of the same span agrees with it.
    let Step::Bytes(head) = ring.step(ring.base, 3) else {
        panic!("there are bytes to send")
    };
    assert_eq!(head, bytes[..3].to_vec());
}

// --------------------------------------------------------- the whole shim

#[tokio::test]
async fn a_client_says_hello_and_then_talks_to_claude_both_ways() {
    // `cat` is claude enough: everything in comes back out.
    let harness = Harness::start("exec /bin/cat", DEFAULT_BUFFER_BYTES).await;
    let mut link = harness.link().await;
    assert!(link.claude_pid() > 1, "the hello carries a real pid");
    assert_eq!(link.total(), 0, "nothing has been said yet");

    link.send_line("{\"type\":\"user\",\"n\":1}").await.expect("send");
    assert_eq!(next(&mut link).await, Output::Line("{\"type\":\"user\",\"n\":1}".into()));
    link.send_line("{\"type\":\"user\",\"n\":2}").await.expect("send");
    assert_eq!(next(&mut link).await, Output::Line("{\"type\":\"user\",\"n\":2}".into()));
}

#[tokio::test]
async fn a_disconnect_leaves_claude_alone_and_a_reattach_replays_everything() {
    let harness = Harness::start("exec /bin/cat", DEFAULT_BUFFER_BYTES).await;
    let mut link = harness.link().await;
    let claude = link.claude_pid();
    link.send_line("one").await.expect("send");
    assert_eq!(next(&mut link).await, Output::Line("one".into()));

    // The server dies mid-session. This is the whole feature.
    drop(link);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(procs::alive(claude), "closing the socket must not close claude's stdin");

    let mut link = harness.link().await;
    assert_eq!(link.claude_pid(), claude, "the same claude, not a new one");
    assert_eq!(link.total(), 4, "the shim kept what claude said while nobody listened");
    assert_eq!(next(&mut link).await, Output::Line("one".into()), "replayed from zero");

    // And it is still a working session, not just a readable one.
    link.send_line("two").await.expect("send");
    assert_eq!(next(&mut link).await, Output::Line("two".into()));
}

#[tokio::test]
async fn a_replaced_client_stops_writing_to_a_stdin_that_is_no_longer_its() {
    let harness = Harness::start("exec /bin/cat", DEFAULT_BUFFER_BYTES).await;
    let mut old = harness.link().await;
    old.send_line("from the old server").await.expect("send");
    assert_eq!(next(&mut old).await, Output::Line("from the old server".into()));

    // A new server attaches without the old one having noticed it is gone —
    // a partitioned or wedged predecessor, which is the everyday shape of an
    // upgrade that did not shut down cleanly.
    let mut new = harness.link().await;
    assert_eq!(next(&mut new).await, Output::Line("from the old server".into()), "replayed from zero");

    // The handshake above has already taken the generation, so what the old
    // one says next is deterministically too late.
    old.send_line("a ghost").await.expect("its socket is still open");
    new.send_line("from the new server").await.expect("send");
    assert_eq!(
        next(&mut new).await,
        Output::Line("from the new server".into()),
        "two writers into one stream-json stdin would interleave mid-line"
    );
}

#[tokio::test]
async fn output_lost_while_nobody_was_attached_arrives_as_a_gap_line() {
    // Forty lines into a ring that holds thirty-two bytes: everything but
    // the tail of it is gone before anybody connects. `line-1\n` through
    // `line-9\n` are seven bytes each and the rest are eight.
    const WRITTEN: u64 = 9 * 7 + 31 * 8;
    let harness = Harness::start("for i in $(seq 1 40); do echo \"line-$i\"; done; exec /bin/cat", 32).await;

    // Wait for all of it to have been recorded rather than for a moment to
    // pass: how long a shell takes to run a loop is not this test's subject,
    // and a machine under load takes as long as it takes.
    let mut link = None;
    for _ in 0..200 {
        let candidate = harness.link().await;
        if candidate.total() >= WRITTEN {
            link = Some(candidate);
            break;
        }
        drop(candidate);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let mut link = link.expect("claude wrote its forty lines within five seconds");
    assert_eq!(link.total(), WRITTEN);

    let Output::Gap { from, to } = next(&mut link).await else {
        panic!("the first thing a client that missed output is told is that it did")
    };
    assert_eq!(from, 0);
    assert!(to > 0 && to < WRITTEN, "a gap that ends inside the stream: {from}..{to}");

    // What survived is whole lines, up to and including the last one claude
    // wrote — the point of trimming to a newline rather than to a byte
    // count. And they account for exactly the bytes the gap did not.
    let mut seen: Vec<String> = Vec::new();
    loop {
        match next(&mut link).await {
            Output::Line(line) => {
                let last = line == "line-40";
                seen.push(line);
                if last {
                    break;
                }
            }
            Output::Gap { .. } => panic!("one gap, not a stutter of them"),
            Output::Oversized { .. } => panic!("unexpected oversized line"),
        }
    }
    assert!(
        seen.iter().all(|line| line.starts_with("line-")),
        "no headless fragment survived the trim: {seen:?}"
    );
    let kept: u64 = seen.iter().map(|line| line.len() as u64 + 1).sum();
    assert_eq!(to + kept, WRITTEN, "the gap ends exactly where the surviving lines begin");
}

#[tokio::test]
async fn claude_exiting_writes_the_tombstone_before_the_stream_closes() {
    let harness = Harness::start("echo bye; exit 7", DEFAULT_BUFFER_BYTES).await;
    let mut link = harness.link().await;
    assert_eq!(next(&mut link).await, Output::Line("bye".into()));

    // EOF on the stream is the client's signal, and the contract is that the
    // tombstone is already there when it arrives.
    assert!(
        tokio::time::timeout(Duration::from_secs(5), link.recv())
            .await
            .expect("the shim closes the stream")
            .is_none(),
        "the stream ends when claude does"
    );
    let exit = harness.sidecars.read_tombstone().expect("the tombstone is written before the half-close");
    assert_eq!(exit.status, Some(7));
    assert_eq!(exit.signal, None);
    assert!(!exit.at.is_empty());
}

#[tokio::test]
async fn claude_s_last_words_are_kept_and_the_socket_is_not() {
    let mut harness = Harness::start("echo 'it all went wrong' >&2; exit 3", DEFAULT_BUFFER_BYTES).await;
    // Attach, so the linger has somebody to drain to and ends promptly.
    let link = harness.link().await;
    let exit = harness.wait_for_tombstone().await;
    assert_eq!(exit.status, Some(3));
    drop(link);

    let shim = tokio::time::timeout(Duration::from_secs(20), &mut harness.shim)
        .await
        .expect("the shim exits after its linger")
        .expect("the shim task");
    assert_eq!(shim, Ok(()));
    assert_eq!(
        harness.sidecars.read_stderr().as_deref(),
        Some("it all went wrong\n"),
        "the stderr tail is the only account of a crash that survives"
    );
    assert!(!harness.sidecars.socket().exists(), "the socket goes with the shim");
}

#[tokio::test]
async fn closing_stdin_ends_the_session_and_a_disconnect_does_not() {
    let harness = Harness::start("exec /bin/cat", DEFAULT_BUFFER_BYTES).await;
    let mut link = harness.link().await;
    link.send_line("still here").await.expect("send");
    assert_eq!(next(&mut link).await, Output::Line("still here".into()));

    link.close_stdin().await.expect("close");
    // `cat` exits when its stdin does, which is exactly what claude does.
    assert!(tokio::time::timeout(Duration::from_secs(5), link.recv())
        .await
        .expect("the stream closes")
        .is_none());
    assert_eq!(harness.wait_for_tombstone().await.status, Some(0), "a clean exit, not a killed one");
}

// ------------------------------------------------------- the corpse guard

#[tokio::test]
async fn attaching_to_a_shim_that_has_buried_its_claude_is_refused() {
    let harness = Harness::start("exit 0", DEFAULT_BUFFER_BYTES).await;
    harness.wait_for_tombstone().await;

    // The socket is still up — the shim lingers for a client that might yet
    // want the tail — so a plain connect succeeds and must not be trusted.
    let raw = connect(harness.sidecars.socket(), Duration::from_secs(5)).await;
    assert!(raw.is_ok(), "the corpse still answers: {raw:?}");
    drop(raw);

    let refused = attach(&harness.sidecars).await;
    assert!(
        matches!(refused, Err(LinkError::Corpse(_))),
        "a tombstone means a fresh spawn, not an attach: {refused:?}"
    );
}

#[tokio::test]
async fn attaching_to_nothing_at_all_is_an_error_rather_than_a_hang() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sidecars = Sidecars::new(dir.path(), "0123456789abcdef");
    let error = attach(&sidecars).await.expect_err("there is no shim");
    assert!(matches!(error, LinkError::Connect(_)), "{error:?}");
}

/// A resident started before the fallback folder was renamed keeps its
/// socket under the old spelling; attach has to reach that shim, not give
/// up because the new folder is empty.
#[tokio::test]
async fn attaching_finds_a_shim_that_bound_under_the_old_tmp_folder() {
    let case = FallbackCase::new("attached-old");
    let sidecars = Sidecars::new(&case.dir, "9f8e7d6c5b4a39281706");
    sidecars.prepare().expect("prepare");
    let [current, legacy] = sidecars.socket_candidates();
    assert!(current.to_string_lossy().starts_with("/tmp/droppen-"), "this case needs the fallback");

    let shim = tokio::spawn(
        Args {
            socket: current.clone(),
            stderr_file: sidecars.stderr(),
            exit_file: sidecars.exit(),
            buffer_bytes: DEFAULT_BUFFER_BYTES,
            command: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "exec /bin/cat".to_string()],
        }
        .run(),
    );
    for _ in 0..200 {
        if current.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(current.exists(), "the shim binds under the current spelling");
    std::fs::rename(current.parent().expect("current folder"), legacy.parent().expect("old folder"))
        .expect("move the shim's folder to its old spelling");

    let mut link = attach(&sidecars).await.expect("attach through the old folder");
    link.send_line("still here").await.expect("send");
    assert_eq!(next(&mut link).await, Output::Line("still here".into()));
    assert!(legacy.exists(), "it really is the old folder's socket that answered");
    drop(link);
    shim.abort();
}

/// A `/tmp` folder another user could have made first is not dialled, even
/// when a socket in it answers: the refusal comes back instead of another
/// process receiving claude's stdin.
#[tokio::test]
async fn attaching_does_not_dial_a_socket_in_a_squatted_old_folder() {
    use std::os::unix::fs::PermissionsExt;

    let case = FallbackCase::new("attached-squatted");
    let sidecars = Sidecars::new(&case.dir, "9f8e7d6c5b4a39281706");
    let [_, legacy] = sidecars.socket_candidates();
    let folder = legacy.parent().expect("old folder").to_path_buf();
    std::fs::create_dir(&folder).expect("pre-create the old folder");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o777)).expect("widen it");
    let listener = std::os::unix::net::UnixListener::bind(&legacy).expect("a socket in it");

    let error = attach(&sidecars).await.expect_err("a squatted folder is not dialled");
    assert!(
        matches!(error, LinkError::Connect(ref error) if error.kind() == std::io::ErrorKind::PermissionDenied),
        "{error:?}"
    );
    drop(listener);
}

#[tokio::test]
async fn a_stale_tombstone_is_cleared_before_a_new_shim_can_be_condemned_by_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sidecars = Sidecars::new(dir.path(), "0123456789abcdef");
    sidecars.prepare().expect("prepare");
    std::fs::write(sidecars.exit(), b"{\"status\":9,\"signal\":null,\"at\":\"then\"}").expect("a corpse from last time");
    assert!(sidecars.tombstoned());
    sidecars.prepare().expect("prepare again");
    assert!(!sidecars.tombstoned(), "yesterday's exit must not condemn today's claude");
}

#[tokio::test]
async fn non_utf8_bytes_on_stdout_do_not_sever_the_link() {
    let harness = Harness::start(r#"printf 'before\n\377\376bad\nafter\n'; sleep 5"#, DEFAULT_BUFFER_BYTES).await;
    let mut link = harness.link().await;
    assert_eq!(next(&mut link).await, Output::Line("before".into()));
    let lossy = next(&mut link).await;
    assert!(matches!(lossy, Output::Line(ref s) if s.contains("bad")), "{lossy:?}");
    assert_eq!(next(&mut link).await, Output::Line("after".into()));
}

// ------------------------------------------------------------- the client

#[test]
fn a_gap_line_is_recognised_and_everything_else_is_claude_s() {
    assert_eq!(classify("{\"shim_gap\":{\"from\":1,\"to\":9}}"), Output::Gap { from: 1, to: 9 });
    // A line of claude's that merely mentions the key is still claude's.
    let quoted = "{\"type\":\"assistant\",\"text\":\"{\\\"shim_gap\\\":1}\"}";
    assert_eq!(classify(quoted), Output::Line(quoted.to_string()));
    assert_eq!(classify(""), Output::Line(String::new()));
}

#[test]
fn top_level_id_scanner_distinguishes_rpc_messages_from_notifications() {
    let scan = |text: &str| {
        let mut full = TopLevelIdScanner::default();
        full.feed(text.as_bytes());
        let mut chunked = TopLevelIdScanner::default();
        for byte in text.as_bytes() {
            chunked.feed(std::slice::from_ref(byte));
        }
        assert_eq!(full.has_rpc_id(), chunked.has_rpc_id(), "chunking mismatch for {text}");
        full.has_rpc_id()
    };

    assert!(scan(r#"{"id":"req-1","result":{"turns":[]}}"#));
    assert!(scan(r#"{"id":42,"method":"item/requestApproval","params":{}}"#));
    assert!(scan(r#"{"result":{"nested":{"id":"inner"}},"id":"req-tail"}"#));
    assert!(scan("  { \"id\" : \"spaced\" , \"result\" : {} }"));

    // Notifications with nested `"id"` fields (such as `item/completed`) must not match.
    assert!(!scan(
        r#"{"method":"item/completed","params":{"threadId":"t","item":{"id":"item-1","text":"abc"}}}"#
    ));
    assert!(!scan(r#"{"method":"item/completed","params":{"text":"{\"id\":\"fake\"}"}}"#));
    assert!(!scan(r#"{"method":"item/completed","params":{"text":"\\\\\"id\":\"fake\""}}"#));
    assert!(!scan(r#"{"method":"id","params":{}}"#));
    assert!(!scan(r#"{"identity":"not-id","params":{}}"#));
    assert!(!scan(r#"{"id":null,"method":"notice"}"#));
    assert!(!scan("not json at all"));
}

#[tokio::test]
async fn oversized_lines_emit_oversized_output_and_preserve_following_lines() {
    let script = r#"python3 -c '
import sys
n = 33 * 1024 * 1024
sys.stdout.write("{\"id\":\"req-1\",\"result\":{\"blob\":\"" + ("a" * n) + "\"}}\n")
sys.stdout.write("{\"method\":\"item/completed\",\"params\":{\"item\":{\"id\":\"item-1\",\"text\":\"" + ("b" * n) + "\"}}}\n")
sys.stdout.write("{\"method\":\"turn/completed\",\"params\":{}}\n")
sys.stdout.flush()
' && exec /bin/cat"#;
    let harness = Harness::start(script, DEFAULT_BUFFER_BYTES).await;
    let mut link = harness.link().await;

    let first = tokio::time::timeout(Duration::from_secs(10), link.recv())
        .await
        .expect("first oversized line arrives promptly")
        .expect("stream open");
    assert!(
        matches!(first, Output::Oversized { bytes, has_rpc_id: true } if bytes > MAX_SHIM_LINE_BYTES as u64),
        "expected oversized RPC response with id: {first:?}"
    );

    let second = tokio::time::timeout(Duration::from_secs(10), link.recv())
        .await
        .expect("second oversized line arrives promptly")
        .expect("stream open");
    assert!(
        matches!(second, Output::Oversized { bytes, has_rpc_id: false } if bytes > MAX_SHIM_LINE_BYTES as u64),
        "expected oversized notification without top-level id: {second:?}"
    );

    assert_eq!(
        next(&mut link).await,
        Output::Line(r#"{"method":"turn/completed","params":{}}"#.into()),
        "subsequent normal line must be delivered intact"
    );
}

#[test]
fn the_sidecars_agree_on_a_directory_and_keep_the_socket_addressable() {
    let sidecars = Sidecars::new("/tmp/shims", "0123456789abcdef");
    assert_eq!(sidecars.exit(), PathBuf::from("/tmp/shims/0123456789abcdef.exit"));
    assert_eq!(sidecars.stderr(), PathBuf::from("/tmp/shims/0123456789abcdef.stderr"));
    assert_eq!(sidecars.socket(), Path::new("/tmp/shims/0123456789abcdef.sock"));

    // The real directory is far longer than a `sun_path`, and the socket has
    // to move rather than fail to bind. See `droppen_pty::sidecar`.
    let deep = PathBuf::from("/Users/somebody/.local/share/remote-hand/instances/production-instance/session-shims");
    let moved = Sidecars::new(&deep, "9f8e7d6c5b4a39281706");
    assert!(
        moved.socket().to_string_lossy().starts_with("/tmp/droppen-"),
        "the address does not fit beside the other files: {}",
        moved.socket().display()
    );
    let [current, legacy] = moved.socket_candidates();
    assert!(
        current.to_string_lossy().starts_with("/tmp/droppen-"),
        "a new shim binds under the new name"
    );
    assert!(
        legacy.to_string_lossy().starts_with("/tmp/remote-hand-"),
        "a shim that survived the rename is still looked for under the old one"
    );
    assert!(moved.exit().starts_with(&deep), "the files that say what a session is never move");
}
/// The session shim command lines, pinned. `--buffer-bytes` is the
/// undocumented test knob; a bad number is ignored, as every shim number is.
#[test]
fn the_session_shim_argument_table() {
    use clap::error::ErrorKind;
    let words = |line: &[&str]| -> Vec<String> { line.iter().map(|word| (*word).to_string()).collect() };
    for (line, command) in [
        (
            &["--socket", "/s", "--stderr-file", "/err", "--exit-file", "/e", "--", "/bin/claude"][..],
            &["/bin/claude"][..],
        ),
        (
            &[
                "--exit-file",
                "/e",
                "--stderr-file",
                "/err",
                "--socket",
                "/s",
                "--",
                "/bin/claude",
                "--flag",
            ],
            &["/bin/claude", "--flag"],
        ),
        (
            &["--socket=/s", "--stderr-file", "/err", "--exit-file", "/e", "--", "/bin/claude"],
            &["/bin/claude"],
        ),
        (
            &["--socket", "/s", "--stderr-file=/err", "--exit-file", "/e", "--", "/bin/claude"],
            &["/bin/claude"],
        ),
    ] {
        let parsed = parse(&words(line)).expect("parsed");
        assert_eq!(parsed.socket, PathBuf::from("/s"), "{line:?}");
        assert_eq!(parsed.stderr_file, PathBuf::from("/err"), "{line:?}");
        assert_eq!(parsed.exit_file, PathBuf::from("/e"), "{line:?}");
        assert_eq!(parsed.command, words(command), "{line:?}");
    }
    for (line, buffer_bytes) in [
        (
            &[
                "--socket",
                "/s",
                "--stderr-file",
                "/err",
                "--exit-file",
                "/e",
                "--buffer-bytes",
                "1024",
                "--",
                "/bin/claude",
            ][..],
            1024,
        ),
        (
            &[
                "--socket",
                "/s",
                "--stderr-file",
                "/err",
                "--exit-file",
                "/e",
                "--buffer-bytes",
                "x",
                "--",
                "/bin/claude",
            ],
            DEFAULT_BUFFER_BYTES,
        ),
        (
            &[
                "--socket",
                "/s",
                "--stderr-file",
                "/err",
                "--exit-file",
                "/e",
                "--buffer-bytes",
                "1",
                "--buffer-bytes",
                "x",
                "--",
                "/bin/claude",
            ],
            DEFAULT_BUFFER_BYTES,
        ),
    ] {
        assert_eq!(parse(&words(line)).expect("parsed").buffer_bytes(), buffer_bytes, "{line:?}");
    }
    let parsed = parse(&words(&[
        "--socket",
        "--",
        "--stderr-file",
        "/err",
        "--exit-file",
        "/e",
        "--",
        "/bin/claude",
    ]))
    .expect("parsed");
    assert_eq!(parsed.socket, PathBuf::from("--"), "a `--` value");

    for (line, expected) in [
        (&[][..], ErrorKind::MissingRequiredArgument),
        (&["--socket", "/s"], ErrorKind::MissingRequiredArgument),
        (&["--socket", "/s", "--stderr-file", "/err"], ErrorKind::MissingRequiredArgument),
        (
            &["--socket", "/s", "--stderr-file", "/err", "--exit-file", "/e"],
            ErrorKind::MissingRequiredArgument,
        ),
        (
            &["--socket", "/s", "--stderr-file", "/err", "--exit-file", "/e", "--"],
            ErrorKind::MissingRequiredArgument,
        ),
        // The command is only ever after the `--`.
        (
            &["--socket", "/s", "--stderr-file", "/err", "--exit-file", "/e", "/bin/claude"],
            ErrorKind::UnknownArgument,
        ),
        (
            &["--exit-file", "/e", "--stderr-file", "/err", "--", "/bin/claude"],
            ErrorKind::MissingRequiredArgument,
        ),
        (
            &["--socket", "/s", "--exit-file", "/e", "--", "/bin/claude"],
            ErrorKind::MissingRequiredArgument,
        ),
        (&["--help"], ErrorKind::DisplayHelp),
    ] {
        assert_eq!(parse(&words(line)).unwrap_err().kind(), expected, "{line:?}");
    }
}
