use super::*;
use droppen_sessions::Source;

/// The control-socket failure names `open` as the server was run, and
/// says exactly what it always did under the old name.
#[test]
fn the_control_socket_failure_names_open_as_the_server_was_run() {
    use droppen_base::program::Name;
    assert_eq!(
        control_socket_failure(Name::Droppen),
        "cannot listen on the control socket; `droppen open` will not work"
    );
    assert_eq!(
        control_socket_failure(Name::Legacy),
        "cannot listen on the control socket; `remote-hand-server open` will not work"
    );
}

/// The server's link host renews the push (VAPID) keypair, and a renewal
/// the state database refuses fails and leaves the keypair as it was:
/// what the link's retry counts on
/// (`agent::link::tests::the_push_keys_are_renewed_again_after_a_failure_without_a_restart`).
#[tokio::test]
async fn the_push_link_host_renews_the_vapid_keys_and_fails_when_refused() {
    use droppen_agent::link::LinkHost;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "agentlink");
    let old = droppen_notify::push::store::vapid_public(&paths).await.unwrap();
    let db = droppen_instance::db::at(paths.instance_db());
    db.write(|tx| {
        tx.execute_batch("CREATE TRIGGER refuse_push BEFORE UPDATE ON kv WHEN NEW.scope = 'push' BEGIN SELECT RAISE(ABORT, 'refused (test)'); END;")
    })
    .unwrap();
    assert!(PushLinkHost.renew_push_keys(&paths).await.is_err(), "refused");
    assert_eq!(droppen_notify::push::store::vapid_public(&paths).await.unwrap(), old);
    db.write(|tx| tx.execute_batch("DROP TRIGGER refuse_push")).unwrap();
    PushLinkHost.renew_push_keys(&paths).await.expect("renewed");
    assert_ne!(droppen_notify::push::store::vapid_public(&paths).await.unwrap(), old, "a new push key");
}

/// Each CLI is registered twice, for its transcripts and for its runs, in
/// two functions here. A CLI in one and not the other would list sessions
/// nothing can drive, or drive sessions nothing lists, and both lists are
/// in [`Source`]'s order.
#[test]
fn every_provider_is_registered_with_its_transcripts() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), "providers-test").expect("valid name");
    dirs.create().expect("instance dirs");
    let accounts = Arc::new(droppen_accounts::store::AccountsStore::new(paths.clone(), logins()));
    let quota = Arc::new(droppen_accounts::quota::QuotaCache::new(paths.clone(), crate::app::logins()));
    let decoration = NotifyDecoration::new(paths.clone(), dirs.clone());
    let providers = ProviderRegistry::new(InjectionRegistry::new(paths, &dirs, accounts, quota, decoration), register_providers);

    let transcripts: Vec<Source> = transcript_sources().iter().map(|reader| reader.source()).collect();
    assert_eq!(providers.sources().collect::<Vec<_>>(), transcripts);
    assert_eq!(
        transcripts,
        [Source::Claude, Source::Codex, Source::Agy, Source::Acp],
        "every source has both"
    );
}

/// A session's Claude root is found by Claude Code's reader alone: with a
/// session in the user's own Claude root, no other CLI's reader names one.
#[tokio::test]
async fn only_claude_code_s_reader_finds_a_claude_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(dir.path().to_path_buf());
    let project = droppen_provider_claude_code::claude_roots::ClaudeRoots::of(&paths)
        .projects_dir(droppen_instance::paths::ClaudeRoot::Local)
        .join("-w");
    std::fs::create_dir_all(&project).expect("project dir");
    std::fs::write(project.join("local.jsonl"), "{}\n").expect("transcript");
    for reader in transcript_sources().iter() {
        let root = (reader.source() == Source::Claude).then_some(droppen_instance::paths::ClaudeRoot::Local);
        assert_eq!(reader.find_root(&paths, "local").await, root, "{:?}", reader.source());
    }
}

