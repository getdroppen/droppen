//! The rest of the session-driving surface: rename, archive, older transcript
//! pages, subagent transcripts and the composer preferences.

use crate::support;

use std::io::Write;

use droppen_instance::db::scope;
use serde_json::{json, Value};
use support::{common, Probe};

const SESSION_ID: &str = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";

#[tokio::test]
async fn pins_are_persisted_listed_and_validated_without_changing_transcripts() {
    let probe = Probe::start().await;
    let path = probe.seed_session(&probe.managed_root(), SESSION_ID, &probe.workspace());
    let before = std::fs::read(&path).unwrap();
    std::fs::File::open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .unwrap();
    let newer = "cccccccc-3333-4333-8333-cccccccccccc";
    probe.seed_session(&probe.managed_root(), newer, &probe.workspace());
    let route = format!("/api/sessions/claude/{SESSION_ID}/pin");
    assert_eq!(probe.get_json("/api/sessions?limit=1").await["sessions"][0]["id"], newer);
    assert_eq!(probe.get_json("/api/sessions").await["sessions"][0]["pinned"], false);
    for _ in 0..2 {
        assert_eq!(probe.send_ok("PUT", &route, json!({"pinned": true}), 200).await["pinned"], true);
    }
    assert_eq!(probe.get_json("/api/sessions?limit=1").await["sessions"][0]["pinned"], true);
    assert_eq!(
        probe.get_json("/api/sessions?limit=1").await["sessions"][0]["id"],
        SESSION_ID,
        "pins are ranked before pagination"
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
    probe.send_ok("PUT", &route, json!({"pinned": false}), 200).await;
    assert_eq!(probe.get_json("/api/sessions").await["sessions"][0]["pinned"], false);
    for body in [json!({}), json!({"pinned": "true"}), json!({"pinned": null})] {
        assert_eq!(probe.send("PUT", &route, body).await.0, 400);
    }
    assert_eq!(
        probe.send("PUT", "/api/sessions/claude/missing/pin", json!({"pinned": true})).await.0,
        404
    );
    let external = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";
    probe.seed_session(&probe.local_root(), external, &probe.workspace());
    assert_eq!(
        probe
            .send("PUT", &format!("/api/sessions/claude/{external}/pin"), json!({"pinned": true}))
            .await
            .0,
        409
    );
}

#[tokio::test]
async fn renaming_outranks_the_derived_title_and_an_empty_name_resets_it() {
    let probe = Probe::start().await;
    // Seeded into the root this server owns, so the plain list shows it: the
    // default list is this server's own sessions.
    probe.seed_session(&probe.managed_root(), SESSION_ID, &probe.workspace());

    let renamed = probe
        .send_ok(
            "PUT",
            &format!("/api/sessions/claude/{SESSION_ID}/title"),
            json!({"title": "  Ported  "}),
            200,
        )
        .await;
    assert_eq!(renamed["title"], "Ported", "the stored title is trimmed");
    assert_eq!(probe.get_json("/api/sessions").await["sessions"][0]["title"], "Ported");

    let reset = probe
        .send_ok("PUT", &format!("/api/sessions/claude/{SESSION_ID}/title"), json!({"title": "   "}), 200)
        .await;
    assert_eq!(reset["title"], "");
    assert_eq!(
        probe.get_json("/api/sessions").await["sessions"][0]["title"],
        "hello",
        "back to the title derived from the transcript"
    );

    let (status, body) = probe
        .send("PUT", "/api/sessions/claude/does-not-exist/title", json!({"title": "x"}))
        .await;
    assert_eq!(status, 404);
    assert_eq!(body["error"], "session not found");

    probe.stop().await;
}

#[tokio::test]
async fn archiving_hides_a_claude_session_from_every_lookup() {
    let probe = Probe::start().await;
    probe.seed_session(&probe.managed_root(), SESSION_ID, &probe.workspace());
    assert_eq!(probe.get_json("/api/sessions").await["total"], 1);

    let archived = probe
        .send_ok("POST", &format!("/api/sessions/claude/{SESSION_ID}/archive"), json!({}), 200)
        .await;
    assert_eq!(archived["accepted"], true);

    assert_eq!(
        probe.get_json("/api/sessions").await["total"],
        0,
        "the hidden list is honoured by the list"
    );
    assert_eq!(
        probe.get(&format!("/api/sessions/claude/{SESSION_ID}")).await.0,
        404,
        "…and by a direct lookup"
    );
    // Archiving it again cannot find it any more, which is a 404 not a crash.
    let (status, _) = probe.send("POST", &format!("/api/sessions/claude/{SESSION_ID}/archive"), json!({})).await;
    assert_eq!(status, 404);

    // One row per hidden session, in the *machine-wide* store rather than this
    // instance's, and that is the half the assertions above cannot see: hiding a
    // session hides it from every server on this machine, which is what the user
    // means by archiving it. The value is unused — the row is the fact.
    assert_eq!(
        common::rows(&probe.config_db(), "SELECT key FROM kv WHERE scope = ?1", (scope::ARCHIVED,)),
        [SESSION_ID]
    );

    probe.stop().await;
}

#[tokio::test]
async fn an_older_page_of_the_transcript_can_be_paged_back_to() {
    let probe = Probe::start().await;
    let workspace = probe.workspace();
    let path = probe.seed_session(&probe.local_root(), SESSION_ID, &workspace);

    let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("append");
    for index in 0..250 {
        writeln!(
            file,
            "{}",
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": format!("line {index}")}]}})
        )
        .expect("write");
    }
    drop(file);

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(detail["totalItems"], 251);
    assert_eq!(detail["startIndex"], 51, "a page is the last two hundred items");
    assert_eq!(detail["hasMoreBefore"], true);

    let page = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}/history?before=51")).await;
    assert_eq!(page["startIndex"], 0);
    assert_eq!(page["endIndex"], 51);
    assert_eq!(page["totalItems"], 251);
    assert_eq!(page["hasMoreBefore"], false);
    assert_eq!(page["items"].as_array().expect("items").len(), 51);
    assert_eq!(page["items"][0]["text"], "hello", "the page ends where the detail page began");
    assert_eq!(page["sig"], detail["sig"]);

    let (status, body) = probe.get("/api/sessions/claude/does-not-exist/history?before=0").await;
    assert_eq!(status, 404, "{body}");

    probe.stop().await;
}

