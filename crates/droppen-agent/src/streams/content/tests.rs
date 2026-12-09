use super::super::test_transcripts::{encode_fp, fingerprint_chain, TestItems, TestRow, RESUME_OVERLAP};
use super::*;

fn items(n: usize, text_len: usize) -> TestItems {
    TestItems::of(
        (0..n)
            .map(|i| {
                serde_json::json!({
                    "role": "assistant", "kind": "text", "text": format!("{i}:{}", "x".repeat(text_len)),
                    "detail": null, "toolName": null, "meta": null, "isError": false, "question": null,
                    "timestamp": null, "truncated": false,
                })
            })
            .collect(),
    )
}

#[test]
fn a_delta_starts_at_the_newest_position_both_sides_agree_on() {
    let path = std::path::Path::new("/tmp/t.jsonl");
    let mut list = items(10, 5);
    let chain = fingerprint_chain(path, &list);
    let cursor = SessionCursor::at(0, 10, &chain, "s");
    assert_eq!(cursor.delta(&chain), Delta::None);
    list.0.extend(items(2, 7).0);
    let grown = fingerprint_chain(path, &list);
    assert_eq!(cursor.delta(&grown), Delta::From(10), "appended: from the old end");
    // The last item rewritten in place (a tool result attaching).
    let mut rewritten = items(10, 5);
    rewritten.0[9]["text"] = "changed".into();
    let chain2 = fingerprint_chain(path, &rewritten);
    assert_eq!(cursor.delta(&chain2), Delta::From(9));
    // Rewritten further back than the cursor remembers: rebuild.
    let mut early = items(10, 5);
    early.0[0]["text"] = "changed".into();
    assert_eq!(cursor.delta(&fingerprint_chain(path, &early)), Delta::Rebuild);
    // Another file entirely.
    assert_eq!(
        cursor.delta(&fingerprint_chain(std::path::Path::new("/tmp/other"), &list)),
        Delta::Rebuild
    );
}

/// A chip that came or went with a mentioned file leaves the chain where
/// it was, so the copy holds what it held: nothing to send, however far
/// back the item is.
#[test]
fn a_chip_that_comes_or_goes_is_no_delta() {
    let path = std::path::Path::new("/tmp/t.jsonl");
    let cursor = SessionCursor::at(0, 10, &fingerprint_chain(path, &items(10, 5)), "s");
    let mut chipped = items(10, 5);
    chipped.1.insert(0, chipped.0[0].clone());
    chipped.0[0]["files"] = serde_json::json!([{"name": "notes.md", "path": "/u/notes.md"}]);
    assert_eq!(cursor.delta(&fingerprint_chain(path, &chipped)), Delta::None);

    let mut renamed = items(10, 5);
    renamed.0[0]["files"] = serde_json::json!([{"name": "notes.md", "path": "/u/notes.md"}]);
    assert_eq!(
        cursor.delta(&fingerprint_chain(path, &renamed)),
        Delta::Rebuild,
        "a file the transcript itself names is part of it"
    );
}

#[test]
fn session_bodies_fit_the_budget_cover_the_range_and_carry_the_fingerprints() {
    let path = std::path::Path::new("/tmp/t.jsonl");
    let list = items(40, 4000);
    let chain = fingerprint_chain(path, &list);
    let bodies = session_bodies(&list, 5, 40, &chain);
    assert!(bodies.len() > 1);
    let mut at = 5;
    for (end, body) in &bodies {
        assert!(body.len() <= BODY_BUDGET);
        let v: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(v["fromIndex"], at);
        assert_eq!(v["endIndex"], *end);
        assert_eq!(v["items"].as_array().unwrap().len(), end - at);
        assert_eq!(v["fp"], encode_fp(&chain.0[*end]));
        assert_eq!(v["prefixFp"], encode_fp(&chain.0[end - RESUME_OVERLAP]));
        at = *end;
    }
    assert_eq!(at, 40);
    // An empty range is one body that says so.
    let empty = session_bodies(&list, 40, 40, &chain);
    assert_eq!(empty.len(), 1);
    assert_eq!(serde_json::from_slice::<Value>(&empty[0].1).unwrap()["items"], serde_json::json!([]));
}

#[test]
fn an_item_too_big_for_a_record_is_cut_down_and_marked() {
    let path = std::path::Path::new("/tmp/t.jsonl");
    let mut list = items(3, 10);
    list.0[1]["detail"] = "é".repeat(200_000).into();
    let chain = fingerprint_chain(path, &list);
    let bodies = session_bodies(&list, 0, 3, &chain);
    let all: Vec<Value> = bodies
        .iter()
        .flat_map(|(_, b)| serde_json::from_slice::<Value>(b).unwrap()["items"].as_array().unwrap().clone())
        .collect();
    assert_eq!(all.len(), 3);
    assert_eq!(all[1]["rhOfflineTruncated"], true);
    assert_eq!(all[1]["truncated"], true);
    assert!(all[1]["detail"].as_str().unwrap().ends_with("[cut short in the offline copy]"));
    assert!(all[0].get("rhOfflineTruncated").is_none());
    for (_, b) in &bodies {
        assert!(b.len() <= BODY_BUDGET);
    }
}