/// An ownership row is written with its own CLI's step after it: the
/// writer takes the row's source from the reader whose step it runs, so a
/// Codex row always comes with the thread's claim, and no other CLI's row
/// writes one. Each reader's own `record_owned` is the same writer.
#[tokio::test]
async fn every_cli_records_ownership_with_its_own_step() {
    use droppen_sessions::owned_sessions::{self, OwnedSessions};
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let claimed = |id: &str| paths.codex_claims_dir().join(id).exists();

    for reader in transcript_sources().iter() {
        let id = format!("{}-a", reader.source().as_str());
        OwnedSessions::record(&paths, reader, &id).await.expect("record");
        assert_eq!(
            claimed(&id),
            reader.source() == Source::Codex,
            "{} runs its own step",
            reader.source().as_str()
        );
    }
    droppen_provider_claude_code::sessions::claude::ClaudeCodeSessions
        .record_owned(&paths, "claude-b")
        .await
        .expect("record");
    droppen_provider_codex::sessions::codex::CodexSessions
        .record_owned(&paths, "codex-b")
        .await
        .expect("record");

    let owned = owned_sessions::read(&paths).await;
    assert_eq!(owned.ids(Source::Codex).collect::<Vec<_>>(), ["codex-a", "codex-b"]);
    assert!(owned.ids(Source::Codex).all(claimed), "every codex row has its claim");
    assert_eq!(owned.ids(Source::Claude).collect::<Vec<_>>(), ["claude-a", "claude-b"]);
    assert!(!owned.ids(Source::Claude).any(claimed), "a claude row claims nothing");
    assert!(!owned.contains(Source::Acp, "acp-a"), "no ACP row is read back");
}

/// What each CLI's sessions are offered for: only Claude Code stops to ask
/// questions, both CLIs run instant chats that can read the attachments
/// they are sent (Claude Code through its one Read tool), and an ACP agent
/// runs neither instant chats nor scheduled tasks.
#[test]
fn every_provider_says_what_its_sessions_are_offered_for() {
    use droppen_provider::Capabilities;
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), "capabilities-test").expect("valid name");
    dirs.create().expect("instance dirs");
    let accounts = Arc::new(droppen_accounts::store::AccountsStore::new(paths.clone(), logins()));
    let quota = Arc::new(droppen_accounts::quota::QuotaCache::new(paths.clone(), crate::app::logins()));
    let decoration = NotifyDecoration::new(paths.clone(), dirs.clone());
    let providers = ProviderRegistry::new(InjectionRegistry::new(paths, &dirs, accounts, quota, decoration), register_providers);

    let all = Capabilities {
        questions: true,
        permissions: true,
        chats: true,
        chat_attachments: true,
        chat_inline_attachments: true,
        schedules: true,
        rotations: true,
        transcript_permission_backfill: true,
    };
    assert_eq!(providers.capabilities(Source::Claude), all);
    assert_eq!(
        providers.capabilities(Source::Codex),
        Capabilities {
            questions: false,
            permissions: true,
            chat_inline_attachments: true,
            rotations: false,
            ..all
        }
    );
    assert_eq!(
        providers.capabilities(Source::Acp),
        Capabilities {
            permissions: true,
            schedules: true,
            ..Capabilities::default()
        }
    );
}