/// A jump to an item far back asks for the whole way to it in one request
/// (`from`): one answer back to the item, capped at 2000 items, proven by the
/// window's start fingerprint like a page. A `from` that is not an index is
/// refused before anything is read.
#[tokio::test]
async fn a_jump_reaches_back_to_an_older_item_in_one_request() {
    let probe = Probe::start().await;
    let path = probe.seed_session(&probe.local_root(), SESSION_ID, &probe.workspace());
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("append");
    for index in 0..2500 {
        writeln!(
            file,
            "{}",
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": format!("line {index}")}]}})
        )
        .expect("write");
    }
    drop(file);

    // The client's window: the newest page, [2301, 2501).
    let history = format!("/api/sessions/claude/{SESSION_ID}/history");
    let window = probe.get_json(&format!("{history}?before=2501")).await;
    assert_eq!(window["startIndex"], 2301);
    let start_fp = window["startFp"].as_str().expect("startFp").to_string();

    let range = probe.get_json(&format!("{history}?before=2301&fp={start_fp}&from=500")).await;
    assert_eq!((range["startIndex"].clone(), range["endIndex"].clone()), (json!(500), json!(2301)));
    assert_eq!(range["items"].as_array().expect("items").len(), 1801);
    assert_eq!(range["items"][0]["text"], "line 499", "item 0 is the seeded greeting");
    assert_eq!(range["hasMoreBefore"], true);
    assert_eq!(range["totalItems"], 2501);

    let capped = probe.get_json(&format!("{history}?before=2301&fp={start_fp}&from=0")).await;
    assert_eq!((capped["startIndex"].clone(), capped["items"].as_array().expect("items").len()), (json!(301), 2000));
    let rest_fp = capped["startFp"].as_str().expect("startFp");
    let rest = probe.get_json(&format!("{history}?before=301&fp={rest_fp}&from=0")).await;
    assert_eq!((rest["startIndex"].clone(), rest["hasMoreBefore"].clone()), (json!(0), json!(false)));

    // Without `from`, the page it always was.
    let page = probe.get_json(&format!("{history}?before=2301&fp={start_fp}")).await;
    assert_eq!((page["startIndex"].clone(), page["endIndex"].clone()), (json!(2101), json!(2301)));

    let (status, body) = probe.get(&format!("{history}?before=2301&fp=stale&from=0")).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("transcript_changed"), "{body}");
    for from in ["-1", "", "x", "1.5"] {
        let (status, body) = probe.get(&format!("{history}?before=2301&fp={start_fp}&from={from}")).await;
        assert_eq!(status, 400, "from={from}: {body}");
    }

    probe.stop().await;
}

/// Whether a file a message names exists is the filesystem's state, not the
/// transcript's: creating it, or deleting it, while the session goes on must
/// not refuse an older page anchored past the mention as `transcript_changed`.
///
/// The page offers the chip as the file was when the parse it is cut from was
/// read. Before anything reads the grown file again, that is the parse already
/// held, which proves the page as well as a fresh one would; once the file is
/// read again (the session feed does on every change), it is the new parse,
/// whose fingerprints the changed chip leaves as they were.
#[tokio::test]
async fn a_file_created_or_deleted_under_a_mention_does_not_refuse_an_older_page() {
    let probe = Probe::start().await;
    let workspace = probe.workspace();
    let path = probe.seed_session(&probe.local_root(), SESSION_ID, &workspace);
    let report = workspace.join("report.md");
    let say = |text: String| {
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("append");
        let line = json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}});
        writeln!(file, "{line}").expect("write");
    };
    say(format!("wrote `{}`", report.display()));
    for index in 0..250 {
        say(format!("line {index}"));
    }

    // The newest page is the client's window: [52, 252), proved by the
    // fingerprint of [0, 52), which covers the mention at 1.
    let window = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}/history?before=252")).await;
    assert_eq!(window["startIndex"], 52);
    let start_fp = window["startFp"].as_str().expect("startFp").to_string();
    let older = format!("/api/sessions/claude/{SESSION_ID}/history?before=52&fp={start_fp}");
    let chips = |page: &Value| page["items"][1]["files"].as_array().map(|files| files.iter().map(|file| file["name"].clone()).collect::<Vec<_>>());
    let (at, older) = (&probe, older.as_str());
    let older_page = || async move {
        let (status, body) = at.get(older).await;
        assert_eq!(status, 200, "a created or deleted file is no change to the transcript: {body}");
        serde_json::from_str::<Value>(&body).expect("json")
    };
    // What the session feed does on every change: read the file at its new
    // signature (the newest page, unchecked, is such a read).
    let read_again = |len: usize| async move { at.get_json(&format!("/api/sessions/claude/{SESSION_ID}/history?before={len}")).await };

    std::fs::write(&report, "# report").expect("write");
    say("line 250".into());
    let page = older_page().await;
    assert_eq!(page["totalItems"], 252, "cut from the parse held, at its own length");
    assert_eq!(chips(&page), None, "with its chips");
    read_again(253).await;
    let page = older_page().await;
    assert_eq!(page["totalItems"], 253, "read again, at the new length");
    assert_eq!(chips(&page), Some(vec![json!("report.md")]), "the chip is offered now the file exists");

    std::fs::remove_file(&report).expect("remove");
    say("line 251".into());
    assert_eq!(chips(&older_page().await), Some(vec![json!("report.md")]), "the parse held, until the file is read again");
    read_again(254).await;
    let page = older_page().await;
    assert_eq!(page["totalItems"], 254);
    assert_eq!(chips(&page), None, "and withdrawn once it is gone");

    probe.stop().await;
}

fn append_jsonl(path: &std::path::Path, value: Value) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).expect("append");
    writeln!(file, "{value}").expect("write");
}

fn append_assistant_text(path: &std::path::Path, text: &str) {
    append_jsonl(path, json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}));
}

/// An answer line appended after a cached parse updates an earlier
/// `AskUserQuestion` item (`question = null`) far before the overlap tail:
/// an unanchored history request must reflect the answered state rather than
/// serving a stale cached parse.
#[tokio::test]
async fn an_unanchored_history_page_after_an_answer_is_not_stale() {
    let probe = Probe::start().await;
    let path = probe.seed_session(&probe.local_root(), SESSION_ID, &probe.workspace());
    append_jsonl(
        &path,
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "q1", "name": "AskUserQuestion", "input": {"questions": [{"question": "Which?", "options": [{"label": "a"}]}]}}]}}),
    );
    for i in 0..10 {
        append_assistant_text(&path, &format!("line {i}"));
    }
    let history = format!("/api/sessions/claude/{SESSION_ID}/history");
    let held = probe.get_json(&format!("{history}?before=12&from=0")).await;
    assert_eq!(held["totalItems"], 12);
    assert!(held["items"][1]["question"].is_array(), "pending question: {}", held["items"][1]);

    append_jsonl(
        &path,
        json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "q1", "content": "a"}]}}),
    );
    let page = probe.get_json(&format!("{history}?before=9&from=0")).await;
    assert!(
        page["items"][1]["question"].is_null(),
        "answered question served stale (sig {}, total {}): {}",
        page["sig"],
        page["totalItems"],
        page["items"][1]
    );
    probe.stop().await;
}

