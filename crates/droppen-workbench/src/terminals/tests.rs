use super::*;

/// A registry on a throwaway home and instance.
fn registry(home: &Path, instance: &str) -> Arc<Registry> {
    let paths = Arc::new(Paths::new(home.to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), instance).expect("instance name");
    dirs.create().expect("create instance dirs");
    Registry::new(paths, Arc::new(dirs))
}

#[test]
fn partial_characters_survive_a_split_read() {
    // "é" is two bytes; feed them one read apart.
    let mut carry = vec![0xc3];
    assert_eq!(carry.take_utf8(), "");
    carry.push(0xa9);
    assert_eq!(carry.take_utf8(), "é");
    assert!(carry.is_empty());

    // Genuinely invalid bytes become one replacement character each.
    let mut carry = vec![b'a', 0xff, b'b'];
    assert_eq!(carry.take_utf8(), "a\u{fffd}b");
}

#[test]
fn the_replay_buffer_keeps_its_tail() {
    let mut text = "abcdef".to_string();
    text.truncate_front(4);
    assert_eq!(text, "cdef");

    // "aéb" is four bytes; a cap of two lands inside the two-byte "é".
    let mut text = "aéb".to_string();
    text.truncate_front(2);
    assert_eq!(text, "b", "a boundary-crossing cut moves forward, it does not corrupt");

    // A cap that happens to land on a boundary keeps everything after it.
    let mut text = "aéb".to_string();
    text.truncate_front(3);
    assert_eq!(text, "éb");
}

#[test]
fn the_harness_variables_are_stripped() {
    std::env::set_var("CLAUDECODE", "1");
    std::env::set_var("CLAUDE_CONFIG_DIR", "/nope");
    std::env::set_var("ANTHROPIC_API_KEY", "sk-ant-nope");
    std::env::set_var("DROPPEN_TERMINAL_KEEP", "kept");

    let env = terminal_env();
    assert!(!env.contains_key("CLAUDECODE"));
    assert!(!env.contains_key("CLAUDE_CONFIG_DIR"));
    assert!(!env.contains_key("ANTHROPIC_API_KEY"));
    assert_eq!(env.get("DROPPEN_TERMINAL_KEEP").map(String::as_str), Some("kept"));
    assert_eq!(env.get("TERM").map(String::as_str), Some(TERM));
}

/// A tool the first-run guide found after the server started is on the
/// `PATH` of the next terminal, with no restart (`setup`).
#[test]
fn a_new_terminal_gets_the_children_s_path() {
    let _guard = droppen_base::process_env::ChildPathGuard::take();
    let dir = tempfile::tempdir().expect("tempdir");
    // A superset of what was there, so a test running beside this one
    // still finds everything it would have.
    let path = format!("{}:{}", droppen_base::process_env::child_path(), dir.path().display());
    droppen_base::process_env::set_child_path(Some(path.clone()));
    assert_eq!(terminal_env().get("PATH"), Some(&path));
}

#[test]
fn a_working_directory_may_not_escape_home() {
    let home = tempfile::tempdir().expect("tempdir");
    let registry = registry(home.path(), "cwd");
    let home_str = home.path().to_string_lossy().into_owned();

    assert_eq!(registry.resolve_safe("").expect("home"), home_str);
    assert_eq!(registry.resolve_safe("~").expect("tilde"), home_str);
    assert_eq!(registry.resolve_safe("~/work").expect("tilde path"), format!("{home_str}/work"));
    assert_eq!(
        registry.resolve_safe(&format!("{home_str}/a/../b")).expect("dotdot"),
        format!("{home_str}/b")
    );
    assert!(registry.resolve_safe("/etc").is_err());
    assert!(registry.resolve_safe(&format!("{home_str}/../elsewhere")).is_err());
}

