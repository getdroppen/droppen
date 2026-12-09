use super::reader::{parse_trailing_gap, read_loop_with_limits, TopLevelIdScanner, TrailingGap, MAX_GAP_MARKER_LEN};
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
    socket: PathBuf,
}

impl FallbackCase {
    fn new(tag: &str) -> FallbackCase {
        let dir = PathBuf::from(format!("/tmp/{}/{tag}", "d".repeat(90)));
        let socket = Sidecars::new(&dir, "9f8e7d6c5b4a39281706").socket().to_path_buf();
        if let Some(folder) = socket.parent() {
            let _ = std::fs::remove_dir_all(folder);
            let _ = std::fs::remove_file(folder);
        }
        let _ = std::fs::remove_dir_all(&dir);
        FallbackCase { dir, socket }
    }
}

impl Drop for FallbackCase {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        if let Some(folder) = self.socket.parent() {
            let _ = std::fs::remove_dir_all(folder);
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

/// A `/tmp` folder another user could have made first is not dialled, even
/// when a socket in it answers: the refusal comes back instead of another
/// process receiving claude's stdin.
#[tokio::test]
async fn attaching_does_not_dial_a_socket_in_a_squatted_folder() {
    use std::os::unix::fs::PermissionsExt;

    let case = FallbackCase::new("attached-squatted");
    let sidecars = Sidecars::new(&case.dir, "9f8e7d6c5b4a39281706");
    let sock = sidecars.socket();
    let folder = sock.parent().expect("fallback folder").to_path_buf();
    std::fs::create_dir(&folder).expect("pre-create the fallback folder");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o777)).expect("widen it");
    let listener = std::os::unix::net::UnixListener::bind(&sock).expect("a socket in it");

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
    let standalone = b"{\"shim_gap\":{\"from\":1,\"to\":9}}\n";
    assert_eq!(
        parse_trailing_gap(standalone, 1, standalone.len() as u64),
        Some(TrailingGap {
            from: 1,
            to: 9,
            prefix_bytes: 0,
            marker_len: standalone.len(),
        })
    );
    // Wrong stream offset, non-monotonic range, CRLF, leading zeros, or whitespace must be rejected.
    assert_eq!(parse_trailing_gap(standalone, 0, standalone.len() as u64), None);
    let equal = b"{\"shim_gap\":{\"from\":9,\"to\":9}}\n";
    assert_eq!(parse_trailing_gap(equal, 9, equal.len() as u64), None);
    let backwards = b"{\"shim_gap\":{\"from\":9,\"to\":8}}\n";
    assert_eq!(parse_trailing_gap(backwards, 9, backwards.len() as u64), None);
    let crlf = b"{\"shim_gap\":{\"from\":1,\"to\":9}}\r\n";
    assert_eq!(parse_trailing_gap(crlf, 1, crlf.len() as u64), None);
    let leading_zero = b"{\"shim_gap\":{\"from\":01,\"to\":9}}\n";
    assert_eq!(parse_trailing_gap(leading_zero, 1, leading_zero.len() as u64), None);
    let spaced = b"{\"shim_gap\":{\"from\": 1,\"to\":9}}\n";
    assert_eq!(parse_trailing_gap(spaced, 1, spaced.len() as u64), None);

    // A line of claude's that merely mentions the key is still claude's.
    let quoted = b"{\"type\":\"assistant\",\"text\":\"{\\\"shim_gap\\\":1}\"}\n";
    assert_eq!(parse_trailing_gap(quoted, 0, quoted.len() as u64), None);
    assert_eq!(parse_trailing_gap(b"", 0, 0), None);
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

// ---------------------------------------------------- mid-line gap & reader

fn gap_marker(from: u64, to: u64) -> Vec<u8> {
    format!("{{\"{GAP}\":{{\"from\":{from},\"to\":{to}}}}}\n").into_bytes()
}

async fn run_reader(wire: &[u8], max_line_bytes: usize, discard_chunk: usize) -> Vec<(Output, u64)> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let cursor = std::io::Cursor::new(wire.to_vec());
    read_loop_with_limits(cursor, tx, max_line_bytes, discard_chunk).await;
    let mut out = Vec::new();
    while let Some(item) = rx.recv().await {
        out.push(item);
    }
    out
}