/// A subagent meta file landing alongside a later transcript append tags an
/// earlier `Task` item far before the overlap tail: an unanchored history
/// request must carry the new `agent` tag rather than serving a stale cache.
#[tokio::test]
async fn an_unanchored_history_page_after_a_subagent_meta_is_not_stale() {
    let probe = Probe::start().await;
    let path = probe.seed_session(&probe.local_root(), SESSION_ID, &probe.workspace());
    append_jsonl(
        &path,
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "task1", "name": "Task", "input": {"description": "explore"}}]}}),
    );
    for i in 0..10 {
        append_assistant_text(&path, &format!("line {i}"));
    }
    let history = format!("/api/sessions/claude/{SESSION_ID}/history");
    let held = probe.get_json(&format!("{history}?before=12&from=0")).await;
    assert_eq!(held["totalItems"], 12);
    assert!(held["items"][1]["agent"].is_null());

    let stem = path.to_string_lossy().strip_suffix(".jsonl").expect("jsonl").to_string();
    let subagents = std::path::PathBuf::from(stem).join("subagents");
    std::fs::create_dir_all(&subagents).expect("subagents");
    std::fs::write(subagents.join("agent-a1.meta.json"), json!({"toolUseId": "task1"}).to_string()).expect("meta");
    append_assistant_text(&path, "line 10");
    let page = probe.get_json(&format!("{history}?before=9&from=0")).await;
    assert_eq!(
        page["items"][1]["agent"], "a1",
        "subagent tag served stale (sig {}, total {}): {}",
        page["sig"], page["totalItems"], page["items"][1]
    );
    probe.stop().await;
}

/// A user message that starts with a multi-byte character used to panic the
/// transcript parser at a byte-2 slice. Every route that reads the transcript
/// has to serve it.
#[tokio::test]
async fn a_leading_chinese_message_is_served_by_the_transcript_routes() {
    let probe = Probe::start().await;
    let workspace = probe.workspace();
    let path = probe.seed_session(&probe.local_root(), SESSION_ID, &workspace);
    let text = "所以结论呢我们应该怎么办".repeat(20);
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("append");
    writeln!(
        file,
        "{}",
        json!({
            "type": "user", "cwd": workspace, "timestamp": "2024-05-01T10:01:00.000Z",
            "message": {"content": [{"type": "text", "text": text}]},
        })
    )
    .expect("write");
    drop(file);

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(detail["items"][1]["text"], text);

    let (status, body) = probe.get(&format!("/api/sessions/claude/{SESSION_ID}/history?before=2")).await;
    assert_eq!(status, 200, "{body}");
    let page: Value = serde_json::from_str(&body).expect("json");
    assert!(
        page["items"].as_array().expect("items").iter().any(|item| item["text"] == text),
        "the history page carries the message"
    );
    probe.stop().await;
}

#[tokio::test]
async fn a_subagent_transcript_is_readable_through_its_task_call() {
    let probe = Probe::start().await;
    let path = probe.seed_session(&probe.local_root(), SESSION_ID, &probe.workspace());

    // The Task call that spawned it, plus the subagent's own files beside it.
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("append");
    writeln!(
        file,
        "{}",
        json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Task", "input": {"description": "explore"}}]},
        })
    )
    .expect("write");
    drop(file);

    let subagents = path.with_extension("").join("subagents");
    std::fs::create_dir_all(&subagents).expect("subagents dir");
    std::fs::write(
        subagents.join("agent-abc.meta.json"),
        json!({"toolUseId": "t1", "description": "explore the repo", "agentType": "Explore"}).to_string(),
    )
    .expect("meta");
    std::fs::write(
        subagents.join("agent-abc.jsonl"),
        format!(
            "{}\n",
            json!({
                "type": "assistant",
                "isSidechain": true,
                "message": {"content": [{"type": "text", "text": "found it"}]},
            })
        ),
    )
    .expect("subagent transcript");

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    let task = detail["items"].as_array().expect("items").iter().find(|item| item["toolName"] == "Task");
    assert_eq!(
        task.expect("the Task call")["agent"],
        "abc",
        "the call is tagged with the agent it spawned"
    );

    let agent = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}/agents/abc")).await;
    assert_eq!(agent["agentType"], "Explore");
    assert_eq!(agent["description"], "explore the repo");
    assert_eq!(agent["totalItems"], 1);
    assert_eq!(agent["omittedItems"], 0);
    assert_eq!(
        agent["items"][0]["text"], "found it",
        "sidechain entries are kept for the subagent's own view"
    );

    for (path, reason) in [
        (
            format!("/api/sessions/claude/{SESSION_ID}/agents/nope"),
            "an agent that was never spawned",
        ),
        (format!("/api/sessions/codex/{SESSION_ID}/agents/abc"), "subagents exist only for claude"),
    ] {
        assert_eq!(probe.get(&path).await.0, 404, "{reason}");
    }
    assert_eq!(
        probe.get(&format!("/api/sessions/claude/{SESSION_ID}/agents/..%2Fescape")).await.0,
        400,
        "a traversing id is malformed, which the TypeScript rejects before the handler"
    );

    probe.stop().await;
}

