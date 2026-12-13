#!/usr/bin/env python3
"""A bounded, local App Server fixture; never talks to a real model.

With `codex-rollout.txt` in its working directory it writes the thread's
rollout under the test home's `.codex/sessions`, as Codex does: its
`session_meta`, then a `turn_context` as each turn starts, naming the model
and effort the turn runs on — the turn's own, else the thread's — and, where
the test home has Codex's state database, the thread's row in it.
"""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import threading
import time

cwd = Path.cwd()
if (cwd / "ignore-sigterm").exists():
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
# The process that started this one, its session shim: a wait below ends the
# moment it is gone, which took this process's stdin with it.
parent = os.getppid()
test_root = next((p for p in [cwd, *cwd.parents] if (p / ".rh-test-root").exists()), None)
if test_root is None:
    sys.exit(97)
(cwd / "codex-argv.bin").write_bytes(b"\0".join(a.encode() for a in sys.argv[1:]) + b"\0")
(cwd / "codex-env.txt").write_text("\n".join(f"{k}={v}" for k, v in os.environ.items()))
with (cwd / "codex-calls.txt").open("a") as calls:
    calls.write("spawn\n")
def archive_thread(thread_id):
    destination = test_root / ".codex/archived_sessions"
    destination.mkdir(parents=True, exist_ok=True)
    for path in (test_root / ".codex/sessions").rglob(f"*-{thread_id}.jsonl"):
        path.rename(destination / path.name)


if len(sys.argv) == 3 and sys.argv[1] == "archive":
    archive_thread(sys.argv[2])
    sys.exit(0)
# `codex delete --force <id>`: record it and remove its archived rollout, as
# the CLI does with the row and the file.
if len(sys.argv) == 4 and sys.argv[1:3] == ["delete", "--force"]:
    if (cwd / "codex-delete-exit.txt").exists():
        flag = (cwd / "codex-delete-exit.txt").read_text().strip()
        if flag == "after":
            # Another server deleted the first row first: that call fails with
            # the row gone; the next one fails with it still there.
            import sqlite3
            marker = cwd / "codex-delete-after-once.txt"
            if not marker.exists():
                marker.write_text("done")
                db = test_root / ".codex/state_5.sqlite"
                with sqlite3.connect(db) as conn:
                    conn.execute("DELETE FROM threads WHERE id = ?", (sys.argv[3],))
            sys.exit(1)
        sys.exit(int(flag))
    deleted = sys.argv[3]
    with (test_root / "codex-deleted.txt").open("a") as log:
        log.write(deleted + "\n")
    for path in (test_root / ".codex/archived_sessions").glob(f"*{deleted}.jsonl"):
        path.unlink(missing_ok=True)
    sys.exit(0)
# An account's model provider follows the subcommand as `-c` overrides.
if sys.argv[1:2] != ["app-server"]:
    sys.exit(0)
if (cwd / "codex-exit.txt").exists():
    sys.exit(int((cwd / "codex-exit.txt").read_text()))

thread = "0199c1a1-2b3c-4d5e-8f60-112233445566"
plan = cwd / "codex-stdout.txt"
if plan.exists():
    for line in plan.read_text().splitlines():
        event = json.loads(line)
        thread = event.get("thread_id", thread)
active = None
sequence = 0
timer = None
lock = threading.RLock()
# The thread's own model and effort, as `thread/start` answered them.
settings = {}


def record_turn(params):
    if not (cwd / "codex-rollout.txt").exists():
        return
    rollout = test_root / ".codex/sessions/2026/01/01" / f"rollout-2026-01-01T00-00-00-{thread}.jsonl"
    rollout.parent.mkdir(parents=True, exist_ok=True)
    lines = []
    if not rollout.exists():
        lines.append({"type": "session_meta", "timestamp": "2026-01-01T00:00:00.000Z",
                      "payload": {"id": thread, "cwd": str(cwd)}})
    lines.append({"type": "turn_context", "timestamp": "2026-01-01T00:00:01.000Z", "payload": {
        "model": params.get("model") or settings.get("model"),
        "effort": params.get("effort") or settings.get("reasoningEffort"),
        "approval_policy": "never", "sandbox_policy": {"type": "workspace-write"}}})
    with rollout.open("a") as out:
        for line in lines:
            out.write(json.dumps(line) + "\n")
    db = test_root / ".codex/state_5.sqlite"
    if db.exists():
        import sqlite3
        now = int(time.time())
        with sqlite3.connect(db) as conn:
            conn.execute(
                "INSERT OR REPLACE INTO threads (id, title, first_user_message, cwd, git_branch, updated_at,"
                " updated_at_ms, rollout_path, archived, source, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, 'cli', ?)",
                (thread, "", "", str(cwd), None, now, now * 1000, str(rollout), now))