/// A session-list row; `scope` as the list spells it (`owned`, `external`).
fn summary(id: &str, scope: &str, updated: &str) -> TestRow {
    TestRow::of(serde_json::json!({
        "pinned": false, "id": id, "source": "claude", "scope": scope, "server": "s", "title": "t",
        "cwd": null, "repoKey": null, "gitBranch": null, "updatedAt": updated, "createdAt": updated,
        "sizeBytes": 1, "filePath": "/x", "status": "idle", "activity": "idle", "resident": null,
        "claudeRoot": null, "accountId": null, "attentionAt": null, "unread": false, "unreadCount": 0,
    }))
}

#[test]
fn the_sync_scope_is_own_sessions_of_the_last_thirty_days() {
    let now = droppen_base::time::parse_iso("2026-10-15T12:00:00Z")
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let scope = Scope::default();
    assert!(scope.admits(&summary("a", "owned", "2026-10-14T00:00:00Z"), now));
    assert!(scope.admits(&summary("a", "owned", "2026-09-16T00:00:00Z"), now));
    assert!(!scope.admits(&summary("a", "owned", "2026-09-01T00:00:00Z"), now), "older than 30 days");
    assert!(
        !scope.admits(&summary("a", "external", "2026-10-14T00:00:00Z"), now),
        "~/.claude is not synced by default"
    );
    assert!(Scope { external: true, ..scope }.admits(&summary("a", "external", "2026-10-14T00:00:00Z"), now));
    assert!(!scope.admits(&summary("a", "owned", "not a date"), now));
    let rows = vec![
        summary("a", "owned", "2026-10-14T00:00:00Z"),
        summary("b", "external", "2026-10-14T00:00:00Z"),
    ];
    let kept = index_rows(&rows, &scope, now);
    assert_eq!(kept.keys().collect::<Vec<_>>(), vec!["claude/a"]);
}

#[test]
fn index_diffs_and_bodies() {
    let held: BTreeMap<String, String> = [("claude/a".into(), "{\"v\":1}".into()), ("claude/b".into(), "{\"v\":1}".into())].into();
    let now: BTreeMap<String, String> = [("claude/a".into(), "{\"v\":2}".into()), ("claude/c".into(), "{\"v\":1}".into())].into();
    let (ups, gone) = index_diff(&held, &now);
    assert_eq!(ups.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), vec!["claude/a", "claude/c"]);
    assert_eq!(gone, vec!["claude/b".to_string()]);
    let bodies = index_bodies(&ups, &gone, false, 7);
    assert_eq!(bodies.len(), 1);
    let v: Value = serde_json::from_slice(&bodies[0].0).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"upserts": [{"v": 2}, {"v": 1}], "removed": ["claude/b"], "asOf": 7})
    );
    // Many rows split across bodies; only the first carries `reset`.
    let many: Vec<(String, String)> = (0..100)
        .map(|i| (format!("claude/{i}"), format!("{{\"pad\":\"{}\"}}", "y".repeat(2000))))
        .collect();
    let split = index_bodies(&many, &[], true, 1);
    assert!(split.len() > 1);
    let firsts: Vec<bool> = split
        .iter()
        .map(|(b, ..)| serde_json::from_slice::<Value>(b).unwrap().get("reset").is_some())
        .collect();
    assert_eq!(firsts.iter().filter(|r| **r).count(), 1);
    assert!(firsts[0]);
    assert_eq!(split.iter().map(|(_, ups, _)| ups.len()).sum::<usize>(), 100);
    for (b, ..) in &split {
        assert!(b.len() <= BODY_BUDGET);
    }
}

#[test]
fn the_daily_index_record_and_the_window_page_are_session_and_index_bodies_old_readers_fold() {
    assert_eq!(serde_json::from_slice::<Value>(&as_of_body(42)).unwrap(), serde_json::json!({"asOf": 42}));
    let path = std::path::Path::new("/tmp/t.jsonl");
    let list = items(10, 5);
    let chain = fingerprint_chain(path, &list);
    let w: Value = serde_json::from_slice(&window_body(4, Some(1_760_000_000_000), &chain)).unwrap();
    assert_eq!(
        w,
        serde_json::json!({
            "fromIndex": 4, "items": [], "endIndex": 4,
            "fp": encode_fp(&chain.0[4]), "prefixFp": encode_fp(&chain.0[1]),
            "base": 4, "before": "2025-10-09T08:53:20.000Z",
        })
    );
    let undated: Value = serde_json::from_slice(&window_body(4, None, &chain)).unwrap();
    assert_eq!(undated["before"], Value::Null);
    // Item times: what parses, and nothing for what does not.
    let mut dated = items(3, 1);
    dated.0[0]["timestamp"] = "2026-10-15T08:00:01.000Z".into();
    dated.0[2]["timestamp"] = "not a time".into();
    assert_eq!(item_times(&dated), vec![Some(1_792_051_201_000), None, None]);
}