/// The fallback index for work the transcript cannot point at.
///
/// Two shapes have no `Task` call to hang off in the session's own file: a
/// Skill-spawned agent, whose meta carries no `toolUseId`, and anything at
/// `spawnDepth` 2 or deeper, whose `toolUseId` names a call in its *parent
/// agent's* transcript. One real session hid eleven agents and 2.5 MB of work
/// that way, so this route lists everything on disk, anchored or not.
#[tokio::test]
async fn every_subagent_is_listed_even_when_the_transcript_cannot_reach_it() {
    let probe = Probe::start().await;
    let path = probe.seed_session(&probe.local_root(), SESSION_ID, &probe.workspace());

    let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("append");
    writeln!(
        file,
        "{}",
        json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Task", "input": {"description": "explore"}}]},
        })
    )
    .expect("write");
    drop(file);

    let subagents = path.with_extension("").join("subagents");
    std::fs::create_dir_all(subagents.join("workflows")).expect("subagents dir");
    let agent = |dir: &std::path::Path, id: &str, meta: Value| {
        if !meta.is_null() {
            std::fs::write(dir.join(format!("agent-{id}.meta.json")), meta.to_string()).expect("meta");
        }
        std::fs::write(
            dir.join(format!("agent-{id}.jsonl")),
            format!(
                "{}\n",
                json!({"type": "assistant", "isSidechain": true, "message": {"content": [{"type": "text", "text": id}]}})
            ),
        )
        .expect("agent transcript");
    };
    agent(&subagents, "abc", json!({"toolUseId": "t1", "agentType": "Explore", "spawnDepth": 1}));
    agent(&subagents, "skill", json!({"agentType": "general-purpose", "spawnDepth": 1}));
    agent(
        &subagents,
        "deep",
        json!({"toolUseId": "toolu_inside_skill", "parentAgentId": "skill", "spawnDepth": 2}),
    );
    agent(&subagents.join("workflows"), "flow", Value::Null);

    let listed = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}/agents")).await;
    let agents = listed["agents"].as_array().expect("agents").clone();
    let by_id = |id: &str| {
        agents
            .iter()
            .find(|agent| agent["agentId"] == id)
            .unwrap_or_else(|| panic!("{id} is missing from {agents:?}"))
            .clone()
    };
    assert_eq!(agents.len(), 4, "including the ones nothing can anchor: {agents:?}");
    assert_eq!(by_id("abc")["anchored"], true);
    assert_eq!(by_id("abc")["agentType"], "Explore");
    assert_eq!(by_id("skill")["anchored"], false, "a Skill's agent has no toolUseId at all");
    assert_eq!(
        by_id("deep")["anchored"],
        false,
        "a grandchild's toolUseId names a call in another transcript"
    );
    assert_eq!(by_id("deep")["spawnDepth"], 2);
    assert_eq!(by_id("deep")["parentAgentId"], "skill");
    assert!(by_id("flow")["bytes"].as_u64().expect("bytes") > 0);
    assert!(by_id("flow")["updatedAt"].is_string());

    // Listed means readable: the one filed under a subdirectory too.
    let nested = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}/agents/flow")).await;
    assert_eq!(nested["items"][0]["text"], "flow");

    assert_eq!(
        probe.get(&format!("/api/sessions/codex/{SESSION_ID}/agents")).await.0,
        404,
        "subagents exist only for claude sessions"
    );
    probe.stop().await;
}

#[tokio::test]
async fn assistant_text_grows_chips_for_files_that_really_exist() {
    let probe = Probe::start().await;
    let workspace = probe.workspace();
    let path = probe.seed_session(&probe.local_root(), SESSION_ID, &workspace);
    std::fs::write(workspace.join("notes.md"), "hi").expect("real file");

    let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("append");
    writeln!(
        file,
        "{}",
        json!({
            "type": "assistant",
            "message": {"content": [{"type": "text", "text": "wrote `notes.md` and `ghost.md`"}]},
        })
    )
    .expect("write");
    drop(file);

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    let last = detail["items"].as_array().expect("items").last().expect("assistant item").clone();
    let files = last["files"].as_array().expect("chips");
    assert_eq!(files.len(), 1, "only the file that exists is offered: {last}");
    assert_eq!(files[0]["name"], "notes.md");
    assert_eq!(files[0]["path"], workspace.join("notes.md").to_string_lossy().to_string());

    probe.stop().await;
}

#[tokio::test]
async fn a_composer_choice_becomes_both_a_session_entry_and_a_source_default() {
    let probe = Probe::start().await;

    let empty = probe.get_json("/api/composer-prefs").await;
    assert_eq!(empty["defaults"], json!({}));
    assert_eq!(empty["sessions"], json!({}));

    let updated = probe
        .send_ok("PUT", "/api/composer-prefs/claude/abc", json!({"model": "opus", "effort": "high"}), 200)
        .await;
    assert_eq!(updated["defaults"]["claude"]["model"], "opus");
    assert_eq!(updated["sessions"]["claude/abc"]["effort"], "high");
    assert!(updated["sessions"]["claude/abc"]["updatedAt"].as_str().is_some());

    // A source default alone leaves the session bucket untouched.
    let defaults_only = probe
        .send_ok("PUT", "/api/composer-prefs/codex", json!({"permission": "read-only"}), 200)
        .await;
    assert_eq!(defaults_only["defaults"]["codex"]["permission"], "read-only");
    assert_eq!(defaults_only["sessions"].as_object().expect("sessions").len(), 1);

    // A partial patch merges rather than replacing.
    let merged = probe
        .send_ok("PUT", "/api/composer-prefs/claude/abc", json!({"effort": "low"}), 200)
        .await;
    assert_eq!(merged["sessions"]["claude/abc"]["model"], "opus", "the untouched field survives");
    assert_eq!(merged["sessions"]["claude/abc"]["effort"], "low");

    // Values that could read as CLI flags never reach the file.
    let (status, _) = probe.send("PUT", "/api/composer-prefs/claude", json!({"model": "--add-dir"})).await;
    assert_eq!(status, 400);

    let reread = probe.get_json("/api/composer-prefs").await;
    assert_eq!(reread["defaults"]["claude"]["model"], "opus", "and the refused patch changed nothing");

    probe.stop().await;
}

/// #563: a message sent with a permission pins it to that session. A pick in
/// another session later moves the source default, and must not reach it.
#[tokio::test]
async fn a_send_pins_its_permission_to_the_session_and_not_the_default() {
    let probe = Probe::start().await;
    let workspace = probe.workspace();
    probe.seed_session(&probe.managed_root(), SESSION_ID, &workspace);

    probe
        .send_ok(
            "POST",
            &format!("/api/sessions/claude/{SESSION_ID}/message"),
            json!({"text": "go", "permission": "plan"}),
            200,
        )
        .await;
    let spawn = probe.wait_for_spawn(&workspace).await;
    assert_eq!(spawn.flag("--permission-mode"), Some("plan"), "the CLI ran with what was sent");

    let prefs = probe.get_json("/api/composer-prefs").await;
    assert_eq!(
        prefs["sessions"].get(&format!("claude/{SESSION_ID}")).and_then(|row| row["permission"].as_str()),
        Some("plan"),
        "the session now has a mode of its own: {prefs}"
    );
    assert_eq!(prefs["defaults"]["claude"]["permission"], Value::Null, "a message is not a pick");

    // Another session's pick writes the default it always wrote, and leaves the
    // pinned session exactly where it was.
    probe
        .send_ok("PUT", "/api/composer-prefs/claude/another", json!({"permission": "bypassPermissions"}), 200)
        .await;
    let prefs = probe.get_json("/api/composer-prefs").await;
    assert_eq!(prefs["defaults"]["claude"]["permission"], "bypassPermissions");
    assert_eq!(
        prefs["sessions"].get(&format!("claude/{SESSION_ID}")).and_then(|row| row["permission"].as_str()),
        Some("plan"),
        "the bypass picked elsewhere never becomes this session's: {prefs}"
    );

    probe.wait_for_injection("claude", SESSION_ID).await;
    probe.stop().await;
}

