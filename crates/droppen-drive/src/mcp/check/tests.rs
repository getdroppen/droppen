use std::sync::{Arc, Mutex};

use gotcha::axum::http::{HeaderMap, StatusCode};
use gotcha::axum::response::IntoResponse;
use gotcha::axum::routing::post;
use gotcha::axum::{Json, Router};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::stdio::{StderrTail, LONG_RUN_OMITTED, MAX_STDERR_BYTES, STDERR_REDACT_WINDOW};
use super::*;
use crate::mcp::store::HttpHeader;
use droppen_base::env_block::EnvVar;
use droppen_base::process_env::redact_values_and_secrets;

/// A client for the tests' own servers on this computer: no proxy.
fn local_client() -> reqwest::Client {
    droppen_base::outbound::plain_client(None).expect("client")
}

fn no_redirect_test_client() -> reqwest::Client {
    droppen_base::outbound::ensure_tls_provider();
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

fn http_server(url: String, headers: Vec<(&str, &str)>) -> McpServer {
    McpServer {
        id: "example-memory".into(),
        name: "Example Memory".into(),
        enabled: true,
        transport: McpTransport::Http,
        agents: vec![],
        url,
        headers: headers
            .into_iter()
            .map(|(n, v)| HttpHeader {
                name: n.into(),
                value: v.into(),
            })
            .collect(),
        command: String::new(),
        args: vec![],
        env: vec![],
        timeout_secs: Some(5),
        last_check: None,
        generation: "gen-test".into(),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

async fn spawn_router(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });
    (format!("http://{addr}/mcp"), handle)
}

#[tokio::test]
async fn http_json_and_sse_checks_succeed_and_send_configured_headers() {
    let seen_auth = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_delete = Arc::new(Mutex::new(false));
    let auth_clone = seen_auth.clone();
    let delete_clone = seen_delete.clone();

    let app = Router::new().route(
        "/mcp",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let auth_clone = auth_clone.clone();
            async move {
                if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
                    auth_clone.lock().unwrap().push(auth.to_string());
                }
                let method = body["method"].as_str().unwrap_or("");
                match method {
                    "initialize" => (
                        StatusCode::OK,
                        [("mcp-session-id", "sess-check-1")],
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "result": {
                                "protocolVersion": "2025-03-26",
                                "serverInfo": { "name": "example-memory", "version": "1.0.0" },
                                "capabilities": { "tools": {} }
                            }
                        })),
                    )
                        .into_response(),
                    "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                    "tools/list" => {
                        assert_eq!(
                            headers.get("mcp-session-id").and_then(|v| v.to_str().ok()),
                            Some("sess-check-1")
                        );
                        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"recall\"},{\"name\":\"record\"}]}}\n\n";
                        (StatusCode::OK, [("content-type", "text/event-stream")], sse).into_response()
                    }
                    _ => StatusCode::BAD_REQUEST.into_response(),
                }
            }
        })
        .delete(move |headers: HeaderMap| {
            let delete_clone = delete_clone.clone();
            async move {
                if headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) == Some("sess-check-1") {
                    *delete_clone.lock().unwrap() = true;
                }
                StatusCode::NO_CONTENT
            }
        }),
    );

    let (url, task) = spawn_router(app).await;
    let server = http_server(url, vec![("Authorization", "Bearer example-chk-aaaaaaaa")]);
    let client = no_redirect_test_client();
    let secrets = server.secret_values();
    let result = check_server(&client, &server, &std::env::temp_dir(), move |t| {
        redact_values_and_secrets(t, secrets.iter().map(String::as_str))
    })
    .await;
    task.abort();

    assert_eq!(result.state, McpServerCheckState::Ready, "{result:?}");
    assert_eq!(result.server_name.0.as_deref(), Some("example-memory"));
    assert_eq!(result.server_version.0.as_deref(), Some("1.0.0"));
    assert_eq!(result.protocol_version.0.as_deref(), Some("2025-03-26"));
    assert_eq!(result.tool_count.0, Some(2));
    assert_eq!(result.tool_names.0, Some(vec!["recall".to_string(), "record".to_string()]));
    assert!(seen_auth.lock().unwrap().iter().all(|v| v == "Bearer example-chk-aaaaaaaa"));
    assert!(*seen_delete.lock().unwrap(), "DELETE closed the check session");
}

