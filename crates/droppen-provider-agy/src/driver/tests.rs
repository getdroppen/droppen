//! Unit and driver-lifecycle tests for the Antigravity (`agy`) session driver:
//! queue preview truncation, receipt transitions, `Event::Closed` cleanup &
//! rate-limit rotation, `SteerQueued` refusal, turn-bound `Cmd::Interrupt`,
//! `interrupt_deadline` escalation, and the commands a turn waits on.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_accounts::login::Logins;
use droppen_accounts::quota::QuotaCache;
use droppen_accounts::store::{AccountProvider, AccountsStore, Credential};
use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;
use droppen_provider::receipts::{now_ms, Claim, Kind};
use droppen_provider::testing::TurnAlerts;
use droppen_provider::{AccountChoice, Phase, Provider, ProviderRegistry, QueueOutcome, SendOptions, SendTo, StartAt};
use droppen_sessions::delivery::ReceiptStatus;
use droppen_sessions::{InjectionRunState, Source};
use tokio::sync::mpsc;

use super::{Cmd, Handle, Message, State};
use crate::login::AgyLogin;
use crate::sessions::store as agy_store;
use crate::Agy;

/// The commands a turn waits on, reported as its background tasks.
mod waiting_commands;

/// Write a fake `agy` ACP binary supporting synthetic test triggers:
/// - `HOLD_TURN` / `HOLD_B`: waits for `release_turn` / `release_b` file
/// - `IGNORE_CANCEL`: stays in `session/prompt` and ignores `session/cancel`
/// - `CRASH_ON_MARKER`: waits for `crash_now` file and exits immediately with code 9
/// - `LIMIT_EOF_NOW`: writes a capacity-exhausted stderr message and exits with EOF
/// - `LIMIT_EOF_ON_MARKER`: waits for `crash_limit_now`, writes capacity-exhausted
///   stderr, and exits with EOF (only when `limit_marker` matches `--gemini-dir`)
/// - `LIMIT_PROMPT_HOLD`: returns JSON-RPC capacity error so driver enters hold;
///   a watcher thread exits the process once `exit_hold_now` appears
/// - `model == "broken-model"`: fails `session/set_config_option` with JSON-RPC error
/// - `model == "slow-model"`: applies `"slow-model"` internally and drops the RPC
///   reply so the driver hits `CONFIG_TIMEOUT`
/// - `model == "exit-after-config"`: closes stdin before replying and exits
/// - a `quota_out` file: the limited account's quota is spent, so every prompt
///   on it is answered the way agy 1.5 does, with its banner as the reply and
///   `end_turn` (after some text and a tool call with `quota_out_after_tool`;
///   after the model's own reply and a usage update with
///   `quota_out_after_reply`)
/// - `QUOTE_BANNER_LONG`, `QUOTE_BANNER_SHORT`, `BANNER_IN_TOOL`: answers that
///   only mention the banner; `BARE_BANNER`: the banner's sentence alone;
///   `BANNER_PASTED`: the banner whole after a tool call, as pasted from a log;
///   `BANNER_EXPLAINED`: the banner, then a line about it; `BANNER_SOON`: the
///   banner with its quota back in two hours
/// - `WAIT_COMMAND`: starts an `execute` call (`WaitMsBeforeAsync` 1500), and a
///   `read` call and an MCP tool call (as `execute`, with a shorter wait) it
///   never ends, says one character, then holds the turn on a
///   thread of its own: a `command_ends` file ends the command, `turn_ends`
///   answers `end_turn`, `turn_fails` answers an error, `agent_exits` exits,
///   and `session/cancel` answers `cancelled` unless an `ignore_cancel` file
///   is there
fn install_driver_fake_agy(bin_dir: &Path, log_file: &Path, limit_marker: Option<&str>) -> PathBuf {
    let log_json = serde_json::to_string(&log_file.display().to_string()).expect("log path json");
    let marker_py = match limit_marker {
        Some(m) => serde_json::to_string(m).expect("marker json"),
        None => "None".to_string(),
    };
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys, threading, time

LOG_FILE = {log_json}
LIMIT_MARKER = {marker_py}

def log(entry):
    with open(LOG_FILE, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry) + "\n")

args = sys.argv[1:]
if not args or args[0] != "acp":
    sys.exit(2)

gemini_dir = ""
if "--gemini-dir" in args:
    idx = args.index("--gemini-dir")
    if idx + 1 < len(args):
        gemini_dir = args[idx + 1]

def watch_exit_hold():
    marker = os.path.join(os.getcwd(), "exit_hold_now")
    while True:
        if os.path.exists(marker):
            os._exit(11)
        time.sleep(0.02)

threading.Thread(target=watch_exit_hold, daemon=True).start()

session_counter = 0
active_model = "synth-model-a"
out_lock = threading.Lock()
cancelled = threading.Event()