/// A session created with a permission owns it from the first message,
/// without turning it into the default. The new-session screen showed the
/// choice, danger styling included, so a dangerous mode is stored as such.
#[tokio::test]
async fn a_new_session_with_a_dangerous_permission_records_it_on_that_session() {
    let probe = Probe::start().await;
    let workspace = probe.workspace();

    let id = probe
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({"source": "claude", "cwd": workspace.to_string_lossy(), "text": "start", "permission": "bypassPermissions"}),
            200,
        )
        .await["id"]
        .as_str()
        .expect("id")
        .to_string();
    probe.wait_for_spawn(&workspace).await;

    let prefs = probe.get_json("/api/composer-prefs").await;
    assert_eq!(
        prefs["sessions"].get(&format!("claude/{id}")).and_then(|row| row["permission"].as_str()),
        Some("bypassPermissions"),
        "the new session's own row holds what it started with: {prefs}"
    );
    assert_eq!(prefs["defaults"]["claude"], Value::Null, "and no source default was invented from it");

    probe.stop().await;
}

/// A send runs with what it carries, but it does not get to replace the mode
/// the user picked in that session (a stale device, or an older build, may
/// send something else).
#[tokio::test]
async fn a_send_never_overwrites_a_sessions_stored_permission() {
    let probe = Probe::start().await;
    let workspace = probe.workspace();
    probe.seed_session(&probe.managed_root(), SESSION_ID, &workspace);
    probe
        .send_ok(
            "PUT",
            &format!("/api/composer-prefs/claude/{SESSION_ID}"),
            json!({"permission": "plan"}),
            200,
        )
        .await;

    probe
        .send_ok(
            "POST",
            &format!("/api/sessions/claude/{SESSION_ID}/message"),
            json!({"text": "go", "permission": "acceptEdits"}),
            200,
        )
        .await;
    let spawn = probe.wait_for_spawn(&workspace).await;
    assert_eq!(spawn.flag("--permission-mode"), Some("acceptEdits"), "the message ran with what it carried");
    let prefs = probe.get_json("/api/composer-prefs").await;
    assert_eq!(
        prefs["sessions"].get(&format!("claude/{SESSION_ID}")).and_then(|row| row["permission"].as_str()),
        Some("plan"),
        "the pick is still the session's own: {prefs}"
    );

    probe.wait_for_injection("claude", SESSION_ID).await;
    probe.stop().await;
}

/// A cross-session message to a Claude session with no process starts one in
/// the permission mode the user picked for that session.
///
/// The message names no settings, so that a running process keeps its own;
/// with nothing running it is the message that starts claude, and an open
/// permission mode was claude's `default` — a prompt for every command the
/// user's `auto` lets through.
#[tokio::test]
async fn a_cross_session_message_starts_an_idle_session_in_its_picked_permission_mode() {
    const CALLER_ID: &str = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";
    let probe = Probe::start().await;
    let workspace = probe.workspace();
    let elsewhere = probe.home.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("the caller's directory");
    probe.seed_session(&probe.managed_root(), CALLER_ID, &elsewhere);
    probe.seed_session(&probe.managed_root(), SESSION_ID, &workspace);
    probe
        .send_ok(
            "PUT",
            &format!("/api/composer-prefs/claude/{SESSION_ID}"),
            json!({"permission": "auto"}),
            200,
        )
        .await;

    let (status, sent) = probe
        .send_as_agent(
            CALLER_ID,
            "POST",
            "/api/agents/send",
            json!({"target": format!("claude/{SESSION_ID}"), "message": "please take a look"}),
        )
        .await;
    assert_eq!(status, 200, "{sent}");
    let spawn = probe.wait_for_spawn(&workspace).await;
    assert_eq!(spawn.flag("--permission-mode"), Some("auto"), "the session's own pick, not claude's default");

    probe.wait_for_injection("claude", SESSION_ID).await;
    probe.stop().await;
}

/// A dangerous mode a message carries — the value the bug put in every
/// session's next send — is never stored as the session's choice.
#[tokio::test]
async fn a_dangerous_permission_in_a_send_is_not_stored() {
    let probe = Probe::start().await;
    let workspace = probe.workspace();
    probe.seed_session(&probe.managed_root(), SESSION_ID, &workspace);

    probe
        .send_ok(
            "POST",
            &format!("/api/sessions/claude/{SESSION_ID}/message"),
            json!({"text": "go", "permission": "bypassPermissions"}),
            200,
        )
        .await;
    let spawn = probe.wait_for_spawn(&workspace).await;
    assert_eq!(
        spawn.flag("--permission-mode"),
        Some("bypassPermissions"),
        "the message itself ran with what was sent"
    );
    let prefs = probe.get_json("/api/composer-prefs").await;
    assert!(
        prefs["sessions"].get(&format!("claude/{SESSION_ID}")).is_none(),
        "a send does not make a dangerous mode the session's choice: {prefs}"
    );
    assert_eq!(prefs["defaults"]["claude"], Value::Null, "nor the default's");

    probe.wait_for_injection("claude", SESSION_ID).await;
    probe.stop().await;
}

#[tokio::test]
async fn a_malformed_request_is_a_400_with_a_json_error() {
    let probe = Probe::start().await;
    probe.seed_session(&probe.local_root(), SESSION_ID, &probe.workspace());

    // axum answers a well-shaped-but-wrong body with a `422 text/plain`, a
    // missing content type with a `415`, and an unparseable path segment with a
    // text `400`. `@hono/zod-validator` answers all three with a JSON 400, and
    // the web client reads `.error` off the response.
    for (method, path, body) in [
        ("POST", format!("/api/sessions/claude/{SESSION_ID}/message"), json!({})),
        ("POST", format!("/api/sessions/claude/{SESSION_ID}/message"), json!({"text": 7})),
        ("POST", "/api/accounts".to_string(), json!({"label": "x", "kind": "bogus", "secret": "y"})),
        ("PUT", "/api/accounts/default".to_string(), json!({})),
        ("PUT", "/api/composer-prefs/nonsense".to_string(), json!({})),
    ] {
        let (status, value) = probe.send(method, &path, body).await;
        assert_eq!(status, 400, "{method} {path} -> {status}: {value}");
        assert!(value["error"].as_str().is_some(), "a failed request always carries `error`: {value}");
    }

    // A query parameter the route requires is the same story.
    let (status, raw) = probe.get(&format!("/api/sessions/claude/{SESSION_ID}/history")).await;
    assert_eq!(status, 400);
    assert!(raw.contains("\"error\""), "{raw}");

    probe.stop().await;
}

