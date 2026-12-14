//! The whole environment, and the account's part of the argv, that each CLI is
//! started with, per provider and per kind of account.
//!
//! `tests/inject.rs` asserts on the variables an account adds. This file pins
//! everything else as well: a variable an account should not have set, or one
//! the server's own environment should have kept, fails here too. The expected
//! side is the server's own environment builder (`claude_env` / `clean_env`)
//! with the account's variables spelled out by hand.
//!
//! The server is the real binary, started with credentials of its own planted
//! in its environment ([`PLANTED`]): the harness's `CLAUDE_*` / `ANTHROPIC_*`
//! variables must never reach a child, whichever login it runs on, and only
//! the account's own block may say what key a codex spawn reads.

use crate::support;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use droppen_base::process_env::{claude_env, clean_env, Env};
use serde_json::{json, Value};
use support::{common, Spawn};

/// A token in the shape the store accepts; the fake CLI takes anything.
const OAUTH_SECRET: &str = "spawn-env-oauth-token";
/// A claude block the way a gateway's documentation writes one.
const CLAUDE_BLOCK: &str = "ANTHROPIC_AUTH_TOKEN=spawn-env-gateway-token\nANTHROPIC_BASE_URL=https://gateway.example.com";
/// A codex block with a key and an endpoint of its own.
const CODEX_BLOCK: &str = "OPENAI_API_KEY=spawn-env-codex-key\nOPENAI_BASE_URL=https://relay.example.com/v1";
/// A codex block whose key is under the fallback name, with no endpoint.
const CODEX_FALLBACK_BLOCK: &str = "CODEX_API_KEY=spawn-env-codex-fallback";
/// The stand-in ACP agent of `tests/acp.rs`.
const FAKE_ACP_AGENT: &str = include_str!("../support/fake_acp_agent.py");
/// A session in the root this server owns.
const OWNED_ID: &str = "cccccccc-3333-4333-8333-cccccccccccc";
/// The thread the fake App Server answers under unless told otherwise.
const CODEX_THREAD: &str = "0199c1a1-2b3c-4d5e-8f60-112233445566";

/// What the server is started with on top of this process' environment: the
/// variables an agent harness or a user's shell leaves behind, credentials
/// included, and the name an `up` run as `droppen` hands its server. The
/// scrub every child gets ([`claude_env`] / [`clean_env`]) drops the
/// `CLAUDE*` and `ANTHROPIC_*` ones and `DROPPEN_RUN_AS`.
const PLANTED: [(&str, &str); 8] = [
    ("DROPPEN_RUN_AS", "droppen"),
    ("CLAUDECODE", "1"),
    ("CLAUDE_CODE_ENTRYPOINT", "planted"),
    ("CLAUDE_CONFIG_DIR", "/planted/claude"),
    ("CLAUDE_CODE_OAUTH_TOKEN", "planted-oauth-token"),
    ("ANTHROPIC_API_KEY", "planted-anthropic-key"),
    ("ANTHROPIC_BASE_URL", "https://planted.invalid"),
    ("OPENAI_API_KEY", "planted-openai-key"),
];
/// The planted variable the scrub leaves, as it leaves any variable of the
/// server's own that is not the harness's: a codex block's own key wins over
/// it, and nothing reads it as an account's.
const INHERITED_OPENAI_KEY: (&str, &str) = ("OPENAI_API_KEY", "planted-openai-key");

/// What the fake CLIs' interpreters add, rewrite or drop on the way in, which
/// no spawn controls: `sh` exports its working directory, its depth and the
/// command it ran; Python coerces a C locale's `LC_CTYPE` to UTF-8; and on
/// macOS the toolchain shims and the dynamic loader adjust the compiler and
/// library search paths of what they start.
const INTERPRETER_OWN: [&str; 9] = ["PWD", "OLDPWD", "SHLVL", "_", "LC_CTYPE", "CPATH", "LIBRARY_PATH", "MANPATH", "SDKROOT"];