#[tokio::test]
async fn http_401_classifies_as_auth_error_and_redacts_reflected_secret() {
    let app = Router::new().route(
        "/mcp",
        post(|headers: HeaderMap| async move {
            let echoed = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
            let bare = echoed.strip_prefix("Bearer ").unwrap_or(echoed);
            (StatusCode::UNAUTHORIZED, format!("invalid token: {bare} (header={echoed})"))
        }),
    );

    let (url, task) = spawn_router(app).await;
    let secret = "example-ref-bbbbbbbb";
    let server = http_server(url, vec![("Authorization", &format!("Bearer {secret}"))]);
    let client = no_redirect_test_client();
    let secrets = server.secret_values();
    let result = check_server(&client, &server, &std::env::temp_dir(), move |t| {
        redact_values_and_secrets(t, secrets.iter().map(String::as_str))
    })
    .await;
    task.abort();

    assert_eq!(result.state, McpServerCheckState::AuthError);
    let error = result.error.0.expect("error message");
    assert!(error.contains("401"), "{error}");
    assert!(!error.contains(secret), "reflected secret leaked: {error}");
    assert!(error.contains("[redacted]"), "{error}");
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_check_runs_handshake_and_redacts_stderr_secrets_on_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ok_script = dir.path().join("fake-mcp-ok.sh");
    std::fs::write(
        &ok_script,
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"example-stdio","version":"0.1.0"},"capabilities":{"tools":{}}}}'
      ;;
    *'"method":"tools/list"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"ping"}]}}'
      exit 0
      ;;
  esac
done
"#,
    )
    .expect("write ok script");

    let client = local_client();
    let ok_server = McpServer {
        id: "example-stdio".into(),
        name: "Example Stdio".into(),
        enabled: true,
        transport: McpTransport::Stdio,
        agents: vec![],
        url: String::new(),
        headers: vec![],
        command: "/bin/sh".into(),
        args: vec![ok_script.to_string_lossy().into_owned()],
        env: vec![EnvVar {
            key: "EXAMPLE_TOKEN".into(),
            value: "example-std-cccccccc".into(),
        }],
        timeout_secs: Some(5),
        last_check: None,
        generation: "gen-test".into(),
        created_at: String::new(),
        updated_at: String::new(),
    };
    let secrets = ok_server.secret_values();
    let ok_res = check_server(&client, &ok_server, &std::env::temp_dir(), move |t| {
        redact_values_and_secrets(t, secrets.iter().map(String::as_str))
    })
    .await;
    assert_eq!(ok_res.state, McpServerCheckState::Ready, "{ok_res:?}");
    assert_eq!(ok_res.server_name.0.as_deref(), Some("example-stdio"));
    assert_eq!(ok_res.tool_count.0, Some(1));
    assert_eq!(ok_res.tool_names.0, Some(vec!["ping".to_string()]));

    // A failing stdio server echoing its env secret to stderr has that secret scrubbed.
    let fail_script = dir.path().join("fake-mcp-fail.sh");
    std::fs::write(&fail_script, "#!/bin/sh\necho \"auth failed for $EXAMPLE_TOKEN\" >&2\nexit 1\n").expect("write fail script");
    let fail_server = McpServer {
        args: vec![fail_script.to_string_lossy().into_owned()],
        ..ok_server
    };
    let secrets = fail_server.secret_values();
    let fail_res = check_server(&client, &fail_server, &std::env::temp_dir(), move |t| {
        redact_values_and_secrets(t, secrets.iter().map(String::as_str))
    })
    .await;
    assert_eq!(fail_res.state, McpServerCheckState::Failed);
    let err = fail_res.error.0.expect("error");
    assert!(!err.contains("example-std-cccccccc"), "stderr secret leaked: {err}");
    assert!(err.contains("[redacted]"), "{err}");
}