def wait_command(req_id, sid):
    """A turn that waits on a command it backgrounded, as agy 1.6 holds one."""
    def put(value):
        with out_lock:
            sys.stdout.write(json.dumps(value) + "\n")
            sys.stdout.flush()
    def update(body):
        put({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": sid, "update": body}}}})
    def marked(name):
        return os.path.exists(os.path.join(os.getcwd(), name))
    update({{"sessionUpdate": "tool_call", "toolCallId": "cmd-1", "title": "sleep 90", "kind": "execute",
            "rawInput": {{"CommandLine": "sleep 90", "WaitMsBeforeAsync": 1500, "toolSummary": "wait for the build"}}}})
    update({{"sessionUpdate": "tool_call", "toolCallId": "rd-1", "title": "Read notes.txt", "kind": "read",
            "rawInput": {{"WaitMsBeforeAsync": 500}}}})
    update({{"sessionUpdate": "tool_call", "toolCallId": "mcp-1", "title": "agents / send_message", "kind": "execute",
            "status": "in_progress",
            "rawInput": {{"ServerName": "agents", "ToolName": "send_message", "Arguments": "{{}}", "WaitMsBeforeAsync": 500}}}})
    update({{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "\u00b7"}}}})
    ended = False
    deadline = time.monotonic() + 15.0
    while time.monotonic() < deadline:
        if cancelled.is_set() and not marked("ignore_cancel"):
            put({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "cancelled"}}}})
            return
        if marked("command_ends") and not ended:
            update({{"sessionUpdate": "tool_call_update", "toolCallId": "cmd-1", "status": "completed",
                    "rawOutput": {{"output": "Command exited with code 0"}}}})
            ended = True
        if marked("turn_ends"):
            put({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
            return
        if marked("turn_fails"):
            put({{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32603, "message": "synthetic turn failure"}}}})
            return
        if marked("agent_exits"):
            os._exit(9)
        time.sleep(0.02)
    put({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
active_mode = "auto"

def build_config_options():
    opts = [
        {{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": active_model,
            "options": [
                {{"value": "synth-model-a", "name": "Synth Model A"}},
                {{"value": "broken-model", "name": "Broken Model"}},
                {{"value": "slow-model", "name": "Slow Model"}},
                {{"value": "exit-after-config", "name": "Exit After Config"}}
            ]
        }}
    ]
    if os.path.exists(os.path.join(os.getcwd(), "mode_as_option")):
        opts.append({{
            "id": "mode",
            "name": "Mode",
            "category": "mode",
            "type": "select",
            "currentValue": active_mode,
            "options": [
                {{"value": "auto", "name": "Auto"}},
                {{"value": "plan", "name": "Plan"}}
            ]
        }})
    return opts

def build_modes():
    return {{
        "currentModeId": active_mode,
        "availableModes": [
            {{"id": "auto", "name": "Auto"}},
            {{"id": "plan", "name": "Plan"}}
        ]
    }}

BANNER = "\n\u26a0 Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 115h46m36s.\n"

def say(sid, update):
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": sid, "update": update}}}}) + "\n")

def say_text(sid, text):
    say(sid, {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": text}}}})

def tool(sid, title, output):
    say(sid, {{"sessionUpdate": "tool_call", "toolCallId": "tc-banner", "title": title, "kind": "read"}})
    say(sid, {{"sessionUpdate": "tool_call_update", "toolCallId": "tc-banner", "status": "completed", "rawOutput": {{"output": output}}}})

def banner_reply(sid, prompt_text, is_limited):
    """Say the reply a banner switch picks; whether one did."""
    if is_limited and os.path.exists(os.path.join(os.getcwd(), "quota_out")):
        if os.path.exists(os.path.join(os.getcwd(), "quota_out_after_tool")):
            say_text(sid, "Let me read the file first.")
            tool(sid, "Read main.rs", "fn main() {{}}")
        if os.path.exists(os.path.join(os.getcwd(), "quota_out_after_reply")):
            say_text(sid, "The parser reads both forms now.\n")
            say(sid, {{"sessionUpdate": "usage_update", "used": 52000, "size": 1000000}})
        say_text(sid, BANNER)
    elif "QUOTE_BANNER_LONG" in prompt_text:
        say_text(sid, "The last session stopped because agy printed this:" + BANNER + "That is the account running out; the banner says when it comes back. " * 3)
    elif "QUOTE_BANNER_SHORT" in prompt_text:
        say_text(sid, "The CLI said:" + BANNER)
    elif "BANNER_IN_TOOL" in prompt_text:
        tool(sid, "Read agy.log", BANNER)
        say_text(sid, "Done: the log has one quota banner in it.")
    elif "BANNER_PASTED" in prompt_text:
        tool(sid, "Read agy.log", BANNER)
        say_text(sid, BANNER)
    elif "BANNER_SOON" in prompt_text:
        say_text(sid, "\n\u26a0 Individual quota reached. Resets in 1h59m.\n")
    elif "BANNER_EXPLAINED" in prompt_text:
        say_text(sid, BANNER.rstrip("\n") + "\nThat is the account's weekly quota running out.")
    elif "BARE_BANNER" in prompt_text:
        say_text(sid, "Individual quota reached.")
    else:
        return False
    return True

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1, "agentCapabilities": {{"loadSession": True}}}}}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "session/new":
        session_counter += 1
        sid = f"agy-drv-{{os.getpid()}}-{{session_counter}}"
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": sid,
                "configOptions": build_config_options(),
                "modes": build_modes()
            }}
        }}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "session/load":
        params = msg.get("params", {{}})
        sid = params.get("sessionId", "")
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "configOptions": build_config_options(),
                "modes": build_modes()
            }}
        }}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "session/set_mode":
        params = msg.get("params", {{}})
        mode_id = params.get("modeId", "")
        log({{"cmd": "set_mode", "mode": mode_id, "pid": os.getpid()}})
        timeout_marker = os.path.join(os.getcwd(), "timeout_next_mode")
        if os.path.exists(timeout_marker):
            try:
                os.remove(timeout_marker)
            except FileNotFoundError:
                pass
            active_mode = mode_id
            continue
        active_mode = mode_id
        sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}) + "\n")
        sys.stdout.flush()
    elif method == "session/set_config_option":
        params = msg.get("params", {{}})
        cfg_id = params.get("configId", "")
        value = params.get("value", "")
        log({{"cmd": "set_config_option", "configId": cfg_id, "value": value, "pid": os.getpid()}})
        if value == "broken-model":
            err = {{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32000, "message": "model switch rejected"}}}}
            sys.stdout.write(json.dumps(err) + "\n")
            sys.stdout.flush()
            continue
        if cfg_id == "mode":
            timeout_marker = os.path.join(os.getcwd(), "timeout_next_mode")
            if os.path.exists(timeout_marker):
                try:
                    os.remove(timeout_marker)
                except FileNotFoundError:
                    pass
                active_mode = value
                continue
            active_mode = value
            resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"configOptions": build_config_options()}}}}
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
            continue
        if value == "slow-model":
            once_marker = os.path.join(os.getcwd(), "timeout_slow_once")
            should_timeout = True
            if os.path.exists(once_marker):
                try:
                    os.remove(once_marker)
                except FileNotFoundError:
                    pass
                should_timeout = True
            elif os.path.exists(os.path.join(os.getcwd(), "allow_slow_model_after_once")):
                should_timeout = False
            if should_timeout:
                active_model = value
                if os.path.exists(os.path.join(os.getcwd(), "emit_update_before_timeout")):
                    notif = {{
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {{
                            "sessionId": params.get("sessionId", ""),
                            "update": {{
                                "sessionUpdate": "config_option_update",
                                "configOptions": build_config_options()
                            }}
                        }}
                    }}
                    sys.stdout.write(json.dumps(notif) + "\n")
                    sys.stdout.flush()
                continue
        active_model = value
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"configOptions": build_config_options()}}}}
        if value == "exit-after-config":
            # Close stdin before answering so the subsequent `session/prompt`
            # write deterministically hits EPIPE on the parent side.
            os.close(0)
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
            sys.stderr.write("agent died right after config\n")
            sys.stderr.flush()
            sys.exit(7)
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "session/prompt":
        params = msg.get("params", {{}})
        sid = params.get("sessionId", "")
        prompt_text = ""
        for block in params.get("prompt", []):
            if isinstance(block, dict) and block.get("type") == "text":
                prompt_text += block.get("text", "")
        log({{"cmd": "prompt", "sid": sid, "text": prompt_text, "model": active_model, "mode": active_mode, "turbo": ("--dangerously-skip-permissions" in args), "pid": os.getpid(), "gemini_dir": gemini_dir}})
        is_limited = LIMIT_MARKER is None or (LIMIT_MARKER in gemini_dir)
        if "LIMIT_EOF_NOW" in prompt_text and is_limited:
            sys.stderr.write("You have exhausted your capacity on this model. Your quota will reset after 2h 15m.\n")
            sys.stderr.flush()
            sys.exit(12)
        if "LIMIT_EOF_ON_MARKER" in prompt_text and is_limited:
            deadline = time.monotonic() + 15.0
            while time.monotonic() < deadline:
                if os.path.exists(os.path.join(os.getcwd(), "crash_limit_now")):
                    sys.stderr.write("You have exhausted your capacity on this model. Your quota will reset after 2h 15m.\n")
                    sys.stderr.flush()
                    sys.exit(12)
                time.sleep(0.02)
        if "LIMIT_PROMPT_HOLD" in prompt_text and is_limited:
            err = {{
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {{
                    "code": -32000,
                    "message": "You have exhausted your capacity on this model. Your quota will reset after 2h 15m."
                }}
            }}
            sys.stdout.write(json.dumps(err) + "\n")
            sys.stdout.flush()
            continue
        if "WAIT_COMMAND" in prompt_text:
            cancelled.clear()
            threading.Thread(target=wait_command, args=(req_id, sid), daemon=True).start()
            continue
        if "IGNORE_CANCEL" in prompt_text:
            # Stay busy and ignore any session/cancel until killed by interrupt_deadline.
            time.sleep(30.0)
            sys.exit(0)
        if "CRASH_ON_MARKER" in prompt_text:
            deadline = time.monotonic() + 15.0
            while time.monotonic() < deadline:
                if os.path.exists(os.path.join(os.getcwd(), "crash_now")):
                    sys.stderr.write("synthetic mid-turn crash\n")
                    sys.stderr.flush()
                    sys.exit(9)
                time.sleep(0.02)
        if "HOLD_TURN" in prompt_text:
            deadline = time.monotonic() + 15.0
            while time.monotonic() < deadline and not os.path.exists(os.path.join(os.getcwd(), "release_turn")):
                time.sleep(0.02)
        if "HOLD_B" in prompt_text:
            deadline = time.monotonic() + 15.0
            while time.monotonic() < deadline and not os.path.exists(os.path.join(os.getcwd(), "release_b")):
                time.sleep(0.02)
        if banner_reply(sid, prompt_text, is_limited):
            sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}}) + "\n")
            sys.stdout.flush()
            continue
        notif = {{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": "synthetic reply"}}
                }}
            }}
        }}
        sys.stdout.write(json.dumps(notif) + "\n")
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "session/cancel":
        log({{"cmd": "cancel"}})
        cancelled.set()
    elif method == "session/close":
        if req_id is not None:
            sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}) + "\n")
            sys.stdout.flush()
