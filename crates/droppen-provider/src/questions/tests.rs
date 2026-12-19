use super::*;
use serde_json::json;

const SESSION: &str = "11111111-1111-4111-8111-111111111111";

fn store() -> (tempfile::TempDir, Questions) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = droppen_instance::db::at(dir.path().join("state.db"));
    (dir, Questions::new(db))
}

fn colours() -> Value {
    json!([
        {"question": "Which colour do you prefer?", "header": "Colour",
         "options": [{"label": "Red", "description": "Warm"}, {"label": "Blue", "description": "Cool"}],
         "multiSelect": false},
        {"question": "Which toppings?", "header": "Toppings",
         "options": [{"label": "Cheese"}, {"label": "Olives"}, {"label": "Basil"}],
         "multiSelect": true}
    ])
}

/// A session's feed resends its state whenever the state's bytes change,
/// every poll. An answered question must therefore read back as the same
/// bytes each time, whatever order its answers were given in.
#[test]
fn an_answered_question_reads_as_the_same_bytes_every_time() {
    let stored = Stored {
        request_id: "req-1".into(),
        session_id: SESSION.into(),
        tool_use_id: Some("toolu-1".into()),
        questions: colours(),
        state: QuestionState::Answered,
        answer: Some(Answer {
            answers: BTreeMap::from([
                ("Which toppings?".to_string(), "Cheese, Olives".to_string()),
                ("Which colour do you prefer?".to_string(), "Blue".to_string()),
                ("Which size?".to_string(), "Large".to_string()),
                ("Which crust?".to_string(), "Thin".to_string()),
            ]),
            ..Answer::default()
        }),
        delivery: None,
        answered_by: None,
        answered_ms: Some(2),
        created_ms: 1,
    };
    let first = serde_json::to_string(&serde_json::to_value(stored.wire()).expect("value")).expect("json");
    for _ in 0..50 {
        let again = serde_json::to_string(&serde_json::to_value(stored.wire()).expect("value")).expect("json");
        assert_eq!(again, first, "the same answers must serialise to the same bytes");
    }
    let sorted = r#""answers":{"Which colour do you prefer?":"Blue","Which crust?":"Thin","Which size?":"Large","Which toppings?":"Cheese, Olives"}"#;
    assert!(first.contains(sorted), "{first}");
}