#[tokio::test]
async fn an_idle_session_reports_no_injection_at_all() {
    let probe = Probe::start().await;
    probe.seed_session(&probe.managed_root(), SESSION_ID, &probe.workspace());

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(detail["injection"], Value::Null, "a session remote-hand never drove has no injection");
    assert_eq!(detail["summary"]["scope"], "owned");
    assert_eq!(detail["canSend"], true);
    assert_eq!(detail["sendBlockReason"], Value::Null);
    assert_eq!(detail["claudeRoot"], "managed");
    assert_eq!(detail["account"], Value::Null);

    probe.stop().await;
}

/// A peek at a session this server made names the model and effort its
/// transcript last ran with, as the detail's `cliChoice` does, and no lineage
/// for a session nothing started through the agent bus. One found only in the
/// user's own CLI directory, which the detail reads in full, is not found
/// here, and neither is one that is nowhere.
#[tokio::test]
async fn a_peek_names_what_an_owned_session_runs_on() {
    let probe = Probe::start().await;
    let cwd = probe.workspace().to_string_lossy().into_owned();
    common::seed_transcript(
        &probe.managed_root(),
        "-workspace",
        SESSION_ID,
        &[
            json!({
                "type": "user", "cwd": cwd, "timestamp": "2024-05-01T10:00:00.000Z",
                "message": {"content": [{"type": "text", "text": "hello"}]},
            }),
            json!({
                "type": "assistant", "cwd": cwd, "timestamp": "2024-05-01T10:00:01.000Z", "effort": "high",
                "message": {"model": "claude-x", "content": [{"type": "text", "text": "hi"}]},
            }),
        ],
    );

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(detail["summary"]["scope"], "owned");
    let peek = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}/peek")).await;
    assert_eq!(peek, json!({"model": detail["cliChoice"]["model"], "effort": detail["cliChoice"]["effort"]}));
    assert_eq!(peek, json!({"model": "claude-x", "effort": "high"}));

    let external = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";
    probe.seed_session(&probe.local_root(), external, &probe.workspace());
    assert_eq!(probe.get(&format!("/api/sessions/claude/{external}")).await.0, 200, "its detail reads it");
    let (status, body) = probe.get(&format!("/api/sessions/claude/{external}/peek")).await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).expect("json")["error"], "session not found");
    assert_eq!(probe.get("/api/sessions/claude/does-not-exist/peek").await.0, 404);

    probe.stop().await;
}

// --- transcript quality: checklist, context usage, recent directories --------

/// Seed a claude transcript dated `created`, working in `cwd`, whose file mtime
/// is pinned to `mtime_secs`.
///
/// Pinning the mtime is the point: "started" and "last active" have to be able
/// to disagree, and letting the filesystem date the writes would make the order
/// depend on how fast the test ran.
fn seed_dated_session(root: &std::path::Path, id: &str, cwd: &str, created: &str, mtime_secs: u64) {
    let path = common::seed_transcript(
        root,
        "-workspace",
        id,
        &[json!({
            "type": "user",
            "cwd": cwd,
            "timestamp": created,
            "message": {"content": [{"type": "text", "text": "hello"}]},
        })],
    );
    common::set_mtime(&path, mtime_secs);
}

/// A session id that is a plain uuid, distinguished by `n`.
fn session_id(n: usize) -> String {
    format!("aaaaaaaa-1111-4111-8111-{n:012}")
}

#[tokio::test]
async fn recent_directories_rank_by_when_work_started_not_by_last_activity() {
    let probe = Probe::start().await;
    let root = probe.local_root();
    // beta was started most recently but has been quiet since; alpha was started
    // earlier and is still being appended to. Ranking by activity would put
    // alpha first, which is the answer this route deliberately does not give.
    seed_dated_session(&root, &session_id(1), "/w/beta", "2026-06-01T00:00:00.000Z", 1_000);
    seed_dated_session(&root, &session_id(2), "/w/alpha", "2026-01-01T00:00:00.000Z", 9_000);
    seed_dated_session(&root, &session_id(3), "/w/alpha", "2026-03-01T00:00:00.000Z", 8_000);

    // `scope=all`: the fixtures are in the user's own root, and the picker
    // deliberately looks at every scope — see `sessions::recent_cwds`.
    let listed = probe.get_json("/api/sessions?scope=all").await;
    assert_eq!(listed["sessions"][0]["cwd"], "/w/alpha", "by activity, alpha leads");

    let body = probe.get_json("/api/sessions/recent-cwds").await;
    assert_eq!(
        body["cwds"],
        json!(["/w/beta", "/w/alpha"]),
        "one entry per directory, newest *start* first"
    );

    // Restricting to one CLI still answers; codex has nothing seeded here.
    assert_eq!(probe.get_json("/api/sessions/recent-cwds?source=claude").await["cwds"], body["cwds"]);
    assert_eq!(probe.get_json("/api/sessions/recent-cwds?source=codex").await["cwds"], json!([]));

    probe.stop().await;
}