#[tokio::test]
async fn http_check_redacts_boundary_spanning_and_encoded_secrets_and_rejects_redirect_oversize_and_truncated_sse() {
    let secret = "example-bnd-0123456789abcdef0123";
    let spaced_secret = "example-spc  with  spaces";
    let encoded_query = "example%2Fqry%2Fffffffff";

    let app = Router::new()
        .route(
            "/auth-boundary",
            post({
                let secret = secret.to_string();
                move || {
                    let secret = secret.clone();
                    async move {
                        // `secret` starts at byte 500, so its first 12 bytes sit
                        // before the 512-byte snippet bound and the rest after it;
                        // `spaced_secret` (consecutive spaces) opens the body.
                        let pad = "A".repeat(467);
                        (StatusCode::UNAUTHORIZED, format!("{spaced_secret} {pad} token={secret} trailing"))
                    }
                }
            }),
        )
        .route(
            "/redirect",
            post(|| async { (StatusCode::FOUND, [("location", "https://other.example.test/mcp")], "moved") }),
        )
        .route(
            "/oversize",
            post(|| async {
                (
                    StatusCode::OK,
                    [("content-type", "application/json")],
                    "x".repeat(MAX_RESPONSE_BYTES + 64),
                )
            }),
        )
        .route(
            "/truncated-sse",
            post(|| async {
                (
                    StatusCode::OK,
                    [("content-type", "text/event-stream")],
                    "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n",
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });

    let client = no_redirect_test_client();

    // 1. M1: secret spanning byte 512 + secret with consecutive spaces redacted BEFORE collapse & clip.
    let bearer_header = format!("Bearer {secret}");
    let auth_server = http_server(
        format!("http://{addr}/auth-boundary"),
        vec![("Authorization", bearer_header.as_str()), ("X-Spaced", spaced_secret)],
    );
    let secrets = auth_server.secret_values();
    let res = check_server(&client, &auth_server, &std::env::temp_dir(), move |t| {
        redact_values_and_secrets(t, secrets.iter().map(String::as_str))
    })
    .await;
    assert_eq!(res.state, McpServerCheckState::AuthError);
    let err = res.error.0.expect("error");
    assert!(!err.contains("example-bnd-"), "boundary-spanning secret prefix leaked: {err}");
    assert!(!err.contains("example-spc"), "spaced secret leaked after collapse: {err}");
    assert!(err.contains("token=[redacted]"), "the secret is redacted whole, then clipped: {err}");

    // 2. M2: unreachable URL with a percent-encoded query secret. The
    //    redactor knows only the decoded form, as before the fix: the
    //    error must not carry the URL at all.
    let dead_server = http_server(format!("http://127.0.0.1:1/mcp?api_key={encoded_query}"), vec![]);
    let decoded_only = redactor(&["example/qry/ffffffff"]);
    let res = check_server(&client, &dead_server, &std::env::temp_dir(), move |t| decoded_only(t)).await;
    assert_eq!(res.state, McpServerCheckState::Unreachable);
    let err = res.error.0.expect("error");
    assert!(!err.contains(encoded_query), "encoded query secret leaked: {err}");
    assert!(!err.contains("example/qry/ffffffff"), "decoded query secret leaked: {err}");

    // 3. L3: 3xx redirect -> ProtocolError.
    let redir_server = http_server(format!("http://{addr}/redirect"), vec![]);
    let res = check_server(&client, &redir_server, &std::env::temp_dir(), |t| t.to_string()).await;
    assert_eq!(res.state, McpServerCheckState::ProtocolError, "{res:?}");

    // 4. L3: > 1 MiB JSON response -> ProtocolError naming the limit.
    let big_server = http_server(format!("http://{addr}/oversize"), vec![]);
    let res = check_server(&client, &big_server, &std::env::temp_dir(), |t| t.to_string()).await;
    assert_eq!(res.state, McpServerCheckState::ProtocolError, "{res:?}");
    assert!(res.error.0.as_deref().is_some_and(|e| e.contains("1 MiB")), "{res:?}");

    // 5. L3: SSE ending without matching JSON-RPC id -> ProtocolError.
    let sse_server = http_server(format!("http://{addr}/truncated-sse"), vec![]);
    let res = check_server(&client, &sse_server, &std::env::temp_dir(), |t| t.to_string()).await;
    assert_eq!(res.state, McpServerCheckState::ProtocolError, "{res:?}");
}

/// An SSE stream that never sends the answer stops being read at 1 MiB,
/// well before the check's timeout, instead of buffering without bound.
#[tokio::test]
async fn http_sse_stream_is_cut_at_1_mib_without_waiting_for_the_timeout() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut request = [0u8; 4096];
        let _ = socket.read(&mut request).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")
            .await
            .expect("head");
        let event = b"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n";
        let mut sent = 0;
        while sent <= MAX_RESPONSE_BYTES + event.len() {
            if socket.write_all(event).await.is_err() {
                return;
            }
            sent += event.len();
        }
        // Hold the stream open: only the 1 MiB bound can end the read.
        tokio::time::sleep(Duration::from_secs(30)).await;
    });

    let client = no_redirect_test_client();
    let server = McpServer {
        timeout_secs: Some(20),
        ..http_server(format!("http://{addr}/mcp"), vec![])
    };
    let started = std::time::Instant::now();
    let res = check_server(&client, &server, &std::env::temp_dir(), |t| t.to_string()).await;
    upstream.abort();
    assert_eq!(res.state, McpServerCheckState::ProtocolError, "{res:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "cut by size, not by the timeout: {:?}",
        started.elapsed()
    );
}