/// The exact line the CLI writes, read back into everything the driver
/// acts on.
#[test]
fn a_can_use_tool_request_is_read_with_everything_the_answer_needs() {
    let line: Value = serde_json::from_str(
        r#"{"type":"control_request","request_id":"req-1","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","display_name":"AskUserQuestion","input":{"questions":[{"question":"Which colour do you prefer?","header":"Colour","options":[{"label":"Red","description":"Warm"},{"label":"Blue","description":"Cool"}],"multiSelect":false}]},"tool_use_id":"toolu_1","requires_user_interaction":true}}"#,
    )
    .expect("json");
    let request = PermissionRequest::parse(&line).expect("a permission request");
    assert_eq!(request.request_id, "req-1");
    assert!(request.is_question());
    assert_eq!(request.tool_use_id.as_deref(), Some("toolu_1"));
    assert_eq!(question_texts(&request.questions()), vec!["Which colour do you prefer?".to_string()]);

    let other: Value = serde_json::from_str(
        r#"{"type":"control_request","request_id":"req-2","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"/etc/x"},"decision_reason":"outside the workspace"}}"#,
    )
    .expect("json");
    let other = PermissionRequest::parse(&other).expect("a permission request");
    assert!(!other.is_question());
    assert_eq!(other.reason.as_deref(), Some("outside the workspace"));
    assert!(permission_denial(&other).contains("Permission to use Write was denied (outside the workspace)"));
    assert!(permission_denial(&other).contains("Droppen"));

    let interrupt: Value = serde_json::from_str(r#"{"type":"control_request","request_id":"x","request":{"subtype":"interrupt"}}"#).expect("json");
    assert_eq!(PermissionRequest::parse(&interrupt), None, "only can_use_tool is a permission request");
}

/// The answer the CLI takes: the questions echoed verbatim, the answers
/// keyed by the exact question text, a multi-select joined with ", ".
#[test]
fn an_answer_echoes_the_questions_and_keys_by_their_exact_text() {
    let questions = colours();
    let answer = Answer {
        answers: BTreeMap::from([
            ("Which colour do you prefer?".to_string(), "Blue".to_string()),
            ("Which toppings?".to_string(), join_choices(&["Cheese".into(), "Olives".into()])),
        ]),
        notes: BTreeMap::new(),
        response: None,
    };
    let response = allow(&questions, &answer);
    assert_eq!(response["behavior"], "allow");
    assert_eq!(
        response["updatedInput"]["questions"], questions,
        "echoed verbatim — the CLI rebuilds the call from it"
    );
    assert_eq!(response["updatedInput"]["answers"]["Which colour do you prefer?"], "Blue");
    assert_eq!(response["updatedInput"]["answers"]["Which toppings?"], "Cheese, Olives");
    assert!(response["updatedInput"].get("response").is_none(), "nothing said, nothing sent");
    assert!(response["updatedInput"].get("annotations").is_none());

    let line: Value = serde_json::from_str(&control_response("req-1", &response)).expect("one line of json");
    assert_eq!(line["type"], "control_response");
    assert_eq!(line["response"]["subtype"], "success");
    assert_eq!(line["response"]["request_id"], "req-1");
    assert_eq!(line["response"]["response"], response);
}

/// "Other": the user's own words, as the answer and beside it — and never
/// as a `response` beside a choice, because claude 2.1.295 then reports
/// the response *instead of* the answers.
#[test]
fn free_text_notes_and_a_response_ride_along() {
    let questions = colours();
    let answer = Answer {
        answers: BTreeMap::from([("Which colour do you prefer?".to_string(), "Teal, if you have it".to_string())]),
        notes: BTreeMap::from([("Which colour do you prefer?".to_string(), "for the header only".to_string())]),
        response: Some("and make it quick".to_string()),
    };
    let response = allow(&questions, &answer);
    assert_eq!(response["updatedInput"]["answers"]["Which colour do you prefer?"], "Teal, if you have it");
    assert_eq!(
        response["updatedInput"]["annotations"]["Which colour do you prefer?"]["notes"], "for the header only; and make it quick",
        "the words beside a choice ride with it"
    );
    assert!(response["updatedInput"].get("response").is_none(), "a response would drop the answers");

    // Beside a choice with no note, the words become its note: on the last
    // question answered, in the order they were asked.
    let both = Answer {
        answers: BTreeMap::from([
            ("Which colour do you prefer?".to_string(), "Blue".to_string()),
            ("Which toppings?".to_string(), "Basil".to_string()),
        ]),
        response: Some("thanks".to_string()),
        ..Answer::default()
    };
    let response = allow(&questions, &both);
    assert_eq!(response["updatedInput"]["annotations"]["Which toppings?"]["notes"], "thanks");
    assert!(response["updatedInput"]["annotations"].get("Which colour do you prefer?").is_none());

    // Instead of a choice — the composer's message while the question is
    // open — the words are the response, and there is nothing to drop.
    let said = Answer {
        response: Some("  just pick one  ".to_string()),
        ..Answer::default()
    };
    let response = allow(&questions, &said);
    assert_eq!(response["updatedInput"]["response"], "just pick one");
    assert_eq!(response["updatedInput"]["answers"], json!({}));
    assert_eq!(response["updatedInput"]["questions"], questions);

    assert_eq!(deny(DISMISSED), json!({"behavior": "deny", "message": DISMISSED}));
    assert_eq!(
        join_choices(&[" a ".into(), "".into(), "b".into()]),
        "a, b",
        "blank choices are not choices"
    );
}

/// One question, in the bytes the CLI writes it with.
const COLOUR: &str = r#"[{"question":"Which colour do you prefer?","header":"Colour","options":[{"label":"Red","description":"Warm"},{"label":"Blue","description":"Cool"}],"multiSelect":false}]"#;

/// The line an answer goes out as, whole, because key order is part of
/// what the CLI is handed and a `Value` compares equal in any order.
///
/// Asked toppings first, so the sorted order of `answers` and
/// `annotations` is visibly not the asked one; read off the CLI's own
/// request line, so the echoed questions keep the CLI's key order.
#[test]
fn an_answer_with_notes_goes_out_as_exactly_these_bytes() {
    let line: Value = serde_json::from_str(concat!(
        r#"{"type":"control_request","request_id":"req-1","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":["#,
        r#"{"question":"Which toppings?","header":"Toppings","options":[{"label":"Cheese","description":"Mild"},{"label":"Olives"}],"multiSelect":true},"#,
        r#"{"question":"Which colour do you prefer?","header":"Colour","options":[{"label":"Red"},{"label":"Blue"}],"multiSelect":false}"#,
        r#"]},"tool_use_id":"toolu_1"}}"#,
    ))
    .expect("json");
    let request = PermissionRequest::parse(&line).expect("a permission request");
    let answer = Answer {
        answers: BTreeMap::from([
            ("Which toppings?".to_string(), "Cheese, Olives".to_string()),
            ("Which colour do you prefer?".to_string(), "Blue".to_string()),
        ]),
        notes: BTreeMap::from([("Which toppings?".to_string(), "no \"extra\" cheese".to_string())]),
        response: Some("thanks — 谢谢".to_string()),
    };
    assert_eq!(
        control_response(&request.request_id, &allow(&request.questions(), &answer)),
        concat!(
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"req-1","response":"#,
            r#"{"behavior":"allow","updatedInput":{"questions":["#,
            r#"{"question":"Which toppings?","header":"Toppings","options":[{"label":"Cheese","description":"Mild"},{"label":"Olives"}],"multiSelect":true},"#,
            r#"{"question":"Which colour do you prefer?","header":"Colour","options":[{"label":"Red"},{"label":"Blue"}],"multiSelect":false}],"#,
            r#""answers":{"Which colour do you prefer?":"Blue","Which toppings?":"Cheese, Olives"},"#,
            r#""annotations":{"Which colour do you prefer?":{"notes":"thanks — 谢谢"},"Which toppings?":{"notes":"no \"extra\" cheese"}}}}}}"#,
        )
    );
}

/// Words typed instead of a choice: `answers` is still there, empty, and
/// `response` comes after it.
#[test]
fn a_response_typed_instead_of_a_choice_goes_out_as_exactly_these_bytes() {
    let questions: Value = serde_json::from_str(COLOUR).expect("json");
    let said = Answer {
        response: Some("  just pick one  ".to_string()),
        ..Answer::default()
    };
    assert_eq!(
        allow(&questions, &said).to_string(),
        [
            r#"{"behavior":"allow","updatedInput":{"questions":"#,
            COLOUR,
            r#","answers":{},"response":"just pick one"}}"#
        ]
        .concat()
    );
}

/// Which keys an answer leaves out, rather than sending as `null`: no
/// `annotations` without a note, and no `response` beside a choice or
/// when only blanks were typed. With a note and words but no choice,
/// all four go out, in this order.
#[test]
fn an_answer_leaves_out_the_keys_it_has_nothing_for() {
    let questions: Value = serde_json::from_str(COLOUR).expect("json");
    let blue = || BTreeMap::from([("Which colour do you prefer?".to_string(), "Blue".to_string())]);
    let chosen = [
        r#"{"behavior":"allow","updatedInput":{"questions":"#,
        COLOUR,
        r#","answers":{"Which colour do you prefer?":"Blue"}}}"#,
    ]
    .concat();
    let only_a_choice = Answer {
        answers: blue(),
        ..Answer::default()
    };
    assert_eq!(allow(&questions, &only_a_choice).to_string(), chosen);
    let a_choice_and_blanks = Answer {
        answers: blue(),
        response: Some("   ".to_string()),
        ..Answer::default()
    };
    assert_eq!(allow(&questions, &a_choice_and_blanks).to_string(), chosen);
    let only_blanks = Answer {
        response: Some("   ".to_string()),
        ..Answer::default()
    };
    assert_eq!(
        allow(&questions, &only_blanks).to_string(),
        [r#"{"behavior":"allow","updatedInput":{"questions":"#, COLOUR, r#","answers":{}}}"#].concat()
    );
    let a_note_and_words = Answer {
        notes: BTreeMap::from([("Which colour do you prefer?".to_string(), "for the header".to_string())]),
        response: Some("you pick".to_string()),
        ..Answer::default()
    };
    assert_eq!(
        allow(&questions, &a_note_and_words).to_string(),
        [
            r#"{"behavior":"allow","updatedInput":{"questions":"#,
            COLOUR,
            r#","answers":{},"annotations":{"Which colour do you prefer?":{"notes":"for the header"}},"response":"you pick"}}"#,
        ]
        .concat()
    );
}

/// Every refusal this server writes, and the error for a request it does
/// not handle, whole.
#[test]
fn refusals_and_errors_go_out_as_exactly_these_bytes() {
    assert_eq!(
        control_response("req-2", &deny(DISMISSED)),
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"req-2","response":{"behavior":"deny","message":"The user chose not to answer this question. Use your own judgement and carry on."}}}"#
    );
    assert_eq!(
        control_response("req-3", &deny(ANSWERED_ELSEWHERE)),
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"req-3","response":{"behavior":"deny","message":"The user answered this question in a separate message; read it and carry on."}}}"#
    );
    let write: Value = serde_json::from_str(
        r#"{"type":"control_request","request_id":"req-4","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"/etc/x"},"decision_reason":"outside the workspace"}}"#,
    )
    .expect("json");
    let write = PermissionRequest::parse(&write).expect("a permission request");
    assert_eq!(
        control_response(&write.request_id, &deny(&permission_denial(&write))),
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"req-4","response":{"behavior":"deny","message":"Permission to use Write was denied (outside the workspace). This session runs under Droppen, which does not grant interactive permissions; do it another way or ask the user to."}}}"#
    );
    assert_eq!(
        control_error("hook-1", "Droppen does not handle this request"),
        r#"{"type":"control_response","response":{"subtype":"error","request_id":"hook-1","error":"Droppen does not handle this request"}}"#
    );
}