#[tokio::test]
async fn gone_directories_are_the_session_directories_no_longer_there() {
    let probe = Probe::start().await;
    let root = probe.local_root();
    let disk = tempfile::tempdir().expect("a directory for the sessions to have run in");
    let here = disk.path().join("repo");
    std::fs::create_dir(&here).expect("a directory that stays");
    let removed = disk.path().join("worktrees/t1");
    let file = disk.path().join("notes.txt");
    std::fs::write(&file, "not a directory").expect("a file where a directory was");
    let path = |p: &std::path::Path| p.to_string_lossy().into_owned();
    seed_dated_session(&root, &session_id(1), &path(&here), "2026-06-01T00:00:00.000Z", 1_000);
    seed_dated_session(&root, &session_id(2), &path(&removed), "2026-06-02T00:00:00.000Z", 1_000);
    seed_dated_session(&root, &session_id(3), &path(&removed), "2026-06-03T00:00:00.000Z", 1_000);
    seed_dated_session(&root, &session_id(4), &path(&file), "2026-06-04T00:00:00.000Z", 1_000);

    // One entry per directory, sorted; the directory that is still there is not one.
    let mut expected = vec![path(&file), path(&removed)];
    expected.sort();
    assert_eq!(probe.get_json("/api/sessions/gone-cwds").await["cwds"], json!(expected));
    // Their sessions are still listed: only the picker leaves the directory out.
    assert_eq!(
        probe.get_json("/api/sessions?scope=all").await["sessions"].as_array().map(Vec::len),
        Some(4)
    );

    // Asked again within half a minute, it is the same answer: the disk is not
    // looked at for every picker that opens (`droppen_sessions::gone`, which
    // pins when it looks again).
    std::fs::create_dir_all(&removed).expect("the worktree, added again");
    assert_eq!(probe.get_json("/api/sessions/gone-cwds").await["cwds"], json!(expected));

    probe.stop().await;
}

#[tokio::test]
async fn recent_directories_stop_at_eight() {
    let probe = Probe::start().await;
    let root = probe.local_root();
    // Twelve directories, started in ascending order, so the newest eight run
    // from 12 down to 5 and the oldest four must not appear.
    for n in 1..=12 {
        let created = format!("2026-01-{n:02}T00:00:00.000Z");
        seed_dated_session(&root, &session_id(n), &format!("/w/dir{n:02}"), &created, 1_000);
    }

    let cwds: Vec<String> = serde_json::from_value(probe.get_json("/api/sessions/recent-cwds").await["cwds"].clone()).expect("a list of paths");
    assert_eq!(cwds.len(), 8);
    assert_eq!(cwds[0], "/w/dir12");
    assert_eq!(cwds[7], "/w/dir05");
    assert!(!cwds.contains(&"/w/dir04".to_string()), "the ninth-newest is over the cap");

    probe.stop().await;
}

#[tokio::test]
async fn a_sessions_checklist_comes_from_the_task_sidecars() {
    let probe = Probe::start().await;
    probe.seed_session(&probe.local_root(), SESSION_ID, &probe.workspace());

    let tasks = probe.local_root().join("tasks").join(SESSION_ID);
    std::fs::create_dir_all(&tasks).expect("tasks dir");
    // The CLI's own bookkeeping shares the directory with the tasks.
    std::fs::write(tasks.join(".lock"), "").expect("lock");
    std::fs::write(tasks.join(".highwatermark"), "10").expect("highwatermark");
    for (name, id, subject, status) in [
        ("1.json", "1", "first task", "completed"),
        ("2.json", "2", "second task", "in_progress"),
        ("10.json", "10", "tenth task", "pending"),
    ] {
        let task = json!({
            "id": id,
            "subject": subject,
            "description": "the long form",
            "activeForm": "doing it",
            "status": status,
            "blocks": [],
            "blockedBy": [],
        });
        std::fs::write(tasks.join(name), task.to_string()).expect("task");
    }

    let checklist = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}/checklist")).await;
    assert_eq!(checklist["total"], 3);
    assert_eq!(checklist["done"], 1);
    assert_eq!(checklist["items"][0]["title"], "first task", "`subject` is what the UI calls a title");
    assert_eq!(checklist["items"][1]["status"], "in_progress");
    assert_eq!(checklist["items"][2]["title"], "tenth task", "numbered, not ordered as text");

    probe.stop().await;
}

#[tokio::test]
async fn a_session_with_no_sidecars_has_an_empty_checklist_and_codex_has_none_at_all() {
    let probe = Probe::start().await;
    probe.seed_session(&probe.local_root(), SESSION_ID, &probe.workspace());

    let checklist = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}/checklist")).await;
    assert_eq!(checklist["items"], json!([]));
    assert_eq!((checklist["total"].as_u64(), checklist["done"].as_u64()), (Some(0), Some(0)));

    let (status, _) = probe.get(&format!("/api/sessions/codex/{SESSION_ID}/checklist")).await;
    assert_eq!(status, 404, "codex keeps no checklists");
    let (status, _) = probe.get("/api/sessions/claude/does-not-exist/checklist").await;
    assert_eq!(status, 404);

    probe.stop().await;
}

#[tokio::test]
async fn the_detail_reports_context_occupancy_against_the_models_own_window() {
    let probe = Probe::start().await;
    let path = probe.seed_session(&probe.local_root(), SESSION_ID, &probe.workspace());
    let turn = json!({
        "type": "assistant",
        "timestamp": "2026-08-27T10:00:00.000Z",
        "message": {
            "role": "assistant",
            "model": "claude-fable-5",
            "content": [{"type": "text", "text": "done"}],
            "usage": {"input_tokens": 2, "cache_read_input_tokens": 878_645, "cache_creation_input_tokens": 259, "output_tokens": 40},
        },
    });
    support::append_line(&path, &turn.to_string());

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(
        detail["contextTokens"], 878_906,
        "fresh input, cache reads and cache writes all occupy the window"
    );
    assert_eq!(detail["contextWindow"], 1_000_000, "a fable model is a long-context one");

    probe.stop().await;
}

/// #563: the detail tells the composer the mode the session's last turn ran
/// under, so a session with no pick of its own does not have to borrow one.
#[tokio::test]
async fn the_detail_reports_the_permission_the_last_turn_ran_under() {
    let probe = Probe::start().await;
    let path = probe.seed_session(&probe.local_root(), SESSION_ID, &probe.workspace());
    support::append_line(
        &path,
        &json!({
            "type": "user",
            "timestamp": "2026-08-27T09:59:59.000Z",
            "permissionMode": "plan",
            "message": {"role": "user", "content": [{"type": "text", "text": "go"}]},
        })
        .to_string(),
    );
    support::append_line(
        &path,
        &json!({
            "type": "assistant",
            "timestamp": "2026-08-27T10:00:00.000Z",
            "message": {"role": "assistant", "model": "claude-fable-5", "content": [{"type": "text", "text": "done"}]},
        })
        .to_string(),
    );

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(detail["cliChoice"]["permission"], "plan", "{detail}");

    probe.stop().await;
}

