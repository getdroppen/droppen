use super::*;
use serde_json::json;

pub(super) fn client(dir: &Path) -> Arc<Client> {
    Client::new(dir.to_path_buf(), droppen_base::process_env::clean_env_bare(), FsGuard::default())
}

#[tokio::test]
async fn read_text_file_rejects_non_regular_files() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let err = client
        .handle("fs/read_text_file", json!({"path": dir.path()}))
        .await
        .expect_err("directory must be rejected");
    assert_eq!(err.code, INVALID_PARAMS);
}

#[tokio::test]
async fn files_are_read_by_line_and_written_whole() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sub/notes.txt");
    let client = client(dir.path());
    client
        .handle(
            "fs/write_text_file",
            json!({"sessionId": "s", "path": file, "content": "one\ntwo\nthree\n"}),
        )
        .await
        .expect("written");
    let all = client.handle("fs/read_text_file", json!({"path": file})).await.expect("read");
    assert_eq!(all["content"], "one\ntwo\nthree\n");
    let part = client
        .handle("fs/read_text_file", json!({"path": file, "line": 2, "limit": 1}))
        .await
        .expect("read");
    assert_eq!(part["content"], "two\n");
    assert_eq!(
        client
            .handle("fs/read_text_file", json!({"path": "relative.txt"}))
            .await
            .unwrap_err()
            .code,
        INVALID_PARAMS
    );
    assert_eq!(client.handle("fs/read_text_file", json!({})).await.unwrap_err().code, INVALID_PARAMS);
}

#[tokio::test]
async fn a_terminal_runs_reports_and_is_released() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let created = client
        .handle(
            "terminal/create",
            json!({"command": "bash", "args": ["-c", "echo out; echo err >&2; exit 3"]}),
        )
        .await
        .expect("created");
    let id = created["terminalId"].clone();
    let exit = client.handle("terminal/wait_for_exit", json!({"terminalId": id})).await.expect("exited");
    assert_eq!(exit["exitCode"], 3);
    let output = client.handle("terminal/output", json!({"terminalId": id})).await.expect("output");
    let text = output["output"].as_str().unwrap();
    assert!(text.contains("out") && text.contains("err"), "{text}");
    assert_eq!(output["exitStatus"]["exitCode"], 3);
    client.handle("terminal/release", json!({"terminalId": id})).await.expect("released");
    assert!(client.handle("terminal/output", json!({"terminalId": id})).await.is_err());
}

#[tokio::test]
async fn a_killed_terminal_takes_its_children_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let created = client
        .handle(
            "terminal/create",
            json!({"command": "bash", "args": ["-c", "sleep 30 & wait"], "cwd": dir.path()}),
        )
        .await
        .expect("created");
    let id = created["terminalId"].clone();
    client.handle("terminal/kill", json!({"terminalId": id})).await.expect("killed");
    let exit = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.handle("terminal/wait_for_exit", json!({"terminalId": id})),
    )
    .await
    .expect("the group died, so its pipes closed")
    .expect("exited");
    assert_eq!(exit["signal"], "SIGKILL");
}

/// A kill can land while the shell is still forking its children, and on
/// macOS one signal to the group then misses the child being forked, which
/// lives on holding the terminal's pipes (#430). Each round kills a shell
/// that starts eight children, at a delay that sweeps its first four
/// milliseconds, and every one must end with its pipes closed.
#[tokio::test]
async fn a_terminal_killed_while_its_shell_forks_takes_every_child() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    for round in 0..68u64 {
        let created = client
            .handle(
                "terminal/create",
                json!({"command": "bash", "args": ["-c", "for _ in 1 2 3 4 5 6 7 8; do sleep 30 & done; wait"], "cwd": dir.path()}),
            )
            .await
            .expect("created");
        let id = created["terminalId"].clone();
        // 0 to 4 ms in steps of 250 µs: across bash starting and forking.
        std::thread::sleep(std::time::Duration::from_micros(round % 17 * 250));
        client.handle("terminal/kill", json!({"terminalId": id})).await.expect("killed");
        let ended = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.handle("terminal/wait_for_exit", json!({"terminalId": id})),
        )
        .await;
        if ended.is_err() {
            // Signal what is left again, so a failed run leaves no child behind.
            client.kill_all();
        }
        assert!(ended.is_ok(), "round {round}: a child outlived the kill, holding the pipes");
        client.handle("terminal/release", json!({"terminalId": id})).await.expect("released");
    }
}