#[test]
fn an_answer_must_answer_what_was_asked() {
    let questions = colours();
    let keyed = |key: &str| Answer {
        answers: BTreeMap::from([(key.to_string(), "Blue".to_string())]),
        ..Answer::default()
    };
    assert!(check_answer(&questions, &keyed("Which colour do you prefer?")).is_ok());
    assert!(
        check_answer(&questions, &keyed("which colour do you prefer?")).is_err(),
        "keyed by the exact text"
    );
    assert!(check_answer(&questions, &Answer::default()).is_err(), "an empty answer is not one");
    assert!(check_answer(
        &questions,
        &Answer {
            response: Some("just pick one".into()),
            ..Answer::default()
        }
    )
    .is_ok());
}

#[test]
fn an_answer_is_bounded_like_a_prompt_over_everything_it_says() {
    let at_the_bound = Answer {
        answers: BTreeMap::from([("Which colour do you prefer?".to_string(), "x".repeat(MAX_ANSWER_CHARS - 10))]),
        notes: BTreeMap::from([("Which colour do you prefer?".to_string(), "y".repeat(5))]),
        response: Some("z".repeat(5)),
    };
    assert!(check_answer_size(&at_the_bound).is_ok());
    let over = Answer {
        response: Some("z".repeat(6)),
        ..at_the_bound
    };
    assert!(check_answer_size(&over).is_err(), "counted together, not per field");
    assert!(
        check_answer_size(&Answer {
            response: Some("日".repeat(MAX_ANSWER_CHARS)),
            ..Answer::default()
        })
        .is_ok(),
        "characters, not bytes"
    );
}