/// The instance is free as soon as the serve task ends, whatever still holds
/// the server's state.
///
/// The state is cloned into every handler and background task, and some of
/// them end after the serve task does. A state that held the lock strongly
/// would keep the instance claimed until the last of them ended, and a
/// server restarted in the same process (which is what the restart tests
/// do) would be refused on a busy machine.
#[tokio::test]
async fn the_instance_is_released_when_serving_ends_while_the_state_lives_on() {
    let home = tempfile::tempdir().expect("tempdir");
    let prepared = RemoteHandApp {
        home_override: Some(home.path().to_path_buf()),
        port_override: Some(0),
        auth_enabled_override: Some(false),
        ..Default::default()
    }
    .prepare()
    .await
    .expect("prepare");
    // The router carries the state, as every handler does. Kept past the
    // serve task, it stands in for whichever holder happens to end last.
    let lingering = prepared.router.clone();
    let cancel = prepared.cancel();
    let cleanups = prepared.cleanups();
    let serving = tokio::spawn(prepared.serve_task());
    cancel.cancel();
    cleanups.run();
    serving.await.expect("the serve task").expect("serve");

    let dirs = InstanceDirs::new(
        &Paths::new(home.path().to_path_buf()).data_dir(),
        droppen_instance::instance::DEFAULT_INSTANCE,
    )
    .expect("the default instance name is valid");
    InstanceLock::acquire(&dirs).expect("the instance is free once its server has stopped serving");
    drop(lingering);
}

/// A production server's claim outlives its serve task, so whatever its
/// process still runs before it exits never shares the instance with a
/// successor. `serve_until_signalled` takes this claim first thing; it is
/// taken directly here so the test does not install the process's signal
/// handlers.
#[tokio::test]
async fn a_production_claim_lasts_past_the_serve_task() {
    let home = tempfile::tempdir().expect("tempdir");
    let prepared = RemoteHandApp {
        home_override: Some(home.path().to_path_buf()),
        port_override: Some(0),
        auth_enabled_override: Some(false),
        ..Default::default()
    }
    .prepare()
    .await
    .expect("prepare");
    prepared.claim_for_process();
    let cancel = prepared.cancel();
    let cleanups = prepared.cleanups();
    let serving = tokio::spawn(prepared.serve_task());
    cancel.cancel();
    cleanups.run();
    serving.await.expect("the serve task").expect("serve");

    let dirs = InstanceDirs::new(
        &Paths::new(home.path().to_path_buf()).data_dir(),
        droppen_instance::instance::DEFAULT_INSTANCE,
    )
    .expect("the default instance name is valid");
    let refused = InstanceLock::acquire(&dirs).expect_err("the instance is still claimed after serving");
    assert!(
        refused.to_string().contains(&format!("pid {}", std::process::id())),
        "by this process: {refused}"
    );
}

/// `/redoc` is not gotcha's Redoc page — its bundle cannot read the
/// OpenAPI 3.2 document — but a redirect to `/scalar`, and the
/// authentication guard covers it like the other documentation paths.
#[tokio::test]
async fn redoc_redirects_to_scalar_and_is_guarded() {
    use gotcha::axum::body::Body;
    use gotcha::axum::http::{header, Request, StatusCode};
    use tower_service::Service;

    let home = tempfile::tempdir().expect("tempdir");
    let get = |router: &mut gotcha::axum::Router| {
        let request = Request::get("/redoc").body(Body::empty()).expect("request");
        router.call(request)
    };

    let (_, mut open) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let response = get(&mut open).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(response.headers()[header::LOCATION], "/scalar");

    let (_, mut guarded) = crate::api::test_support::guarded_router(home.path(), Some(true)).await;
    let response = get(&mut guarded).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "the documentation paths need a login");
}

/// Whether a session can be sent to, through the readers registered here:
/// each CLI's refusals are its own reader's ([`TranscriptSources::sendability`]).
mod sendability {
    use super::*;
    use droppen_sessions::{SessionScope, SessionStatus};

    #[test]
    fn a_live_claude_session_cannot_be_sent_to() {
        let sources = crate::app::transcript_sources();
        let owned = SessionScope::Owned;
        assert!(sources.sendability(Source::Claude, owned, SessionStatus::Idle, false, false).0);
        assert!(!sources.sendability(Source::Claude, owned, SessionStatus::Waiting, false, false).0);
        assert!(sources.sendability(Source::Codex, owned, SessionStatus::Waiting, false, false).0);
        assert!(!sources.sendability(Source::Codex, owned, SessionStatus::Running, false, false).0);
    }

