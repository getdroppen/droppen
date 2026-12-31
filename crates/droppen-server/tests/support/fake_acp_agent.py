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
it may not. A prompt containing "wait" holds
its turn open until it is cancelled; one containing "fail" streams a little
and is answered with an error. A prompt containing "background command"
starts an `execute` call (`WaitMsBeforeAsync` 1500) and a `read` call it never
ends, says one character, and holds its turn the way Antigravity holds one on
a command it moved to the background: a `command-ends` file in its working
directory ends the command, `turn-ends` ends the turn, `turn-errs` answers it
with an error, `agent-exits` ends the process, and a cancel ends it as
cancelled. A prompt containing "terse" announces a tool
call with only its tool name and sends the title and input in the first
update, holding the call open half a second. `FAKE_AGENT_SLOW=<method>=<seconds>,...`
makes it take that long over a request, after writing it down, so a test can
act while the request is in flight; `FAKE_AGENT_HOLD=<method>=<file>,...` holds
one the same way until `<file>` is there in its working directory, for as long
as the test wants, and `FAKE_AGENT_HOLD_WHILE=<method>=<file>,...` while
`<file>` is there, so a process in another directory, as a probe of what the
agent offers is, is not held; `FAKE_AGENT_DEAF` the same as `FAKE_AGENT_SLOW`, but after
answering, without reading what it is sent meanwhile. `FAKE_AGENT_TITLE` is
what it calls itself, and `FAKE_AGENT_FIRST_MODEL` a model it offers before the
others, which its sessions start on; `FAKE_AGENT_LAST_MODEL` one it offers after
them. `FAKE_AGENT_EFFORTS=<model>=<effort>/<effort>,...` gives those models an
effort ladder of their own (an empty one: no effort option at all), which a
session publishes once switched to one — a rung it does not have becomes its
first — and `FAKE_AGENT_VARIANTS=1` lists every model's ladder up front as
`models.availableModels` `{model}-{effort}` variants, as Antigravity does.
`FAKE_AGENT_OFFERS_NOTHING=1` makes its sessions offer no option and no mode.
`FAKE_AGENT_MODES=<mode>,...` are the modes it offers in place of its own; its
sessions start in the first.

