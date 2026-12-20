use super::*;

/// An append grows the text and moves the mtime on; a truncation, a
/// shorter copy or an older one shows in the signature and is refused.
#[tokio::test]
async fn a_signature_tells_an_append_from_a_rewrite_it_can_see() {
    use std::io::Write;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("t.jsonl");
    std::fs::write(&path, "one\ntwo\n").expect("write");
    let first = file_signature(&path).await.expect("sig");
    assert!(may_have_grown(&first, &first), "unchanged");
    writeln!(std::fs::OpenOptions::new().append(true).open(&path).expect("open"), "three").expect("append");
    let appended = file_signature(&path).await.expect("sig");
    assert!(may_have_grown(&first, &appended), "appended");
    assert!(!may_have_grown(&appended, &first), "shorter");
    std::fs::write(&path, "x\n").expect("rewrite");
    let rewritten = file_signature(&path).await.expect("sig");
    assert!(!may_have_grown(&appended, &rewritten), "rewritten shorter");

    assert!(!may_have_grown("10:2000.5", "12:1000.25"), "an older copy");
    assert!(may_have_grown("10:1000.25", "12:2000.5"));
    assert_eq!(growth("10:1000.25", "12:2000.5"), Some(Growth { bytes: 2, millis: 1000.25 }));
    assert_eq!(growth("10:1000", "10:1000"), Some(Growth { bytes: 0, millis: 0.0 }));
    assert_eq!(growth("12:2000", "10:1000"), None);
    assert!(!may_have_grown("", "12:2000.5"), "no signature to compare");
    assert!(!may_have_grown("10:1000", "garbage"));
}

/// #446: the transcript says `deepseek-v4.1-flash`, the process was asked
/// for `deepseek-v4.1-flash[1m]`, and the composer has to show (and send)
/// the second or the next process is started on the 200k variant.
#[test]
fn the_choice_names_the_long_context_variant_its_process_runs() {
    let recorded = CliChoice {
        model: Nullable(Some("deepseek-v4.1-flash".into())),
        effort: Nullable(Some("high".into())),
        permission: Nullable(Some("plan".into())),
        at: Nullable(Some("2026-10-31T00:00:00.000Z".into())),
    };
    let run = recorded.clone().run_by(Some("deepseek-v4.1-flash[1m]"));
    assert_eq!(run.model.0.as_deref(), Some("deepseek-v4.1-flash[1m]"));
    assert_eq!(
        (run.effort.0.as_deref(), run.permission.0.as_deref(), run.at.0.as_deref()),
        (Some("high"), Some("plan"), Some("2026-10-31T00:00:00.000Z")),
        "the rest is the transcript's"
    );
    assert_eq!(
        recorded.clone().run_by(Some("glm-5[1m]")).model.0.as_deref(),
        Some("deepseek-v4.1-flash"),
        "a process of another model says nothing about this one"
    );
    assert_eq!(recorded.run_by(None).model.0.as_deref(), Some("deepseek-v4.1-flash"));
}