/// Whether `sh` can pass this name on at all: it drops a variable whose name
/// is not an identifier (cargo's `CARGO_BIN_EXE_droppen-server`).
fn is_shell_name(key: &str) -> bool {
    let mut chars = key.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn comparable(env: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, String> {
    env.into_iter()
        .filter(|(key, _)| !INTERPRETER_OWN.contains(&key.as_str()) && !key.starts_with("DYLD_") && is_shell_name(key))
        .collect()
}

/// Assert that the child got exactly `expected`, naming every difference by
/// variable only: half of these values are credentials, and a failing test's
/// output is a log like any other.
fn assert_env(spawn: &Spawn, expected: Env, what: &str) {
    let got = comparable(spawn.env.clone());
    let expected = comparable(expected);
    let mut diff = Vec::new();
    for (key, value) in &expected {
        match got.get(key) {
            Some(seen) if seen == value => {}
            Some(_) => diff.push(format!("{key}: a different value")),
            None => diff.push(format!("{key}: missing")),
        }
    }
    for key in got.keys() {
        if !expected.contains_key(key) {
            diff.push(format!("{key}: not expected"));
        }
    }
    assert!(diff.is_empty(), "{what}: the child's environment differs:\n{}", diff.join("\n"));
}

fn pairs(vars: &[(&str, &str)]) -> Vec<(String, String)> {
    vars.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
}

/// The real server binary on a home directory of its own, with [`PLANTED`] in
/// its environment.
///
/// It kills what it started on the way out ([`common::Spawned`]): the server,
/// and then the residents and app servers the journal names, which lead
/// process groups of their own so that they outlive a server.
struct Server {
    addr: SocketAddr,
    /// Declared before `home`, so the server and its CLIs are gone before it is.
    _server: common::Spawned,
    home: tempfile::TempDir,
}

impl Server {
    async fn start() -> Server {
        let server = Server::start_empty().await;
        for provider in ["claude", "codex"] {
            let (status, body) = server
                .send(
                    "POST",
                    "/api/accounts",
                    json!({"label": "Local login", "kind": "local", "provider": provider}),
                )
                .await;
            assert!(status == 201 || status == 409, "seed local {provider} -> {status}: {body}");
        }
        server
    }

    async fn start_empty() -> Server {
        support::ensure_fake_clis_on_path();
        let home = tempfile::tempdir().expect("tempdir");
        // The marker the fake CLIs walk up to find the test's own root.
        std::fs::write(home.path().join(".rh-test-root"), "").expect("marker");
        let spawned = common::spawn_server(home.path(), droppen_instance::instance::DEFAULT_INSTANCE, &PLANTED).await;
        Server {
            addr: spawned.addr,
            _server: spawned,
            home,
        }
    }

    fn home(&self) -> &Path {
        self.home.path()
    }

    fn workspace(&self) -> PathBuf {
        let dir = self.home().join("workspace");
        std::fs::create_dir_all(&dir).expect("workspace");
        dir
    }

    fn managed_root(&self) -> String {
        support::owned_claude_root(self.home()).to_string_lossy().into_owned()
    }

    /// What every child of this server inherits on top of this process' own
    /// environment: the variables `spawn_server` starts it with, and the one
    /// planted variable the scrub leaves.
    fn inherited(&self) -> Vec<(String, String)> {
        let home = self.home().to_string_lossy().into_owned();
        pairs(&[
            ("APP_HOME_DIR", &home),
            ("APP_AUTH__ENABLED", "false"),
            ("APP_SERVER__PORT", "0"),
            ("APP_SERVER__HOST", "127.0.0.1"),
            INHERITED_OPENAI_KEY,
        ])
    }

    /// The environment a claude child is expected to get: this process'
    /// environment through the scrub, what this server inherits, and the
    /// account's variables last.
    fn claude_env(&self, account: &[(&str, &str)]) -> Env {
        let mut env = claude_env(self.inherited());
        env.extend(pairs(account));
        env
    }

    /// The same for a codex child, which gets no sandbox marker.
    fn clean_env(&self, account: &[(&str, &str)]) -> Env {
        let mut env = clean_env(self.inherited());
        env.extend(pairs(account));
        env
    }

    async fn send(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let bytes = serde_json::to_vec(&body).expect("json");
        let (status, _, raw) = common::http(self.addr, method, path, &[("Content-Type", "application/json")], &bytes).await;
        let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        (status, value)
    }

    async fn send_ok(&self, method: &str, path: &str, body: Value, expect: u16) -> Value {
        let (status, value) = self.send(method, path, body).await;
        assert_eq!(status, expect, "{method} {path} -> {status}: {value}");
        value
    }

    async fn create(&self, body: Value) -> String {
        let created = self.send_ok("POST", "/api/accounts", body, 201).await;
        created["id"].as_str().expect("account id").to_string()
    }

    /// Make `account` what `provider`'s new sessions run on when they name none.
    async fn make_default(&self, account: &str, provider: &str) {
        self.send_ok("PUT", "/api/accounts/default", json!({"accountId": account, "provider": provider}), 200)
            .await;
    }

    /// Rest `account` under `scope` until cleared, written where the limit log
    /// writes a limit its CLI reported.
    fn rest(&self, account: &str, scope: &str) {
        let db = self.home().join(".local/share/remote-hand/instances/default/state.db");
        let conn = rusqlite::Connection::open(&db).expect("the instance database");
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).expect("after 1970").as_millis() as i64;
        conn.execute(
            "INSERT INTO account_rest (account_id, scope, class, until_ms, reason, source, observed_ms)
             VALUES (?1, ?2, 'session', NULL, 'a limit the test reports', 'test', ?3)",
            rusqlite::params![account, scope, now],
        )
        .expect("rest the account");
    }

    /// Turn the notify channel on, as the settings page does.
    async fn notify_on(&self) {
        self.send_ok(
            "PUT",
            "/api/notify/config",
            json!({"enabled": true, "endpoint": "https://api.day.app/FAKEBARKDEVICEKEY0Wc31"}),
            200,
        )
        .await;
    }

    /// `env` with what the notify channel gives claude session `id`: the
    /// `droppen-notify` program's directory ahead of `PATH`, this server's
    /// address, and a token that names the session.
    async fn with_notify(&self, mut env: Env, id: &str) -> Env {
        let bin = self.home().join(".local/share/remote-hand/instances/default/session-bin");
        let path = format!("{}:{}", bin.display(), env.get("PATH").expect("a PATH"));
        let paths = droppen_instance::paths::Paths::new(self.home().to_path_buf());
        let secret = droppen_notify::notify::store::secret(&paths).await.expect("the channel's secret");
        let key = droppen_sessions::attention::seen::key_of(droppen_sessions::Source::Claude, id);
        let token = droppen_notify::notify::token::mint(&secret, droppen_instance::instance::DEFAULT_INSTANCE, &key);
        env.insert("PATH".to_string(), path);
        env.insert(
            "DROPPEN_NOTIFY_URL".to_string(),
            format!("http://127.0.0.1:{}/api/notify", self.addr.port()),
        );
        env.insert("DROPPEN_NOTIFY_TOKEN".to_string(), token);
        env
    }

    /// Where a chat's session runs.
    fn chats_dir(&self) -> PathBuf {
        self.home().join(".local/share/remote-hand/chats")
    }

    /// Bring every scheduled task's next run to a second ago, so the runner
    /// fires it on its next tick rather than at the top of the next minute.
    fn make_tasks_due(&self) {
        let db = self.home().join(".local/share/remote-hand/instances/default/state.db");
        let conn = rusqlite::Connection::open(&db).expect("the instance database");
        let due = droppen_base::time::iso8601(SystemTime::now() - Duration::from_secs(1));
        let rows: Vec<(i64, String)> = conn
            .prepare("SELECT rowid, payload FROM scheduled_tasks")
            .expect("the task table")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("the tasks")
            .collect::<Result<_, _>>()
            .expect("the tasks");
        assert!(!rows.is_empty(), "no task to bring forward");
        for (rowid, payload) in rows {
            let mut task: Value = serde_json::from_str(&payload).expect("a task");
            task["nextRunAt"] = json!(due);
            conn.execute(
                "UPDATE scheduled_tasks SET payload = ?1 WHERE rowid = ?2",
                rusqlite::params![task.to_string(), rowid],
            )
            .expect("bring the task forward");
        }
    }

    /// Wait until no run is going on for this session, so the next message is
    /// taken by an idle process.
    async fn wait_idle(&self, source: &str, id: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let (_, detail) = self.send("GET", &format!("/api/sessions/{source}/{id}"), Value::Null).await;
            if detail["injection"]["state"].as_str().is_some_and(|state| state != "running") {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "{source}/{id} never finished its turn: {detail}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// The `nth` spawn of the fake `claude` in `dir`, once its dumps are whole.
async fn claude_spawn(dir: &Path, nth: usize) -> Spawn {
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    loop {
        if support::call_count(dir) >= nth {
            if let Some(spawn) = Spawn::read(dir) {
                return spawn;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "spawn {nth} was never recorded in {}",
            dir.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn start_claude(server: &Server, account: Value) -> Spawn {
    let workspace = server.workspace();
    let mut body = json!({"source": "claude", "cwd": workspace.to_string_lossy(), "text": "start"});
    if let Some(account) = account.as_object() {
        for (key, value) in account {
            body[key] = value.clone();
        }
    }
    server.send_ok("POST", "/api/sessions/new", body, 200).await;
    let spawn = claude_spawn(&workspace, 1).await;
    assert!(spawn.is_resident(), "a claude session is one resident process: {:?}", spawn.argv);
    spawn
}

/// `accountId: null`: the machine's own login, so nothing of the server's
/// managed root and no credential at all — none of the planted ones either.
#[tokio::test]
async fn a_claude_start_on_the_local_login_gets_the_server_environment_and_nothing_else() {
    let server = Server::start().await;
    let spawn = start_claude(&server, json!({"accountId": null})).await;
    assert_env(&spawn, server.claude_env(&[]), "local login");
}

#[tokio::test]
async fn a_claude_start_on_an_oauth_account_gets_the_managed_root_and_the_token() {
    let server = Server::start().await;
    let account = server
        .create(json!({"label": "Work", "kind": "oauth_token", "secret": OAUTH_SECRET}))
        .await;
    let spawn = start_claude(&server, json!({"accountId": account})).await;
    let root = server.managed_root();
    assert_env(
        &spawn,
        server.claude_env(&[("CLAUDE_CONFIG_DIR", &root), ("CLAUDE_CODE_OAUTH_TOKEN", OAUTH_SECRET)]),
        "oauth account",
    );
}

/// A block is handed over as it stands, on top of the managed root.
#[tokio::test]
async fn a_claude_start_on_an_env_account_gets_the_managed_root_and_the_block_as_typed() {
    let server = Server::start().await;
    let account = server.create(json!({"label": "Gateway", "kind": "env", "env": CLAUDE_BLOCK})).await;
    let spawn = start_claude(&server, json!({"accountId": account})).await;
    let root = server.managed_root();
    assert_env(
        &spawn,
        server.claude_env(&[
            ("CLAUDE_CONFIG_DIR", &root),
            ("ANTHROPIC_AUTH_TOKEN", "spawn-env-gateway-token"),
            ("ANTHROPIC_BASE_URL", "https://gateway.example.com"),
        ]),
        "env account",
    );
}

/// Wait until the fake `claude` in `dir` has read a line of stdin with `text`
/// in it: the message reached a process, whichever one it was.
async fn claude_read(dir: &Path, text: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    while !std::fs::read_to_string(dir.join("stdin.jsonl")).unwrap_or_default().contains(text) {
        assert!(std::time::Instant::now() < deadline, "no claude in {} ever read {text:?}", dir.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The auto-compact window in an account's settings reaches the CLI as the
/// CLI's own variable, after the token. A message with nothing changed is
/// taken by the process that is running; a window changed or cleared in the
/// settings reaches that session with its next message, which resumes it in a
/// new process — and saving the setting alone restarts nothing.
#[tokio::test]
async fn an_accounts_auto_compact_window_reaches_the_cli_and_a_change_reaches_the_next_message() {
    let server = Server::start().await;
    let account = server
        .create(json!({"label": "Work", "kind": "oauth_token", "secret": OAUTH_SECRET}))
        .await;
    let window = |value: Value| {
        let (server, path) = (&server, format!("/api/accounts/{account}"));
        async move { server.send_ok("PATCH", &path, json!({"autoCompactWindow": value}), 200).await }
    };
    assert_eq!(window(json!(500_000)).await["autoCompactWindow"], 500_000);

    let spawn = start_claude(&server, json!({"accountId": account})).await;
    let root = server.managed_root();
    let under = |window: Option<&str>| {
        let mut vars = vec![("CLAUDE_CONFIG_DIR", root.as_str()), ("CLAUDE_CODE_OAUTH_TOKEN", OAUTH_SECRET)];
        vars.extend(window.map(|window| ("CLAUDE_CODE_AUTO_COMPACT_WINDOW", window)));
        server.claude_env(&vars)
    };
    assert_env(&spawn, under(Some("500000")), "a new session under the account");
    let id = spawn.flag("--session-id").expect("a new session's id").to_string();
    let workspace = server.workspace();
    // The transcript the real CLI writes on its first turn, which the fake does
    // not: a send is to a session that exists.
    support::common::seed_transcript(
        &support::owned_claude_root(server.home()),
        "-workspace",
        &id,
        &[json!({
            "type": "user",
            "cwd": workspace.to_string_lossy(),
            "timestamp": "2024-05-01T10:00:00.000Z",
            "message": {"content": [{"type": "text", "text": "start"}]},
        })],
    );
    let send = |text: &str| {
        let (server, path, body) = (&server, format!("/api/sessions/claude/{id}/message"), json!({"text": text}));
        async move { server.send_ok("POST", &path, body, 200).await }
    };

    send("nothing-changed").await;
    claude_read(&workspace, "nothing-changed").await;
    assert_eq!(
        support::call_count(&workspace),
        1,
        "the same window: the running process takes the message"
    );

    for (nth, value, expected) in [(2, json!(600_000), Some("600000")), (3, Value::Null, None)] {
        window(value).await;
        assert_eq!(support::call_count(&workspace), nth - 1, "saving the setting restarts nothing by itself");
        let text = format!("after-change-{nth}");
        send(&text).await;
        let spawn = claude_spawn(&workspace, nth).await;
        assert_eq!(spawn.flag("--resume"), Some(id.as_str()), "the same conversation, resumed");
        assert_env(&spawn, under(expected), &format!("the message after the change to {expected:?}"));
        claude_read(&workspace, &text).await;
    }
}

/// Real shim + fake `claude` child-process environment matrix for
/// `CLAUDE_CODE_AUTO_COMPACT_WINDOW`:
///
/// 1. OAuth without `autoCompactWindow` on 1M models (`claude-opus-4-8[1m]`,
///    `fable`): unset.
/// 2. Local machine login on 1M model: unset.
/// 3. Direct official API key (bare and with `api.anthropic.com`) on 1M model:
///    unset.
/// 4. Third-party gateway (`ANTHROPIC_BASE_URL` != `api.anthropic.com`):
///    - non-official `[1m]` model via `--model` (`synthetic-gateway-model[1m]`):
///      `1000000`;
///    - non-official `[1m]` model via `ANTHROPIC_MODEL`: `1000000`;
///    - official Claude 1M model behind a reverse proxy: unset;
///    - explicit `CLAUDE_CODE_MAX_CONTEXT_TOKENS=500000`: `500000`.
/// 5. Account with explicit `autoCompactWindow` (OAuth 500k on 1M model):
///    `500000`.
#[tokio::test]
async fn auto_compact_window_enforcement_is_scoped_in_spawned_claude_env() {
    let server = Server::start().await;
    let root = server.managed_root();

    let spawn_in = |name: &str, extra: Value| {
        let server = &server;
        let name = name.to_string();
        let dir = server.home().join(&name);
        std::fs::create_dir_all(&dir).expect("case workspace");
        async move {
            let mut body = json!({"source": "claude", "cwd": dir.to_string_lossy(), "text": "start"});
            if let Some(obj) = extra.as_object() {
                for (key, value) in obj {
                    body[key] = value.clone();
                }
            }
            server.send_ok("POST", "/api/sessions/new", body, 200).await;
            let spawn = claude_spawn(&dir, 1).await;
            assert!(spawn.is_resident(), "{name}: expected resident process: {:?}", spawn.argv);
            spawn
        }
    };

    // 1. OAuth (unset autoCompactWindow) + 1M models -> no CLAUDE_CODE_AUTO_COMPACT_WINDOW.
    let oauth = server
        .create(json!({"label": "OAuth", "kind": "oauth_token", "secret": OAUTH_SECRET}))
        .await;
    for (dir, model) in [("case-oauth-1m", "claude-opus-4-8[1m]"), ("case-oauth-fable", "fable")] {
        let spawn = spawn_in(dir, json!({"accountId": oauth, "model": model})).await;
        assert_eq!(spawn.env("CLAUDE_CODE_AUTO_COMPACT_WINDOW"), None, "{dir}: must leave CLI default");
        assert_env(
            &spawn,
            server.claude_env(&[("CLAUDE_CONFIG_DIR", &root), ("CLAUDE_CODE_OAUTH_TOKEN", OAUTH_SECRET)]),
            dir,
        );
    }

    // 2. Local login + 1M model -> no CLAUDE_CODE_AUTO_COMPACT_WINDOW.
    let spawn = spawn_in("case-local-1m", json!({"accountId": null, "model": "claude-opus-4-8[1m]"})).await;
    assert_eq!(spawn.env("CLAUDE_CODE_AUTO_COMPACT_WINDOW"), None, "local login must leave CLI default");
    assert_env(&spawn, server.claude_env(&[]), "case-local-1m");

    // 3. Direct official API key (bare and explicit api.anthropic.com) + 1M model -> unset.
    let api_key = server
        .create(json!({"label": "OfficialKey", "kind": "env", "env": "ANTHROPIC_API_KEY=spawn-env-official-key"}))
        .await;
    let spawn = spawn_in("case-apikey-1m", json!({"accountId": api_key, "model": "claude-opus-4-8[1m]"})).await;
    assert_eq!(
        spawn.env("CLAUDE_CODE_AUTO_COMPACT_WINDOW"),
        None,
        "direct API key must leave CLI default"
    );
    assert_env(
        &spawn,
        server.claude_env(&[("CLAUDE_CONFIG_DIR", &root), ("ANTHROPIC_API_KEY", "spawn-env-official-key")]),
        "case-apikey-1m",
    );

    let official_url_key = server
        .create(json!({
            "label": "OfficialUrlKey",
            "kind": "env",
            "env": "ANTHROPIC_API_KEY=spawn-env-official-url-key\nANTHROPIC_BASE_URL=https://api.anthropic.com",
        }))
        .await;
    let spawn = spawn_in(
        "case-official-url-1m",
        json!({"accountId": official_url_key, "model": "claude-opus-4-8[1m]"}),
    )
    .await;
    assert_eq!(
        spawn.env("CLAUDE_CODE_AUTO_COMPACT_WINDOW"),
        None,
        "direct api.anthropic.com must leave CLI default"
    );
    assert_env(
        &spawn,
        server.claude_env(&[
            ("CLAUDE_CONFIG_DIR", &root),
            ("ANTHROPIC_API_KEY", "spawn-env-official-url-key"),
            ("ANTHROPIC_BASE_URL", "https://api.anthropic.com"),
        ]),
        "case-official-url-1m",
    );

    // 4a. Third-party gateway + non-official [1m] asked model -> 1000000.
    let gateway = server.create(json!({"label": "Gateway", "kind": "env", "env": CLAUDE_BLOCK})).await;
    let spawn = spawn_in(
        "case-gateway-custom-1m",
        json!({"accountId": gateway, "model": "synthetic-gateway-model[1m]"}),
    )
    .await;
    assert_eq!(spawn.env("CLAUDE_CODE_AUTO_COMPACT_WINDOW"), Some("1000000"));
    assert_env(
        &spawn,
        server.claude_env(&[
            ("CLAUDE_CONFIG_DIR", &root),
            ("ANTHROPIC_AUTH_TOKEN", "spawn-env-gateway-token"),
            ("ANTHROPIC_BASE_URL", "https://gateway.example.com"),
            ("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "1000000"),
        ]),
        "case-gateway-custom-1m",
    );

    // 4b. Third-party gateway + non-official [1m] via ANTHROPIC_MODEL (no --model) -> 1000000.
    let gateway_env_model = server
        .create(json!({
            "label": "GatewayEnvModel",
            "kind": "env",
            "env": "ANTHROPIC_AUTH_TOKEN=spawn-env-gateway-token\nANTHROPIC_BASE_URL=https://gateway.example.com\nANTHROPIC_MODEL=synthetic-gateway-model[1m]",
        }))
        .await;
    let spawn = spawn_in("case-gateway-env-model-1m", json!({"accountId": gateway_env_model})).await;
    assert_eq!(spawn.env("CLAUDE_CODE_AUTO_COMPACT_WINDOW"), Some("1000000"));
    assert_env(
        &spawn,
        server.claude_env(&[
            ("CLAUDE_CONFIG_DIR", &root),
            ("ANTHROPIC_AUTH_TOKEN", "spawn-env-gateway-token"),
            ("ANTHROPIC_BASE_URL", "https://gateway.example.com"),
            ("ANTHROPIC_MODEL", "synthetic-gateway-model[1m]"),
            ("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "1000000"),
        ]),
        "case-gateway-env-model-1m",
    );

    // 4c. Reverse proxy (custom ANTHROPIC_BASE_URL) serving an official Claude 1M model -> unset.
    let spawn = spawn_in("case-proxy-official-1m", json!({"accountId": gateway, "model": "claude-opus-4-8[1m]"})).await;
    assert_eq!(
        spawn.env("CLAUDE_CODE_AUTO_COMPACT_WINDOW"),
        None,
        "reverse proxy serving official Claude model must not force 1M window"
    );
    assert_env(
        &spawn,
        server.claude_env(&[
            ("CLAUDE_CONFIG_DIR", &root),
            ("ANTHROPIC_AUTH_TOKEN", "spawn-env-gateway-token"),
            ("ANTHROPIC_BASE_URL", "https://gateway.example.com"),
        ]),
        "case-proxy-official-1m",
    );

    // 4d. Explicit CLAUDE_CODE_MAX_CONTEXT_TOKENS -> injected verbatim.
    let gateway_declared = server
        .create(json!({
            "label": "GatewayDeclared",
            "kind": "env",
            "env": "ANTHROPIC_AUTH_TOKEN=spawn-env-gateway-token\nANTHROPIC_BASE_URL=https://gateway.example.com\nCLAUDE_CODE_MAX_CONTEXT_TOKENS=500000",
        }))
        .await;
    let spawn = spawn_in("case-gateway-max-tokens", json!({"accountId": gateway_declared})).await;
    assert_eq!(spawn.env("CLAUDE_CODE_AUTO_COMPACT_WINDOW"), Some("500000"));
    assert_env(
        &spawn,
        server.claude_env(&[
            ("CLAUDE_CONFIG_DIR", &root),
            ("ANTHROPIC_AUTH_TOKEN", "spawn-env-gateway-token"),
            ("ANTHROPIC_BASE_URL", "https://gateway.example.com"),
            ("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "500000"),
            ("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "500000"),
        ]),
        "case-gateway-max-tokens",
    );

    // 5. Account with explicit autoCompactWindow (OAuth 500k on 1M model) -> 500000.
    server
        .send_ok("PATCH", &format!("/api/accounts/{oauth}"), json!({"autoCompactWindow": 500_000}), 200)
        .await;
    let spawn = spawn_in("case-oauth-explicit-window", json!({"accountId": oauth, "model": "claude-opus-4-8[1m]"})).await;
    assert_eq!(spawn.env("CLAUDE_CODE_AUTO_COMPACT_WINDOW"), Some("500000"));
    assert_env(
        &spawn,
        server.claude_env(&[
            ("CLAUDE_CONFIG_DIR", &root),
            ("CLAUDE_CODE_OAUTH_TOKEN", OAUTH_SECRET),
            ("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "500000"),
        ]),
        "case-oauth-explicit-window",
    );
}

/// Seed a session in the server's own root and bind it to `account`.
async fn bound_session(server: &Server, account: &str) -> PathBuf {
    let workspace = server.workspace();
    support::common::seed_transcript(
        &support::owned_claude_root(server.home()),
        "-workspace",
        OWNED_ID,
        &[json!({
            "type": "user",
            "cwd": workspace.to_string_lossy(),
            "timestamp": "2024-05-01T10:00:00.000Z",
            "message": {"content": [{"type": "text", "text": "hello"}]},
        })],
    );
    server
        .send_ok(
            "PUT",
            &format!("/api/sessions/claude/{OWNED_ID}/account"),
            json!({"accountId": account}),
            200,
        )
        .await;
    workspace
}

async fn resume_claude(server: &Server, workspace: &Path) -> Spawn {
    server
        .send_ok(
            "POST",
            &format!("/api/sessions/claude/{OWNED_ID}/message"),
            json!({"text": "carry on"}),
            200,
        )
        .await;
    let spawn = claude_spawn(workspace, 1).await;
    assert_eq!(spawn.flag("--resume"), Some(OWNED_ID));
    spawn
}

/// A resume finds the account the session is bound to, and builds the same
/// environment a start under it would.
#[tokio::test]
async fn a_claude_resume_of_a_session_bound_to_an_env_account_gets_its_block() {
    let server = Server::start().await;
    let account = server.create(json!({"label": "Gateway", "kind": "env", "env": CLAUDE_BLOCK})).await;
    let workspace = bound_session(&server, &account).await;
    let spawn = resume_claude(&server, &workspace).await;
    let root = server.managed_root();
    assert_env(
        &spawn,
        server.claude_env(&[
            ("CLAUDE_CONFIG_DIR", &root),
            ("ANTHROPIC_AUTH_TOKEN", "spawn-env-gateway-token"),
            ("ANTHROPIC_BASE_URL", "https://gateway.example.com"),
        ]),
        "env-bound resume",
    );
}

#[tokio::test]
async fn a_claude_resume_of_a_session_bound_to_an_oauth_account_gets_its_token() {
    let server = Server::start().await;
    let account = server
        .create(json!({"label": "Work", "kind": "oauth_token", "secret": OAUTH_SECRET}))
        .await;
    let workspace = bound_session(&server, &account).await;
    let spawn = resume_claude(&server, &workspace).await;
    let root = server.managed_root();
    assert_env(
        &spawn,
        server.claude_env(&[("CLAUDE_CONFIG_DIR", &root), ("CLAUDE_CODE_OAUTH_TOKEN", OAUTH_SECRET)]),
        "oauth-bound resume",
    );
}

/// An owned session with no account runs under the managed root's own login.
#[tokio::test]
async fn a_claude_resume_of_an_owned_session_with_no_account_gets_the_managed_root_only() {
    let server = Server::start().await;
    let workspace = server.workspace();
    support::common::seed_transcript(
        &support::owned_claude_root(server.home()),
        "-workspace",
        OWNED_ID,
        &[json!({
            "type": "user",
            "cwd": workspace.to_string_lossy(),
            "timestamp": "2024-05-01T10:00:00.000Z",
            "message": {"content": [{"type": "text", "text": "hello"}]},
        })],
    );
    let spawn = resume_claude(&server, &workspace).await;
    let root = server.managed_root();
    assert_env(&spawn, server.claude_env(&[("CLAUDE_CONFIG_DIR", &root)]), "owned resume");
}

/// The `nth` App Server's command line and environment, and the
/// `thread/start` or `thread/resume` request it was sent.
async fn codex_spawn(dir: &Path, nth: usize) -> (Spawn, Value) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let spawns = std::fs::read_to_string(dir.join("codex-calls.txt")).unwrap_or_default().lines().count();
        let requests: Vec<Value> = std::fs::read_to_string(dir.join("codex-stdin.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|request: &Value| request["method"] == "thread/start" || request["method"] == "thread/resume")
            .collect();
        if spawns >= nth && requests.len() >= nth {
            let spawn = Spawn::read_codex(dir).expect("codex spawn");
            return (spawn, requests[nth - 1].clone());
        }
        assert!(
            std::time::Instant::now() < deadline,
            "app server {nth} never started in {}",
            dir.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn start_codex(server: &Server, account: Option<&str>) -> (Spawn, Value) {
    let workspace = server.workspace();
    let mut body = json!({"source": "codex", "cwd": workspace.to_string_lossy(), "text": "start", "permission": "read-only"});
    if let Some(account) = account {
        body["accountId"] = json!(account);
    }
    server.send_ok("POST", "/api/sessions/new", body, 200).await;
    codex_spawn(&workspace, 1).await
}

/// The `-c` overrides an account's model provider adds after `app-server`.
fn provider_argv(base_url: &str) -> Vec<String> {
    vec![
        "app-server".to_string(),
        "-c".to_string(),
        format!(
            "model_providers.remote_hand={{name=\"remote-hand\",base_url=\"{base_url}\",env_key=\"DROPPEN_CODEX_API_KEY\",wire_api=\"responses\"}}"
        ),
        "-c".to_string(),
        "model_provider=remote_hand".to_string(),
    ]
}

/// Strip and validate the three `-c mcp_servers.droppen_agents.*` overrides
/// injected for every non-chat Codex session, returning the rest of `argv` and
/// the `0600` config path carried in `DROPPEN_AGENTS_CONFIG`.
fn strip_codex_mcp_args(argv: &[String]) -> (Vec<String>, String) {
    assert!(
        argv.iter().all(|a| !a.contains("rha1.")),
        "capability token must never appear in codex argv: {argv:?}"
    );
    let mut rest = Vec::new();
    let mut saw_cmd = false;
    let mut saw_args = false;
    let mut config_path = None;
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == "-c" && i + 1 < argv.len() {
            let val = &argv[i + 1];
            if val.starts_with("mcp_servers.droppen_agents.command=") {
                saw_cmd = true;
                i += 2;
                continue;
            }
            if val == "mcp_servers.droppen_agents.args=[\"mcp-agents\"]" {
                saw_args = true;
                i += 2;
                continue;
            }
            if let Some(tail) = val.strip_prefix("mcp_servers.droppen_agents.env={DROPPEN_AGENTS_CONFIG=\"") {
                if let Some(path) = tail.strip_suffix("\"}") {
                    config_path = Some(path.to_string());
                    i += 2;
                    continue;
                }
            }
        }
        rest.push(argv[i].clone());
        i += 1;
    }
    assert!(saw_cmd && saw_args, "missing droppen_agents MCP args in {argv:?}");
    let path = config_path.unwrap_or_else(|| panic!("missing DROPPEN_AGENTS_CONFIG in {argv:?}"));
    (rest, path)
}

/// With no account, `codex app-server` carries only its `droppen-agents` MCP
/// overrides beside codex's own login and the server's clean environment.
#[tokio::test]
async fn a_codex_start_with_no_account_is_the_bare_app_server() {
    let server = Server::start().await;
    let (spawn, start) = start_codex(&server, None).await;
    let (rest, _) = strip_codex_mcp_args(&spawn.argv);
    assert_eq!(rest, ["app-server"]);
    assert_env(&spawn, server.clean_env(&[]), "codex, no account");
    assert_eq!(start["method"], "thread/start");
    assert_eq!(
        start["params"],
        json!({
            "cwd": server.workspace(),
            "approvalPolicy": {
                "granular": {
                    "sandbox_approval": false,
                    "rules": false,
                    "skill_approval": false,
                    "request_permissions": false,
                    "mcp_elicitations": true
                }
            },
            "approvalsReviewer": "user"
        })
    );
}

/// An account adds a model provider whose key is read from a variable of the
/// server's, because `app-server` reads no key variable of codex's own. The
/// block's own `OPENAI_API_KEY` wins over the one the server inherited.
#[tokio::test]
async fn a_codex_start_on_an_env_account_gets_the_block_its_key_and_a_provider_of_its_own() {
    let server = Server::start().await;
    let account = server
        .create(json!({"label": "Relay", "kind": "env", "env": CODEX_BLOCK, "provider": "codex"}))
        .await;
    let (spawn, start) = start_codex(&server, Some(&account)).await;
    let (rest, _) = strip_codex_mcp_args(&spawn.argv);
    assert_eq!(rest, provider_argv("https://relay.example.com/v1"));
    assert_env(
        &spawn,
        server.clean_env(&[
            ("OPENAI_API_KEY", "spawn-env-codex-key"),
            ("OPENAI_BASE_URL", "https://relay.example.com/v1"),
            ("DROPPEN_CODEX_API_KEY", "spawn-env-codex-key"),
        ]),
        "codex env account",
    );
    assert_eq!(
        start["params"],
        json!({
            "cwd": server.workspace(),
            "approvalPolicy": {
                "granular": {
                    "sandbox_approval": false,
                    "rules": false,
                    "skill_approval": false,
                    "request_permissions": false,
                    "mcp_elicitations": true
                }
            },
            "approvalsReviewer": "user",
            "modelProvider": "remote_hand"
        })
    );
}

/// `CODEX_API_KEY` is the fallback key, read out of the block and never out of
/// the server's own `OPENAI_API_KEY`; a block naming no endpoint gets the
/// vendor's.
#[tokio::test]
async fn a_codex_block_with_only_the_fallback_key_gets_it_and_the_default_endpoint() {
    let server = Server::start().await;
    let account = server
        .create(json!({"label": "Fallback", "kind": "env", "env": CODEX_FALLBACK_BLOCK, "provider": "codex"}))
        .await;
    let (spawn, _) = start_codex(&server, Some(&account)).await;
    let (rest, _) = strip_codex_mcp_args(&spawn.argv);
    assert_eq!(rest, provider_argv("https://api.openai.com/v1"));
    assert_env(
        &spawn,
        server.clean_env(&[
            ("CODEX_API_KEY", "spawn-env-codex-fallback"),
            ("DROPPEN_CODEX_API_KEY", "spawn-env-codex-fallback"),
        ]),
        "codex fallback key",
    );
}

use crate::common::seed_codex_rollout as seed_rollout;

/// A message naming an account on a thread whose App Server runs without one
/// retires that process and resumes the thread under the account.
#[tokio::test]
async fn a_codex_resume_on_an_env_account_restarts_the_app_server_under_it() {
    let server = Server::start().await;
    let account = server
        .create(json!({"label": "Relay", "kind": "env", "env": CODEX_BLOCK, "provider": "codex"}))
        .await;
    let workspace = server.workspace();
    seed_rollout(server.home(), CODEX_THREAD, &workspace);
    let (first, _) = start_codex(&server, None).await;
    let (first_rest, _) = strip_codex_mcp_args(&first.argv);
    assert_eq!(first_rest, ["app-server"]);
    server.wait_idle("codex", CODEX_THREAD).await;

    server
        .send_ok(
            "POST",
            &format!("/api/sessions/codex/{CODEX_THREAD}/message"),
            json!({"text": "carry on", "accountId": account}),
            200,
        )
        .await;
    let (spawn, resume) = codex_spawn(&workspace, 2).await;
    let (rest, _) = strip_codex_mcp_args(&spawn.argv);
    assert_eq!(rest, provider_argv("https://relay.example.com/v1"));
    assert_env(
        &spawn,
        server.clean_env(&[
            ("OPENAI_API_KEY", "spawn-env-codex-key"),
            ("OPENAI_BASE_URL", "https://relay.example.com/v1"),
            ("DROPPEN_CODEX_API_KEY", "spawn-env-codex-key"),
        ]),
        "codex resume",
    );
    assert_eq!(resume["method"], "thread/resume");
    assert_eq!(resume["params"]["threadId"], CODEX_THREAD);
    assert_eq!(resume["params"]["modelProvider"], "remote_hand");
}

/// A chat names no account, so it runs on the default one, with the
/// environment an explicit start under that account gets. The default is made
/// after a pool account, so the first account is not mistaken for it.
#[tokio::test]
async fn a_claude_chat_runs_on_the_default_account() {
    let server = Server::start().await;
    server
        .create(json!({"label": "Gateway", "kind": "env", "env": CLAUDE_BLOCK, "rotation": true}))
        .await;
    let account = server
        .create(json!({"label": "Work", "kind": "oauth_token", "secret": OAUTH_SECRET}))
        .await;
    server.make_default(&account, "claude").await;
    server
        .send_ok("POST", "/api/chats/new", json!({"backend": "claude", "text": "hi"}), 200)
        .await;
    let spawn = claude_spawn(&server.chats_dir(), 1).await;
    let root = server.managed_root();
    assert_env(
        &spawn,
        server.claude_env(&[("CLAUDE_CONFIG_DIR", &root), ("CLAUDE_CODE_OAUTH_TOKEN", OAUTH_SECRET)]),
        "claude chat on the default account",
    );
}

#[tokio::test]
async fn a_codex_chat_runs_on_the_default_account() {
    let server = Server::start().await;
    server
        .create(json!({"label": "Fallback", "kind": "env", "env": CODEX_FALLBACK_BLOCK, "provider": "codex"}))
        .await;
    let account = server
        .create(json!({"label": "Relay", "kind": "env", "env": CODEX_BLOCK, "provider": "codex"}))
        .await;
    server.make_default(&account, "codex").await;
    server
        .send_ok("POST", "/api/chats/new", json!({"backend": "codex", "text": "hi"}), 200)
        .await;
    let (spawn, _) = codex_spawn(&server.chats_dir(), 1).await;
    assert_eq!(spawn.argv, provider_argv("https://relay.example.com/v1"));
    assert_env(
        &spawn,
        server.clean_env(&[
            ("OPENAI_API_KEY", "spawn-env-codex-key"),
            ("OPENAI_BASE_URL", "https://relay.example.com/v1"),
            ("DROPPEN_CODEX_API_KEY", "spawn-env-codex-key"),
        ]),
        "codex chat on the default account",
    );
}

/// A scheduled task names no account either, and runs on the default one.
#[tokio::test]
async fn a_scheduled_claude_task_runs_on_the_default_account() {
    let server = Server::start().await;
    server
        .create(json!({"label": "Work", "kind": "oauth_token", "secret": OAUTH_SECRET}))
        .await;
    let account = server.create(json!({"label": "Gateway", "kind": "env", "env": CLAUDE_BLOCK})).await;
    server.make_default(&account, "claude").await;
    let workspace = server.workspace();
    server
        .send_ok(
            "POST",
            "/api/scheduled-tasks",
            json!({"source": "claude", "expr": "* * * * *", "cwd": workspace.to_string_lossy(), "prompt": "tick"}),
            200,
        )
        .await;
    server.make_tasks_due();
    let spawn = claude_spawn(&workspace, 1).await;
    let root = server.managed_root();
    assert_env(
        &spawn,
        server.claude_env(&[
            ("CLAUDE_CONFIG_DIR", &root),
            ("ANTHROPIC_AUTH_TOKEN", "spawn-env-gateway-token"),
            ("ANTHROPIC_BASE_URL", "https://gateway.example.com"),
        ]),
        "scheduled task on the default account",
    );
}

/// `accountFrom: "start"`: an account the start rule named, checked again at
/// the spawn. The default rests on opus, so a start naming no model goes to
/// the pool account, and one asking for sonnet stays on the default.
///
/// The rule names the pool account, so a start it named runs there, even
/// asking for sonnet. A third account it does not name, so a start it named
/// there goes where sonnet lands now: the default.
#[tokio::test]
async fn a_claude_start_the_rule_named_runs_where_the_rule_puts_it() {
    let server = Server::start_empty().await;
    let pool = server
        .create(json!({"label": "Gateway", "kind": "env", "env": CLAUDE_BLOCK, "rotation": true}))
        .await;
    let default = server
        .create(json!({"label": "Work", "kind": "oauth_token", "secret": OAUTH_SECRET}))
        .await;
    let other = server
        .create(
            json!({"label": "Other", "kind": "env", "env": "ANTHROPIC_AUTH_TOKEN=other-gateway-token\nANTHROPIC_BASE_URL=https://other.example.com"}),
        )
        .await;
    server.make_default(&default, "claude").await;
    server.rest(&default, "opus");
    let root = server.managed_root();
    let on_pool = server.claude_env(&[
        ("CLAUDE_CONFIG_DIR", &root),
        ("ANTHROPIC_AUTH_TOKEN", "spawn-env-gateway-token"),
        ("ANTHROPIC_BASE_URL", "https://gateway.example.com"),
    ]);

    let spawn = start_claude(&server, json!({"accountId": pool, "accountFrom": "start", "model": "sonnet"})).await;
    assert_env(&spawn, on_pool, "the account the rule still names");

    let elsewhere = server.home().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("elsewhere");
    server
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({
                "source": "claude", "cwd": elsewhere.to_string_lossy(), "text": "start", "model": "sonnet",
                "accountId": other, "accountFrom": "start",
            }),
            200,
        )
        .await;
    assert_env(
        &claude_spawn(&elsewhere, 1).await,
        server.claude_env(&[("CLAUDE_CONFIG_DIR", &root), ("CLAUDE_CODE_OAUTH_TOKEN", OAUTH_SECRET)]),
        "an account the rule does not name",
    );
}

#[tokio::test]
async fn a_codex_start_the_rule_named_runs_on_it() {
    let server = Server::start().await;
    server
        .create(json!({"label": "Fallback", "kind": "env", "env": CODEX_FALLBACK_BLOCK, "provider": "codex"}))
        .await;
    let account = server
        .create(json!({"label": "Relay", "kind": "env", "env": CODEX_BLOCK, "provider": "codex"}))
        .await;
    server.make_default(&account, "codex").await;
    let workspace = server.workspace();
    server
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({
                "source": "codex", "cwd": workspace.to_string_lossy(), "text": "start", "permission": "read-only",
                "accountId": account, "accountFrom": "start",
            }),
            200,
        )
        .await;
    let (spawn, _) = codex_spawn(&workspace, 1).await;
    let (rest, _) = strip_codex_mcp_args(&spawn.argv);
    assert_eq!(rest, provider_argv("https://relay.example.com/v1"));
    assert_env(
        &spawn,
        server.clean_env(&[
            ("OPENAI_API_KEY", "spawn-env-codex-key"),
            ("OPENAI_BASE_URL", "https://relay.example.com/v1"),
            ("DROPPEN_CODEX_API_KEY", "spawn-env-codex-key"),
        ]),
        "codex, the account the rule named",
    );
}

/// What the stand-in ACP agent in `dir` was started with.
async fn acp_spawn(dir: &Path) -> Spawn {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(raw) = std::fs::read_to_string(dir.join("agent-spawn.json")) {
            let spawned: Value = serde_json::from_str(&raw).expect("the agent's dump");
            let strings = |value: &Value| value.as_str().expect("a string").to_string();
            return Spawn {
                argv: spawned["argv"].as_array().expect("argv").iter().map(strings).collect(),
                env: spawned["env"]
                    .as_object()
                    .expect("env")
                    .iter()
                    .map(|(key, value)| (key.clone(), strings(value)))
                    .collect(),
            };
        }
        assert!(std::time::Instant::now() < deadline, "the agent never started in {}", dir.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// An ACP agent gets the server's environment and the variables its settings
/// give it, and no account's.
#[tokio::test]
async fn an_acp_start_gets_the_server_environment_and_the_agents_own_variables() {
    let server = Server::start().await;
    let program = server.home().join("bin/fake-agent");
    std::fs::create_dir_all(program.parent().expect("bin")).expect("bin dir");
    std::fs::write(&program, FAKE_ACP_AGENT).expect("fake agent");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    server
        .send_ok(
            "PUT",
            "/api/acp/agents/fake",
            json!({"command": program.to_string_lossy(), "args": ["--acp", "--stdio"], "env": "FAKE_AGENT_MARK=pinned"}),
            200,
        )
        .await;
    let workspace = server.workspace();
    server
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({"source": "acp", "acpAgent": "fake", "cwd": workspace.to_string_lossy(), "text": "start"}),
            200,
        )
        .await;
    let spawn = acp_spawn(&workspace).await;
    assert_eq!(spawn.argv, ["--acp", "--stdio"]);
    assert_env(&spawn, server.clean_env(&[("FAKE_AGENT_MARK", "pinned")]), "acp agent");
}

/// With the notify channel on, a claude start gets `droppen-notify` ahead of
/// its `PATH`, this server's address and a token for the session, and the
/// skill goes into the managed root it runs in. A start on the local login gets
/// the same variables and no skill: that root is the user's own. Codex is not
/// decorated.
#[tokio::test]
async fn a_start_with_the_notify_channel_on_gets_the_channel_on_claude_only() {
    let server = Server::start().await;
    server.notify_on().await;
    let account = server
        .create(json!({"label": "Work", "kind": "oauth_token", "secret": OAUTH_SECRET}))
        .await;
    let workspace = server.workspace();
    let started = server
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({"source": "claude", "cwd": workspace.to_string_lossy(), "text": "start", "accountId": account}),
            200,
        )
        .await;
    let id = started["id"].as_str().expect("the session id");
    let spawn = claude_spawn(&workspace, 1).await;
    let root = server.managed_root();
    let expected = server.claude_env(&[("CLAUDE_CONFIG_DIR", &root), ("CLAUDE_CODE_OAUTH_TOKEN", OAUTH_SECRET)]);
    assert_env(&spawn, server.with_notify(expected, id).await, "claude start, notify on");
    assert!(
        Path::new(&root).join("skills/droppen-notify/SKILL.md").exists(),
        "the skill is in the managed root"
    );

    let local = server.home().join("local");
    std::fs::create_dir_all(&local).expect("local");
    let started = server
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({"source": "claude", "cwd": local.to_string_lossy(), "text": "start", "accountId": null}),
            200,
        )
        .await;
    let id = started["id"].as_str().expect("the session id");
    let spawn = claude_spawn(&local, 1).await;
    assert_env(
        &spawn,
        server.with_notify(server.claude_env(&[]), id).await,
        "claude local login, notify on",
    );
    assert!(
        !server.home().join(".claude/skills/droppen-notify").exists(),
        "nothing is written into the user's own root"
    );

    let codex = server.home().join("codex");
    std::fs::create_dir_all(&codex).expect("codex");
    server
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({"source": "codex", "cwd": codex.to_string_lossy(), "text": "start", "permission": "read-only"}),
            200,
        )
        .await;
    let (spawn, _) = codex_spawn(&codex, 1).await;
    assert_env(&spawn, server.clean_env(&[]), "codex, notify on");
}

/// A resume is decorated as a start is, with a token for the session it
/// resumes.
#[tokio::test]
async fn a_claude_resume_with_the_notify_channel_on_gets_the_channel() {
    let server = Server::start().await;
    server.notify_on().await;
    let account = server
        .create(json!({"label": "Work", "kind": "oauth_token", "secret": OAUTH_SECRET}))
        .await;
    let workspace = bound_session(&server, &account).await;
    let spawn = resume_claude(&server, &workspace).await;
    let root = server.managed_root();
    let expected = server.claude_env(&[("CLAUDE_CONFIG_DIR", &root), ("CLAUDE_CODE_OAUTH_TOKEN", OAUTH_SECRET)]);
    assert_env(&spawn, server.with_notify(expected, OWNED_ID).await, "claude resume, notify on");
    assert!(
        Path::new(&root).join("skills/droppen-notify/SKILL.md").exists(),
        "the skill is in the managed root"
    );
}

/// Ordinary Claude Code and Codex sessions each receive private (`0600`)
/// `droppen-agents` credentials that authenticate them to `/api/agents` and
/// let them see each other across providers, while instant chats receive none.
#[tokio::test]
async fn claude_and_codex_sessions_receive_private_mcp_configs_while_chats_do_not() {
    let server = Server::start().await;
    let workspace = server.workspace();

    // Ordinary Claude session: `--mcp-config <0600 json>` with `droppen-agents`.
    let claude_started = server
        .send_ok(
            "POST",
            "/api/sessions/new",
            json!({"source": "claude", "cwd": workspace.to_string_lossy(), "text": "hello claude"}),
            200,
        )
        .await;
    let claude_id = claude_started["id"].as_str().expect("claude id").to_string();
    let claude_sp = claude_spawn(&workspace, 1).await;
    let mcp_flag_pos = claude_sp
        .argv
        .iter()
        .position(|a| a == "--mcp-config")
        .unwrap_or_else(|| panic!("expected --mcp-config in {:?}", claude_sp.argv));
    let claude_cfg_path = PathBuf::from(&claude_sp.argv[mcp_flag_pos + 1]);
    assert_eq!(
        std::fs::metadata(&claude_cfg_path).expect("claude cfg metadata").permissions().mode() & 0o777,
        0o600
    );
    let claude_cfg: Value = serde_json::from_slice(&std::fs::read(&claude_cfg_path).expect("read claude cfg")).expect("json");
    let claude_env = &claude_cfg["mcpServers"]["droppen-agents"]["env"];
    let claude_url = claude_env["DROPPEN_AGENTS_URL"].as_str().expect("claude url");
    let claude_token = claude_env["DROPPEN_AGENTS_TOKEN"].as_str().expect("claude token");
    assert!(claude_token.starts_with("rha1."), "{claude_token}");

    // Ordinary Codex session: `-c mcp_servers.droppen_agents.*` referencing a
    // `0600` config file written immediately after `thread/start`.
    let (codex_sp, _) = start_codex(&server, None).await;
    let (_, codex_cfg_str) = strip_codex_mcp_args(&codex_sp.argv);
    let codex_cfg_path = PathBuf::from(&codex_cfg_str);
    assert_eq!(
        std::fs::metadata(&codex_cfg_path).expect("codex cfg metadata").permissions().mode() & 0o777,
        0o600
    );
    let codex_cfg: Value = serde_json::from_slice(&std::fs::read(&codex_cfg_path).expect("read codex cfg")).expect("json");
    let codex_url = codex_cfg["url"].as_str().expect("codex url");
    let codex_token = codex_cfg["token"].as_str().expect("codex token");
    assert!(codex_token.starts_with("rha1."), "{codex_token}");

    // Both credentials authenticate to the local agent bus under their own ref.
    let http = droppen_base::outbound::plain_client(None).expect("a client");
    let claude_list: Value = http
        .get(format!("{claude_url}/api/agents"))
        .bearer_auth(claude_token)
        .send()
        .await
        .expect("claude list")
        .json()
        .await
        .expect("json");
    assert_eq!(claude_list["self"]["ref"], format!("claude/{claude_id}"), "{claude_list:#}");

    let codex_list: Value = http
        .get(format!("{codex_url}/api/agents"))
        .bearer_auth(codex_token)
        .send()
        .await
        .expect("codex list")
        .json()
        .await
        .expect("json");
    assert_eq!(codex_list["self"]["ref"], format!("codex/{CODEX_THREAD}"), "{codex_list:#}");

    // Instant chats on both providers must never receive injected MCP config.
    let chat_dir = server.chats_dir();
    server
        .send_ok("POST", "/api/chats/new", json!({"backend": "claude", "text": "quick question"}), 200)
        .await;
    let claude_chat_sp = claude_spawn(&chat_dir, 1).await;
    assert!(
        !claude_chat_sp.argv.iter().any(|a| a == "--mcp-config"),
        "claude chat must not get --mcp-config: {:?}",
        claude_chat_sp.argv
    );

    // Separate server for the Codex chat because the stand-in app-server returns
    // one fixed `CODEX_THREAD` id per process.
    let chat_server = Server::start().await;
    let codex_chat_dir = chat_server.chats_dir();
    chat_server
        .send_ok("POST", "/api/chats/new", json!({"backend": "codex", "text": "quick codex question"}), 200)
        .await;
    let (codex_chat_sp, _) = codex_spawn(&codex_chat_dir, 1).await;
    assert_eq!(codex_chat_sp.argv, ["app-server"], "codex chat must not get droppen_agents MCP");
}
