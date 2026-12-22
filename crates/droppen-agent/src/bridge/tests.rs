use super::*;
use serde_json::json;

const PLAIN: Standing = Standing {
    admin: false,
    view: View::Fresh,
    controls: true,
};
const ADMIN: Standing = Standing {
    admin: true,
    view: View::Fresh,
    controls: true,
};
const STALE_ADMIN: Standing = Standing {
    admin: true,
    view: View::Stale,
    controls: true,
};

/// The routes held back while the push keys are renewed: the key and a
/// subscription against it, however they are written — not forgetting a
/// subscription, nor anything else.
#[test]
fn the_push_key_routes_are_known_however_they_are_written() {
    for (method, path) in [
        ("GET", "/api/push/vapid"),
        ("get", "/api/push/vapid?x=1"),
        ("HEAD", "/api/push/vapid"),
        ("GET", "/api/push/%76apid"),
        ("POST", "/api/push/subscriptions"),
        ("POST", "/api/push/sub%73criptions#x"),
    ] {
        assert!(push_key_route(method, path), "{method} {path}");
    }
    for (method, path) in [
        ("DELETE", "/api/push/subscriptions"),
        ("POST", "/api/push/vapid"),
        ("GET", "/api/push/vapid/x"),
        ("GET", "/api/prefs"),
        ("POST", "/rh/rotate"),
    ] {
        assert!(!push_key_route(method, path), "{method} {path}");
    }
}