/// The mode is read from the newest turn that has an opinion on it, and a
/// turn that records none settles the question: an older entry's mode may
/// be one the session narrowed away from.
#[tokio::test]
async fn only_the_newest_permission_reading_counts() {
    use std::io::Write;

    async fn choice_of(lines: &[&str]) -> CliChoice {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("t.jsonl");
        let mut file = std::fs::File::create(&path).expect("create");
        for line in lines {
            writeln!(file, "{line}").expect("write");
        }
        CliChoice::read_back(
            &path,
            &["\"type\":\"assistant\"", "\"type\":\"user\""],
            |entry| {
                if entry.get("type").and_then(serde_json::Value::as_str) != Some("assistant") {
                    return None;
                }
                Some((
                    entry
                        .get("message")
                        .and_then(|message| message.get("model"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                    entry.get("effort").and_then(serde_json::Value::as_str).map(str::to_owned),
                ))
            },
            |entry| {
                if entry.get("type").and_then(serde_json::Value::as_str) != Some("user") {
                    return None;
                }
                Some(entry.get("permissionMode").and_then(serde_json::Value::as_str).map(str::to_owned))
            },
        )
        .await
        .expect("choice")
    }

    let newest = choice_of(&[
        r#"{"type":"user","timestamp":"1","permissionMode":"bypassPermissions","message":{"content":[{"type":"text","text":"go"}]}}"#,
        r#"{"type":"assistant","timestamp":"2","message":{"model":"opus"},"effort":"high"}"#,
        r#"{"type":"user","timestamp":"3","permissionMode":"plan","message":{"content":[{"type":"text","text":"again"}]}}"#,
    ])
    .await;
    assert_eq!(newest.permission.0.as_deref(), Some("plan"));
    assert_eq!((newest.model.0.as_deref(), newest.effort.0.as_deref()), (Some("opus"), Some("high")));

    // The same transcript from a CLI that stopped recording the field after
    // its first turn: the old `bypassPermissions` must not stand in.
    let stale = choice_of(&[
        r#"{"type":"user","timestamp":"1","permissionMode":"bypassPermissions","message":{"content":[{"type":"text","text":"go"}]}}"#,
        r#"{"type":"assistant","timestamp":"2","message":{"model":"opus"},"effort":"high"}"#,
        r#"{"type":"user","timestamp":"3","message":{"content":[{"type":"text","text":"again"}]}}"#,
    ])
    .await;
    assert_eq!(stale.permission.0, None);
}

/// A row with nothing driving it, so the transcript heuristic is all there is.
fn row(status: SessionStatus) -> SessionSummary {
    SessionSummary {
        pinned: false,
        id: "s".into(),
        source: Source::Claude,
        scope: SessionScope::Owned,
        server: "default".into(),
        title: "t".into(),
        cwd: Nullable(None),
        repo_key: Nullable(None),
        git_branch: Nullable(None),
        updated_at: String::new(),
        created_at: String::new(),
        size_bytes: 0,
        file_path: String::new(),
        status,
        activity: SessionActivity::from_status(status),
        resident: Nullable(None),
        claude_root: None,
        acp_agent: None,
        agent_name: None,
        account_id: None,
        attention_at: Nullable(None),
        unread: false,
        unread_count: 0,
        asking: false,
        children: Vec::new(),
        parent_id: Nullable(None),
    }
}

fn resident(phase: ResidentPhase, queued: u32, background: u32) -> ResidentInfo {
    ResidentInfo {
        phase,
        queued,
        queued_messages: Vec::new(),
        background,
        tasks: Vec::new(),
        awaiting_background: false,
        stalled: false,
        turn_started_at: Nullable(None),
        asking: false,
        turbo: None,
        permission_mode: None,
        requested_permission_mode: None,
        scheduled: None,
    }
}

/// The contradiction this whole field exists to settle.
///
/// `claude_activity_status` reads the tail of the transcript, and a turn
/// whose recent writing is all sidechain — an agent thirty seconds into a
/// half-hour of subagent work — ends on an assistant `text` block and is
/// read as `waiting`. The driver holds the process and knows better, so it
/// is the driver that is believed.
#[test]
fn a_working_resident_outranks_what_the_transcript_looks_like() {
    let mut summary = row(SessionStatus::Waiting);
    apply_driver(&mut summary, Some(&resident(ResidentPhase::Working, 0, 0)), true, None);
    assert_eq!(summary.activity, SessionActivity::Working);
    assert_eq!(summary.status, SessionStatus::Running, "the driver wins");
    assert_eq!(summary.resident.as_ref().map(|r| r.phase), Some(ResidentPhase::Working));
}

/// The launch window, which is exactly when a user is most likely to look.
#[test]
fn a_starting_resident_is_already_working() {
    let mut summary = row(SessionStatus::Idle);
    apply_driver(&mut summary, Some(&resident(ResidentPhase::Starting, 1, 0)), false, None);
    assert_eq!(summary.activity, SessionActivity::Working);
    assert_eq!(summary.status, SessionStatus::Running);
}

/// The reported bug: a message queued behind a turn had nowhere to show up,
/// so the session read as finished and the message looked lost.
#[test]
fn a_queue_behind_an_idle_process_is_not_an_idle_session() {
    let mut summary = row(SessionStatus::Waiting);
    apply_driver(&mut summary, Some(&resident(ResidentPhase::Idle, 2, 0)), false, None);
    assert_eq!(summary.activity, SessionActivity::Queued);
    assert_eq!(summary.status, SessionStatus::Running, "something is still going to happen");
    assert_eq!(summary.resident.as_ref().map(|r| r.queued), Some(2));
}

/// Background work outlives its turn, and is the one kind of work that must
/// *not* read as a turn in flight: the composer is open, and a message sent
/// now goes straight in.
#[test]
fn background_work_is_its_own_answer() {
    let mut summary = row(SessionStatus::Waiting);
    apply_driver(&mut summary, Some(&resident(ResidentPhase::Idle, 0, 3)), false, None);
    assert_eq!(summary.activity, SessionActivity::Background);
    assert_eq!(summary.status, SessionStatus::Waiting, "corrected upwards only");
}

/// A genuinely idle resident leaves the transcript to say what kind of idle
/// it is: "waiting on you" is a distinction the driver cannot make.
#[test]
fn an_idle_resident_does_not_overwrite_the_transcripts_answer() {
    for status in [SessionStatus::Idle, SessionStatus::Waiting] {
        let mut summary = row(status);
        apply_driver(&mut summary, Some(&resident(ResidentPhase::Idle, 0, 0)), false, None);
        assert_eq!(summary.activity, SessionActivity::Idle);
        assert_eq!(summary.status, status);
    }
}

/// Without a resident, a question the transcript ends on only asks while
/// nothing is running: a run in flight is not blocked on the user however
/// the file reads.
#[test]
fn a_question_read_off_a_transcript_only_asks_while_nothing_is_in_flight() {
    for (injecting, asking) in [(true, false), (false, true)] {
        let mut summary = row(SessionStatus::Waiting);
        summary.asking = true;
        apply_driver(&mut summary, None, injecting, None);
        assert_eq!(summary.asking, asking, "{:?} with injecting={injecting}", summary.activity);
    }
}

/// With one, the resident decides — and claude asks mid-turn, so the case
/// that matters is a *working* resident holding a question open. The rule
/// above would hide exactly that one; a resident that holds nothing open
/// is not asking, whatever the transcript's tail looks like.
#[test]
fn a_resident_holding_a_question_open_is_asking_while_its_turn_is_in_flight() {
    for (phase, queued, background, holding, asking) in [
        (ResidentPhase::Working, 0, 0, true, true),
        (ResidentPhase::Working, 2, 0, true, true),
        (ResidentPhase::Working, 0, 0, false, false),
        (ResidentPhase::Idle, 1, 0, false, false),
        (ResidentPhase::Idle, 0, 0, false, false),
        (ResidentPhase::Idle, 0, 2, false, false),
    ] {
        let mut summary = row(SessionStatus::Waiting);
        summary.asking = true;
        let resident = ResidentInfo {
            asking: holding,
            turbo: None,
            ..resident(phase, queued, background)
        };
        apply_driver(&mut summary, Some(&resident), phase == ResidentPhase::Working, None);
        assert_eq!(
            summary.asking, asking,
            "{phase:?} queued={queued} background={background} holding={holding}"
        );
    }
    let mut working = row(SessionStatus::Waiting);
    apply_driver(
        &mut working,
        Some(&ResidentInfo {
            asking: true,
            ..resident(ResidentPhase::Working, 0, 0)
        }),
        true,
        None,
    );
    assert_eq!(
        (working.activity, working.status, working.asking),
        (SessionActivity::Working, SessionStatus::Running, true),
        "still working, and asking"
    );
}

/// Codex has no residents, so its runs are the only driver signal there is.
#[test]
fn a_run_in_flight_counts_as_working_without_a_resident() {
    let mut summary = row(SessionStatus::Idle);
    summary.source = Source::Codex;
    apply_driver(&mut summary, None, true, None);
    assert_eq!(summary.activity, SessionActivity::Working);
    assert_eq!(summary.status, SessionStatus::Running);
    assert!(summary.resident.as_ref().is_none());
}

/// A killed Codex process may never append `turn_aborted`, leaving a recent
/// `task_started` as the transcript's last word. The process the driver just
/// reaped is stronger evidence than that stale tail.
#[test]
fn a_finished_codex_run_outranks_its_stale_running_tail() {
    let mut summary = row(SessionStatus::Running);
    summary.source = Source::Codex;
    summary.updated_at = "2026-09-11T10:00:00.000Z".into();
    apply_driver(&mut summary, None, false, Some("2026-09-11T10:00:01.000Z"));
    assert_eq!(summary.activity, SessionActivity::Idle);
    assert_eq!(summary.status, SessionStatus::Waiting, "the composer is released after the process exits");
}

/// The finish record describes only remote-hand's last run. If the rollout
/// changed later, Codex may now be running in a terminal and the transcript
/// must regain the deciding vote.
#[test]
fn a_newer_codex_tail_outranks_an_old_finish_record() {
    let mut summary = row(SessionStatus::Running);
    summary.source = Source::Codex;
    summary.updated_at = "2026-09-11T10:00:02.000Z".into();
    apply_driver(&mut summary, None, false, Some("2026-09-11T10:00:01.000Z"));
    assert_eq!(summary.activity, SessionActivity::Working);
    assert_eq!(summary.status, SessionStatus::Running, "a newer external process still blocks sending");
}

/// A session nobody here drives is described by its transcript alone, and
/// `waiting` is not work.
#[test]
fn an_undriven_row_falls_back_to_its_status() {
    for (status, activity) in [
        (SessionStatus::Running, SessionActivity::Working),
        (SessionStatus::Waiting, SessionActivity::Idle),
        (SessionStatus::Idle, SessionActivity::Idle),
    ] {
        let mut summary = row(status);
        apply_driver(&mut summary, None, false, None);
        assert_eq!(summary.activity, activity, "{status:?}");
        assert_eq!(summary.status, status, "nothing to correct it with");
    }
}

/// The snapshot is keyed the way the registry is: every map by
/// [`SessionRef::scoped_key`], both sources alike.
#[test]
fn a_driver_snapshot_is_read_by_the_keys_it_was_built_with() {
    let server = ServerId::new("alice").expect("a valid server name");
    let states = DriverStates::new(
        server.clone(),
        HashMap::from([(
            SessionRef::new(server.clone(), Source::Claude, "s").scoped_key(),
            resident(ResidentPhase::Working, 0, 0),
        )]),
        HashSet::from([SessionRef::new(server.clone(), Source::Codex, "c").scoped_key()]),
        HashMap::new(),
    );
    assert!(states.resident(Source::Claude, "s").is_some());
    assert!(states.resident(Source::Codex, "s").is_none(), "the sources share no key");
    assert!(states.injecting(Source::Codex, "c"));
    assert!(!states.injecting(Source::Claude, "c"));

    // A snapshot another server took is not this one's to read.
    let elsewhere = DriverStates::new(
        ServerId::new("bob").expect("a valid server name"),
        states.residents.clone(),
        states.running.clone(),
        HashMap::new(),
    );
    assert!(elsewhere.resident(Source::Claude, "s").is_none());
    assert!(!elsewhere.injecting(Source::Codex, "c"));

    let mut rows = vec![row(SessionStatus::Waiting)];
    states.apply(&TranscriptSources::default(), &mut rows);
    assert_eq!(rows[0].activity, SessionActivity::Working);
}

#[test]
fn a_scope_filter_admits_exactly_what_it_names() {
    assert!(ScopeFilter::default() == ScopeFilter::Owned, "the sidebar's view is the default");
    assert!(ScopeFilter::Owned.admits(SessionScope::Owned));
    assert!(!ScopeFilter::Owned.admits(SessionScope::External));
    assert!(ScopeFilter::External.admits(SessionScope::External));
    assert!(!ScopeFilter::External.admits(SessionScope::Owned));
    assert!(ScopeFilter::All.admits(SessionScope::Owned) && ScopeFilter::All.admits(SessionScope::External));
}

/// The two fields the composer reads to tell a setting waiting to apply from
/// one in force are spelled as a client reads them, and are absent — not
/// `null` — from a row with nothing to say, so the bytes of every row from an
/// engine that says nothing stay what they were.
#[test]
fn the_running_mode_and_scheduled_work_are_on_the_row_only_when_known() {
    let mut known = resident(ResidentPhase::Idle, 0, 0);
    known.permission_mode = Some("default".into());
    known.requested_permission_mode = Some("auto".into());
    known.scheduled = Some(2);
    let wire = serde_json::to_value(&known).unwrap();
    assert_eq!(wire["permissionMode"], "default");
    assert_eq!(wire["requestedPermissionMode"], "auto");
    assert_eq!(wire["scheduled"], 2);
    assert_eq!(serde_json::from_value::<ResidentInfo>(wire).unwrap(), known);

    let unknown = serde_json::to_value(resident(ResidentPhase::Idle, 0, 0)).unwrap();
    assert!(unknown.get("permissionMode").is_none(), "{unknown}");
    assert!(unknown.get("requestedPermissionMode").is_none(), "{unknown}");
    assert!(unknown.get("scheduled").is_none(), "{unknown}");
    assert_eq!(
        serde_json::from_value::<ResidentInfo>(unknown).unwrap(),
        resident(ResidentPhase::Idle, 0, 0)
    );
}