sys.exit(0)
"#,
    );
    let agy_bin = bin_dir.join("agy");
    std::fs::write(&agy_bin, script).expect("write fake agy");
    std::fs::set_permissions(&agy_bin, std::fs::Permissions::from_mode(0o755)).expect("chmod agy");
    agy_bin
}

fn setup_providers(home: &Path, interrupt_step: Duration) -> (Arc<Paths>, Arc<AccountsStore>, Arc<ProviderRegistry>, Arc<TurnAlerts>) {
    let paths = Arc::new(Paths::new(home.to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), "agy-drv-test").expect("valid instance");
    dirs.create().expect("dirs");
    let logins = Logins {
        agy: Arc::new(AgyLogin),
        ..Logins::stand_ins()
    };
    let accounts = Arc::new(AccountsStore::new(paths.clone(), logins.clone()));
    let quota = Arc::new(QuotaCache::new(paths.clone(), logins));
    let host = droppen_provider::testing::host(
        paths.clone(),
        &dirs,
        accounts.clone(),
        quota,
        Duration::from_secs(60),
        interrupt_step,
        Duration::from_secs(60),
    );
    let alerts = Arc::new(TurnAlerts::default());
    let _ = host.alerts.set(alerts.clone());
    let injections = droppen_provider::testing::injection_registry_on(host, dirs, droppen_provider::testing::no_decoration());
    let providers = ProviderRegistry::new(injections, |reg, inj| {
        reg.register(Arc::new(Agy::new(inj.clone())));
    });
    (paths, accounts, providers, alerts)
}