/// A device that is not an admin reaches every route that *uses* the
/// computer, and none that changes who signs in, what runs, its
/// credentials or its push — percent-encoded or not; an admin needs a
/// twelve-hour-fresh view for those; and nobody reaches the local Droppen
/// link or gateway over a channel.
#[test]
fn devices_that_are_not_admins_reach_only_what_uses_the_computer() {
    for (method, path) in [
        ("GET", "/api/sessions?limit=5"),
        ("POST", "/api/sessions/claude/abc/message"),
        ("POST", "/api/terminals"),
        ("GET", "/api/fs/read?path=%2Ftmp"),
        ("POST", "/api/fs/upload"),
        ("GET", "/api/settings"),
        ("GET", "/api/accounts"),
        ("PUT", "/api/sessions/claude/abc/account"),
        ("GET", "/api/auth/status"),
        ("GET", "/api/notify/config"),
        ("POST", "/api/scheduled-tasks"),
        ("POST", "/api/schedules"),
        ("GET", "/api/schedules/abc/runs?limit=5"),
        ("POST", "/api/schedules/abc/run"),
        // A person does it on their phone too; the route refuses the rest.
        ("POST", "/api/schedules/abc/approve"),
        ("GET", "/rh/info"),
        ("HEAD", "/api/sessions"),
        ("GET", "/api/sessions/claude/a%20b"),
        ("PUT", "/api/screens/order"),
        ("POST", "/api/notify/test"),
        // Which agents there are, by name: no values, nothing to run.
        ("GET", "/api/acp/agents"),
        ("POST", "/api/sessions/acp/abc/message"),
        // Where a session's inputs are: a read, like search.
        ("GET", "/api/sessions/claude/abc/inputs?origin=peer&before=10&limit=5"),
    ] {
        assert_eq!(refusal(method, path, PLAIN), None, "{method} {path}");
    }
    for (method, path) in [
        ("POST", "/api/server/self-upgrade"),
        ("post", "/api/server/self-upgrade"),
        ("GET", "/api/auth/sessions"),
        ("POST", "/api/auth/password"),
        ("DELETE", "/api/auth/sessions/s-1"),
        ("POST", "/api/auth/ticket"),
        ("POST", "/api/accounts"),
        ("PATCH", "/api/accounts/a-1"),
        ("DELETE", "/api/accounts/a-1"),
        ("PUT", "/api/accounts/default"),
        ("POST", "/api/accounts/setup-token"),
        // Its answer carries the token the capture read off the screen.
        ("GET", "/api/accounts/setup-token/c-1"),
        ("HEAD", "/api/accounts/setup-token/c-1"),
        ("head", "/api/accounts/setup-token/c-1"),
        ("PUT", "/api/notify/config"),
        ("PUT", "/api/chat-provider"),
        // They name the programs ACP sessions run.
        ("PUT", "/api/acp/agents/bub"),
        ("DELETE", "/api/acp/agents/bub"),
        ("POST", "/api/acp/agents/bub/check"),
        ("GET", "/api/acp/agents/bub/check"),
        ("POST", "/api/push/subscriptions"),
        ("GET", "/api/push/vapid"),
        ("POST", "/rh/machine-key"),
        ("POST", "/rh/display-name"),
        ("POST", "/rh/rotate"),
        ("post", "/rh/rotate?x=1"),
    ] {
        assert_eq!(refusal(method, path, PLAIN), Some(Refusal::LimitedDevice), "{method} {path}");
        assert_eq!(refusal(method, path, STALE_ADMIN), Some(Refusal::Stale(View::Stale)), "{method} {path}");
        assert_eq!(refusal(method, path, ADMIN), None, "{method} {path}");
    }
    for path in [
        "/api/cloud",
        "/api/cloud/link",
        "/api/cloud/link/return",
        "/api/cloud/unlink",
        "/api/agg/ws?ticket=x",
        "/api/%63loud/link",
    ] {
        assert_eq!(refusal("POST", path, ADMIN), Some(Refusal::NotFromCloud), "{path}");
        assert_eq!(refusal("GET", path, PLAIN), Some(Refusal::NotFromCloud), "{path}");
    }
    // A session's own `rh-notify`: its capability is a bearer only a
    // process this server spawned holds, which no channel carries.
    for path in ["/api/notify", "/api/%6Eotify", "/api/notify?x=1"] {
        assert_eq!(refusal("POST", path, ADMIN), Some(Refusal::NotFromCloud), "{path}");
        assert_eq!(refusal("POST", path, PLAIN), Some(Refusal::NotFromCloud), "{path}");
    }
    // The local session-to-session agent bus is loopback-only too.
    for (method, path) in [
        ("GET", "/api/agents"),
        ("GET", "/api/agents?source=claude"),
        ("POST", "/api/agents/send"),
        ("GET", "/api/agents/claude/abc/transcript"),
        ("POST", "/api/agents/status/subscribe"),
        ("POST", "/api/agents/status/receipts"),
        ("GET", "/api/agents/accounts"),
        ("POST", "/api/mcp-proxy/example-memory"),
        ("DELETE", "/api/mcp-proxy/example-memory"),
        ("GET", "/api/mcp-proxy/example-memory"),
        ("POST", "/api/mcp-proxy/example-memory/token"),
    ] {
        assert_eq!(refusal(method, path, ADMIN), Some(Refusal::NotFromCloud), "{method} {path}");
        assert_eq!(refusal(method, path, PLAIN), Some(Refusal::NotFromCloud), "{method} {path}");
    }
    // Cloud-enabled plugin routes are allowed (`Use`); management routes
    // (install, uninstall, enabled/cloud switches) stay `NotFromCloud`.
    for (method, path) in [
        ("GET", "/api/plugins"),
        ("GET", "/api/plugins/tasks/package"),
        ("POST", "/api/plugins/tasks/fetch"),
        ("GET", "/api/plugins/tasks/docs"),
        ("GET", "/api/plugins/tasks/docs/state"),
        ("PUT", "/api/plugins/tasks/docs/state"),
        ("GET", "/api/plugins/tasks/docs/events%2F2026-10"),
        ("PUT", "/api/plugins/tasks/docs/events%2f2026-10"),
        ("POST", "/api/plugins/tasks/batch"),
    ] {
        assert_eq!(refusal(method, path, ADMIN), None, "{method} {path}");
        assert_eq!(refusal(method, path, PLAIN), None, "{method} {path}");
    }
    for (method, path) in [
        ("POST", "/api/plugins"),
        ("DELETE", "/api/plugins/tasks"),
        ("PUT", "/api/plugins/tasks/enabled"),
        ("PUT", "/api/plugins/tasks/cloud"),
    ] {
        assert_eq!(refusal(method, path, ADMIN), Some(Refusal::NotFromCloud), "{method} {path}");
        assert_eq!(refusal(method, path, PLAIN), Some(Refusal::NotFromCloud), "{method} {path}");
    }
    for (method, path) in [
        ("GET", "/api/plugins/tasks/enabled"),
        ("GET", "/api/plugins/tasks/docs/events%2F2026-10/history"),
        ("GET", "/api/plugins/tasks/notices"),
        ("GET", "/api/plugins%2Ftasks/docs/state"),
        ("GET", "/api/%70lugins"),
    ] {
        assert_eq!(refusal(method, path, ADMIN), Some(Refusal::Unlisted), "{method} {path}");
        assert_eq!(refusal(method, path, PLAIN), Some(Refusal::Unlisted), "{method} {path}");
    }
    assert_eq!(Refusal::NotFromCloud.answer().0, 403);
    assert_eq!(Refusal::NotFromCloud.answer().1["error"], "not_from_cloud");
    // An allow-list: what no entry classifies is refused to everybody —
    // a route nobody registered, a method a route does not take, a
    // spelling the router would not match.
    for (method, path) in [
        ("GET", "/api/nope"),
        ("POST", "/api/sessions"),
        ("OPTIONS", "/api/sessions"),
        ("GET", "/api/sessions/"),
        ("GET", "/api/sessions/claude//detail"),
        ("POST", "/api/server/self%2Dupgrade"),
        ("POST", "/rh/direct"),
        ("GET", "/rh/nope"),
        ("GET", "/rh/rotate"),
        ("POST", "/rh/%72otate"),
        // The Tasks routes went into a plugin, and a plugin's prefix is
        // `/api/plugins` exactly: neither is a route the server registers.
        ("GET", "/api/tasks/state"),
        ("GET", "/api/pluginsfoo"),
    ] {
        assert_eq!(refusal(method, path, ADMIN), Some(Refusal::Unlisted), "{method} {path}");
        assert_eq!(refusal(method, path, PLAIN), Some(Refusal::Unlisted), "{method} {path}");
    }
    assert_eq!(Refusal::LimitedDevice.answer().0, 403);
    assert_eq!(Refusal::LimitedDevice.answer().1["error"], "limited_device");
    assert_eq!(Refusal::Stale(View::Stale).answer().0, 412);
    assert_eq!(Refusal::Unlisted.answer(), (403, Refusal::Unlisted.answer().1));
    assert_eq!(Refusal::Unlisted.answer().1["error"], "not_offered");
}

