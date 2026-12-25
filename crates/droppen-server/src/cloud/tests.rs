use std::collections::BTreeMap;

use super::file::CloudFile;
use crate::cloud::link_handoff::{self, Handoff};

use super::*;

/// A refusal's body, byte for byte: pages act on `error` and show
/// `message`, and the gateway's `bye` carries both.
#[test]
fn a_refusal_is_written_as_pinned() {
    let refused = refusal(StatusCode::FORBIDDEN, "no_remote_access", "not here");
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert_eq!(refused.body().to_string(), r#"{"error":"no_remote_access","message":"not here"}"#);
}

fn attempt(owner: &str, expires_ms: u64) -> Option<Attempt> {
    Some(Attempt {
        id: "a1".into(),
        nonce: "n1".into(),
        owner: owner.into(),
        hub: "wss://api.droppen.app".into(),
        hub_web: DEFAULT_HUB.into(),
        aggregate: true,
        expires_ms,
        handoff: None,
    })
}

fn code_of(e: ApiError) -> (u16, String) {
    (e.status().as_u16(), e.body()["error"].as_str().unwrap_or_default().to_string())
}

#[test]
fn an_attempt_is_only_the_opener_s_with_its_nonce_until_it_expires() {
    let slot = attempt("alice", 1_000);
    assert!(check_attempt(&slot, "a1", Some("n1"), "alice", 999).is_ok());
    assert_eq!(
        code_of(check_attempt(&slot, "a1", Some("n1"), "bob", 999).unwrap_err()),
        (403, "not_your_attempt".into())
    );
    assert_eq!(
        code_of(check_attempt(&slot, "a1", Some("n2"), "alice", 999).unwrap_err()),
        (403, "bad_nonce".into())
    );
    assert_eq!(
        code_of(check_attempt(&slot, "a1", Some("n1"), "alice", 1_000).unwrap_err()),
        (410, "expired".into())
    );
    assert_eq!(
        code_of(check_attempt(&slot, "a2", Some("n1"), "alice", 999).unwrap_err()),
        (404, "no_attempt".into())
    );
    assert_eq!(
        code_of(check_attempt(&None, "a1", Some("n1"), "alice", 999).unwrap_err()),
        (404, "no_attempt".into())
    );
}

/// Review of the local sign-in: `finish` checked the attempt, let go of
/// the lock, enrolled, and only then dropped it — two racing finishes
/// both got through. The attempt is checked and used up at once now.
#[test]
fn an_attempt_is_used_up_by_the_first_finish() {
    let mut slot = attempt("alice", 1_000);
    assert!(
        take_attempt(&mut slot, "a1", "n2", "alice", 999).is_err(),
        "a wrong nonce uses nothing up"
    );
    assert!(slot.is_some());
    assert!(take_attempt(&mut slot, "a1", "n1", "bob", 999).is_err(), "nor does someone else");
    assert!(slot.is_some());
    assert!(take_attempt(&mut slot, "a1", "n1", "alice", 999).is_ok());
    assert!(slot.is_none(), "used up");
    assert_eq!(
        code_of(take_attempt(&mut slot, "a1", "n1", "alice", 999).unwrap_err()),
        (404, "no_attempt".into())
    );
}

#[test]
fn the_popup_s_code_is_read_with_either_prefix_and_anything_else_is_a_bad_code() {
    let code = droppen_proto::identity::EnrollCode {
        account_fingerprint: [3; 16],
        secret: [4; 16],
    };
    let text = code.to_string();
    let body = &text["RH1-".len()..];
    for ok in [
        text.clone(),
        format!("DR1-{body}"),
        format!("dr1-{body}").to_lowercase(),
        format!(" {text}\n"),
    ] {
        assert_eq!(finish_code(&ok).unwrap(), code, "{ok}");
    }
    for bad in [
        format!("DRP1-{body}"),
        format!("RHP1-{body}"),
        format!("DR2-{body}"),
        "RH1-nope".into(),
        String::new(),
    ] {
        assert_eq!(code_of(finish_code(&bad).unwrap_err()), (400, "bad_code".into()), "{bad}");
    }
}

#[test]
fn a_bridged_device_is_refused_before_anything_else() {
    let bridged = MaybeIdentity(Some(droppen_http::identity::AuthIdentity {
        username: "cloud:d-abc".into(),
        token_sha256: None,
    }));
    assert_eq!(code_of(caller(&bridged).unwrap_err()), (403, "not_from_cloud".into()));
    let local = MaybeIdentity(Some(droppen_http::identity::AuthIdentity {
        username: "alice".into(),
        token_sha256: None,
    }));
    assert_eq!(caller(&local).unwrap().as_deref(), Some("alice"));
    assert_eq!(caller(&MaybeIdentity(None)).unwrap(), None);
}

fn created(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(u, c)| (u.to_string(), c.to_string())).collect()
}