/// An entry with no shim behind it, for the bookkeeping that does not need
/// one. Everything that *does* is an integration test, because a shim is a
/// second process and the unit-test binary is not the server.
///
/// The outbound receiver comes back with it and must be kept: it is what a
/// link task would be draining, and dropping it turns every [`Entry::tell`]
/// into a discarded `send` — the very failure these tests are about.
fn bare_entry(dir: &Path) -> (Arc<Entry>, mpsc::UnboundedReceiver<Frame>) {
    let (outbound, outbound_rx) = mpsc::unbounded_channel();
    let entry = Arc::new(Entry {
        seq: 0,
        info: Mutex::new(TerminalInfo {
            id: "unit".into(),
            title: "terminal 1".into(),
            cwd: dir.to_string_lossy().into_owned(),
            created_at: "2026-01-01T00:00:00.000Z".into(),
        }),
        replay: Mutex::new(Replay::default()),
        listeners: Mutex::new(Listeners::default()),
        outbound,
        linked: watch::Sender::new(true),
        sidecars: Sidecars::new(dir, "unit"),
        shim_pid: 0,
        shell_pid: AtomicU32::new(0),
        exited: AtomicBool::new(false),
        on_exit: Mutex::new(None),
        cursor: AtomicU64::new(0),
        flushed: AtomicU64::new(0),
        detach: CancellationToken::new(),
        killed: AtomicBool::new(false),
        size_locked: AtomicBool::new(false),
    });
    (entry, outbound_rx)
}

/// The cursor is what a restart resumes from, so how often it is written is
/// the difference between duplicated output and lost output. It lags by up
/// to [`shim::CURSOR_FLUSH_EVERY`], deliberately, and never runs ahead.
#[tokio::test]
async fn the_cursor_file_lags_by_one_flush_interval_and_never_leads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (entry, _outbound) = bare_entry(dir.path());

    // Nothing is written until a whole interval has been consumed.
    entry.advance(shim::CURSOR_FLUSH_EVERY - 1);
    assert_eq!(entry.sidecars.read_cursor().await, 0, "a partial interval is not recorded");

    entry.advance(1);
    assert_eq!(entry.sidecars.read_cursor().await, shim::CURSOR_FLUSH_EVERY);

    // And the record never claims more than has actually been consumed.
    entry.advance(shim::CURSOR_FLUSH_EVERY / 2);
    let recorded = entry.sidecars.read_cursor().await;
    assert_eq!(recorded, shim::CURSOR_FLUSH_EVERY, "still within the same interval");
    assert!(recorded < entry.cursor.load(Ordering::SeqCst), "the cursor file lags rather than leads");

    entry.advance(shim::CURSOR_FLUSH_EVERY);
    assert_eq!(entry.sidecars.read_cursor().await, entry.cursor.load(Ordering::SeqCst));
}

/// A gap is the one thing that moves the cursor without any output being
/// consumed, and it is written out immediately: what was lost must not be
/// asked for again after a restart.
#[tokio::test]
async fn a_gap_jumps_the_cursor_and_records_it_at_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (entry, _outbound) = bare_entry(dir.path());
    let mut carry = Vec::new();

    entry.advance(10);
    let frame = Frame::json(proto::GAP, &proto::Gap { from: 10, to: 4106 });
    assert!(matches!(entry.ingest(frame, &mut carry, None), Ingested::Repaint));

    assert_eq!(entry.cursor.load(Ordering::SeqCst), 4106);
    assert_eq!(
        entry.sidecars.read_cursor().await,
        4106,
        "a gap is recorded without waiting for a flush interval"
    );
    entry.flush();
    let replay = entry.replay.lock().expect("replay");
    assert!(
        replay.buffer.contains("output gap: 4096 bytes lost"),
        "the loss is visible: {:?}",
        replay.buffer
    );
}