/// Redact closure over `secrets` plus the `sk-…` pattern layer, as the
/// check route builds it.
fn redactor(secrets: &[&str]) -> Arc<dyn Fn(&str) -> String + Send + Sync> {
    let secrets: Vec<String> = secrets.iter().map(|s| (*s).to_string()).collect();
    Arc::new(move |text: &str| redact_values_and_secrets(text, secrets.iter().map(String::as_str)))
}

/// Whether `text` shows any `window`-byte piece of `secret`.
fn shows_piece_of(text: &str, secret: &str, window: usize) -> bool {
    secret
        .as_bytes()
        .windows(window)
        .any(|piece| text.contains(std::str::from_utf8(piece).expect("ascii")))
}

#[test]
fn stderr_tail_never_cuts_a_secret_into_a_readable_piece() {
    let secret = "example-tail-0123456789abcdef012";
    // An unknown `sk-` key only the pattern layer knows.
    let unknown = "sk-ant-api03-example0123456789abcdefghij";
    // `trail` puts the last-8-KiB cut inside the secret (7790), inside the
    // unknown key (7830), or past both (8172).
    for chunk in [1usize, 7, 1000, 1024, 4096] {
        for lead in [0usize, 8150, 8170, 8180, 16_380, 24_560] {
            for trail in [7790usize, 7830, 8172] {
                let mut stream = Vec::new();
                stream.extend(std::iter::repeat_n(b'a', lead));
                stream.extend_from_slice(format!("\nfailed {secret} and {unknown}\n").as_bytes());
                stream.extend(std::iter::repeat_n(b'z', trail));
                stream.push(b'\n');
                stream.extend(std::iter::repeat_n(b'y', 300));
                let mut tail = StderrTail::new(redactor(&[secret]));
                for piece in stream.chunks(chunk) {
                    tail.push(piece);
                }
                let out = tail.finish();
                let case = format!("chunk={chunk} lead={lead} trail={trail}");
                assert!(out.len() <= MAX_STDERR_BYTES, "{case}: {} bytes", out.len());
                assert!(!shows_piece_of(&out, secret, 10), "{case}: {out}");
                assert!(!shows_piece_of(&out, &unknown[7..], 10), "{case}: {out}");
                assert!(out.ends_with(&"y".repeat(300)), "{case}: the newest bytes are kept");
            }
        }
    }

    // One line longer than the window, no newline, with the keys arriving
    // as it overflows: settled at its last whitespace, so neither is cut.
    for chunk in [1usize, 7, 1024] {
        let mut tail = StderrTail::new(redactor(&[secret]));
        let line = format!("{} {secret} {unknown} {}", "b".repeat(STDERR_REDACT_WINDOW - 10), "c".repeat(100));
        for piece in line.as_bytes().chunks(chunk) {
            tail.push(piece);
        }
        let out = tail.finish();
        assert!(!shows_piece_of(&out, secret, 10), "chunk={chunk}: {out}");
        assert!(!shows_piece_of(&out, &unknown[7..], 10), "chunk={chunk}: {out}");
    }

    // A run with no whitespace at all that outgrows the window, a key
    // across the point where it does or after it: the run is left out
    // whole, the rest of it too, and what follows its newline is kept.
    for chunk in [1usize, 7, 1024] {
        for lead in [STDERR_REDACT_WINDOW - 10, STDERR_REDACT_WINDOW - 30, STDERR_REDACT_WINDOW + 50] {
            let mut tail = StderrTail::new(redactor(&[secret]));
            let line = format!("{}{secret}{unknown}{}\n{}", "b".repeat(lead), "c".repeat(9000), "y".repeat(300));
            for piece in line.as_bytes().chunks(chunk) {
                tail.push(piece);
            }
            let out = tail.finish();
            let case = format!("chunk={chunk} lead={lead}");
            assert!(!shows_piece_of(&out, secret, 10), "{case}: {out}");
            assert!(!shows_piece_of(&out, &unknown[7..], 10), "{case}: {out}");
            assert!(out.contains(LONG_RUN_OMITTED), "{case}: says what it left out");
            assert!(out.ends_with(&"y".repeat(300)), "{case}: the next line is kept");
        }
    }

    // r3 L2: a value with spaces in it (a passphrase) right after such a
    // run: no word of it survives, the rest of the line goes with the run.
    // (The run outgrows the window before the value arrives; a cut that
    // falls inside the value is the documented boundary.)
    let phrase = "example-phrase wordAAAA1 wordBBBB2 wordCCCC3 wordDDDD4";
    for chunk in [1usize, 7, 256] {
        for lead in [STDERR_REDACT_WINDOW + 300, STDERR_REDACT_WINDOW + 2000] {
            let mut tail = StderrTail::new(redactor(&[phrase]));
            let line = format!("{}{phrase} and more\n{}", "b".repeat(lead), "y".repeat(300));
            for piece in line.as_bytes().chunks(chunk) {
                tail.push(piece);
            }
            let out = tail.finish();
            let case = format!("chunk={chunk} lead={lead}");
            for word in phrase.split(' ') {
                assert!(!out.contains(word), "{case}: {word} kept: {out}");
            }
            assert!(out.contains(LONG_RUN_OMITTED) && out.ends_with(&"y".repeat(300)), "{case}: {out}");
        }
    }

    // Multi-byte characters split across reads survive intact in a long
    // line that is settled at its whitespace.
    let mut tail = StderrTail::new(redactor(&[]));
    let text = format!("{} ", "é".repeat(99)).repeat(200);
    for piece in text.as_bytes().chunks(1023) {
        tail.push(piece);
    }
    let out = tail.finish();
    assert!(!out.contains('\u{fffd}'), "no replacement characters from split reads");
    assert!(out.chars().all(|c| c == 'é' || c == ' '));
}