    #[test]
    fn an_in_flight_injection_outranks_every_other_verdict() {
        let sources = crate::app::transcript_sources();
        let (can_send, reason) = sources.sendability(Source::Codex, SessionScope::Owned, SessionStatus::Idle, true, false);
        assert!(!can_send);
        assert_eq!(reason.as_deref(), Some("a message from Droppen is still running"));
    }

    /// The two arms a resident lifts, and the one it does not.
    ///
    /// Both of the block arms below would fire for a healthy resident, and each
    /// would be wrong in the same way: the busy CLI they are describing is this
    /// server's own, taking messages in order. If either survived, a session
    /// would answer its first message and refuse every one after it.
    #[test]
    fn a_resident_session_takes_messages_while_it_is_busy() {
        let sources = crate::app::transcript_sources();
        let owned = SessionScope::Owned;
        assert!(
            sources.sendability(Source::Claude, owned, SessionStatus::Idle, true, true).0,
            "a turn in flight is queued behind, not refused"
        );
        assert!(
            sources.sendability(Source::Claude, owned, SessionStatus::Waiting, false, true).0,
            "the live claude the probe found is the resident this server started"
        );
        // Ownership is the one thing it does not lift.
        assert!(
            !sources
                .sendability(Source::Claude, SessionScope::External, SessionStatus::Idle, false, true)
                .0
        );
    }

    /// An idle, unlocked, perfectly healthy session this server did not make is
    /// still not this server's to drive.
    #[test]
    fn somebody_elses_session_is_never_sendable() {
        let sources = crate::app::transcript_sources();
        for source in [Source::Claude, Source::Codex] {
            let (can_send, reason) = sources.sendability(source, SessionScope::External, SessionStatus::Idle, false, false);
            assert!(!can_send, "{source} external sessions are browse-only");
            assert!(reason.is_some_and(|reason| !reason.is_empty()));
        }
        // And ownership is checked before the injection state, which cannot
        // meaningfully exist for a session this server never started.
        assert!(
            !sources
                .sendability(Source::Claude, SessionScope::External, SessionStatus::Idle, true, false)
                .0
        );
    }

    /// Each CLI's refusals, word for word: the composer shows them as they are.
    /// Every registered reader is checked, and the `match` makes a new source
    /// say its words here before this compiles.
    #[test]
    fn every_source_refuses_in_its_own_words() {
        type Live = fn(SessionStatus) -> Option<&'static str>;
        let sources = crate::app::transcript_sources();
        for reader in sources.iter() {
            let source = reader.source();
            let (external, live): (&str, Live) = match source {
                Source::Claude => (
                    "this session was not started by this instance; continue it where it was started",
                    |status| (status != SessionStatus::Idle).then_some("attached to a live local Claude Code process"),
                ),
                Source::Codex => ("this codex session was started elsewhere; continue it where it was started", |status| {
                    (status == SessionStatus::Running).then_some("session is currently running")
                }),
                Source::Acp => ("this ACP session was started elsewhere; continue it where it was started", |_| None),
                Source::Agy => ("this Antigravity session was started elsewhere; continue it where it was started", |_| {
                    None
                }),
            };
            assert_eq!(
                sources.sendability(source, SessionScope::External, SessionStatus::Idle, false, false),
                (false, Some(external.to_string())),
                "{source}"
            );
            for status in [SessionStatus::Idle, SessionStatus::Running, SessionStatus::Waiting] {
                let expected = live(status).map_or((true, None), |reason| (false, Some(reason.to_string())));
                assert_eq!(
                    sources.sendability(source, SessionScope::Owned, status, false, false),
                    expected,
                    "{source} {status:?}"
                );
            }
        }
        // A source with no reader lists no sessions, but its fallback wording
        // still says what happened.
        assert_eq!(
            TranscriptSources::default().sendability(Source::Claude, SessionScope::External, SessionStatus::Idle, false, false),
            (
                false,
                Some("this claude session was started elsewhere; continue it where it was started".to_string())
            )
        );
    }
}