/// A repaint is not part of the output stream: it must not move the cursor,
/// or the bytes it stands in for would never be asked for again.
#[tokio::test]
async fn a_snapshot_repaints_without_consuming_output() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (entry, _outbound) = bare_entry(dir.path());
    let mut carry = Vec::new();

    let frame = Frame::raw(proto::OUTPUT, b"hello".to_vec());
    assert!(matches!(entry.ingest(frame, &mut carry, None), Ingested::Data));
    assert_eq!(entry.cursor.load(Ordering::SeqCst), 5);

    let frame = Frame::raw(proto::SNAPSHOT, b"\x1b[H\x1b[Jhello".to_vec());
    assert!(matches!(entry.ingest(frame, &mut carry, None), Ingested::Repaint));
    assert_eq!(entry.cursor.load(Ordering::SeqCst), 5, "a repaint is not output");
}

/// A terminal whose link is down is indistinguishable from a healthy one at
/// the sending end, because an unbounded channel accepts a keystroke whether
/// or not anything will ever drain it. The link flag is the only thing that
/// can tell a client apart.
#[tokio::test]
async fn a_link_that_goes_down_stops_pretending_keystrokes_arrive() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (entry, mut outbound) = bare_entry(dir.path());
    let attachment = entry.attach();

    assert!(attachment.is_linked(), "an entry is born holding a link");
    assert!(attachment.write("ls\r"), "a keystroke on a live link is delivered");
    assert!(outbound.try_recv().is_ok(), "and really was queued for the shim");

    // What `LinkTask::run` does the moment it falls out of its inner loop, before
    // it starts backing off inside `relink`.
    entry.set_linked(false);
    assert!(!attachment.is_linked());
    assert!(!attachment.write("ls\r"), "a keystroke into a dead link is reported, not swallowed");
    assert!(
        outbound.try_recv().is_ok(),
        "it is still queued, because a reconnect a second later should deliver it"
    );

    entry.set_linked(true);
    assert!(attachment.write("ls\r"), "and a relink makes the terminal usable again");
}

/// A client told the terminal is unreachable has to hear when it stops being,
/// or the note becomes a lie that outlives the problem it described.
#[tokio::test]
async fn a_relink_wakes_the_clients_that_were_told_the_link_was_down() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (entry, _outbound) = bare_entry(dir.path());
    let attachment = entry.attach();
    let mut changes = attachment.link_changes();

    entry.set_linked(false);
    changes.changed().await.expect("the entry outlives its attachment");
    assert!(!*changes.borrow_and_update());

    // A failed retry inside `relink` is not news: a terminal that was down
    // and is still down must not blink at the client once a second.
    entry.set_linked(false);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), changes.changed()).await.is_err(),
        "a link that was already down wakes nobody"
    );

    entry.set_linked(true);
    changes.changed().await.expect("the entry outlives its attachment");
    assert!(*changes.borrow_and_update(), "the client learns the terminal is usable again");
}

/// An attachment's replay followed by everything already on its queue.
fn everything_sent(attachment: &mut Attachment) -> String {
    let mut seen = attachment.replay.clone();
    while let Ok(chunk) = attachment.rx.try_recv() {
        match chunk {
            Chunk::Data(data) => seen.push_str(&data),
            Chunk::TooSlow => panic!("a client this small is never too slow"),
        }
    }
    seen
}

/// A client that attaches while output waits out the coalescing interval
/// gets each byte exactly once: the pending output is flushed into the
/// replay at attach, and the flush at the end of the interval must not send
/// it a second time.
#[tokio::test]
async fn an_attach_mid_interval_gets_each_byte_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (entry, _outbound) = bare_entry(dir.path());

    entry.push_pending("one ");
    entry.flush();
    // Held back: within an interval of the last flush.
    entry.push_pending("two ");
    let mut attachment = entry.attach();
    // The interval ends.
    entry.flush();
    entry.push_pending("three");
    entry.flush();

    let seen = everything_sent(&mut attachment);
    assert_eq!(seen, "one two three", "the replay and the queue together hold the stream once");
}