#[test]
fn the_status_keeps_no_credentials_and_its_fingerprint_ignores_the_time() {
    let accounts = serde_json::json!({"accounts": [{"id": "a1", "label": "work", "kind": "oauth", "provider": "anthropic", "email": "e@x", "usageEnabled": true, "token": "SECRET", "envKeys": ["K"]}], "defaultAccountId": "a1"});
    let a = StatusBody::new(
        1,
        Some("mac".into()),
        Some(0),
        Some(serde_json::json!({"hostname": "mac"})),
        Some(&accounts),
        None,
        Some(CliVersions {
            claude: Some("2.0".into()),
            codex: None,
        }),
    )
    .encode();
    let b = StatusBody::new(
        2,
        Some("mac".into()),
        Some(0),
        Some(serde_json::json!({"hostname": "mac"})),
        Some(&accounts),
        None,
        Some(CliVersions {
            claude: Some("2.0".into()),
            codex: None,
        }),
    )
    .encode();
    let text = String::from_utf8(a.clone()).unwrap();
    assert!(!text.contains("SECRET") && !text.contains("envKeys"));
    assert_eq!(
        serde_json::from_slice::<Value>(&a).unwrap()["accounts"]["accounts"][0]["rotation"],
        Value::Null,
        "absent stays absent"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&a).unwrap()["accounts"]["local"],
        Value::Null,
        "a list without local logins"
    );
    assert_eq!(status_fingerprint(&a), status_fingerprint(&b));
    let c = StatusBody::new(
        3,
        Some("mac".into()),
        Some(0),
        Some(serde_json::json!({"hostname": "other"})),
        None,
        None,
        None,
    )
    .encode();
    assert_ne!(status_fingerprint(&a), status_fingerprint(&c));
    let renamed = StatusBody::new(
        4,
        Some("studio".into()),
        Some(0),
        Some(serde_json::json!({"hostname": "mac"})),
        None,
        None,
        None,
    )
    .encode();
    assert_eq!(serde_json::from_slice::<Value>(&renamed).unwrap()["displayName"], "studio");
}

/// The local logins travel with the accounts — their state and whether
/// one was chosen as the default, so an offline Settings shows which
/// default is set — but not their rests, whose reasons are a CLI's words.
#[test]
fn the_status_carries_each_local_logins_state_and_choice_but_not_its_rests() {
    let accounts = serde_json::json!({
        "accounts": [{"id": "a1", "label": "work", "rotation": true, "rest": [{"scope": "all", "reason": "weekly limit"}]}],
        "defaultAccountId": null, "defaultCodexAccountId": null,
        "local": {
            "claude": {"state": "signed_out", "isDefault": true, "rest": [{"scope": "all", "class": "auth", "reason": "OAuth session expired"}]},
            "codex": {"state": "unknown", "isDefault": false, "rest": []},
        },
    });
    let body = StatusBody::new(1, Some("mac".into()), Some(0), None, Some(&accounts), None, None).encode();
    let parsed = serde_json::from_slice::<Value>(&body).unwrap();
    assert_eq!(parsed["accounts"]["accounts"][0]["rotation"], true, "whether each account may stand in");
    let local = &parsed["accounts"]["local"];
    assert_eq!(
        local,
        &serde_json::json!({"claude": {"state": "signed_out", "isDefault": true}, "codex": {"state": "unknown", "isDefault": false}})
    );
    let text = String::from_utf8(body).unwrap();
    assert!(
        !text.contains("OAuth session expired") && !text.contains("weekly limit"),
        "no rests, the accounts' nor the logins'"
    );

    // When Antigravity fields are present, they travel with the same digest shape (minus rests).
    let with_agy = serde_json::json!({
        "accounts": [],
        "defaultAccountId": null,
        "defaultCodexAccountId": null,
        "defaultAgyAccountId": "agy-1",
        "local": {
            "claude": {"state": "signed_in", "isDefault": false, "rest": []},
            "codex": {"state": "unknown", "isDefault": false, "rest": []},
            "agy": {"state": "signed_in", "isDefault": false, "rest": [{"scope": "gemini", "reason": "quota exhausted"}]},
        },
    });
    let agy_body = StatusBody::new(1, Some("mac".into()), Some(0), None, Some(&with_agy), None, None).encode();
    let agy_parsed = serde_json::from_slice::<Value>(&agy_body).unwrap();
    assert_eq!(agy_parsed["accounts"]["defaultAgyAccountId"], "agy-1");
    assert_eq!(agy_parsed["accounts"]["local"]["agy"], serde_json::json!({"state": "signed_in", "isDefault": false}));
    assert!(!String::from_utf8(agy_body).unwrap().contains("quota exhausted"));
}