/// A stdio server running `script` with `/bin/sh`, with one env secret.
/// The script is read by the shell, not executed: executing a file just
/// written can fail with ETXTBSY while another test's fork still holds a
/// copy of its write descriptor.
#[cfg(unix)]
fn stdio_server(dir: &std::path::Path, name: &str, script: &str, secret: &str, timeout_secs: u32) -> McpServer {
    let path = dir.join(name);
    std::fs::write(&path, script).expect("write script");
    McpServer {
        id: "example-stdio".into(),
        name: "example-stdio".into(),
        enabled: true,
        transport: McpTransport::Stdio,
        agents: vec![],
        url: String::new(),
        headers: vec![],
        command: "/bin/sh".into(),
        args: vec![path.to_string_lossy().into_owned()],
        env: vec![EnvVar {
            key: "EXAMPLE_TOKEN".into(),
            value: secret.into(),
        }],
        timeout_secs: Some(timeout_secs),
        last_check: None,
        generation: "gen-test".into(),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

/// M1: stderr prints a 32-byte secret, then 8172 bytes of filler, so the
/// last 8 KiB start 12 bytes into the secret.
#[cfg(unix)]
#[tokio::test]
async fn stdio_check_redacts_stderr_before_keeping_its_last_8_kib() {
    let dir = tempfile::tempdir().expect("tempdir");
    let secret = "example-tail-0123456789abcdef012";
    let server = stdio_server(
        dir.path(),
        "stderr-boundary.sh",
        "#!/bin/sh\nprintf '%s' \"$EXAMPLE_TOKEN\" >&2\nhead -c 8172 /dev/zero | tr '\\0' 'x' >&2\nexit 1\n",
        secret,
        5,
    );
    let secrets = server.secret_values();
    let res = check_server(&local_client(), &server, &std::env::temp_dir(), move |t| {
        redact_values_and_secrets(t, secrets.iter().map(String::as_str))
    })
    .await;
    assert_eq!(res.state, McpServerCheckState::Failed);
    let err = res.error.0.expect("error");
    assert!(!shows_piece_of(&err, secret, 10), "stderr boundary suffix leaked: {err}");
    assert!(err.contains("stderr: [redacted]x"), "{err}");
}

/// L5: stdout writes more than 1 MiB without a newline and stays open: the
/// read stops at the bound instead of growing until the timeout.
#[cfg(unix)]
#[tokio::test]
async fn stdio_check_bounds_a_stdout_line_without_waiting_for_the_timeout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = stdio_server(
        dir.path(),
        "giant-stdout.sh",
        "#!/bin/sh\nhead -c 1100000 /dev/zero | tr '\\0' 'a'\nsleep 30\n",
        "example-giant-aaaaaaaa",
        20,
    );
    let started = std::time::Instant::now();
    let res = check_server(&local_client(), &server, &std::env::temp_dir(), |t| t.to_string()).await;
    assert_eq!(res.state, McpServerCheckState::ProtocolError, "{res:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "cut by size, not by the timeout: {:?}",
        started.elapsed()
    );
}

/// M4: a wrapper starts a background grandchild and hangs; once the check
/// times out, the whole process group is gone, grandchild included.
#[cfg(unix)]
#[tokio::test]
async fn stdio_check_stops_the_whole_process_group_on_timeout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("grandchild.pid");
    let server = stdio_server(
        dir.path(),
        "hang-grandchild.sh",
        &format!("#!/bin/sh\nsleep 60 &\necho $! > \"{}\"\nsleep 60\n", pid_file.display()),
        "example-hang-aaaaaaaa",
        1,
    );
    let res = check_server(&local_client(), &server, &std::env::temp_dir(), |t| t.to_string()).await;
    assert_eq!(res.state, McpServerCheckState::Unreachable, "{res:?}");

    let grandchild_pid: i32 = std::fs::read_to_string(&pid_file)
        .expect("grandchild pid written")
        .trim()
        .parse()
        .expect("numeric pid");
    // Give the kernel a brief moment to reap the killed grandchild.
    let mut alive = true;
    for _ in 0..20 {
        // SAFETY: signal 0 probes whether the grandchild pid still exists.
        let rc = unsafe { libc::kill(grandchild_pid as libc::pid_t, 0) };
        if rc != 0 {
            alive = false;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    if alive {
        // Clean up before failing so the test never leaves an orphan.
        // SAFETY: the pid this test's own script wrote.
        unsafe { libc::kill(grandchild_pid as libc::pid_t, libc::SIGKILL) };
    }
    assert!(!alive, "grandchild pid {grandchild_pid} must be terminated with its process group");
}

/// N2: the caller drops a running check (its request went away): the
/// whole process group goes with it, grandchild included.
#[cfg(unix)]
#[tokio::test]
async fn a_cancelled_stdio_check_kills_the_whole_process_group() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("grandchild.pid");
    let server = stdio_server(
        dir.path(),
        "hang-grandchild.sh",
        &format!("#!/bin/sh\nsleep 60 &\necho $! > \"{}\"\nsleep 60\n", pid_file.display()),
        "example-cancel-aaaaaaaa",
        30,
    );
    let client = local_client();
    // Boxed so that dropping it drops the check itself, not a pin to it.
    let home = std::env::temp_dir();
    let mut check = Box::pin(check_server(&client, &server, &home, |t| t.to_string()));
    let grandchild_pid: i32 = loop {
        tokio::select! {
            res = &mut check => panic!("the check must still be running: {res:?}"),
            () = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
        if let Some(pid) = std::fs::read_to_string(&pid_file).ok().and_then(|pid| pid.trim().parse().ok()) {
            break pid;
        }
    };
    drop(check);

    let mut alive = true;
    for _ in 0..40 {
        // SAFETY: signal 0 probes whether the grandchild pid still exists.
        if unsafe { libc::kill(grandchild_pid as libc::pid_t, 0) } != 0 {
            alive = false;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    if alive {
        // SAFETY: the pid this test's own script wrote.
        unsafe { libc::kill(grandchild_pid as libc::pid_t, libc::SIGKILL) };
    }
    assert!(!alive, "grandchild pid {grandchild_pid} must die when the check is dropped");
}

/// A stdio server is checked in this server's home directory, where a
/// session's hosted one runs too, not wherever this server was started.
#[tokio::test]
async fn a_stdio_check_runs_in_the_home_directory() {
    let home = tempfile::tempdir().expect("home");
    let script = home.path().join("where.sh");
    std::fs::write(
        &script,
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"example-stdio","version":"%s"},"capabilities":{"tools":{}}}}\n' "$(pwd -P)"
      ;;
    *'"method":"tools/list"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}'
      exit 0
      ;;
  esac
done
"#,
    )
    .expect("script");
    let mut server = http_server(String::new(), vec![]);
    server.transport = McpTransport::Stdio;
    server.command = "/bin/sh".into();
    server.args = vec![script.to_string_lossy().into_owned()];
    let res = check_server(&local_client(), &server, home.path(), |t| t.to_string()).await;
    assert_eq!(res.state, McpServerCheckState::Ready, "{res:?}");
    let here = std::fs::canonicalize(home.path()).expect("home");
    assert_eq!(res.server_version.0.as_deref(), here.to_str(), "it ran in the home directory");
}

/// A URL names this computer by its host as written; a name is not
/// looked up.
#[test]
fn a_url_names_this_computer_by_its_host_as_written() {
    use crate::mcp::is_loopback_url as here;
    for url in [
        "http://127.0.0.1/mcp",
        "http://127.5.6.7:8080/mcp",
        "https://[::1]:9/mcp",
        "http://[::ffff:127.0.0.1]/mcp",
        "http://localhost/mcp",
        "http://LOCALHOST:3000/mcp",
        "http://api.localhost/mcp",
        "http://localhost./mcp",
        "http://user:pass@127.0.0.1/mcp",
        "http://0.0.0.0:8000/mcp",
        "http://[::]:8000/mcp",
        "http://[::ffff:0.0.0.0]/mcp",
    ] {
        assert!(here(url), "{url}");
    }
    for url in [
        "http://example.test/mcp",
        "http://128.0.0.1/mcp",
        "http://[::2]/mcp",
        "http://localhost.example.test/mcp",
        "http://evillocalhost/mcp",
        "http://0.0.0.1/mcp",
        "http://10.0.0.1/mcp",
        "not a url",
        "",
    ] {
        assert!(!here(url), "{url}");
    }
}

/// A check of a server on this computer takes no proxy, though the
/// environment names one: the proxy could not reach it, and would be
/// handed its credentials. One of a server away from it takes the
/// user's.
#[tokio::test]
async fn a_check_of_a_server_on_this_computer_takes_no_proxy() {
    use crate::mcp::behind_a_proxy;
    if let Some(seen) = behind_a_proxy::rerun("mcp::check::tests::a_check_of_a_server_on_this_computer_takes_no_proxy") {
        assert!(
            seen.iter().all(|request| ["127.0.0.1", "localhost", "0.0.0.0", "cccccccc"]
                .iter()
                .all(|here| !request.contains(here))),
            "nothing for this computer reached the proxy: {seen:?}"
        );
        assert!(
            seen.iter().any(|request| request.contains("example.test")),
            "a server away from it went through it: {seen:?}"
        );
        return;
    }
    let url = behind_a_proxy::example_server().await;
    let home = tempfile::tempdir().expect("tempdir");
    let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
    let mcp = crate::mcp::McpServers::new(Arc::new(paths));
    for here in [url.clone(), url.replace("127.0.0.1", "localhost"), url.replace("127.0.0.1", "0.0.0.0")] {
        let server = http_server(here.clone(), vec![("Authorization", "Bearer example-check-cccccccc")]);
        let res = check_server(mcp.http_for(&server.url), &server, &std::env::temp_dir(), |t| t.to_string()).await;
        assert_eq!(res.state, McpServerCheckState::Ready, "{here}: {res:?}");
    }
    let away = http_server("http://example.test/mcp".into(), vec![("Authorization", "Bearer example-away-dddddddd")]);
    let _ = check_server(mcp.http_for(&away.url), &away, &std::env::temp_dir(), |t| t.to_string()).await;
    behind_a_proxy::done();
}

mod requests;