/// The other half of the same race, which only a second thread can reach:
/// a flush that landed between an attach's read of the replay and its
/// registration went to every client but that one, and was lost to it.
#[test]
fn attaches_racing_the_flushes_see_the_stream_whole() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (entry, _outbound) = bare_entry(dir.path());
    let producer = {
        let entry = entry.clone();
        std::thread::spawn(move || {
            // About 24 KiB in all, inside BUFFER_CAP, so the replay never
            // drops its front and every client must end up with all of it.
            for n in 0..5_000 {
                entry.push_pending(&format!("{n},"));
                if n % 3 == 0 {
                    entry.flush();
                }
            }
            entry.flush();
        })
    };
    let mut attachments = Vec::new();
    while !producer.is_finished() && attachments.len() < 500 {
        attachments.push(entry.attach());
        std::thread::yield_now();
    }
    producer.join().expect("the producer");

    let whole = entry.replay.lock().expect("replay").buffer.clone();
    for (n, mut attachment) in attachments.into_iter().enumerate() {
        let seen = everything_sent(&mut attachment);
        assert!(seen == whole, "client {n} saw {} bytes of a {}-byte stream", seen.len(), whole.len());
    }
}

/// A burst of output that is all there at once must not cut off a client
/// that takes every chunk as soon as it gets the chance. Here it is 6 MiB
/// already queued on the link, in the largest frames a shim sends, with
/// the client on the same thread as the link task, which is where it
/// stood when its process had been waiting for the CPU.
#[tokio::test]
async fn a_burst_does_not_cut_off_a_client_that_keeps_up() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (entry, outbound) = bare_entry(dir.path());
    let mut attachment = entry.attach();
    const BURST: usize = 6 * 1024 * 1024;
    let frames = (0..BURST / (256 * 1024))
        .map(|_| Frame::raw(proto::OUTPUT, vec![b'y'; 256 * 1024]))
        .collect();
    let (link, _queued) = client::Link::preloaded(frames).expect("a preloaded link");
    tokio::spawn(
        LinkTask {
            registry: Weak::new(),
            id: "unit".into(),
            entry: entry.clone(),
            link,
            outbound,
            on_data: None,
            carry: Vec::new(),
        }
        .run(),
    );

    let mut seen = 0;
    while seen < BURST {
        match tokio::time::timeout(Duration::from_secs(5), attachment.next_chunk())
            .await
            .expect("the burst arrives")
        {
            Some(Chunk::Data(data)) => seen += data.len(),
            Some(Chunk::TooSlow) => panic!("a client taking every chunk as it came was cut off after {seen} bytes"),
            None => panic!("the stream ended after {seen} bytes"),
        }
    }
    entry.detach.cancel();
}

/// How a [`stand_in_shim`]'s shell ends.
enum ShellEnd {
    /// On a `k` frame, the way a real shim ends it: tombstone first and `x`
    /// frame second, but with this long between the two. That gap is what a
    /// busy machine produces, here with a fixed length. `None` never sends
    /// the frame at all.
    Killed(Option<Duration>),
    /// On its own, right after the hello: tombstone, last output, `x`.
    Exits,
}