#[test]
fn the_status_says_what_the_computer_runs() {
    let body = StatusBody::new(1, Some("box".into()), Some(0), None, None, None, None);
    let os = Os {
        name: "macos".into(),
        version: Some("15.3".into()),
        distro: None,
        arch: "aarch64".into(),
    };
    let with = body.clone().with_system(&os, "0.2.122").encode();
    let body = body.encode();
    let v: Value = serde_json::from_slice(&with).unwrap();
    assert_eq!((v["os"]["name"].as_str(), v["agentVersion"].as_str()), (Some("macos"), Some("0.2.122")));
    assert_eq!(v["displayName"], "box", "the rest is as it was");
    assert_ne!(
        status_fingerprint(&body),
        status_fingerprint(&with),
        "an upgrade is a change worth writing"
    );
}

#[test]
fn account_changes_go_into_the_status_and_change_it() {
    use crate::state::Alarm;
    let body = StatusBody::new(1, Some("box".into()), Some(0), None, None, None, None);
    assert_eq!(body.clone().with_changes(&[]).encode(), body.encode(), "no changes, no field");
    let changes = [Alarm {
        at_ms: 7,
        what: "device m-2 (runs AI) was added by d-1".into(),
    }];
    let with = body.clone().with_changes(&changes).encode();
    let body = body.encode();
    let v: Value = serde_json::from_slice(&with).unwrap();
    assert_eq!(v["changes"][0]["atMs"], 7);
    assert_eq!(v["changes"][0]["what"], "device m-2 (runs AI) was added by d-1");
    assert_ne!(status_fingerprint(&with), status_fingerprint(&body), "a new change is a new record");
}

#[test]
fn the_devices_that_opened_a_channel_are_always_in_the_status_and_change_it() {
    use crate::state::{Controller, Controllers};
    let body = StatusBody::new(1, Some("box".into()), Some(0), None, None, None, None);
    let nobody = Controllers {
        from: 0,
        from_ms: 1_000,
        seq: 4,
        devices: Vec::new(),
    };
    let empty = body.clone().with_controllers(Some(&nobody)).encode();
    let v: Value = serde_json::from_slice(&empty).unwrap();
    assert_eq!(
        v["controllers"],
        serde_json::json!({"from": 0, "fromMs": 1_000, "seq": 4, "devices": []}),
        "there even when nobody opened a channel: its absence means an agent that does not say"
    );
    assert_eq!(v["displayName"], "box", "the rest is as it was");
    assert_ne!(status_fingerprint(&empty), status_fingerprint(&body.encode()));
    let one = Controllers {
        devices: vec![Controller {
            id: "d-1".into(),
            first_ms: 2_000,
        }],
        ..nobody.clone()
    };
    let named: Value = serde_json::from_slice(&body.clone().with_controllers(Some(&one)).encode()).unwrap();
    assert_eq!(named["controllers"]["devices"], serde_json::json!([{"id": "d-1", "firstMs": 2_000}]));
    let with_one = body.clone().with_controllers(Some(&one)).encode();
    assert_ne!(
        status_fingerprint(&with_one),
        status_fingerprint(&empty),
        "a device that opened a channel is a new record"
    );
    let moved = Controllers { seq: 5, ..nobody };
    assert_ne!(
        status_fingerprint(&body.clone().with_controllers(Some(&moved)).encode()),
        status_fingerprint(&empty),
        "and so is the chain moving on"
    );
    let unknown: Value = serde_json::from_slice(&body.clone().with_controllers(None).encode()).unwrap();
    assert_eq!(unknown["controllers"], Value::Null, "no chain yet: nothing to say");
}

#[test]
fn alarms_go_into_the_status_and_change_it() {
    use crate::state::Alarm;
    let body = StatusBody::new(5, Some("studio".into()), Some(0), None, None, None, None);
    assert_eq!(body.clone().with_alarms(&[]).encode(), body.encode(), "no alarms, no field");
    let alarms = [Alarm {
        at_ms: 4,
        what: "the hub served a device chain that conflicts with this device's".into(),
    }];
    let with = body.clone().with_alarms(&alarms).encode();
    let body = body.encode();
    let v: Value = serde_json::from_slice(&with).unwrap();
    assert_eq!(v["alarms"][0]["atMs"], 4);
    assert!(v["alarms"][0]["what"].as_str().unwrap().contains("conflicts"));
    assert_ne!(status_fingerprint(&with), status_fingerprint(&body), "a new alarm is a new record");
}