/// Every refusal, and the push-key answer while it renews, compared
/// whole: device pages of any version read these bodies.
#[test]
fn every_refusal_has_its_documented_body() {
    let cases = [
        (
            Refusal::LimitedDevice,
            403,
            json!({"error": "limited_device", "message": "this device cannot manage the account: ask an admin device, or change it on the device itself"}),
        ),
        (
            Refusal::Stale(View::Behind),
            412,
            json!({"error": "stale", "reason": "behind", "message": "an admin device has seen more of the account's device chain than the device you reach, which has to catch up first"}),
        ),
        (
            Refusal::Stale(View::Fork),
            412,
            json!({"error": "stale", "reason": "fork", "message": "the device you reach has a view of the account's device chain that conflicts with what an admin device vouched for"}),
        ),
        (
            Refusal::Stale(View::Stale),
            412,
            json!({"error": "stale", "reason": "stale", "message": "no admin device vouched for the account as the device you reach sees it in the last 12 hours: attest and retry"}),
        ),
        (
            Refusal::Stale(View::Fresh),
            412,
            json!({"error": "stale", "reason": "stale", "message": "no admin device vouched for the account as the device you reach sees it in the last 12 hours: attest and retry"}),
        ),
        (
            Refusal::Lapsed,
            412,
            json!({"error": "stale", "reason": "lapsed", "message": "the device you reach takes no control from this device now: no admin device vouched for the account as it sees it in the last 7 days, or this device may no longer control it"}),
        ),
        (
            Refusal::NotFromCloud,
            403,
            json!({"error": "not_from_cloud", "message": "this is done on the device itself only, not from another device"}),
        ),
        (
            Refusal::Unlisted,
            403,
            json!({"error": "not_offered", "message": "the device you reach does not offer that to other devices"}),
        ),
    ];
    for (refusal, status, body) in cases {
        assert_eq!(refusal.answer(), (status, body), "{refusal:?}");
    }
    assert_eq!(
        push_renewing_answer(),
        (
            503,
            json!({"error": "push_renewing", "message": "this computer is renewing its push keys with its identity key: ask again in a moment"})
        )
    );
}

/// A 412 says why — `reason` is
/// `stale` (nobody vouched within twelve hours: attest and retry),
/// `behind` (an admin vouched for more of the chain: catch up) or `fork`
/// (an admin vouched for a conflicting chain) — as the agent's freshness
/// check came out; only `stale` asks for an attestation.
#[test]
fn a_stale_answer_says_why() {
    for (view, reason) in [(View::Stale, "stale"), (View::Behind, "behind"), (View::Fork, "fork")] {
        let admin = Standing {
            admin: true,
            view,
            controls: true,
        };
        let refused = refusal("POST", "/rh/display-name", admin);
        assert_eq!(refused, Some(Refusal::Stale(view)));
        let (status, body) = refused.unwrap().answer();
        assert_eq!(
            (status, body["error"].as_str(), body["reason"].as_str()),
            (412, Some("stale"), Some(reason))
        );
        let message = body["message"].as_str().unwrap();
        assert_eq!(message.contains("attest and retry"), view == View::Stale, "{message}");
        assert_eq!(refusal("GET", "/rh/info", admin), None, "what uses the computer needs no fresh view");
    }
    assert_eq!(
        refusal(
            "POST",
            "/rh/display-name",
            Standing {
                admin: false,
                view: View::Fork,
                controls: true,
            }
        ),
        Some(Refusal::LimitedDevice),
        "not an admin comes first"
    );
}