With `FAKE_AGENT_MCP_COMMAND` set, it starts each `mcp-bridge` MCP server its
session is opened with, with that program in place of the server's command
and only the server's own variables (and `PATH`), and runs `initialize`,
`notifications/initialized` and `tools/list` on it; what each answered goes to
`agent-mcp.jsonl` beside the call log, and what it wrote to stderr to
`mcp-<name>.stderr`. A prompt `call mcp <server> <tool>` calls that tool and
says what came back. A prompt `read file <path>` asks the client for the file
(`fs/read_text_file`) and says what it got. `FAKE_AGENT_MCP_STRICT=1` refuses to open a session when
one of its servers fails to start, naming it, as some agents do;
`FAKE_AGENT_MCP_STRICT=quiet` refuses without saying which;
`FAKE_AGENT_MCP_STRICT=flaky` refuses the first session it is asked to open
with MCP servers for a reason of its own that mentions them in passing;
`FAKE_AGENT_MCP_HANG=1` never answers a `session/new` or `session/load` that
gives it any MCP server. A `session/new` or `session/load` it logs names the
processes logged before it that still run (`othersAlive`).
"""
import json
import os
from pathlib import Path
import sys
import threading
import time

# Started with the arguments the settings give it, and only those — or with
# Turbo's skip-all flag after them, which Droppen adds for a session in Turbo
# when the stand-in is configured as `agy`. Every start is appended to
# `$FAKE_AGENT_SPAWNS`, when set, with its arguments and working directory;
# `FAKE_AGENT_FAIL_WITH_FLAG=1` makes a start with the flag fail, and
# `FAKE_AGENT_SLOW_WITH_FLAG=<seconds>` makes one take that long to answer
# `initialize`. `FAKE_AGENT_REFUSE=<configId>=<value>,...` refuses those switches.
SKIP_FLAG = "--dangerously-skip-permissions"
if sys.argv[1:] not in (["--acp", "--stdio"], ["--acp", "--stdio", SKIP_FLAG]):
    sys.exit(2)
if os.environ.get("FAKE_AGENT_SPAWNS"):
    with open(os.environ["FAKE_AGENT_SPAWNS"], "a") as out:
        out.write(json.dumps({"argv": sys.argv[1:], "cwd": os.getcwd(), "mark": os.environ.get("FAKE_AGENT_MARK")}) + "\n")
if SKIP_FLAG in sys.argv and os.environ.get("FAKE_AGENT_FAIL_WITH_FLAG") == "1":
    sys.exit(3)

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
if os.environ.get("FAKE_AGENT_SPAWN_STARTUP_CHILD") == "1":
    import subprocess
    startup_child = subprocess.Popen(
        ["sleep", "30"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    )
    startup_tmp = cwd / "acp-startup-child-pid.tmp"
    startup_tmp.write_text(str(startup_child.pid))
    os.replace(startup_tmp, cwd / "acp-startup-child-pid.txt")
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
if os.environ.get("FAKE_AGENT_LAST_MODEL"):
    MODELS.append((os.environ["FAKE_AGENT_LAST_MODEL"], "Last"))
EFFORTS = ["auto", "low", "high"]
LADDERS = {
    model: [effort for effort in efforts.split("/") if effort]
    for model, efforts in (pair.split("=", 1) for pair in os.environ.get("FAKE_AGENT_EFFORTS", "").split(",") if "=" in pair)
}
VARIANTS = os.environ.get("FAKE_AGENT_VARIANTS") == "1"
OFFERS_NOTHING = os.environ.get("FAKE_AGENT_OFFERS_NOTHING") == "1"


def ladder(model):
    return LADDERS.get(model, EFFORTS)
MODES = [("default", "Default"), ("accept-edits", "Accept edits"), ("auto", "Auto"), ("plan", "Plan")]
if os.environ.get("FAKE_AGENT_MODES"):
    MODES = [(mode, mode.title()) for mode in os.environ["FAKE_AGENT_MODES"].split(",")]
for extra in os.environ.get("FAKE_AGENT_EXTRA_MODES", "").split(","):
    extra = extra.strip()
    if extra and not any(v == extra for v, _ in MODES):
        MODES.append((extra, extra.title()))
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
held = dict(pair.split("=", 1) for pair in os.environ.get("FAKE_AGENT_HOLD", "").split(",") if "=" in pair)
held_while = dict(pair.split("=", 1) for pair in os.environ.get("FAKE_AGENT_HOLD_WHILE", "").split(",") if "=" in pair)


def hold(method):
    """Wait until the file `FAKE_AGENT_HOLD` names for `method` is there, and
    while the one `FAKE_AGENT_HOLD_WHILE` names is, as `nap` waits."""
    release = cwd / held[method] if method in held else None
    marker = cwd / held_while[method] if method in held_while else None
    while (release is not None and not release.exists()) or (marker is not None and marker.exists()):
        if os.getppid() != parent:
            sys.exit(97)
        time.sleep(0.02)
if SKIP_FLAG in sys.argv and os.environ.get("FAKE_AGENT_SLOW_WITH_FLAG"):
    slow["initialize"] = float(os.environ["FAKE_AGENT_SLOW_WITH_FLAG"])
refused = {tuple(pair.split("=", 1)) for pair in os.environ.get("FAKE_AGENT_REFUSE", "").split(",") if "=" in pair}


MCP_COMMAND = os.environ.get("FAKE_AGENT_MCP_COMMAND")
MCP_STRICT = os.environ.get("FAKE_AGENT_MCP_STRICT")
# The MCP servers the open session runs, by name.
mcp_clients = {}


class McpClient:
    """One stdio MCP server this agent started, spoken to one request at a time."""

    def __init__(self, name, command, args, env):
        import subprocess
        self.name = name
        self.lock = threading.Lock()
        self.next = 0
        self.proc = subprocess.Popen(
            [command] + args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=open(cwd / f"mcp-{name}.stderr", "ab"), env=env, text=True, bufsize=1)

    def request(self, method, params):
        with self.lock:
            self.next += 1
            request_id = self.next
            self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}) + "\n")
            self.proc.stdin.flush()
            while True:
                line = self.proc.stdout.readline()
                if not line:
                    return {"error": {"message": "the MCP server exited"}}
                message = json.loads(line)
                if message.get("id") == request_id:
                    return message

    def notify(self, method):
        with self.lock:
            self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": method}) + "\n")
            self.proc.stdin.flush()

    def close(self):
        try:
            self.proc.stdin.close()
            self.proc.wait(10)
        except Exception:
            self.proc.kill()


def start_mcp(servers):
    """Start the bridges among `servers`; the names of those that failed."""
    for client in mcp_clients.values():
        client.close()
    mcp_clients.clear()
    failed = []
    if not MCP_COMMAND:
        return failed
    for server in servers:
        if server.get("args") != ["mcp-bridge"]:
            continue
        name = server["name"]
        env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin")}
        env.update({var["name"]: var["value"] for var in server.get("env", [])})
        client = McpClient(name, MCP_COMMAND, server["args"], env)
        init = client.request("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                             "clientInfo": {"name": "fake-agent", "version": "0.1.0"}})
        entry = {"server": name, "envNames": sorted(var["name"] for var in server.get("env", []))}
        if "result" in init:
            client.notify("notifications/initialized")
            listed = client.request("tools/list", {})
            entry["ok"] = True
            entry["tools"] = [tool["name"] for tool in listed.get("result", {}).get("tools", [])]
            mcp_clients[name] = client
        else:
            entry["ok"] = False
            entry["error"] = init.get("error")
            client.close()
            failed.append(name)
        with lock, (calls.parent / "agent-mcp.jsonl").open("a") as out:
            out.write(json.dumps(entry) + "\n")
    return failed


flaky_left = [1 if os.environ.get("FAKE_AGENT_MCP_STRICT") == "flaky" else 0]


def hangs(servers):
    """Never answer, given any MCP server, with FAKE_AGENT_MCP_HANG."""
    if servers and os.environ.get("FAKE_AGENT_MCP_HANG"):
        nap(600)
        return True
    return False


def flaky(request, servers):
    """Refuse once, for a reason that is not about the servers, naming them."""
    if not flaky_left[0] or not servers:
        return False
    flaky_left[0] -= 1
    names = ", ".join(server["name"] for server in servers)
    emit({"jsonrpc": "2.0", "id": request["id"],
          "error": {"code": -32603, "message": f"too many requests while loading {names}; try again"}})
    return True


def refuse_for_mcp(request, failed):
    """Refuse to open a session one of whose MCP servers failed, if strict."""
    if not failed or not MCP_STRICT:
        return False
    for client in mcp_clients.values():
        client.close()
    mcp_clients.clear()
    said = "an MCP server failed to start" if MCP_STRICT == "quiet" else f"MCP server {failed[0]} failed to start"
    emit({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32603, "message": said}})
    return True


def session_state(session):
    return runtime.setdefault(session, {"model": MODELS[0][0], "reasoning_effort": "auto", "mode": MODES[0][0]})


def config_options(session):
    if OFFERS_NOTHING:
        return []
    current = session_state(session)
    opts = [
        {"id": "model", "name": "Model", "category": "model", "type": "select",
         "currentValue": current["model"], "options": [{"value": v, "name": n} for v, n in MODELS]},
    ]
    if ladder(current["model"]):
        opts.append({"id": "reasoning_effort", "name": "Reasoning effort", "category": "thought_level", "type": "select",
                     "currentValue": current["reasoning_effort"],
                     "options": [{"value": v, "name": v.title()} for v in ladder(current["model"])]})
    opts.append({"id": "fast", "name": "Fast", "type": "boolean", "currentValue": False})
    if not NO_MODES and not LEGACY_MODES:
        opts.append({
            "id": "mode", "name": "Mode", "category": "mode", "type": "select",
            "currentValue": current["mode"], "options": [{"value": v, "name": n} for v, n in MODES],
        })
    return opts


def available_models():
    return [{"modelId": f"{model}-{effort}" if effort else model}
            for model, _ in MODELS for effort in (ladder(model) or [None])]


def legacy_modes(session):
    if NO_MODES or OFFERS_NOTHING:
        return None
    current = session_state(session)
    return {
        "currentModeId": current["mode"],
        "availableModes": [{"id": v, "name": n} for v, n in MODES],
    }


def log(entry):
    with lock, calls.open("a") as out:
        out.write(json.dumps(entry) + "\n")


def others_alive():
    """The pids of the other processes that logged here and still run."""
    pids = set()
    try:
        for line in calls.read_text().splitlines():
            try:
                pids.add(json.loads(line).get("pid"))
            except ValueError:
                pass
    except OSError:
        return []
    alive = []
    for pid in sorted(pid for pid in pids - {None, os.getpid()}):
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            continue
        except PermissionError:
            pass
        alive.append(pid)
    return alive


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


def run_turn(request):
    params = request["params"]
    session = params["sessionId"]
    text = params["prompt"][0]["text"]
    if text.startswith("call mcp "):
        _, _, server, tool = text.split()[:4]
        client = mcp_clients.get(server)
        if client is None:
            said = f"no MCP server {server}"
        else:
            called = client.request("tools/call", {"name": tool, "arguments": {}})
            if "result" in called:
                said = " ".join(part.get("text", "") for part in called["result"].get("content", []))
            else:
                said = f"error {called.get('error', {}).get('code')}: {called.get('error', {}).get('message')}"
        update(session, chunk("agent_message_chunk", f"mcp said: {said}"))
        answer(request, {"stopReason": "end_turn"})
        return
    if text.startswith("read file "):
        path = text[len("read file "):].strip()
        read = ask("fs/read_text_file", {"sessionId": session, "path": path})
        if "result" in read:
            said = f"read: {read['result'].get('content', '')}"
        else:
            said = f"refused {read.get('error', {}).get('code')}"
        update(session, chunk("agent_message_chunk", said))
        answer(request, {"stopReason": "end_turn"})
        return
    if "leave terminal running" in text:
        ask("terminal/create", {"sessionId": session, "command": "/bin/sh", "args": ["-c", "sleep 30"]})
        answer(request, {"stopReason": "end_turn"})
        return
    if "spawn background child" in text:
        import subprocess
        child = subprocess.Popen(["sleep", "30"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        tmp = cwd / "acp-child-pid.tmp"
        tmp.write_text(str(child.pid))
        os.replace(tmp, cwd / "acp-child-pid.txt")
        answer(request, {"stopReason": "end_turn"})
        return
    if "post-turn permission" in text:
        answer(request, {"stopReason": "end_turn"})
        tool = {"toolCallId": "call-post-perm", "title": "run check", "kind": "execute", "status": "pending"}
        ask("session/request_permission", {"sessionId": session, "toolCall": tool,
                                           "options": [{"optionId": "once", "name": "Allow once", "kind": "allow_once"}]})
        return
    if "ask the client" in text:
        ask_the_client(session)
        answer(request, {"stopReason": "end_turn"})
        return
    if "background command" in text:
        update(session, {"sessionUpdate": "tool_call", "toolCallId": "call-bg", "title": "sleep 90", "kind": "execute",
                         "status": "in_progress",
                         "rawInput": {"CommandLine": "sleep 90", "WaitMsBeforeAsync": 1500, "toolSummary": "wait for the build"}})
        update(session, {"sessionUpdate": "tool_call", "toolCallId": "call-read", "title": "Read notes.txt", "kind": "read",
                         "rawInput": {"WaitMsBeforeAsync": 500}})
        update(session, chunk("agent_message_chunk", "\u00b7"))
        done = threading.Event()
        waiting[session] = done
        ended = False
        until = time.monotonic() + 30
        while not done.is_set() and time.monotonic() < until:
            if (cwd / "command-ends").exists() and not ended:
                update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "call-bg", "status": "completed",
                                 "content": [{"type": "content", "content": {"type": "text", "text": "done"}}]})
                ended = True
            if (cwd / "turn-ends").exists():
                answer(request, {"stopReason": "end_turn"})
                return
            if (cwd / "turn-errs").exists():
                emit({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32603, "message": "the model is unavailable"}})
                return
            if (cwd / "agent-exits").exists():
                os._exit(9)
            nap(0.02)
        answer(request, {"stopReason": "cancelled"})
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
    for token in text.split():
        if token.startswith("self-switch-mode:"):
            target_mode = token.split(":", 1)[1].strip()
            if target_mode:
                session_state(session)["mode"] = target_mode
                update(session, {"sessionUpdate": "current_mode_update", "currentModeId": target_mode})
                update(session, {"sessionUpdate": "config_option_update", "configOptions": config_options(session)})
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
    entry = {"method": method, "params": params, "mark": os.environ.get("FAKE_AGENT_MARK"), "pid": os.getpid()}
    if method in ("session/new", "session/load"):
        entry["othersAlive"] = others_alive()
    log(entry)
    nap(slow.get(method, 0))
    hold(method)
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
        if hangs(params.get("mcpServers", [])) or flaky(request, params.get("mcpServers", [])) or refuse_for_mcp(request, start_mcp(params.get("mcpServers", []))):
            continue
        session = "f00dfeed0123456789abcdef01234567"
        runtime.pop(session, None)
        body = {"sessionId": session, "configOptions": config_options(session)}
        if VARIANTS:
            body["models"] = {"currentModelId": session_state(session)["model"], "availableModels": available_models()}
        modes = legacy_modes(session)
        if modes is not None:
            body["modes"] = modes
        answer(request, body)
    elif method == "session/set_config_option":
        session, config, value = params["sessionId"], params["configId"], params["value"]
        allowed = {"model": [v for v, _ in MODELS], "reasoning_effort": ladder(session_state(session)["model"])}
        if not NO_MODES and not LEGACY_MODES:
            allowed["mode"] = [v for v, _ in MODES]
        choices = allowed.get(config)
        if choices is None or value not in choices or (config, value) in refused:
            emit({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32602, "message": f"invalid {config}: {value}"}})
        else:
            state = session_state(session)
            state[config] = value
            if config == "model" and state["reasoning_effort"] not in ladder(value):
                state["reasoning_effort"] = (ladder(value) or [None])[0]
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
        if Path("fail-load").exists():
            emit({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32603, "message": "simulated load error"}})
            continue
        if hangs(params.get("mcpServers", [])) or flaky(request, params.get("mcpServers", [])) or refuse_for_mcp(request, start_mcp(params.get("mcpServers", []))):
            continue
        session = params["sessionId"]
        update(session, chunk("user_message_chunk", "an old question"))
        update(session, chunk("agent_message_chunk", "an old answer"))
        body = {"configOptions": config_options(session)}
        if VARIANTS:
            body["models"] = {"currentModelId": session_state(session)["model"], "availableModels": available_models()}
        modes = legacy_modes(session)
        if modes is not None:
            body["modes"] = modes
        answer(request, body)
        exit_once = Path("exit-after-load-once")
        if exit_once.exists():
            exit_once.unlink()
            os._exit(1)
    elif method == "session/prompt":
        threading.Thread(target=run_turn, args=(request,), daemon=True).start()
    elif "id" in request:
        emit({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32601, "message": "unknown"}})
    nap(deaf.get(method, 0))