/// The fallback once the process that asked is gone.
#[test]
fn an_answer_to_an_expired_question_reads_as_a_message_that_says_what_it_answers() {
    let questions = colours();
    let one = Answer {
        answers: BTreeMap::from([("Which colour do you prefer?".to_string(), "Blue".to_string())]),
        ..Answer::default()
    };
    assert_eq!(
        as_message(&questions, &one),
        "Answer to your question \"Which colour do you prefer?\": Blue"
    );
    let both = Answer {
        answers: BTreeMap::from([
            ("Which colour do you prefer?".to_string(), "Blue".to_string()),
            ("Which toppings?".to_string(), "Cheese, Olives".to_string()),
        ]),
        response: Some("thanks".into()),
        ..Answer::default()
    };
    assert_eq!(
        as_message(&questions, &both),
        "Answers to your questions:\n- \"Which colour do you prefer?\": Blue\n- \"Which toppings?\": Cheese, Olives\n\nthanks"
    );
    let said = Answer {
        response: Some("whatever you think".into()),
        ..Answer::default()
    };
    assert_eq!(
        as_message(&questions, &said),
        "Answer to your question \"Which colour do you prefer?\": whatever you think"
    );
}

/// Two devices, one question: the second is told who got there first.
#[test]
fn a_question_is_answered_once_and_the_second_answer_finds_the_first() {
    let (_dir, store) = store();
    let now = now_ms();
    assert!(store.open("req-1", SESSION, Some("toolu_1"), &colours(), now));
    assert!(
        !store.open("req-1", SESSION, Some("toolu_1"), &colours(), now),
        "a replay finds it on file"
    );

    let answer = Answer {
        answers: BTreeMap::from([("Which colour do you prefer?".to_string(), "Blue".to_string())]),
        ..Answer::default()
    };
    let delivery = allow(&colours(), &answer);
    let first = store
        .resolve(
            "req-1",
            &[QuestionState::Pending],
            QuestionState::Answered,
            Some(&answer),
            Resolution {
                delivery: Some(&delivery),
                by: Some("phone"),
                now: now + 5,
            },
        )
        .expect("the first answer wins");
    assert_eq!(first.state, QuestionState::Answered);
    assert_eq!(first.answered_by.as_deref(), Some("phone"));
    assert_eq!(first.answered_ms, Some(now + 5));
    assert_eq!(first.delivery, Some(delivery));

    let second = store
        .resolve(
            "req-1",
            &[QuestionState::Pending],
            QuestionState::Answered,
            Some(&answer),
            Resolution {
                delivery: None,
                by: Some("laptop"),
                now: now + 9,
            },
        )
        .expect_err("the second finds it answered");
    let second = second.expect("and is told by whom");
    assert_eq!(second.answered_by.as_deref(), Some("phone"));
    assert!(
        !store.close("req-1", QuestionState::Cancelled, now + 10),
        "an answered question is not cancelled after the fact"
    );
    assert!(store
        .resolve(
            "nope",
            &[QuestionState::Pending],
            QuestionState::Answered,
            None,
            Resolution {
                delivery: None,
                by: None,
                now,
            },
        )
        .unwrap_err()
        .is_none());

    let wire = store.for_session(SESSION, now + 10);
    assert_eq!(wire.len(), 1);
    assert_eq!(wire[0].state, QuestionState::Answered);
    assert_eq!(
        wire[0]
            .answers
            .0
            .as_ref()
            .and_then(|answers| answers.get("Which colour do you prefer?"))
            .map(String::as_str),
        Some("Blue")
    );
    assert_eq!(wire[0].questions.len(), 2);
    assert_eq!(wire[0].tool_use_id.0.as_deref(), Some("toolu_1"));
}

