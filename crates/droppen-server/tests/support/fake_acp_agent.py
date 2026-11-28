#!/usr/bin/env python3
"""A bounded, local stand-in for an ACP agent; never talks to a real model.

Speaks the part of ACP Droppen uses: initialize, session/new, session/load,
session/set_config_option, session/close, session/prompt and session/cancel.
Its sessions offer a model and a reasoning effort as configuration options,
as real agents' do. Everything it is asked is appended to `agent-calls.jsonl` in its
working directory — or to `$FAKE_AGENT_LOG`, which a probe's scratch directory
needs — so a test can read what it was sent; the arguments and environment it was
started with go to `agent-spawn.json` in its working directory, and every line it
reads, answers included, goes as it came to `agent-stdin.jsonl` beside the call
log. A prompt containing "ask the client" makes it ask the client for a
permission, a file, a terminal and a method nobody offers, waiting for each
answer, and then write one file under each form a request id may take, and some
it may not. A prompt containing "ask permission" announces a file write and
asks the client's permission for it, offering allow-always, allow-once and
reject-once in that order; one containing "ask without allow" offers only the
two rejections, and "ask always only" allow-always and reject-once. Each writes
the answer it got to `permission-answers.jsonl` in its working directory before
it ends the turn. A prompt containing "ask later" ends its turn at once and
leaves a task behind that, between turns, asks the same once a test creates
`ask-1`, `ask-2`, … in the working directory, as a background task of a real
agent may. `FAKE_AGENT_REFUSE=<configId>=<value>,...` refuses those switches.
A prompt containing "wait" holds
its turn open until it is cancelled; one containing "fail" streams a little
and is answered with an error. A prompt containing "terse" announces a tool
call with only its tool name and sends the title and input in the first
update, holding the call open half a second. `FAKE_AGENT_SLOW=<method>=<seconds>,...`
makes it take that long over a request, after writing it down, so a test can
act while the request is in flight; `FAKE_AGENT_DEAF` the same, but after
answering, without reading what it is sent meanwhile. `FAKE_AGENT_TITLE` is
what it calls itself, and `FAKE_AGENT_FIRST_MODEL` a model it offers before the
others, which its sessions start on.
"""
import json
import os
from pathlib import Path
import sys
import threading
import time

# Started with the arguments the settings give it, and only those.
if sys.argv[1:] != ["--acp", "--stdio"]:
    sys.exit(2)

# A plugin that prints to the wrong stream: not the protocol, and the client
# has to read past it.
print("agent: loading plugins", flush=True)

cwd = Path.cwd()
# The process that started this one. A slow or deaf request's wait ends the
# moment it is gone, which took this process's stdin with it: a test process
# that was killed would otherwise leave this one asleep for as long as asked.
parent = os.getppid()


def nap(seconds):
    """Sleep this long, unless the process that started this one goes first."""
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        if os.getppid() != parent:
            sys.exit(97)
        time.sleep(min(0.05, max(0.0, until - time.monotonic())))
# Renamed into place, so a reader never sees half of it.
spawned = cwd / "agent-spawn.json.tmp"
spawned.write_text(json.dumps({"argv": sys.argv[1:], "env": dict(os.environ)}))
spawned.replace(cwd / "agent-spawn.json")
calls = Path(os.environ["FAKE_AGENT_LOG"]) if os.environ.get("FAKE_AGENT_LOG") else cwd / "agent-calls.jsonl"
stdin_log = calls.parent / "agent-stdin.jsonl"
lock = threading.Lock()
waiting = {}
# The client's answers to what this agent asked it, by request id as JSON.
answers = {}
# The ids the stand-in writes a file under, each named: the forms JSON-RPC
# allows (a string, any number, null) and some it does not.
IDS = [("string", "s-1"), ("big", 9223372036854775808), ("fraction", 1.5), ("null", None),
       ("boolean", True), ("object", {"k": 1}), ("array", [1])]
asked = [0]