#[tokio::test]
async fn phase1_midline_gap_emits_oversized_then_gap_and_keeps_offsets_exact() {
    for (prefix, expect_rpc_id) in [
        (&b"{\"id\":\"req-1\",\"blob\":\"aaaaaaaaaa"[..], true),
        (&b"{\"method\":\"notice\",\"item\":{\"id\":\"nested\"},\"blob\":\"aaa"[..], false),
    ] {
        let mut wire = Vec::new();
        let line1 = b"{\"type\":\"hello\"}\n";
        wire.extend_from_slice(line1);
        let line1_len = line1.len() as u64;

        let from = line1_len + prefix.len() as u64;
        let to = from + 10_000;
        wire.extend_from_slice(prefix);
        wire.extend_from_slice(&gap_marker(from, to));

        let tail = b"bbbbbb\"}\n";
        wire.extend_from_slice(tail);

        let next_line = b"{\"method\":\"turn/completed\"}\n";
        wire.extend_from_slice(next_line);

        let events = run_reader(&wire, 256, 64).await;
        assert_eq!(
            events,
            vec![
                (Output::Line("{\"type\":\"hello\"}".into()), line1_len),
                (
                    Output::Oversized {
                        bytes: prefix.len() as u64,
                        has_rpc_id: expect_rpc_id,
                    },
                    from,
                ),
                (Output::Gap { from, to }, to),
                (
                    Output::Oversized {
                        bytes: tail.len() as u64,
                        has_rpc_id: false,
                    },
                    to + tail.len() as u64,
                ),
                (
                    Output::Line("{\"method\":\"turn/completed\"}".into()),
                    to + tail.len() as u64 + next_line.len() as u64,
                ),
            ]
        );
    }
}

#[tokio::test]
async fn phase1_exact_max_line_bytes_plus_one_with_newline_still_detects_gap() {
    const MAX_LINE: usize = 128;
    let marker = gap_marker(0, 5000);
    // Construct a prefix whose length plus the marker equals exactly `MAX_LINE + 1`.
    let head = b"{\"id\":7,\"x\":\"";
    let pad_len = (MAX_LINE + 1) - marker.len() - head.len();
    let mut prefix = Vec::with_capacity(head.len() + pad_len);
    prefix.extend_from_slice(head);
    prefix.resize(head.len() + pad_len, b'a');

    let from = prefix.len() as u64;
    let to = from + 5000;
    let real_marker = gap_marker(from, to);
    // Adjust padding once we know the exact decimal width of `from` and `to`.
    let adjusted_pad = (MAX_LINE + 1) - real_marker.len() - head.len();
    prefix.truncate(head.len());
    prefix.resize(head.len() + adjusted_pad, b'a');
    let from = prefix.len() as u64;
    let to = from + 5000;
    let real_marker = gap_marker(from, to);
    assert_eq!(prefix.len() + real_marker.len(), MAX_LINE + 1);

    let mut wire = Vec::new();
    wire.extend_from_slice(&prefix);
    wire.extend_from_slice(&real_marker);
    let tail = b"rest\"}\n";
    wire.extend_from_slice(tail);
    let after = b"{\"ok\":true}\n";
    wire.extend_from_slice(after);

    let events = run_reader(&wire, MAX_LINE, 64).await;
    assert_eq!(
        events,
        vec![
            (
                Output::Oversized {
                    bytes: from,
                    has_rpc_id: true,
                },
                from,
            ),
            (Output::Gap { from, to }, to),
            (
                Output::Oversized {
                    bytes: tail.len() as u64,
                    has_rpc_id: false,
                },
                to + tail.len() as u64,
            ),
            (
                Output::Line("{\"ok\":true}".into()),
                to + tail.len() as u64 + after.len() as u64,
            ),
        ]
    );
}