/// A stand-in shim on `sidecars`' socket, minding a shell it says is
/// `shell_pid` and that ends as `end` says.
///
/// Nothing here signals anything. Pass pid 0 when no real process should
/// be reachable through the entry at all.
fn stand_in_shim(sidecars: &Sidecars, shell_pid: u32, end: ShellEnd) {
    sidecars.ensure_socket_dir().expect("the shim socket directory");
    let listener = tokio::net::UnixListener::bind(sidecars.socket()).expect("bind the shim socket");
    let tombstone = sidecars.exit();
    let bury = move || {
        let record = proto::Tombstone {
            exit_code: -1,
            at: "2026-01-01T00:00:00.000Z".into(),
        };
        std::fs::write(&tombstone, serde_json::to_vec(&record).expect("encode")).expect("write the tombstone");
    };
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("the server dials in");
        let (mut reader, mut writer) = stream.into_split();
        let hello = proto::read_frame(&mut reader).await.expect("read the hello").expect("a hello");
        assert_eq!(hello.kind, proto::HELLO);
        let reply = Frame::json(proto::HELLO, &proto::Hello2 { shell_pid, total: 0 });
        proto::write_frame(&mut writer, &reply).await.expect("answer the hello");
        let announce = match end {
            ShellEnd::Exits => {
                bury();
                Duration::ZERO
            }
            ShellEnd::Killed(announce) => {
                loop {
                    match proto::read_frame(&mut reader).await {
                        Ok(Some(frame)) if frame.kind == proto::KILL => break,
                        Ok(Some(_)) => continue,
                        _ => return,
                    }
                }
                bury();
                let Some(delay) = announce else {
                    // The link stays open and nothing more is said.
                    std::future::pending::<()>().await;
                    return;
                };
                delay
            }
        };
        tokio::time::sleep(announce).await;
        let _ = proto::write_frame(&mut writer, &Frame::raw(proto::OUTPUT, b"bye\r\n".to_vec())).await;
        let _ = proto::write_frame(&mut writer, &Frame::json(proto::EXIT, &proto::Exit { code: -1 })).await;
    });
}

/// A terminal on a [`stand_in_shim`] that ends as `end` says, with one client
/// attached. Neither of its pids reaches a real process.
async fn terminal_with_a_client(home: &Path, end: ShellEnd) -> (Arc<Registry>, String, Attachment) {
    terminal_with_pids(home, 0, 0, end).await
}

/// [`terminal_with_a_client`], with the shell and shim pids the entry will
/// believe in.
async fn terminal_with_pids(home: &Path, shell_pid: u32, shim_pid: u32, end: ShellEnd) -> (Arc<Registry>, String, Attachment) {
    let registry = registry(home, "kill");
    // A fresh id each time: the socket is named after it, and may sit in a
    // directory every test in this process shares.
    let id = uuid::Uuid::new_v4().to_string();
    let sidecars = Sidecars::new(registry.instance.pty_shims(), &id);
    stand_in_shim(&sidecars, shell_pid, end);
    let link = client::connect(&sidecars.socket(), 0).await.expect("link to the stand-in shim");
    let info = TerminalInfo {
        id: id.clone(),
        title: "terminal 1".into(),
        cwd: home.to_string_lossy().into_owned(),
        created_at: "2026-01-01T00:00:00.000Z".into(),
    };
    let (entry, outbound) = registry.register(info, 0, sidecars, shim_pid, &link, None);
    start_link(Arc::downgrade(&registry), entry, link, outbound, None, Vec::new());
    let attachment = registry.attach(&id).expect("attachable");
    (registry, id, attachment)
}

/// Everything a client is sent up to and including the exit note.
async fn read_through_the_exit_note(attachment: &mut Attachment, within: Duration) -> String {
    let deadline = Instant::now() + within;
    let mut seen = String::new();
    while !seen.contains(EXIT_NOTE) {
        match tokio::time::timeout_at(deadline, attachment.next_chunk()).await {
            Ok(Some(Chunk::Data(data))) => seen.push_str(&data),
            Ok(other) => panic!("the stream ended without the exit note ({other:?}); saw {seen:?}"),
            Err(_) => panic!("no exit note within {within:?}; saw {seen:?}"),
        }
    }
    seen
}

/// The shim writes its tombstone, then drains the pty, then sends `x`. A
/// reaper that cuts the link on the tombstone would leave without noting the
/// exit, and the client would wait for a note that never comes; here that
/// gap is a fixed 300 ms, well past the reaper's 25 ms poll.
#[tokio::test]
async fn a_kill_waits_for_the_exit_frame_that_trails_the_tombstone() {
    let home = tempfile::tempdir().expect("tempdir");
    let (registry, id, mut attachment) = terminal_with_a_client(home.path(), ShellEnd::Killed(Some(Duration::from_millis(300)))).await;

    assert!(registry.kill_terminal(&id));
    let seen = read_through_the_exit_note(&mut attachment, Duration::from_secs(5)).await;
    assert_eq!(
        seen,
        format!("bye\r\n{EXIT_NOTE}"),
        "the shell's last output reaches the client, and then the note"
    );
}