#[test]
fn a_question_whose_process_did_not_survive_expires_and_one_that_did_stays() {
    let (_dir, store) = store();
    let now = now_ms();
    store.open("held", SESSION, None, &colours(), now);
    store.open("orphan", "22222222-2222-4222-8222-222222222222", None, &colours(), now);
    assert_eq!(store.expire_unheld(&HashSet::from([SESSION.to_string()]), now + 1), 1);
    assert_eq!(store.get("held").map(|q| q.state), Some(QuestionState::Pending));
    assert_eq!(store.get("orphan").map(|q| q.state), Some(QuestionState::Expired));
    assert_eq!(store.pending_for(SESSION).len(), 1);

    // Expired is answerable, once: the answer becomes a message.
    assert!(store
        .resolve(
            "orphan",
            &[QuestionState::Expired],
            QuestionState::Answered,
            Some(&Answer::default()),
            Resolution {
                delivery: None,
                by: None,
                now: now + 2,
            },
        )
        .is_ok());
    assert!(store
        .resolve(
            "orphan",
            &[QuestionState::Expired],
            QuestionState::Answered,
            Some(&Answer::default()),
            Resolution {
                delivery: None,
                by: None,
                now: now + 3,
            },
        )
        .is_err());
    // An answer that could not be written goes back to waiting.
    assert!(store.rewind("orphan", QuestionState::Answered, QuestionState::Pending, now + 4));
    assert!(!store.rewind("orphan", QuestionState::Answered, QuestionState::Pending, now + 4), "once");
    let back = store.get("orphan").expect("row");
    assert_eq!((back.state, back.answer, back.answered_by), (QuestionState::Pending, None, None));
}

#[test]
fn settled_questions_older_than_a_week_are_pruned_and_pending_ones_never_are() {
    let (_dir, store) = store();
    let now = now_ms();
    let then = now - KEEP_FOR_MS - 1;
    store.open("old-answered", SESSION, None, &colours(), then);
    store.close("old-answered", QuestionState::Cancelled, then);
    store.open("old-pending", SESSION, None, &colours(), then);
    store.prune(now);
    assert!(store.get("old-answered").is_none());
    assert!(store.get("old-pending").is_some());
    assert_eq!(store.for_session(SESSION, now).len(), 1, "a pending question is shown however old it is");
}

#[test]
fn a_stream_user_line_names_the_calls_it_answers() {
    let line: Value = serde_json::from_str(
        r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"User has answered"}]}}"#,
    )
    .expect("json");
    assert_eq!(answered_tool_uses(&line), vec!["toolu_1".to_string()]);
    assert!(answered_tool_uses(&json!({"type": "assistant"})).is_empty());
}

#[test]
fn all_pending_returns_every_pending_question_oldest_first() {
    let (_dir, store) = store();
    store.open("q-later", "sess-b", None, &colours(), 2_000);
    store.open("q-earlier", "sess-a", None, &colours(), 1_000);
    store.open("q-settled", "sess-a", None, &colours(), 500);
    store.close("q-settled", QuestionState::Dismissed, 600);

    let pending = store.all_pending();
    let ids: Vec<(&str, &str)> = pending.iter().map(|q| (q.request_id.as_str(), q.session_id.as_str())).collect();
    assert_eq!(ids, vec![("q-earlier", "sess-a"), ("q-later", "sess-b")]);
}