/// A device whose control lapsed, or that may no longer control this
/// machine, has nothing served — what uses the computer included: 412
/// `stale`, `lapsed`.
#[test]
fn a_device_that_no_longer_controls_this_machine_has_nothing_served() {
    let lapsed = Standing { controls: false, ..ADMIN };
    for (method, path) in [("GET", "/rh/info"), ("POST", "/rh/display-name"), ("GET", "/api/sessions")] {
        assert_eq!(refusal(method, path, lapsed), Some(Refusal::Lapsed), "{method} {path}");
    }
    let (status, body) = Refusal::Lapsed.answer();
    assert_eq!(
        (status, body["error"].as_str(), body["reason"].as_str()),
        (412, Some("stale"), Some("lapsed"))
    );
}

#[test]
fn each_class_reaches_only_its_routes() {
    assert!(allowed(StreamClass::Rpc, "/api/sessions?limit=5"));
    assert!(allowed(StreamClass::Rpc, "/api/terminals"));
    assert!(!allowed(StreamClass::Rpc, "/openapi.json"));
    assert!(!allowed(StreamClass::Rpc, "/api/../embed/x"));
    assert!(!allowed(StreamClass::Rpc, "/api//x"));
    assert!(!allowed(StreamClass::Rpc, "/api/x y"));
    assert!(allowed(StreamClass::Mux, "/api/events?v=2&z=1"));
    assert!(!allowed(StreamClass::Mux, "/api/events/x"));
    assert!(!allowed(StreamClass::Mux, "/api/sessions"));
    assert!(allowed(StreamClass::Term, "/api/terminals/abc-1_2/ws"));
    assert!(!allowed(StreamClass::Term, "/api/terminals//ws"));
    assert!(!allowed(StreamClass::Term, "/api/terminals/a/b/ws"));
    assert!(!allowed(StreamClass::Term, "/api/events"));
    assert!(!allowed(StreamClass::Blob, "/api/fs/read"));
    assert!(allowed(StreamClass::Blob, "/api/fs/download?path=%2Ftmp%2Fa.png&inline=true"));
    assert!(allowed(StreamClass::Blob, "/api/media/github?url=x"));
    assert!(allowed(StreamClass::Blob, "/api/fs/upload"));
    assert!(allowed(StreamClass::Blob, "/api/uploads"));
    assert!(allowed(StreamClass::Blob, "/api/voice/transcribe?provider=openai"));
    assert!(!allowed(StreamClass::Blob, "/api/voice/providers"));
    assert!(!allowed(StreamClass::Blob, "/api/sessions"));
    assert!(allowed(StreamClass::Rpc, "/rh/machine-key"));
    assert!(!allowed(StreamClass::Blob, "/rh/machine-key"));
    assert!(allowed(StreamClass::Rpc, "/rh/rotate"));
    assert!(!allowed(StreamClass::Mux, "/rh/rotate"));
    assert!(!allowed(StreamClass::Term, "/rh/rotate"));
    assert!(!allowed(StreamClass::Mux, "/rh/info"));
    assert!(!allowed(StreamClass::Rpc, "/rh/../api/x"));
    // Percent-encoded dot segments and slashes are refused too.
    for path in [
        "/api/%2e%2e/embed/x",
        "/api/%2E%2E/embed",
        "/api/sessions/%2e",
        "/api/a%2fb",
        "/api/a%5c..%5cb",
        "/rh/%2e%2e/api/x",
    ] {
        assert!(!allowed(StreamClass::Rpc, path), "{path}");
    }
    assert!(
        allowed(StreamClass::Rpc, "/api/fs/download?path=%2Ftmp%2Fa.png"),
        "the query is not the route"
    );
    assert!(allowed(StreamClass::Rpc, "/api/sessions/claude/a%20b"));
    // A plugin document's encoded slash is allowed only on
    // `/api/plugins/{valid_id}/docs/{valid_doc_name}`.
    assert!(allowed(StreamClass::Rpc, "/api/plugins/tasks/docs/events%2F2026-10"));
    for path in [
        "/api/plugins/tasks/docs/events%2f2026-10/history",
        "/api/plugins/tasks/docs%2Fstate",
        "/api/plugins/tasks/batch%2Fx",
        "/api/plugins/Tasks/docs/a%2Fb",
        "/api/plugins/tasks/docs/a%2F..%2Fb",
        "/api/plugins/tasks/docs/a%2F%2Fb",
        "/api/plugins/tasks/docs/a%2Fb/other",
    ] {
        assert!(!allowed(StreamClass::Rpc, path), "{path}");
    }
}

mod body;