/// A shim that never sends `x` cannot keep the note from a client either:
/// when the reaper stops waiting and cuts the link, the cut notes the exit.
#[tokio::test]
async fn a_killed_terminal_whose_shim_never_announces_still_tells_its_clients() {
    let home = tempfile::tempdir().expect("tempdir");
    let (registry, id, mut attachment) = terminal_with_a_client(home.path(), ShellEnd::Killed(None)).await;

    assert!(registry.kill_terminal(&id));
    let seen = read_through_the_exit_note(&mut attachment, EXIT_FRAME_GRACE + Duration::from_secs(5)).await;
    assert_eq!(seen, EXIT_NOTE);
}

/// A detach on shutdown must not note an exit: the shell is still running,
/// and the next server adopts it.
#[tokio::test]
async fn a_shutdown_detach_tells_clients_nothing() {
    let home = tempfile::tempdir().expect("tempdir");
    let (registry, _id, mut attachment) = terminal_with_a_client(home.path(), ShellEnd::Killed(None)).await;

    assert_eq!(registry.shutdown_all(), 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), attachment.next_chunk()).await.is_err(),
        "no exit note for a shell that lives on"
    );
}

/// A process this test owns, in a process group of its own, standing in
/// for whatever reused a dead terminal's pid.
fn bystander() -> std::process::Child {
    use std::os::unix::process::CommandExt;
    std::process::Command::new("sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .expect("spawn a bystander")
}

/// Whether a bystander is still running, allowing a signal sent a moment
/// ago the time to land.
fn untouched(child: &mut std::process::Child) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(300);
    while std::time::Instant::now() < deadline {
        if child.try_wait().expect("try_wait").is_some() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Closing a terminal that has already exited, within the [`REAP_AFTER`]
/// window its clients get to read the note in, must start no reaper: the
/// reaper would wait for a tombstone the link task has already swept, then
/// `SIGKILL` the dead shell's process group and `SIGTERM` the shim pid,
/// either of which may by then belong to an unrelated process. Here both
/// pids name live bystanders, and [`Entry::signal_directly`] — which is what
/// [`Registry::kill_all`] uses — makes any signal show at once.
#[tokio::test]
async fn closing_a_terminal_that_already_exited_signals_nobody() {
    let home = tempfile::tempdir().expect("tempdir");
    let mut shell = bystander();
    let mut shim = bystander();
    let (registry, id, mut attachment) = terminal_with_pids(home.path(), shell.id(), shim.id(), ShellEnd::Exits).await;
    read_through_the_exit_note(&mut attachment, Duration::from_secs(5)).await;

    assert!(registry.kill_terminal(&id), "a finished tab that is still listed for its note closes");
    assert!(!registry.kill_terminal(&id), "and is gone once it has");
    let reaping = !registry.dying.lock().expect("dying").is_empty();
    registry.kill_all();

    let (shell_ok, shim_ok) = (untouched(&mut shell), untouched(&mut shim));
    for child in [&mut shell, &mut shim] {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert!(shell_ok, "the dead shell's process group was signalled");
    assert!(shim_ok, "the dead terminal's shim pid was signalled");
    assert!(!reaping, "no reaper for a process that is already gone");
}

#[test]
fn the_default_title_counts_terminals() {
    assert_eq!(default_title(None, 3), "terminal 3");
    assert_eq!(default_title(Some("   "), 3), "terminal 3");
    assert_eq!(default_title(Some("  build  "), 3), "build");
}