MODELS = [("fake:small", "Small"), ("openrouter:vendor/big", "Big")]
if os.environ.get("FAKE_AGENT_FIRST_MODEL"):
    MODELS.insert(0, (os.environ["FAKE_AGENT_FIRST_MODEL"], "First"))
EFFORTS = ["auto", "low", "high"]
MODES = [("default", "Default"), ("accept-edits", "Accept edits"), ("auto", "Auto"), ("plan", "Plan")]
NO_MODES = os.environ.get("FAKE_AGENT_NO_MODES") == "1"
LEGACY_MODES = os.environ.get("FAKE_AGENT_LEGACY_MODES") == "1"
# Each session's model, effort and mode, as set_config_option / set_mode leave them.
runtime = {}
def pauses(variable):
    return {
        method: float(seconds)
        for method, seconds in (pair.split("=", 1) for pair in os.environ.get(variable, "").split(",") if pair)
    }


slow = pauses("FAKE_AGENT_SLOW")
deaf = pauses("FAKE_AGENT_DEAF")
refused = {tuple(pair.split("=", 1)) for pair in os.environ.get("FAKE_AGENT_REFUSE", "").split(",") if "=" in pair}
asking_later = []


def session_state(session):
    return runtime.setdefault(session, {"model": MODELS[0][0], "reasoning_effort": "auto", "mode": MODES[0][0]})


def config_options(session):
    current = session_state(session)
    opts = [
        {"id": "model", "name": "Model", "category": "model", "type": "select",
         "currentValue": current["model"], "options": [{"value": v, "name": n} for v, n in MODELS]},
        {"id": "reasoning_effort", "name": "Reasoning effort", "category": "thought_level", "type": "select",
         "currentValue": current["reasoning_effort"], "options": [{"value": v, "name": v.title()} for v in EFFORTS]},
        {"id": "fast", "name": "Fast", "type": "boolean", "currentValue": False},
    ]
    if not NO_MODES and not LEGACY_MODES:
        opts.append({
            "id": "mode", "name": "Mode", "category": "mode", "type": "select",
            "currentValue": current["mode"], "options": [{"value": v, "name": n} for v, n in MODES],
        })
    return opts


def legacy_modes(session):
    if NO_MODES:
        return None
    current = session_state(session)
    return {
        "currentModeId": current["mode"],
        "availableModes": [{"id": v, "name": n} for v, n in MODES],
    }


def log(entry):
    with lock, calls.open("a") as out:
        out.write(json.dumps(entry) + "\n")


def emit(value):
    with lock:
        sys.stdout.write(json.dumps(value) + "\n")
        sys.stdout.flush()


def update(session, body):
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": body}})


def chunk(kind, text):
    return {"sessionUpdate": kind, "content": {"type": "text", "text": text}}


def answer(request, result):
    emit({"jsonrpc": "2.0", "id": request["id"], "result": result})