#[tokio::test]
async fn phase2_midline_gap_handles_every_byte_split_across_raw_and_discard_chunks() {
    // Sweep every single split offset across both `raw -> discard[0]` and
    // `discard[0] -> discard[1]` boundaries, including 1-byte trailing `\n`
    // chunks, and also exercise `max_line_bytes < MAX_GAP_MARKER_LEN` so
    // `TailWindow::push` cannot underflow when `raw.len() < 69`.
    for (max_line, discard_chunk) in [(128usize, 64usize), (32usize, 16usize)] {
        let sample_marker = gap_marker(1000, 9000);
        let marker_len = sample_marker.len();
        let seam_positions = [max_line + 1, max_line + 1 + discard_chunk];

        for seam in seam_positions {
            for marker_before_seam in 0..=marker_len {
                if seam < marker_before_seam + 20 {
                    continue;
                }
                for (head, expect_rpc_id) in [
                    (&b"{\"id\":\"r\",\"d\":\""[..], true),
                    (&b"{\"m\":\"n\",\"d\":\""[..], false),
                ] {
                    let prefix_len = seam - marker_before_seam;
                    let mut prefix = Vec::with_capacity(prefix_len);
                    prefix.extend_from_slice(head);
                    prefix.resize(prefix_len, b'x');

                    let from = prefix.len() as u64;
                    let to = from + 50_000;
                    let marker = gap_marker(from, to);

                    let mut wire = Vec::new();
                    wire.extend_from_slice(&prefix);
                    wire.extend_from_slice(&marker);
                    let tail = b"tail\"}\n";
                    wire.extend_from_slice(tail);
                    let next_line = b"{\"after\":1}\n";
                    wire.extend_from_slice(next_line);

                    let events = run_reader(&wire, max_line, discard_chunk).await;
                    assert_eq!(
                        events,
                        vec![
                            (
                                Output::Oversized {
                                    bytes: from,
                                    has_rpc_id: expect_rpc_id,
                                },
                                from,
                            ),
                            (Output::Gap { from, to }, to),
                            (
                                Output::Oversized {
                                    bytes: tail.len() as u64,
                                    has_rpc_id: false,
                                },
                                to + tail.len() as u64,
                            ),
                            (
                                Output::Line("{\"after\":1}".into()),
                                to + tail.len() as u64 + next_line.len() as u64,
                            ),
                        ],
                        "failed at max_line={max_line} discard_chunk={discard_chunk} seam={seam} marker_before_seam={marker_before_seam}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn phase2_tail_window_flushes_on_normal_newline_and_excludes_gap_marker_from_scanner() {
    // 1. Normal oversized RPC response where `,"id":42}\n` lives strictly inside
    //    the final 69-byte `TailWindow`: normal `\n` must flush all remaining bytes
    //    into `TopLevelIdScanner`.
    let mut normal = Vec::new();
    normal.extend_from_slice(b"{\"result\":\"");
    normal.extend(std::iter::repeat_n(b'a', 256));
    normal.extend_from_slice(b"\",\"id\":42}\n");
    let normal_len = normal.len() as u64;
    assert!(normal_len > 128);
    assert!(b"\",\"id\":42}\n".len() < MAX_GAP_MARKER_LEN);

    let events = run_reader(&normal, 128, 64).await;
    assert_eq!(
        events,
        vec![(
            Output::Oversized {
                bytes: normal_len,
                has_rpc_id: true,
            },
            normal_len,
        )]
    );

    // 2. Oversized line whose prefix ends right at `,"id":` immediately before
    //    a mid-line gap marker: the marker's opening `{` must NEVER be fed to
    //    `TopLevelIdScanner`, otherwise `awaiting_id_value` would falsely see `{`.
    let mut cut_at_id_colon = Vec::new();
    cut_at_id_colon.extend_from_slice(b"{\"result\":\"");
    cut_at_id_colon.extend(std::iter::repeat_n(b'b', 200));
    cut_at_id_colon.extend_from_slice(b"\",\"id\":");
    let from = cut_at_id_colon.len() as u64;
    let to = from + 10_000;
    cut_at_id_colon.extend_from_slice(&gap_marker(from, to));

    let events = run_reader(&cut_at_id_colon, 128, 64).await;
    assert_eq!(
        events,
        vec![
            (
                Output::Oversized {
                    bytes: from,
                    has_rpc_id: false,
                },
                from,
            ),
            (Output::Gap { from, to }, to),
        ]
    );

    // 3. Oversized line whose `,"id":42` sits inside the 69-byte window just
    //    before a mid-line gap marker: `flush_prefix` must feed `,"id":42`
    //    (without feeding the marker) so `has_rpc_id` is still `true`.
    let mut id_before_gap = Vec::new();
    id_before_gap.extend_from_slice(b"{\"result\":\"");
    id_before_gap.extend(std::iter::repeat_n(b'c', 200));
    id_before_gap.extend_from_slice(b"\",\"id\":42");
    let from = id_before_gap.len() as u64;
    let to = from + 10_000;
    id_before_gap.extend_from_slice(&gap_marker(from, to));

    let events = run_reader(&id_before_gap, 128, 64).await;
    assert_eq!(
        events,
        vec![
            (
                Output::Oversized {
                    bytes: from,
                    has_rpc_id: true,
                },
                from,
            ),
            (Output::Gap { from, to }, to),
        ]
    );
}

#[tokio::test]
async fn rfind_finds_real_trailing_gap_after_fake_prefix_inside_69b_window() {
    let fake = b"{\"shim_gap\":{\"from\":1,\"to\":2}";
    // Test both Phase 1 (`prefix < max_line`) and Phase 2 (`prefix > max_line`).
    for (pad_len, max_line) in [(10usize, 256usize), (160usize, 128usize)] {
        let mut wire = Vec::new();
        wire.extend_from_slice(b"{\"id\":9,\"d\":\"");
        wire.extend(std::iter::repeat_n(b'z', pad_len));
        wire.extend_from_slice(fake);
        let from = wire.len() as u64;
        let to = from + 500;
        let real = gap_marker(from, to);
        // Ensure both the fake prefix and real marker sit together within the 69-byte tail window.
        assert!(
            fake.len() + real.len() <= MAX_GAP_MARKER_LEN,
            "fake ({}) + real ({}) must fit in 69 B",
            fake.len(),
            real.len()
        );
        wire.extend_from_slice(&real);

        let events = run_reader(&wire, max_line, 64).await;
        assert_eq!(
            events,
            vec![
                (
                    Output::Oversized {
                        bytes: from,
                        has_rpc_id: true,
                    },
                    from,
                ),
                (Output::Gap { from, to }, to),
            ],
            "failed for pad_len={pad_len}, max_line={max_line}"
        );
    }
}

#[tokio::test]
async fn consecutive_gaps_keep_after_midline_gap_and_force_tail_has_rpc_id_false() {
    let mut wire = Vec::new();

    // Segment 1: head of an oversized RPC response hits first mid-line gap.
    let seg1 = b"{\"id\":\"req-big\",\"payload\":\"aaaa";
    let gap1_from = seg1.len() as u64;
    let gap1_to = 100_000u64;
    wire.extend_from_slice(seg1);
    wire.extend_from_slice(&gap_marker(gap1_from, gap1_to));

    // Segment 2: consecutive standalone gap (prefix == 0) must preserve `after_midline_gap = true`.
    let gap2_from = gap1_to;
    let gap2_to = 200_000u64;
    wire.extend_from_slice(&gap_marker(gap2_from, gap2_to));

    // Segment 3: middle fragment happens to start with `{"id":"nested"` and hits another mid-line gap.
    // Because we are already in `after_midline_gap`, `has_rpc_id` MUST be forced to `false`.
    let seg3 = b"{\"id\":\"nested\",\"more\":\"bbbb";
    let gap3_from = gap2_to + seg3.len() as u64;
    let gap3_to = 300_000u64;
    wire.extend_from_slice(seg3);
    wire.extend_from_slice(&gap_marker(gap3_from, gap3_to));

    // Segment 4: oversized (> max_line_bytes) headless tail that ALSO starts with `{"id":"tail-nested"`!
    // Must still force `has_rpc_id = false` and clear `after_midline_gap` once `\n` lands.
    let mut seg4 = Vec::new();
    seg4.extend_from_slice(b"{\"id\":\"tail-nested\",\"blob\":\"");
    seg4.extend(std::iter::repeat_n(b'q', 160));
    seg4.extend_from_slice(b"\"}\n");
    let seg4_end = gap3_to + seg4.len() as u64;
    wire.extend_from_slice(&seg4);

    // Segment 5: subsequent normal line must be delivered intact with exact offset.
    let next_line = b"{\"id\":\"req-next\",\"result\":{}}\n";
    wire.extend_from_slice(next_line);

    let events = run_reader(&wire, 128, 64).await;
    assert_eq!(
        events,
        vec![
            (
                Output::Oversized {
                    bytes: seg1.len() as u64,
                    has_rpc_id: true,
                },
                gap1_from,
            ),
            (Output::Gap { from: gap1_from, to: gap1_to }, gap1_to),
            (Output::Gap { from: gap2_from, to: gap2_to }, gap2_to),
            (
                Output::Oversized {
                    bytes: seg3.len() as u64,
                    has_rpc_id: false,
                },
                gap3_from,
            ),
            (Output::Gap { from: gap3_from, to: gap3_to }, gap3_to),
            (
                Output::Oversized {
                    bytes: seg4.len() as u64,
                    has_rpc_id: false,
                },
                seg4_end,
            ),
            (
                Output::Line("{\"id\":\"req-next\",\"result\":{}}".into()),
                seg4_end + next_line.len() as u64,
            ),
        ]
    );
}

#[tokio::test]
async fn truncated_utf8_before_midline_gap_preserves_exact_byte_offsets() {
    // 0xE4 0xB8 is the first two bytes of U+4E2D ('中'), missing the final 0xAD byte.
    // Lossy UTF-8 decoding would turn it into a 3-byte U+FFFD and shift offsets if run before gap detection.
    for (pad_len, max_line) in [(8usize, 256usize), (150usize, 128usize)] {
        let mut wire = Vec::new();
        wire.extend_from_slice(b"{\"id\":3,\"s\":\"");
        wire.extend(std::iter::repeat_n(b'a', pad_len));
        wire.extend_from_slice("中".as_bytes());
        wire.extend_from_slice(&[0xE4, 0xB8]);
        let from = wire.len() as u64;
        let to = from + 4096;
        wire.extend_from_slice(&gap_marker(from, to));

        let events = run_reader(&wire, max_line, 64).await;
        assert_eq!(
            events,
            vec![
                (
                    Output::Oversized {
                        bytes: from,
                        has_rpc_id: true,
                    },
                    from,
                ),
                (Output::Gap { from, to }, to),
            ],
            "failed for pad_len={pad_len}, max_line={max_line}"
        );
    }
}

#[tokio::test]
async fn false_positive_gap_like_payloads_are_not_misclassified() {
    let mut wire = Vec::new();
    let mut offset = 0u64;

    // 1. Escaped gap marker inside a JSON string.
    let escaped = b"{\"text\":\"{\\\"shim_gap\\\":{\\\"from\\\":0,\\\"to\\\":99}}\"}\n";
    wire.extend_from_slice(escaped);
    let o1 = offset + escaped.len() as u64;
    offset = o1;

    // 2. Nested JSON object ending with `}}}\n`.
    let nested = format!("{{\"outer\":{{\"shim_gap\":{{\"from\":{offset},\"to\":99999}}}}}}\n").into_bytes();
    wire.extend_from_slice(&nested);
    let o2 = offset + nested.len() as u64;
    offset = o2;

    // 3. Exact marker text with wrong `from` offset.
    let wrong_offset = format!("prefix{{\"shim_gap\":{{\"from\":{},\"to\":99999}}}}\n", offset + 1).into_bytes();
    wire.extend_from_slice(&wrong_offset);
    let o3 = offset + wrong_offset.len() as u64;
    offset = o3;

    // 4. Exact marker text with `\r\n` instead of `\n`.
    let crlf_from = offset + 6;
    let crlf = format!("prefix{{\"shim_gap\":{{\"from\":{crlf_from},\"to\":99999}}}}\r\n").into_bytes();
    wire.extend_from_slice(&crlf);
    let o4 = offset + crlf.len() as u64;
    offset = o4;

    // 5. Phase 2 oversized line with exact marker text but wrong `from` offset.
    let mut oversized_wrong = Vec::new();
    oversized_wrong.extend_from_slice(b"{\"id\":5,\"d\":\"");
    oversized_wrong.extend(std::iter::repeat_n(b'p', 150));
    let bogus_from = offset + oversized_wrong.len() as u64 + 7;
    oversized_wrong.extend_from_slice(&gap_marker(bogus_from, bogus_from + 100));
    wire.extend_from_slice(&oversized_wrong);
    let o5 = offset + oversized_wrong.len() as u64;

    let events = run_reader(&wire, 128, 64).await;
    assert_eq!(
        events,
        vec![
            (Output::Line(String::from_utf8_lossy(escaped).trim_end().to_string()), o1),
            (Output::Line(String::from_utf8_lossy(&nested).trim_end().to_string()), o2),
            (Output::Line(String::from_utf8_lossy(&wrong_offset).trim_end().to_string()), o3),
            (Output::Line(String::from_utf8_lossy(&crlf).trim_end_matches(['\r', '\n']).to_string()), o4),
            (
                Output::Oversized {
                    bytes: oversized_wrong.len() as u64,
                    has_rpc_id: true,
                },
                o5,
            ),
        ]
    );
}

#[tokio::test]
async fn after_midline_gap_preserves_complete_json_object_lines_and_skips_non_json_tails() {
    // Case A: valid JSON object line immediately after a mid-line gap (e.g.
    // `cap < L <= cap + 64 KiB` where the ring cleared right at the end of the
    // oversized line) must NOT be swallowed.
    for valid_next in [
        &b"{\"type\":\"result\",\"ok\":true}\n"[..],
        &b"{\"type\":\"result\",\"ok\":true}\r\n"[..],
        &b"  {\"type\":\"result\",\"ok\":true}  \n"[..],
    ] {
        let mut wire = Vec::new();
        let prefix = b"{\"id\":1,\"blob\":\"aaa";
        let from = prefix.len() as u64;
        let to = 5000u64;
        wire.extend_from_slice(prefix);
        wire.extend_from_slice(&gap_marker(from, to));
        wire.extend_from_slice(valid_next);

        let events = run_reader(&wire, 256, 64).await;
        let expected_line = String::from_utf8_lossy(valid_next)
            .trim_end_matches('\n')
            .trim_end_matches('\r')
            .to_string();
        assert_eq!(
            events,
            vec![
                (Output::Oversized { bytes: from, has_rpc_id: true }, from),
                (Output::Gap { from, to }, to),
                (Output::Line(expected_line), to + valid_next.len() as u64),
            ]
        );
    }

    // Case B: non-JSON plain text, JSON array, truncated JSON suffix, or two
    // concatenated JSON objects after a mid-line gap are treated as headless
    // tails (`Output::Oversized { has_rpc_id: false }`), and the following
    // plain-text line is delivered normally once `after_midline_gap` resets.
    for tail in [
        &b"plain text tail\n"[..],
        &b"[1,2,3]\n"[..],
        &b"\"id\":\"nested\"}\n"[..],
        &b"{\"a\":1}{\"b\":2}\n"[..],
    ] {
        let mut wire = Vec::new();
        let prefix = b"{\"id\":1,\"blob\":\"aaa";
        let from = prefix.len() as u64;
        let to = 5000u64;
        let after_tail = b"normal plain line after reset\n";
        wire.extend_from_slice(prefix);
        wire.extend_from_slice(&gap_marker(from, to));
        wire.extend_from_slice(tail);
        wire.extend_from_slice(after_tail);

        let events = run_reader(&wire, 256, 64).await;
        assert_eq!(
            events,
            vec![
                (Output::Oversized { bytes: from, has_rpc_id: true }, from),
                (Output::Gap { from, to }, to),
                (
                    Output::Oversized {
                        bytes: tail.len() as u64,
                        has_rpc_id: false,
                    },
                    to + tail.len() as u64,
                ),
                (
                    Output::Line("normal plain line after reset".into()),
                    to + tail.len() as u64 + after_tail.len() as u64,
                ),
            ],
            "failed for tail {:?}",
            String::from_utf8_lossy(tail)
        );
    }
}

#[tokio::test]
async fn phase2_discard_chunks_larger_than_tail_window_feed_every_byte_to_scanner() {
    // Production `DISCARD_CHUNK` (64 KiB) is larger than `MAX_GAP_MARKER_LEN` (69 B),
    // which exercises `TailWindow::push`'s `slice.len() >= MAX_GAP_MARKER_LEN` branch
    // while `self.len > 0`. Sweep `shift` across the `raw -> discard[0]` seam so
    // `,"id":42` lands inside the buffered 69 B window when a >=69 B chunk arrives.
    const MAX_LINE: usize = 128;
    const DISCARD_CHUNK: usize = 100;
    assert!(DISCARD_CHUNK >= MAX_GAP_MARKER_LEN);

    for shift in 0..120usize {
        let mut rpc_line = Vec::new();
        rpc_line.extend_from_slice(b"{\"blob\":\"");
        rpc_line.extend(std::iter::repeat_n(b'a', shift));
        rpc_line.extend_from_slice(b"\",\"id\":42,\"pad\":\"");
        rpc_line.extend(std::iter::repeat_n(b'p', 220));
        rpc_line.extend_from_slice(b"\"}\n");
        let rpc_len = rpc_line.len() as u64;

        let events = run_reader(&rpc_line, MAX_LINE, DISCARD_CHUNK).await;
        assert_eq!(
            events,
            vec![(
                Output::Oversized {
                    bytes: rpc_len,
                    has_rpc_id: true,
                },
                rpc_len,
            )],
            "missing top-level id across >=69 B discard seam at shift={shift}"
        );

        let mut notif_line = Vec::new();
        notif_line.extend_from_slice(b"{\"method\":\"notice\",\"blob\":\"");
        notif_line.extend(std::iter::repeat_n(b'b', shift));
        notif_line.extend_from_slice(b"\",\"item\":{\"id\":\"nested\"},\"pad\":\"");
        notif_line.extend(std::iter::repeat_n(b'q', 220));
        notif_line.extend_from_slice(b"\"}\n");
        let notif_len = notif_line.len() as u64;

        let events = run_reader(&notif_line, MAX_LINE, DISCARD_CHUNK).await;
        assert_eq!(
            events,
            vec![(
                Output::Oversized {
                    bytes: notif_len,
                    has_rpc_id: false,
                },
                notif_len,
            )],
            "false top-level id across >=69 B discard seam at shift={shift}"
        );
    }
}

#[tokio::test]
async fn after_midline_gap_resets_after_phase2_oversized_headless_tail() {
    const MAX_LINE: usize = 128;
    const DISCARD_CHUNK: usize = 100;

    let mut wire = Vec::new();

    // 1. Mid-line gap sets `after_midline_gap = true`.
    let head = b"{\"id\":1,\"blob\":\"aaaa";
    let from = head.len() as u64;
    let to = 10_000u64;
    wire.extend_from_slice(head);
    wire.extend_from_slice(&gap_marker(from, to));

    // 2. Oversized (> MAX_LINE) headless tail completes in Phase 2 and MUST reset
    //    `after_midline_gap` back to `false` (while itself reporting `has_rpc_id = false`).
    let mut headless_tail = Vec::new();
    headless_tail.extend_from_slice(b"{\"id\":\"nested-tail\",\"d\":\"");
    headless_tail.extend(std::iter::repeat_n(b'x', 180));
    headless_tail.extend_from_slice(b"\"}\n");
    let tail_end = to + headless_tail.len() as u64;
    wire.extend_from_slice(&headless_tail);

    // 3. A subsequent genuine oversized RPC response MUST report `has_rpc_id = true`,
    //    proving `after_midline_gap` was reset after Phase 2.
    let mut next_rpc = Vec::new();
    next_rpc.extend_from_slice(b"{\"id\":7,\"result\":\"");
    next_rpc.extend(std::iter::repeat_n(b'r', 180));
    next_rpc.extend_from_slice(b"\"}\n");
    let rpc_end = tail_end + next_rpc.len() as u64;
    wire.extend_from_slice(&next_rpc);

    // 4. And a following plain-text line is delivered normally.
    let plain = b"plain-after-reset\n";
    let plain_end = rpc_end + plain.len() as u64;
    wire.extend_from_slice(plain);

    let events = run_reader(&wire, MAX_LINE, DISCARD_CHUNK).await;
    assert_eq!(
        events,
        vec![
            (
                Output::Oversized {
                    bytes: from,
                    has_rpc_id: true,
                },
                from,
            ),
            (Output::Gap { from, to }, to),
            (
                Output::Oversized {
                    bytes: headless_tail.len() as u64,
                    has_rpc_id: false,
                },
                tail_end,
            ),
            (
                Output::Oversized {
                    bytes: next_rpc.len() as u64,
                    has_rpc_id: true,
                },
                rpc_end,
            ),
            (Output::Line("plain-after-reset".into()), plain_end),
        ]
    );
}