#[tokio::test]
async fn output_keeps_the_newest_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let created = client
        .handle(
            "terminal/create",
            json!({"command": "bash", "args": ["-c", "printf 'abcdefghij'"], "outputByteLimit": 4}),
        )
        .await
        .expect("created");
    let id = created["terminalId"].clone();
    client.handle("terminal/wait_for_exit", json!({"terminalId": id})).await.expect("exited");
    let output = client.handle("terminal/output", json!({"terminalId": id})).await.expect("output");
    assert_eq!((output["output"].as_str(), output["truncated"].as_bool()), (Some("ghij"), Some(true)));
}

/// Each answer as the agent reads it, byte for byte: what is left out is
/// left out, not `null`.
#[tokio::test]
async fn each_answer_in_its_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    let client = client(dir.path());
    let ask = |method: &'static str, params: Value| {
        let client = client.clone();
        async move { client.handle(method, params).await.expect(method).to_string() }
    };
    let written = ask("fs/write_text_file", json!({"sessionId": "s", "path": file, "content": "one\ntwo\n"})).await;
    assert_eq!(written, "{}");
    let read = ask("fs/read_text_file", json!({"sessionId": "s", "path": file, "line": 2})).await;
    assert_eq!(read, r#"{"content":"two\n"}"#);
    let created = ask("terminal/create", json!({"command": "/bin/sh", "args": ["-c", "printf done; exit 3"]})).await;
    assert_eq!(created, r#"{"terminalId":"term-1"}"#);
    let exited = ask("terminal/wait_for_exit", json!({"terminalId": "term-1"})).await;
    assert_eq!(exited, r#"{"exitCode":3}"#);
    let output = ask("terminal/output", json!({"terminalId": "term-1"})).await;
    assert_eq!(output, r#"{"output":"done","truncated":false,"exitStatus":{"exitCode":3}}"#);
    assert_eq!(ask("terminal/kill", json!({"terminalId": "term-1"})).await, "{}");
    assert_eq!(ask("terminal/release", json!({"terminalId": "term-1"})).await, "{}");

    let running = ask("terminal/create", json!({"command": "/bin/sh", "args": ["-c", "sleep 30"]})).await;
    assert_eq!(running, r#"{"terminalId":"term-2"}"#);
    let early = ask("terminal/output", json!({"terminalId": "term-2"})).await;
    assert_eq!(early, r#"{"output":"","truncated":false}"#);
    assert_eq!(ask("terminal/kill", json!({"terminalId": "term-2"})).await, "{}");
    let killed = ask("terminal/wait_for_exit", json!({"terminalId": "term-2"})).await;
    assert_eq!(killed, r#"{"signal":"SIGKILL"}"#);

    let permission = ask("session/request_permission", json!({})).await;
    assert_eq!(permission, r#"{"outcome":{"outcome":"cancelled"}}"#);
    let refused = client.handle("nope", json!({})).await.unwrap_err();
    assert_eq!(
        (refused.code, refused.message.as_str()),
        (METHOD_NOT_FOUND, "nope is not supported by Droppen")
    );
}

/// An exit code the protocol cannot hold is left out, never wrapped; the
/// signal is kept.
#[test]
fn a_negative_exit_code_is_left_out_and_the_signal_kept() {
    let status = |code: Option<i32>, signal: Option<&str>| {
        let exit = Exit {
            code,
            signal: signal.map(str::to_owned),
        };
        serde_json::to_string(&exit.status()).unwrap()
    };
    assert_eq!(status(Some(-1), Some("SIGKILL")), r#"{"signal":"SIGKILL"}"#);
    assert_eq!(status(Some(-1), None), "{}");
    assert_eq!(status(Some(0), None), r#"{"exitCode":0}"#);
    assert_eq!(status(Some(i32::MAX), None), r#"{"exitCode":2147483647}"#);
}

#[tokio::test]
async fn permission_is_declined_and_the_unknown_refused() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let answer = client.handle("session/request_permission", json!({})).await.expect("answered");
    assert_eq!(answer["outcome"]["outcome"], "cancelled");
    assert_eq!(client.handle("nope", json!({})).await.unwrap_err().code, METHOD_NOT_FOUND);
}