def ask(method, params):
    with lock:
        asked[0] += 1
        request_id = asked[0]
        answers[json.dumps(request_id)] = [threading.Event(), None]
    emit({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
    answers[json.dumps(request_id)][0].wait(10)
    return answers.pop(json.dumps(request_id))[1] or {}


def ask_the_client(session):
    tool = {"toolCallId": "call-2", "title": "rm -rf build", "kind": "execute", "status": "pending"}
    ask("session/request_permission", {"sessionId": session, "toolCall": tool,
                                       "options": [{"optionId": "once", "name": "Allow once", "kind": "allow_once"}]})
    ask("fs/read_text_file", {"sessionId": session, "path": str(cwd / "notes.txt"), "line": 2, "limit": 1})
    ask("fs/write_text_file", {"sessionId": session, "path": str(cwd / "out.txt"), "content": "written"})
    created = ask("terminal/create", {"sessionId": session, "command": "/bin/sh", "args": ["-c", "printf done; exit 3"]})
    terminal = created.get("result", {}).get("terminalId")
    ask("terminal/wait_for_exit", {"sessionId": session, "terminalId": terminal})
    ask("terminal/output", {"sessionId": session, "terminalId": terminal})
    ask("terminal/release", {"sessionId": session, "terminalId": terminal})
    ask("nope/method", {"sessionId": session})
    # One at a time, each answer is the next one: under the request's own id,
    # or under null where the client refused the id.
    for name, request_id in IDS:
        slot = [threading.Event(), None]
        with lock:
            answers[json.dumps(request_id)] = answers["null"] = slot
        emit({"jsonrpc": "2.0", "id": request_id, "method": "fs/write_text_file",
              "params": {"sessionId": session, "path": str(cwd / f"id-{name}.txt"), "content": name}})
        slot[0].wait(10)
        answers.pop(json.dumps(request_id), None)
        answers.pop("null", None)


def ask_permission(session, options):
    """Announce a file write, ask the client's permission for it, and note the answer."""
    tool = {"toolCallId": "call-write", "title": "write notes.txt", "kind": "edit", "status": "pending"}
    update(session, {"sessionUpdate": "tool_call", **tool, "rawInput": {"path": "notes.txt"}})
    got = ask("session/request_permission", {"sessionId": session, "toolCall": tool, "options": options})
    with lock, (cwd / "permission-answers.jsonl").open("a") as out:
        out.write(json.dumps(got.get("result")) + "\n")
    update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "call-write", "status": "completed",
                     "content": [{"type": "content", "content": {"type": "text", "text": "written"}}]})
    update(session, chunk("agent_message_chunk", "Done"))


ALLOW_ONCE_OR_REJECT = [{"optionId": "once", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "reject", "name": "Reject", "kind": "reject_once"}]


def ask_later(session):
    """Between turns, ask for a permission each time a test makes the next `ask-<n>`."""
    n = 1
    while True:
        trigger = cwd / f"ask-{n}"
        while not trigger.exists():
            nap(0.05)
        ask_permission(session, ALLOW_ONCE_OR_REJECT)
        n += 1


def run_turn(request):
    params = request["params"]
    session = params["sessionId"]
    text = params["prompt"][0]["text"]
    if "ask the client" in text:
        ask_the_client(session)
        answer(request, {"stopReason": "end_turn"})
        return
    if "ask permission" in text:
        ask_permission(session, [{"optionId": "always", "name": "Always allow", "kind": "allow_always"},
                                 {"optionId": "once", "name": "Allow once", "kind": "allow_once"},
                                 {"optionId": "reject", "name": "Reject", "kind": "reject_once"}])
        answer(request, {"stopReason": "end_turn"})
        return
    if "ask always only" in text:
        ask_permission(session, [{"optionId": "always", "name": "Always allow", "kind": "allow_always"},
                                 {"optionId": "reject", "name": "Reject", "kind": "reject_once"}])
        answer(request, {"stopReason": "end_turn"})
        return
    if "ask later" in text:
        if not asking_later:
            asking_later.append(threading.Thread(target=ask_later, args=(session,), daemon=True))
            asking_later[0].start()
        update(session, chunk("agent_message_chunk", "Later"))
        answer(request, {"stopReason": "end_turn"})
        return
    if "ask without allow" in text:
        ask_permission(session, [{"optionId": "reject", "name": "Reject", "kind": "reject_once"},
                                 {"optionId": "never", "name": "Always reject", "kind": "reject_always"}])
        answer(request, {"stopReason": "end_turn"})
        return
    if "wait" in text:
        done = threading.Event()
        waiting[session] = done
        update(session, chunk("agent_message_chunk", "Working on it"))
        done.wait(30)
        answer(request, {"stopReason": "cancelled"})
        return
    if "terse" in text:
        # The call says nothing but its tool name; the first update is the one
        # that says what it is, and it runs for a moment before ending.
        update(session, {"sessionUpdate": "tool_call", "toolCallId": "call-terse",
                         "title": "exec", "kind": "execute", "rawInput": None})
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "call-terse", "status": "pending",
                         "title": "List current directory", "rawInput": {"command": "ls -la"}})
        time.sleep(0.5)
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "call-terse", "status": "completed",
                         "content": [{"type": "content", "content": {"type": "text", "text": "ok"}}]})
        answer(request, {"stopReason": "end_turn"})
        return
    if "fail" in text:
        update(session, chunk("agent_message_chunk", "Trying"))
        emit({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32603, "message": "the model is unavailable"}})
        return
    update(session, chunk("agent_thought_chunk", "Thinking about "))
    update(session, chunk("agent_thought_chunk", text))
    update(session, {"sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "echo hi",
                     "kind": "execute", "status": "in_progress", "rawInput": {"cmd": "echo hi"}})
    update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed",
                     "content": [{"type": "content", "content": {"type": "text", "text": "hi"}}]})
    update(session, chunk("agent_message_chunk", "Hello "))
    update(session, chunk("agent_message_chunk", "from the agent"))
    # Context usage arrives after the answer streams, as a real agent may send it.
    update(session, {"sessionUpdate": "usage_update", "used": 4020, "size": 128000})
    answer(request, {"stopReason": "end_turn"})