fn claim_receipt(providers: &ProviderRegistry, client_id: &str, session_id: Option<&str>) -> String {
    let receipts = providers.injections().host.receipts().clone();
    let Claim::Owned { qid } = receipts
        .claim(client_id, Kind::Message, Source::Agy, session_id, now_ms())
        .expect("claim receipt")
    else {
        panic!("expected new claim for {client_id}");
    };
    receipts.complete(client_id, "{}", session_id, now_ms());
    qid
}

fn receipt_status(providers: &ProviderRegistry, session_id: &str, client_id: &str) -> Option<ReceiptStatus> {
    providers
        .injections()
        .host
        .receipts()
        .for_session(Source::Agy, session_id, now_ms())
        .into_iter()
        .find(|r| r.client_message_id == client_id)
        .map(|r| r.status)
}

async fn wait_for<F: Fn() -> bool>(label: &str, cond: F) {
    for _ in 0..600 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {label}");
}

/// Every prompt the fake agy was given, in order, with the account directory it ran under.
fn prompts(log: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry["cmd"] == "prompt")
        .map(|entry| {
            (
                entry["gemini_dir"].as_str().unwrap_or_default().to_string(),
                entry["text"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn prompts_on(log: &Path, account_id: &str) -> Vec<String> {
    prompts(log)
        .into_iter()
        .filter(|(dir, _)| dir.contains(account_id))
        .map(|(_, text)| text)
        .collect()
}

#[test]
fn queued_preview_truncates_without_ellipsis_and_excludes_continuations() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = State::default();
    let long_unicode = "🚀".repeat(215);
    state.queue.push_back(Message {
        id: "q-long".into(),
        text: long_unicode,
        images: Vec::new(),
        files: Vec::new(),
        model: None,
        effort: None,
        permission: None,
        explicit_permission: false,
        account: None,
        pinned_account: false,
        switches: 0,
        is_continuation: false,
    });
    state.queue.push_back(Message {
        id: "q-cont".into(),
        text: "internal continuation".into(),
        images: Vec::new(),
        files: Vec::new(),
        model: None,
        effort: None,
        permission: None,
        explicit_permission: false,
        account: None,
        pinned_account: false,
        switches: 1,
        is_continuation: true,
    });
    state.queue.push_back(Message {
        id: "q-short".into(),
        text: "follow up".into(),
        images: Vec::new(),
        files: Vec::new(),
        model: None,
        effort: None,
        permission: None,
        explicit_permission: false,
        account: None,
        pinned_account: false,
        switches: 0,
        is_continuation: false,
    });

    let handle = Handle::new(tx, Arc::new(Mutex::new(state)));
    let snap = handle.state();
    assert_eq!(snap.queued, 2, "queued must match visible queued_messages.len() without continuations");
    assert_eq!(snap.queued_messages.len(), 2);
    assert_eq!(snap.queued_messages[0].id, "q-long");
    assert_eq!(snap.queued_messages[0].text.chars().count(), 200);
    assert_eq!(snap.queued_messages[0].text, "🚀".repeat(200));
    assert!(!snap.queued_messages[0].text.ends_with('…'), "preview must not embed ellipsis");
    assert_eq!(snap.queued_messages[1].id, "q-short");
    assert_eq!(snap.queued_messages[1].text, "follow up");
    assert!(!handle.interrupt(), "interrupt on idle driver must return false");
}

#[tokio::test]
async fn receipts_sent_drop_failed_steer_refused_and_turn_started_at_cleared() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = install_driver_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let (_paths, _accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "HOLD_TURN initial prompt",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");

    wait_for("initial turn working", || {
        agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;
    assert!(
        agy.run().resident(&session_id).and_then(|s| s.turn_started_at).is_some(),
        "turn_started_at must be set while working"
    );

    // Queue two named messages behind the active turn: one to drop, one >200 chars to run.
    let qid_drop = claim_receipt(&providers, "client-drop", Some(&session_id));
    let qid_long = claim_receipt(&providers, "client-long", Some(&session_id));
    let long_prompt = format!("synthetic-long-{}", "a".repeat(220));

    let s1 = agy
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "message to withdraw",
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_drop.clone()),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue drop");
    let s2 = agy
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: &long_prompt,
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_long.clone()),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue long");
    assert!(s1.queued && s2.queued);

    // Verify resident preview contract on live queued messages.
    let snap = agy.run().resident(&session_id).expect("resident");
    assert_eq!(snap.queued, 2);
    assert_eq!(snap.queued_messages.len(), 2);
    assert_eq!(snap.queued_messages[1].text.chars().count(), 200);
    assert!(!snap.queued_messages[1].text.ends_with('…'));

    // SteerQueued refuses existing entries without cancelling, and returns Unknown for missing ids.
    let refused = agy.run().steer_queued(&session_id, &qid_long).await;
    assert!(matches!(refused, QueueOutcome::Refused { .. }), "expected Refused, got {refused:?}");
    let unknown = agy.run().steer_queued(&session_id, "does-not-exist").await;
    assert_eq!(unknown, QueueOutcome::Unknown);

    // DropQueued removes the queued message and marks its receipt Failed.
    let dropped = agy.run().drop_queued(&session_id, &qid_drop).await;
    assert_eq!(dropped, QueueOutcome::Done);
    assert_eq!(receipt_status(&providers, &session_id, "client-drop"), Some(ReceiptStatus::Failed));
    assert_eq!(agy.run().resident(&session_id).expect("resident").queued, 1);

    // Release turn 1 so `client-long` pumps and runs to completion; only after
    // the fake process has drained stdin up through turn 2 do we assert no
    // `session/cancel` was ever sent.
    std::fs::write(work.join("release_turn"), "1").expect("release");
    wait_for("long queued prompt delivered and settled", || {
        receipt_status(&providers, &session_id, "client-long") == Some(ReceiptStatus::Sent)
            && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;

    let log_after_second = std::fs::read_to_string(&log).expect("log");
    assert!(log_after_second.contains("synthetic-long-"), "second turn reached fake agent");
    assert!(
        !log_after_second.contains("\"cmd\": \"cancel\""),
        "refused steer must never send session/cancel: {log_after_second}"
    );

    let idle_snap = agy.run().resident(&session_id).expect("idle resident");
    assert_eq!(idle_snap.queued, 0);
    assert_eq!(idle_snap.turn_started_at, None, "turn_started_at must clear on turn end");
    assert!(!agy.run().interrupt(&session_id), "interrupt while idle returns false");

    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
}

#[tokio::test]
async fn stale_double_stop_from_previous_turn_does_not_cancel_next_turn_or_drop_queue() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = install_driver_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let (_paths, _accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_millis(250));
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    // Start turn 1 (A), wait until working, then queue turn 2 (B) and turn 3 (C).
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "HOLD_TURN turn A",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");
    wait_for("turn A working", || {
        agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;

    let qid_b = claim_receipt(&providers, "client-b", Some(&session_id));
    let qid_c = claim_receipt(&providers, "client-c", Some(&session_id));
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "HOLD_B turn B",
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_b),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue B");
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "turn C follow-up",
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_c),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue C");

    // Release turn A so the driver finishes A and starts B (turn 2).
    std::fs::write(work.join("release_turn"), "1").expect("release A");
    wait_for("turn B running", || {
        std::fs::read_to_string(&log).unwrap_or_default().contains("HOLD_B turn B")
            && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;

    // Deliver two stale interrupts targeting turn 1 (A) after B (turn 2) is already in flight.
    let handle = agy.agy_runs().handle_for_test(&session_id).expect("handle");
    handle.tx.send(Cmd::Interrupt(1)).expect("stale stop 1");
    handle.tx.send(Cmd::Interrupt(1)).expect("stale stop 2");

    // Give the driver loop plenty of time to consume both stale stops and exceed interrupt_step.
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        agy.run()
            .resident(&session_id)
            .is_some_and(|s| s.phase == Phase::Working && s.queued == 1),
        "stale stops for turn 1 must neither cancel turn 2 nor drop turn 3"
    );

    // Release turn B and verify both B and C complete cleanly with zero cancels sent.
    std::fs::write(work.join("release_b"), "1").expect("release B");
    wait_for("turns B and C settled", || {
        receipt_status(&providers, &session_id, "client-b") == Some(ReceiptStatus::Sent)
            && receipt_status(&providers, &session_id, "client-c") == Some(ReceiptStatus::Sent)
            && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;

    let log_raw = std::fs::read_to_string(&log).expect("log");
    assert!(log_raw.contains("turn C follow-up"));
    assert!(
        !log_raw.contains("\"cmd\": \"cancel\""),
        "turn B must never have received session/cancel: {log_raw}"
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn closed_event_and_prompt_failure_fail_remaining_queue_and_exit_cleanly() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = install_driver_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let (_paths, _accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    // Case 1: agent crashes mid-turn while another message is queued behind it.
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "CRASH_ON_MARKER turn",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");
    wait_for("crash turn working", || {
        agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;

    let qid_stranded = claim_receipt(&providers, "client-stranded", Some(&session_id));
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "queued when agent exits",
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_stranded),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue stranded");

    std::fs::write(work.join("crash_now"), "1").expect("crash marker");

    wait_for("driver exits after Event::Closed", || agy.run().resident(&session_id).is_none()).await;
    assert_eq!(
        receipt_status(&providers, &session_id, "client-stranded"),
        Some(ReceiptStatus::Failed),
        "remaining queued message must be marked Failed on Event::Closed"
    );

    // Case 2: agent exits right after `session/set_config_option` so `conn.prompt()` fails.
    let _ = std::fs::remove_file(work.join("crash_now"));
    let session_id_2 = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "warm up session",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start 2");
    wait_for("session 2 idle", || {
        agy.run().resident(&session_id_2).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;

    let qid_prompt_fail = claim_receipt(&providers, "client-prompt-fail", Some(&session_id_2));
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id_2,
                text: "prompt into exiting process",
                cwd: None,
                options: &SendOptions {
                    model: Some("exit-after-config".into()),
                    message_id: Some(qid_prompt_fail),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("send prompt fail");

    wait_for("prompt-fail driver exits and marks Failed", || {
        agy.run().resident(&session_id_2).is_none() && receipt_status(&providers, &session_id_2, "client-prompt-fail") == Some(ReceiptStatus::Failed)
    })
    .await;
}

#[tokio::test]
async fn closed_rate_limit_without_candidate_records_final_failure_with_and_without_queue() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");

    let (paths, accounts, providers, alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let acct_a = accounts
        .create("Solo AGY", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create solo account");
    let agy_bin = install_driver_fake_agy(&bin, &log, Some(&acct_a.id));
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();
    let acct_opts = |message_id: Option<String>| SendOptions {
        account: AccountChoice::Account(acct_a.id.clone()),
        message_id,
        ..SendOptions::default()
    };

    // Subcase 1: EOF with capacity-exhausted stderr and NO queued messages.
    let sid_empty = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "LIMIT_EOF_NOW solo no queue",
                options: &acct_opts(None),
            },
        )
        .await
        .expect("start solo");
    wait_for("solo driver exits on rate-limit EOF", || agy.run().resident(&sid_empty).is_none()).await;

    let raw_empty = std::fs::read_to_string(agy_store(&paths).locate_flat(&sid_empty).await.expect("transcript")).expect("read");
    assert!(
        raw_empty.contains("exhausted your capacity"),
        "transcript must record turn error: {raw_empty}"
    );
    let ends_after_1 = alerts.ends();
    assert_eq!(
        ends_after_1.len(),
        1,
        "notify_turn must fire on rate-limit EOF without candidate: {ends_after_1:?}"
    );
    assert_eq!(ends_after_1[0].0, InjectionRunState::Failed);

    // Subcase 2: EOF with capacity-exhausted stderr WITH a queued message behind it.
    let sid_queued = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "warm up for queued limit EOF",
                options: &acct_opts(None),
            },
        )
        .await
        .expect("start warm");
    // Reset limit rests by testing on a fresh account so start succeeds cleanly.
    wait_for("warm idle", || agy.run().resident(&sid_queued).is_some_and(|s| s.phase == Phase::Idle)).await;
    let qid_in_flight = claim_receipt(&providers, "client-eof-in-flight", Some(&sid_queued));
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &sid_queued,
                text: "LIMIT_EOF_ON_MARKER turn",
                cwd: None,
                options: &acct_opts(Some(qid_in_flight)),
            },
        )
        .await
        .expect("send in-flight");
    wait_for("in-flight sent", || {
        receipt_status(&providers, &sid_queued, "client-eof-in-flight") == Some(ReceiptStatus::Sent)
    })
    .await;

    let qid_waiting = claim_receipt(&providers, "client-eof-queued", Some(&sid_queued));
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &sid_queued,
                text: "queued behind limit EOF",
                cwd: None,
                options: &acct_opts(Some(qid_waiting)),
            },
        )
        .await
        .expect("queue behind");

    let seen_before = alerts.seen().len();
    std::fs::write(work.join("crash_limit_now"), "1").expect("trigger limit EOF");
    wait_for("queued driver exits on rate-limit EOF", || agy.run().resident(&sid_queued).is_none()).await;

    // In-flight receipt stays Sent; queued receipt becomes Failed; notify_turn saw queued == 0.
    assert_eq!(receipt_status(&providers, &sid_queued, "client-eof-in-flight"), Some(ReceiptStatus::Sent));
    assert_eq!(receipt_status(&providers, &sid_queued, "client-eof-queued"), Some(ReceiptStatus::Failed));
    let new_seen = &alerts.seen()[seen_before..];
    assert_eq!(new_seen.len(), 1, "exactly one failure alert emitted: {new_seen:?}");
    assert_eq!(new_seen[0].2.as_ref().map(|r| r.queued), Some(0), "notify_turn must see queued == 0");

    // Subcase 3: already paused in hold via Prompted, then child exits (EOF) with empty queue.
    let _ = std::fs::remove_file(work.join("crash_limit_now"));
    let sid_hold = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "LIMIT_PROMPT_HOLD turn",
                options: &acct_opts(None),
            },
        )
        .await
        .expect("start hold");
    wait_for("driver entered hold", || {
        agy.run().resident(&sid_hold).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;
    let hold_handle = agy.agy_runs().handle_for_test(&sid_hold).expect("hold handle");
    let original_started_at = hold_handle.injection().expect("running injection while holding").started_at;
    tokio::time::sleep(Duration::from_millis(40)).await;
    let ends_before_hold_eof = alerts.ends().len();
    std::fs::write(work.join("exit_hold_now"), "1").expect("trigger hold EOF");
    wait_for("held driver exits cleanly on EOF", || agy.run().resident(&sid_hold).is_none()).await;
    let ends_after_hold_eof = alerts.ends();
    assert_eq!(
        ends_after_hold_eof.len(),
        ends_before_hold_eof + 1,
        "EOF while holding must emit final Failed turn notification"
    );
    assert_eq!(ends_after_hold_eof.last().unwrap().0, InjectionRunState::Failed);
    let final_inj = hold_handle.injection().expect("final injection after hold-EOF");
    assert_eq!(final_inj.state, InjectionRunState::Failed);
    assert_eq!(
        final_inj.started_at, original_started_at,
        "hold-EOF must preserve original started_at rather than overwriting with finished_at"
    );
    assert!(final_inj.finished_at.0.is_some(), "finished_at must be populated on hold-EOF");
    assert_ne!(
        final_inj.finished_at.0.as_deref(),
        Some(original_started_at.as_str()),
        "finished_at must record exit time after original started_at"
    );
    let raw_hold = std::fs::read_to_string(agy_store(&paths).locate_flat(&sid_hold).await.expect("transcript")).expect("read");
    assert!(
        raw_hold.contains("paused on rate limit"),
        "transcript must record hold-EOF error: {raw_hold}"
    );
}

#[tokio::test]
async fn closed_rate_limit_with_candidate_switches_and_runs_queued_messages() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");

    let (_paths, accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let acct_a = accounts
        .create("Pool A", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create A");
    let acct_b = accounts
        .create("Pool B", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create B");
    let agy_bin = install_driver_fake_agy(&bin, &log, Some(&acct_a.id));
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();
    let opts_a = SendOptions {
        account: AccountChoice::Account(acct_a.id.clone()),
        ..SendOptions::default()
    };

    // Subcase 1: rate-limit EOF on A with NO queued messages switches to B and completes cleanly.
    let sid_solo_switch = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "LIMIT_EOF_NOW switch without queue",
                options: &opts_a,
            },
        )
        .await
        .expect("start solo switch on A");
    wait_for("solo switch rotated to B and settled", || {
        prompts_on(&log, &acct_b.id)
            .iter()
            .any(|text| text.contains("LIMIT_EOF_NOW switch without queue"))
            && agy.run().resident(&sid_solo_switch).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;
    assert_eq!(
        accounts.session_account_id_for(&sid_solo_switch, AccountProvider::Agy).await.as_deref(),
        Some(acct_b.id.as_str()),
        "no-queue rate-limit EOF rotated session to Pool B"
    );
    agy.agy_runs().handle_for_test(&sid_solo_switch).expect("handle").shutdown().await;

    // Subcase 2: rate-limit EOF on A WITH a queued follow-up switches to B and runs both.
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "LIMIT_EOF_ON_MARKER switch test",
                options: &opts_a,
            },
        )
        .await
        .expect("start on A");
    wait_for("turn on A working", || {
        agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;

    let qid_after = claim_receipt(&providers, "client-after-switch", Some(&session_id));
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "queued follow-up runs on B",
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_after),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue follow-up");

    std::fs::write(work.join("crash_limit_now"), "1").expect("trigger limit EOF on A");

    // Driver must stay alive, rotate to B, run continuation, AND run the queued follow-up on B.
    wait_for("rotated to B and drained follow-up", || {
        receipt_status(&providers, &session_id, "client-after-switch") == Some(ReceiptStatus::Sent)
            && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;

    assert_eq!(
        accounts.session_account_id_for(&session_id, AccountProvider::Agy).await.as_deref(),
        Some(acct_b.id.as_str()),
        "session rebound to Pool B"
    );

    // Parse fake agent JSONL log by `gemini_dir` and verify exact prompt count
    // and continuation ordering on Pool B across both subcases.
    let entries: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .expect("log")
        .lines()
        .map(|l| serde_json::from_str(l).expect("json"))
        .collect();
    let pool_b_prompts: Vec<&str> = entries
        .iter()
        .filter(|e| e["cmd"] == "prompt" && e["gemini_dir"].as_str().unwrap_or("").contains(&acct_b.id))
        .filter_map(|e| e["text"].as_str())
        .collect();
    assert_eq!(
        pool_b_prompts.len(),
        3,
        "Pool B must receive 1 continuation for subcase 1 + 1 continuation then 1 queued follow-up for subcase 2: {pool_b_prompts:#?}"
    );
    assert!(
        pool_b_prompts[0].contains("LIMIT_EOF_NOW switch without queue"),
        "first Pool B prompt is subcase 1 continuation: {}",
        pool_b_prompts[0]
    );
    assert!(
        pool_b_prompts[1].contains("LIMIT_EOF_ON_MARKER switch test"),
        "second Pool B prompt is subcase 2 continuation before queued follow-up: {}",
        pool_b_prompts[1]
    );
    assert_eq!(
        pool_b_prompts[2], "queued follow-up runs on B",
        "third Pool B prompt is the queued follow-up in order"
    );

    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
}

#[tokio::test]
async fn interrupt_deadline_terminates_unresponsive_agent_and_notifies_with_empty_queue() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = install_driver_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    // Short interrupt escalation step so the test finishes quickly.
    let (paths, _accounts, providers, alerts) = setup_providers(home.path(), Duration::from_millis(250));
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "IGNORE_CANCEL long turn",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");
    wait_for("unresponsive turn working", || {
        agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;

    let qid_waiting = claim_receipt(&providers, "client-behind-stuck", Some(&session_id));
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "waiting behind stuck turn",
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_waiting),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue behind stuck turn");

    // Request interrupt; fake agent ignores `session/cancel` so `interrupt_deadline` must escalate.
    assert!(agy.run().interrupt(&session_id));

    wait_for("interrupt_deadline kills unresponsive agent", || {
        agy.run().resident(&session_id).is_none()
    })
    .await;
    assert_eq!(
        receipt_status(&providers, &session_id, "client-behind-stuck"),
        Some(ReceiptStatus::Failed)
    );

    // MEDIUM 4: when `notify_turn` fired inside `died()`, the queue must already have been drained (`queued == 0`).
    let seen = alerts.seen();
    let ends = alerts.ends();
    assert_eq!(seen.len(), 1, "expected one turn alert from died(): {seen:?}");
    assert_eq!(
        seen[0].2.as_ref().map(|r| r.queued),
        Some(0),
        "notify_turn inside died() must observe queued == 0"
    );
    assert_eq!(ends[0].0, InjectionRunState::Failed);
    assert!(ends[0].2, "interrupted flag preserved on escalated cancel");

    let transcript_path = agy_store(&paths).locate_flat(&session_id).await.expect("transcript");
    let raw = std::fs::read_to_string(&transcript_path).expect("read transcript");
    assert!(
        raw.contains("did not stop after cancel; terminated"),
        "transcript should record interrupt timeout escalation: {raw}"
    );
}

/// The permission mode the row reports.
mod permission_mode;
/// A spent quota reported as a turn's answer.
mod soft_refusal;
/// Messages sent into the turn in flight.
mod steer;