/// Security review of S1-5, F8, and the user's decision of 2026-10-19:
/// other devices' copies go only to the owner and the local accounts the
/// owner allowed — never while there is no owner, it is gone, or
/// `cloud.json` does not read; and what was said of a name holds for that
/// account only (review of S1-7, round 3).
#[test]
fn only_the_owner_and_whom_it_allowed_see_other_devices() {
    let t = "2026-10-19T00:00:00.000Z";
    let accounts = created(&[("alice", t), ("bob", t), ("carol", t), ("dave", t)]);
    let file = CloudFile {
        owner: Some("alice".into()),
        remote_access: [("bob".to_string(), true), ("carol".to_string(), false)].into_iter().collect(),
        accounts_since: created(&[("alice", t), ("bob", t)]),
        ..CloudFile::default()
    };
    let sees = |file: Option<&CloudFile>, accounts: &BTreeMap<String, String>, auth: bool, user: Option<&str>| {
        sees_other_devices(file, accounts, auth, user)
    };
    assert!(sees(Some(&file), &accounts, true, Some("alice")), "the owner");
    assert!(sees(Some(&file), &accounts, true, Some("bob")), "let see them");
    assert!(!sees(Some(&file), &accounts, true, Some("carol")), "not let");
    assert!(!sees(Some(&file), &accounts, true, Some("dave")), "never asked about");
    assert!(!sees(Some(&file), &accounts, false, Some("alice")), "local authentication off");
    assert!(!sees(Some(&file), &accounts, true, None), "nobody signed in");
    let gone = created(&[("bob", t)]);
    assert!(
        !sees(Some(&file), &gone, true, Some("bob")),
        "the owner's account is gone: nor whom it allowed"
    );
    // Removed and made again under the same name: another account, which inherits nothing.
    let again = "2026-10-19T09:00:00.000Z";
    assert!(
        !sees(Some(&file), &created(&[("alice", again), ("bob", t)]), true, Some("alice")),
        "a new alice is not the owner"
    );
    assert!(
        !sees(Some(&file), &created(&[("alice", t), ("bob", again)]), true, Some("bob")),
        "a new bob is not allowed"
    );
    // An allowance from before accounts were bound: nobody's (the owner allows again).
    let unbound = CloudFile {
        accounts_since: created(&[("alice", t)]),
        ..file.clone()
    };
    assert!(!sees(Some(&unbound), &accounts, true, Some("bob")));
    // An owner from before accounts were bound: the account made before the sign-in only.
    let legacy = CloudFile {
        owner: Some("alice".into()),
        linked_at: droppen_base::time::parse_iso_ms(t).map(|ms| ms as u64 + 1),
        ..CloudFile::default()
    };
    assert!(sees(Some(&legacy), &accounts, true, Some("alice")));
    assert!(!sees(Some(&legacy), &created(&[("alice", again)]), true, Some("alice")));
    let ownerless = CloudFile {
        remote_access: [("bob".to_string(), true)].into_iter().collect(),
        accounts_since: created(&[("bob", t)]),
        ..CloudFile::default()
    };
    assert!(!sees(Some(&ownerless), &accounts, true, Some("bob")), "no owner: nobody");
    assert!(!sees(None, &accounts, true, Some("alice")), "cloud.json does not read");
}