for raw in sys.stdin:
    with lock, stdin_log.open("a") as out:
        out.write(raw)
    request = json.loads(raw)
    method = request.get("method")
    if method is None:
        pending = answers.get(json.dumps(request.get("id")))
        if pending:
            pending[1] = request
            pending[0].set()
        continue
    params = request.get("params", {})
    log({"method": method, "params": params, "mark": os.environ.get("FAKE_AGENT_MARK")})
    nap(slow.get(method, 0))
    if method == "session/cancel":
        done = waiting.pop(params.get("sessionId"), None)
        if done:
            done.set()
    elif method == "initialize":
        answer(request, {"protocolVersion": 1, "agentCapabilities": {
            "loadSession": True, "sessionCapabilities": {"close": {}},
            "promptCapabilities": {"image": True, "embeddedContext": True}},
            "agentInfo": {"name": "fake-agent", "title": os.environ.get("FAKE_AGENT_TITLE", "Fake agent"), "version": "0.1.0"}})
    elif method == "session/new":
        session = "f00dfeed0123456789abcdef01234567"
        runtime.pop(session, None)
        body = {"sessionId": session, "configOptions": config_options(session)}
        modes = legacy_modes(session)
        if modes is not None:
            body["modes"] = modes
        answer(request, body)
    elif method == "session/set_config_option":
        session, config, value = params["sessionId"], params["configId"], params["value"]
        allowed = {"model": [v for v, _ in MODELS], "reasoning_effort": EFFORTS}
        if not NO_MODES and not LEGACY_MODES:
            allowed["mode"] = [v for v, _ in MODES]
        choices = allowed.get(config)
        if choices is None or value not in choices or (config, value) in refused:
            emit({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32602, "message": f"invalid {config}: {value}"}})
        else:
            session_state(session)[config] = value
            answer(request, {"configOptions": config_options(session)})
    elif method == "session/set_mode":
        session, mode_id = params["sessionId"], params["modeId"]
        if NO_MODES or mode_id not in [v for v, _ in MODES]:
            emit({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32602, "message": f"invalid mode: {mode_id}"}})
        else:
            session_state(session)["mode"] = mode_id
            update(session, {"sessionUpdate": "current_mode_update", "currentModeId": mode_id})
            answer(request, {})
    elif method == "session/close":
        runtime.pop(params["sessionId"], None)
        answer(request, {})
    elif method == "session/load":
        session = params["sessionId"]
        update(session, chunk("user_message_chunk", "an old question"))
        update(session, chunk("agent_message_chunk", "an old answer"))
        body = {"configOptions": config_options(session)}
        modes = legacy_modes(session)
        if modes is not None:
            body["modes"] = modes
        answer(request, body)
    elif method == "session/prompt":
        threading.Thread(target=run_turn, args=(request,), daemon=True).start()
    elif "id" in request:
        emit({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32601, "message": "unknown"}})
    nap(deaf.get(method, 0))