/// What the first-run guide runs never names a credential path: a scan of
/// the guide's files and of every function they call into, in whichever
/// crate it lives. Here, at the entry, because the entry is the one place
/// that sees them all by path.
mod credential_paths {
    /// The credential paths the guide must never name outside a comment.
    const CREDENTIAL_FRAGMENTS: [&str; 6] = [
        ".credentials.json",
        ".claude.json",
        ".codex/auth.json",
        "auth.json",
        "find-generic-password",
        "Claude Code-credentials",
    ];

    /// Every non-comment line of `code` that names a credential path.
    fn credential_mentions(code: &str) -> Vec<String> {
        code.lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .filter(|line| CREDENTIAL_FRAGMENTS.iter().any(|fragment| line.contains(fragment)))
            .map(str::to_string)
            .collect()
    }

    /// The source of `fn name` in `source`: from its signature to the brace
    /// that closes its body.
    fn function_source<'a>(source: &'a str, name: &str) -> &'a str {
        let start = [format!("fn {name}("), format!("fn {name}<")]
            .iter()
            .find_map(|signature| source.find(signature.as_str()))
            .unwrap_or_else(|| panic!("fn {name} is where the scan expects it"));
        let open = start + source[start..].find('{').expect("a body");
        let mut depth = 0usize;
        for (offset, c) in source[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &source[start..open + offset + 1];
                    }
                }
                _ => {}
            }
        }
        panic!("fn {name} ends")
    }

    /// The module promises it never opens a credential file. Words in comments
    /// are how the promise is written down; anywhere else, a fragment of one of
    /// these paths is a read waiting to happen. The promise covers what the
    /// module calls into, too: the `claude auth status` parser, the plan label,
    /// the codex app-server conversation and the terminal-text cleaner.
    #[test]
    fn no_source_the_module_runs_names_a_credential_path() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        // The tests below spell the fragments out to check for them; the
        // scan stops where a file's tests module begins. Not at its first
        // `#[cfg(test)]`, which can be a test-only item above code that
        // runs (`tasks`' `TRUST_ROOT`).
        let tests = regex::Regex::new(r"#\[cfg\(test\)\]\n(pub\(crate\) )?mod tests\b").expect("the tests-module pattern");
        let mut checked = 0;
        for entry in std::fs::read_dir(src.join("setup")).expect("crates/droppen-server/src/setup") {
            let path = entry.expect("entry").path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("source");
            let code = tests.find(&source).map_or(source.as_str(), |found| &source[..found.start()]);
            assert_eq!(credential_mentions(code), Vec::<String>::new(), "{}", path.display());
            checked += 1;
        }
        assert!(checked >= 6, "the scan found the module's files");

        for (file, functions) in [
            ("../../droppen-accounts/src/lib.rs", &["parse_auth_status"][..]),
            ("../../droppen-base/src/text.rs", &["strip_ansi"][..]),
            ("../../droppen-provider-claude-code/src/login.rs", &["plan_label"][..]),
            (
                "../../droppen-provider-codex/src/quota.rs",
                &["app_server_call", "ask", "send", "reply"][..],
            ),
            ("../../droppen-provider-codex/src/login.rs", &["app_server_call"][..]),
            ("../../droppen-base/src/process_env.rs", &["apply_env"][..]),
        ] {
            let source = std::fs::read_to_string(src.join(file)).expect(file);
            for name in functions {
                let body = function_source(&source, name);
                assert_eq!(credential_mentions(body), Vec::<String>::new(), "{file}: fn {name}");
            }
        }
        assert_eq!(
            credential_mentions("let path = home.join(\".codex/auth.json\");"),
            ["let path = home.join(\".codex/auth.json\");"],
            "the scan would see one"
        );
    }
}