fn valid_code() -> String {
    droppen_proto::identity::EnrollCode {
        account_fingerprint: [3; 16],
        secret: [4; 16],
    }
    .to_string()
}

/// An attempt's browser answer after it expired, or for an attempt that
/// takes none, is refused — and a refusal leaves the attempt be.
#[test]
fn an_answer_through_the_browser_is_refused_once_the_attempt_expired() {
    let machine = crate::cloud::link_handoff::HandoffMachine {
        hostname: "laptop".into(),
        sign_key: [1; 32],
        dh_key: [2; 32],
        enrolled: None,
    };
    let handoff = Handoff::new("https://droppen.app", "a1", 1_000, "http://127.0.0.1:8700", &machine);
    let reply = serde_json::json!({"code": valid_code()});
    let (_, sealed) = crate::cloud::link_handoff::answer(handoff.url(), &reply, None);
    let sealed = link_handoff::sealed_bytes(&sealed).unwrap();
    let with = |handoff: Option<Handoff>| attempt("alice", 1_000).map(|a| Attempt { handoff, ..a });
    let mut slot = with(Some(handoff.clone()));
    assert_eq!(
        code_of(take_handed_back(&mut slot, "a1", &sealed, 1_000).unwrap_err()),
        (410, "expired".into())
    );
    assert_eq!(
        code_of(take_handed_back(&mut slot, "a2", &sealed, 999).unwrap_err()),
        (404, "no_attempt".into())
    );
    let mut none = with(None);
    assert_eq!(
        code_of(take_handed_back(&mut none, "a1", &sealed, 999).unwrap_err()),
        (409, "no_handoff".into())
    );
    let (taken, reply) = take_handed_back(&mut slot, "a1", &sealed, 999).unwrap();
    assert_eq!((taken.owner.as_str(), reply.code), ("alice", valid_code()));
    assert!(slot.is_none());
}

#[test]
fn hubs_resolve_to_an_agent_origin_and_a_web_origin() {
    assert_eq!(DEFAULT_HUB, "https://api.droppen.app");
    assert_eq!(DEFAULT_HUB_WEB, "https://my.droppen.app");
    assert_eq!(resolve_hub(Some("https://api.droppen.app")).unwrap(), "wss://api.droppen.app");
    assert_eq!(web_origin("wss://api.droppen.app"), "https://api.droppen.app");
    assert_eq!(known_web_origin("wss://api.droppen.app"), "https://my.droppen.app");
    // The apex is a temporary machine alias during the compatibility window.
    assert_eq!(resolve_hub(Some("https://droppen.app")).unwrap(), "wss://droppen.app");
    assert_eq!(web_origin("wss://droppen.app"), "https://droppen.app");
    assert_eq!(known_web_origin("wss://droppen.app"), "https://droppen.app");
    assert_eq!(resolve_hub(Some("http://127.0.0.1:9000/")).unwrap(), "ws://127.0.0.1:9000");
    assert_eq!(web_origin("ws://127.0.0.1:9000"), "http://127.0.0.1:9000");
    assert_eq!(known_web_origin("ws://127.0.0.1:9000"), "http://127.0.0.1:9000");
    assert_eq!(code_of(resolve_hub(Some("http://evil.example")).unwrap_err()).1, "bad_hub");
}