def emit(value):
    print(json.dumps(value), flush=True)


def complete(turn, status="completed"):
    global active
    with lock:
        if active != turn:
            return
        active = None
        emit({"method": "turn/completed", "params": {
            "threadId": thread, "turn": {"id": turn, "status": status}}})


try:
    for raw in sys.stdin:
        request = json.loads(raw)
        with lock:
            with (cwd / "codex-stdin.jsonl").open("a") as log:
                log.write(raw)
            method = request.get("method")
            params = request.get("params", {})
            if "id" not in request:
                continue
            result = {}
            # A start held at its first answer for as long as `init-hold` is
            # there: what a slow app server looks like to the server.
            if method == "initialize":
                while (cwd / "init-hold").exists():
                    if os.getppid() != parent:
                        sys.exit(97)
                    time.sleep(0.01)
                if (cwd / "init-reject-capabilities.txt").exists() and params.get("capabilities"):
                    emit({"id": request["id"], "error": {
                        "code": -32602,
                        "message": "unknown field `capabilities`",
                    }})
                    continue
            if method in ("thread/start", "thread/resume"):
                if (cwd / "reject-granular.txt").exists() and isinstance(params.get("approvalPolicy"), dict):
                    emit({"id": request["id"], "error": {
                        "code": -32600,
                        "message": "askForApproval.granular requires experimentalApi capability",
                    }})
                    continue
                if method == "thread/resume":
                    reject_path = cwd / "resume-reject-exclude-turns.txt"
                    if reject_path.exists():
                        mode = reject_path.read_text().strip()
                        if mode == "always-experimental":
                            emit({"id": request["id"], "error": {
                                "code": -32600,
                                "message": "thread/resume.excludeTurns requires experimentalApi capability",
                            }})
                            continue
                        if mode == "unrelated":
                            emit({"id": request["id"], "error": {
                                "code": -32600,
                                "message": "thread not found",
                            }})
                            continue
                        if mode == "unrelated-experimental":
                            emit({"id": request["id"], "error": {
                                "code": -32600,
                                "message": "thread/resume.initialTurnsPage requires experimentalApi capability",
                            }})
                            continue
                        if params.get("excludeTurns"):
                            emit({"id": request["id"], "error": {
                                "code": -32600,
                                "message": "thread/resume.excludeTurns requires experimentalApi capability",
                            }})
                            continue
                thread = params.get("threadId", thread)
                if method == "thread/resume" and (cwd / "resume-thread.txt").exists():
                    thread = (cwd / "resume-thread.txt").read_text().strip()
                turns = []
                if method == "thread/resume":
                    always_oversized = cwd / "resume-always-oversized-bytes.txt"
                    oversized = cwd / "resume-oversized-bytes.txt"
                    if always_oversized.exists():
                        size = int(always_oversized.read_text().strip())
                        turns = [{"id": "turn-0", "status": "completed", "items": [{"type": "text", "text": "x" * size}]}]
                    elif oversized.exists() and not params.get("excludeTurns"):
                        size = int(oversized.read_text().strip())
                        turns = [{"id": "turn-0", "status": "completed", "items": [{"type": "text", "text": "x" * size}]}]
                result = {"thread": {"id": thread, "turns": turns}, "model": "test-model",
                          "reasoningEffort": "low", "sandbox": {"type": "readOnly"}}
                # A planned answer replaces the settings: a key it leaves out is absent.
                if (cwd / "thread-settings.json").exists():
                    result = {"thread": result["thread"], **json.loads((cwd / "thread-settings.json").read_text())}
                settings = result
            elif method == "turn/start":
                if (cwd / "reject-granular.txt").exists() and isinstance(params.get("approvalPolicy"), dict):
                    emit({"id": request["id"], "error": {
                        "code": -32600,
                        "message": "askForApproval.granular requires experimentalApi capability",
                    }})
                    continue
                sequence += 1
                active = f"turn-{sequence}"
                turn = active
                record_turn(params)
                if (cwd / "spawn-child").exists():
                    child = subprocess.Popen(["sleep", "60"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                    tmp = cwd / "child-pid.tmp"
                    tmp.write_text(str(child.pid))
                    os.replace(tmp, cwd / "child-pid.txt")
                    (cwd / "spawn-child").unlink(missing_ok=True)
                emit({"method": "turn/started", "params": {
                    "threadId": thread, "turn": {"id": turn, "status": "inProgress"}}})
                result = {"turn": {"id": turn, "status": "inProgress"}}
                oversized_resp = cwd / "turn-oversized-response-bytes.txt"
                if oversized_resp.exists():
                    size = int(oversized_resp.read_text().strip())
                    result["payload"] = "x" * size
                oversized_notif = cwd / "turn-oversized-notification-bytes.txt"
                if oversized_notif.exists():
                    size = int(oversized_notif.read_text().strip())
                    emit({"id": request["id"], "result": result})
                    emit({"method": "item/completed", "params": {
                        "threadId": thread,
                        "turnId": turn,
                        "item": {"id": "item-big-1", "type": "agentMessage", "text": "x" * size},
                    }})
                    complete(turn)
                    continue
                delay = float((cwd / "sleep.txt").read_text()) if (cwd / "sleep.txt").exists() else 0.01
                timer = threading.Timer(delay, complete, [turn])
                timer.daemon = True
                timer.start()
            elif method == "turn/steer":
                if active != params.get("expectedTurnId") or active is None:
                    emit({"id": request["id"], "error": {"code": -32600, "message": "turn mismatch"}})
                    continue
                result = {"turnId": active}
            elif method == "turn/interrupt":
                if timer:
                    timer.cancel()
                complete(params["turnId"], "interrupted")
            elif method == "thread/archive":
                if (cwd / "archive-error.txt").exists():
                    emit({"id": request["id"], "error": {"code": -32600, "message": "archive fixture refused"}})
                    continue
                archive_thread(params["threadId"])
                emit({"method": "thread/archived", "params": {"threadId": thread}})
            emit({"id": request["id"], "result": result})
finally:
    if timer:
        timer.cancel()
    # Optional deterministic hold after stdin EOF for testing exit-window concurrency
    # (M1) or ignored-SIGTERM retirement timeouts (L10).
    if (cwd / "exit-hold").exists():
        (cwd / "exit-holding").write_text(str(os.getpid()))
        deadline = time.time() + 15.0
        while (cwd / "exit-hold").exists() and time.time() < deadline:
            time.sleep(0.02)
    if (cwd / "ignore-sigterm").exists():
        tmp = cwd / "wedged-pid.tmp"
        tmp.write_text(str(os.getpid()))
        os.replace(tmp, cwd / "wedged-pid.txt")
        spawned_child = False
        deadline = time.time() + 15.0
        while (cwd / "ignore-sigterm").exists() and time.time() < deadline:
            if not spawned_child and (cwd / "spawn-wedged-child").exists():
                spawned_child = True
                child_code = (
                    "import os, pathlib, signal, sys, time\n"
                    "cwd = pathlib.Path(sys.argv[1])\n"
                    "def on_term(_sig, _frame):\n"
                    "    (cwd / 'wedged-child-got-sigterm').write_text(str(os.getpid()))\n"
                    "    sys.exit(0)\n"
                    "signal.signal(signal.SIGTERM, on_term)\n"
                    "tmp = cwd / 'wedged-child-pid.tmp'\n"
                    "tmp.write_text(str(os.getpid()))\n"
                    "os.replace(tmp, cwd / 'wedged-child-pid.txt')\n"
                    "time.sleep(20)\n"
                )
                subprocess.Popen(
                    [sys.executable, "-c", child_code, str(cwd)],
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
            time.sleep(0.05)