/// #446: a model asked for with `[1m]` runs against the 1M window, and
/// Claude Code records it without the marker (claude 2.1.312:
/// `--model deepseek-v4.1-flash[1m]` writes `"model":"deepseek-v4.1-flash"` on
/// the entry). The transcript alone reads as 200k; the process this server
/// started says 1M, and the composer is told the model it runs, marker and all.
#[tokio::test]
async fn a_session_run_with_a_long_context_ask_is_measured_against_the_long_window() {
    let probe = Probe::start().await;
    let workspace = probe.workspace();
    let path = probe.seed_session(&probe.managed_root(), SESSION_ID, &workspace);
    let turn = json!({
        "type": "assistant",
        "timestamp": "2026-10-31T07:00:00.000Z",
        "message": {
            "role": "assistant",
            "model": "deepseek-v4.1-flash",
            "content": [{"type": "text", "text": "done"}],
            "usage": {"input_tokens": 12, "cache_read_input_tokens": 29_988, "cache_creation_input_tokens": 0, "output_tokens": 3},
        },
    });
    support::append_line(&path, &turn.to_string());

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(
        (detail["contextWindow"].as_u64(), detail["cliChoice"]["model"].as_str()),
        (Some(200_000), Some("deepseek-v4.1-flash")),
        "with nothing running, the transcript is all there is"
    );

    let (status, body) = probe
        .send(
            "POST",
            &format!("/api/sessions/claude/{SESSION_ID}/message"),
            json!({"text": "carry on", "model": "deepseek-v4.1-flash[1m]"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let spawn = probe.wait_for_spawn(&workspace).await;
    assert_eq!(spawn.flag("--model"), Some("deepseek-v4.1-flash[1m]"));
    probe.wait_for_injection("claude", SESSION_ID).await;

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(detail["contextTokens"], 30_000, "the reading is the transcript's");
    assert_eq!(detail["contextWindow"], 1_000_000, "measured against the window the process runs: {detail}");
    assert_eq!(
        detail["cliChoice"]["model"], "deepseek-v4.1-flash[1m]",
        "so the composer offers, and sends, the model that is running"
    );

    probe.stop().await;
}

/// A session whose last turn says `deepseek-v4.1-flash`, as Claude Code
/// records a `deepseek-v4.1-flash[1m]` turn, and that nothing on this server
/// runs: its process ended, or it never had one here.
fn seed_a_long_context_turn(probe: &Probe) {
    let path = probe.seed_session(&probe.managed_root(), SESSION_ID, &probe.workspace());
    let turn = json!({
        "type": "assistant",
        "timestamp": "2026-10-31T07:00:00.000Z",
        "message": {
            "role": "assistant",
            "model": "deepseek-v4.1-flash",
            "content": [{"type": "text", "text": "done"}],
            "usage": {"input_tokens": 12, "cache_read_input_tokens": 29_988, "cache_creation_input_tokens": 0, "output_tokens": 3},
        },
    });
    support::append_line(&path, &turn.to_string());
}

/// With no process, what the next message asks for is the word on the model:
/// the composer's pick for the session. The marker comes from it, so the
/// window stays 1M, and the composer, which follows the transcript's model
/// after a turn, is handed the marked id to send rather than the bare one.
#[tokio::test]
async fn with_no_process_the_session_s_own_pick_names_the_long_context_variant() {
    let probe = Probe::start().await;
    seed_a_long_context_turn(&probe);
    probe
        .send_ok(
            "PUT",
            &format!("/api/composer-prefs/claude/{SESSION_ID}"),
            json!({"model": "deepseek-v4.1-flash[1m]"}),
            200,
        )
        .await;

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(detail["resident"], Value::Null, "nothing runs it here: {detail}");
    assert_eq!(detail["contextTokens"], 30_000);
    assert_eq!(detail["contextWindow"], 1_000_000, "{detail}");
    assert_eq!(detail["cliChoice"]["model"], "deepseek-v4.1-flash[1m]");

    // A pick of another model says nothing about this turn's window.
    probe
        .send_ok("PUT", &format!("/api/composer-prefs/claude/{SESSION_ID}"), json!({"model": "glm-5[1m]"}), 200)
        .await;
    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(
        (detail["contextWindow"].as_u64(), detail["cliChoice"]["model"].as_str()),
        (Some(200_000), Some("deepseek-v4.1-flash"))
    );

    probe.stop().await;
}

/// A peek names the model as the detail does, the long-context marker the
/// transcript leaves out included: here from the session's own pick.
#[tokio::test]
async fn a_peek_names_the_long_context_variant_as_the_detail_does() {
    let probe = Probe::start().await;
    seed_a_long_context_turn(&probe);
    probe
        .send_ok(
            "PUT",
            &format!("/api/composer-prefs/claude/{SESSION_ID}"),
            json!({"model": "deepseek-v4.1-flash[1m]"}),
            200,
        )
        .await;

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(detail["cliChoice"]["model"], "deepseek-v4.1-flash[1m]", "{detail}");
    let peek = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}/peek")).await;
    assert_eq!(peek, json!({"model": "deepseek-v4.1-flash[1m]"}));

    probe.stop().await;
}

/// With no process and no pick, a session bound to an env account runs the
/// model the account's block names (`ANTHROPIC_MODEL`), and that is where the
/// marker comes from.
#[tokio::test]
async fn with_no_process_and_no_pick_the_account_s_own_model_names_the_variant() {
    let probe = Probe::start().await;
    seed_a_long_context_turn(&probe);
    let created = probe
        .send_ok(
            "POST",
            "/api/accounts",
            json!({
                "label": "Gateway",
                "kind": "env",
                "env": "ANTHROPIC_AUTH_TOKEN=gateway-token-446\nANTHROPIC_BASE_URL=https://gateway.example.com\nANTHROPIC_MODEL=deepseek-v4.1-flash[1m]",
            }),
            201,
        )
        .await;
    let account = created["id"].as_str().expect("account id");
    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(detail["contextWindow"], 200_000, "an account the session is not bound to says nothing about it");

    probe
        .send_ok("PUT", &format!("/api/sessions/claude/{SESSION_ID}/account"), json!({"accountId": account}), 200)
        .await;
    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(detail["contextWindow"], 1_000_000, "{detail}");
    assert_eq!(detail["cliChoice"]["model"], "deepseek-v4.1-flash[1m]");

    probe.stop().await;
}

#[tokio::test]
async fn a_session_that_has_never_run_has_no_context_reading() {
    let probe = Probe::start().await;
    probe.seed_session(&probe.local_root(), SESSION_ID, &probe.workspace());

    let detail = probe.get_json(&format!("/api/sessions/claude/{SESSION_ID}")).await;
    assert_eq!(detail["contextTokens"], Value::Null);
    assert_eq!(detail["contextWindow"], 200_000, "an unknown model gets the ordinary window");

    probe.stop().await;
}