/// The hand-over moves only a link the local owner signed in: an owner
/// that is an account — the desktop app's included — keeps it.
#[test]
fn only_a_link_the_local_owner_signed_in_is_handed_over() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(home.path().to_path_buf(), "handover");
    std::fs::create_dir_all(paths.instance_dir()).unwrap();
    let t = "2026-10-19T00:00:00.000Z".to_string();
    let accounts = vec![("droppen-app".to_string(), t.clone(), true), ("ada".to_string(), t.clone(), false)];
    assert_eq!(LinkFile::of(&paths).hand_over_from_local_owner(&accounts), Ok(None), "no cloud.json");
    let write = |owner: &str| {
        let file = CloudFile {
            owner: Some(owner.into()),
            ..CloudFile::default()
        };
        std::fs::write(LinkFile::of(&paths).path(), serde_json::to_vec(&file).unwrap()).unwrap();
    };
    write("droppen-app");
    assert_eq!(
        LinkFile::of(&paths).hand_over_from_local_owner(&accounts),
        Ok(None),
        "the app linked it: the app keeps it"
    );
    write(droppen_auth::LOCAL_OWNER);
    assert_eq!(
        LinkFile::of(&paths).hand_over_from_local_owner(&accounts[..1]),
        Ok(None),
        "no user account yet: nobody to hand it to"
    );
    assert_eq!(LinkFile::of(&paths).hand_over_from_local_owner(&accounts), Ok(Some("ada".into())));
    let file: CloudFile = serde_json::from_slice(&std::fs::read(LinkFile::of(&paths).path()).unwrap()).unwrap();
    assert_eq!(file.owner.as_deref(), Some("ada"));
    assert_eq!(file.accounts_since.get("ada"), Some(&t));
}

#[test]
fn the_owner_decides_whether_this_computer_controls_others() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "wanttest");
    std::fs::create_dir_all(paths.instance_dir()).unwrap();
    let file = crate::cloud::LinkFile::of(&paths).path();
    // Enrolled from the command line: no file, on.
    assert!(crate::cloud::LinkFile::of(&paths).wants_aggregator());
    let write = |v: serde_json::Value| std::fs::write(&file, v.to_string()).unwrap();
    // Signed in from the local settings, with aggregation (the default): on.
    write(serde_json::json!({"owner": "alice", "aggregate": true, "linkedAt": 5}));
    assert!(crate::cloud::LinkFile::of(&paths).wants_aggregator());
    // Without it, or turned off by a release from before (no `aggregatorOff`): off.
    write(serde_json::json!({"owner": "alice", "aggregate": false, "linkedAt": 5}));
    assert!(!crate::cloud::LinkFile::of(&paths).wants_aggregator());
    // Turned off: off, whatever else.
    write(serde_json::json!({"aggregate": true, "aggregatorOff": true}));
    assert!(!crate::cloud::LinkFile::of(&paths).wants_aggregator());
    // A file with no sign-in in it (an owner set before any): on.
    write(serde_json::json!({"remoteAccess": {}}));
    assert!(crate::cloud::LinkFile::of(&paths).wants_aggregator());
    // A file that does not parse may be the owner's "off": off (N3).
    std::fs::write(&file, b"{\"aggregatorOff\": tr").unwrap();
    assert!(!crate::cloud::LinkFile::of(&paths).wants_aggregator());
}

/// The aggregator's [`droppen_agent::aggregator::Switch`] is `cloud.json` as it is
/// when asked: one value follows every change of the file.
#[test]
fn the_aggregators_switch_reads_the_file_on_every_ask() {
    use droppen_agent::aggregator::Switch;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "switchtest");
    std::fs::create_dir_all(paths.instance_dir()).unwrap();
    let switch = LinkFile::of(&paths);
    assert!(switch.is_on(), "no file: on");
    std::fs::write(switch.path(), br#"{"aggregate": false, "aggregatorOff": true}"#).unwrap();
    assert!(!switch.is_on(), "turned off");
    std::fs::write(switch.path(), br#"{"aggregate": true}"#).unwrap();
    assert!(switch.is_on(), "on again");
    std::fs::write(switch.path(), b"{\"aggregatorOff\": tr").unwrap();
    assert!(!switch.is_on(), "does not parse: off");
}
