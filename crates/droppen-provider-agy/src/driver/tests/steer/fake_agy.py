#!/usr/bin/env python3
"""A stand-in `agy acp` that takes a prompt into the turn it is running.

It answers in the order agy 1.6.7 was recorded to: the prompt before a new one
ends about 7 ms after the new one comes, while the turn goes on; the last one
ends with the turn. A turn that fails with a message still to be read leaves
that message's prompt open until another prompt comes, or a cancel.

A prompt says what its turn does, as words the agent runs in order:

  say:TEXT    says TEXT
  wait:NAME   a step that goes on until the file NAME is in the session's
              directory; what is sent meanwhile is read after it
  idle:NAME   the same, but waiting on a background command: what is sent
              meanwhile is read at once
  hush:NAME   goes on without a word until that file is there
  cmd:ID      starts the command ID, done:ID ends it
  daemon:ID   the same for a command meant to stay up
  timer:ID    the same for a timer, cron:ID for one that goes off by the clock
  ask:ID      asks for permission to run the command ID, and waits for the answer
  fail        fails as agy does: says why in a line of its own, and stops
  warn        says such a line, and goes on
  banner      fails that way, out of quota, on a login the file `limited`
              beside this one names, any with `*`; elsewhere says "went through"
  exit        exits

Files in the session's directory change it for a while:

  version         the version it says it is, when not 1.6.7
  queues_prompts  runs a prompt sent mid-turn after the turn, as an old agy does
  refuse_next     refuses the next prompt sent mid-turn, or after a turn that
                  failed (removed once it has)
  ignore_prompts  does nothing about any prompt
  ignore_cancel   does nothing about a cancel
  exit_on_cancel  exits on one
  ended           ends what a turn that failed left running
  slow_answer     ends the prompt before a new one this many ms after it
  fail_earlier    ends it with an error of its own
  deaf_after      closes its input after this many prompts, and goes on
  full_after      reads nothing after this many prompts, with its input full to
                  the last byte, until the file `reads_on` is there (Linux)
"""
import json
import os
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
LOG = os.path.join(HERE, "agy-log.jsonl")
ARGS = sys.argv[1:]
LOGIN = ARGS[ARGS.index("--gemini-dir") + 1] if "--gemini-dir" in ARGS else ""

cond = threading.Condition()
out = threading.Lock()


def put(message):
    with out:
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
        sys.stdout.flush()


def log(cmd, **more):
    entry = {"cmd": cmd, "session": os.path.basename(os.getcwd()), "login": LOGIN, **more}
    with out:
        with open(LOG, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(entry) + "\n")


def marked(name):
    return os.path.exists(os.path.join(os.getcwd(), name))


def read_mark(name, default):
    try:
        with open(os.path.join(os.getcwd(), name), encoding="utf-8") as fh:
            return fh.read().strip()
    except FileNotFoundError:
        return default


def fill_input():
    """Fill this program's own input with blank lines, as far as it goes."""
    pipe = os.open("/proc/self/fd/0", os.O_WRONLY | os.O_NONBLOCK)
    for size in (4096, 1):
        try:
            while True:
                os.write(pipe, b"\n" * size)
        except BlockingIOError:
            pass
    os.close(pipe)


class Session:
    def __init__(self, sid):
        self.sid = sid
        self.open = []  # prompts not answered, oldest first
        self.unread = []  # what was sent and no step has read
        self.backlog = []  # prompts an old agy runs after the turn
        self.turn = 0  # the turn running, by number; 0 when none is
        self.turns = 0
        self.commands = []
        self.asking = None
        self.told_usage = True  # nothing said since the last usage update
        self.values = {"model": "model-a", "thought_level": "low"}
        self.mode = "auto"

    def options(self):
        def one(opt_id, category, values):
            return {
                "id": opt_id,
                "name": opt_id,
                "category": category,
                "type": "select",
                "currentValue": self.values[opt_id],
                "options": [{"value": v, "name": v} for v in values],
            }

        return [
            one("model", "model", ["model-a", "model-b"]),
            one("thought_level", "thought_level", ["low", "high"]),
        ]

    def modes(self):
        return {"currentModeId": self.mode, "availableModes": [{"id": m, "name": m} for m in ("auto", "plan")]}

    def update(self, body):
        put({"method": "session/update", "params": {"sessionId": self.sid, "update": body}})

    def say(self, text):
        self.told_usage = False
        self.update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})

    def usage(self):
        """Read out the context's usage, as agy does once a reply is done."""
        if not self.told_usage:
            self.update({"sessionUpdate": "usage_update", "used": 100, "size": 1000})
        self.told_usage = True

    def answer(self, req_id, stop):
        log("answer", id=req_id, stop=stop)
        put({"id": req_id, "result": {"stopReason": stop}})

    def end_earlier(self, req_id):
        """End the prompt a newer one took over from, unless it is over."""
        with cond:
            if req_id in self.open:
                self.open.remove(req_id)
                if marked("fail_earlier"):
                    put({"id": req_id, "error": {"code": -32603, "message": "synthetic failure"}})
                else:
                    self.answer(req_id, "end_turn")

    def prompt(self, req_id, text):
        with cond:
            log("prompt", id=req_id, text=text, turbo="--dangerously-skip-permissions" in ARGS)
            if marked("ignore_prompts"):
                self.open.append(req_id)
                return
            if "INVALID" in text:
                put({"id": req_id, "error": {"code": -32602, "message": "Invalid prompt: prompt[0]"}})
                return
            if self.turn or (self.open and marked("refuse_next")):
                self.prompt_mid_turn(req_id, text)
                return
            # A prompt left open by a turn that failed ends now, and what it
            # said is read before this one.
            for stuck in list(self.open):
                threading.Timer(float(read_mark("slow_answer", "9")) / 1000, self.end_earlier, [stuck]).start()
            self.open.append(req_id)
            self.unread.append(text)
            self.turns += 1
            self.turn = self.turns
            threading.Thread(target=self.run, args=(self.turn,), daemon=True).start()

    def prompt_mid_turn(self, req_id, text):
        if self.asking or marked("refuse_next"):
            if marked("refuse_next"):
                os.remove(os.path.join(os.getcwd(), "refuse_next"))
            said = "Can't add this prompt to the session: the running prompt is waiting for a permission or question answer"
            put({"id": req_id, "error": {"code": -32603, "message": said}})
            return
        if marked("queues_prompts"):
            self.backlog.append((req_id, text))
            return
        earlier = self.open[-1]
        self.open.append(req_id)
        self.unread.append(text)
        delay = float(read_mark("slow_answer", "7")) / 1000
        threading.Timer(delay, self.end_earlier, [earlier]).start()
        cond.notify_all()

    def cancel(self):
        with cond:
            log("cancel")
            if marked("exit_on_cancel"):
                os._exit(9)
            if marked("ignore_cancel"):
                return
            self.turn = 0
            self.asking = None
            for command in self.commands:
                self.update({"sessionUpdate": "tool_call_update", "toolCallId": command, "status": "failed", "rawOutput": {"output": "terminated"}})
            self.commands = []
            for req_id in self.open:
                self.answer(req_id, "cancelled")
            self.open = []
            cond.notify_all()

    def over(self, turn):
        return self.turn != turn

    def read(self, turn):
        """Read the oldest message not read, and do what it says."""
        with cond:
            if self.over(turn) or not self.unread:
                return False
            text = self.unread.pop(0)
            log("read", text=text)
        went_on = self.steps(turn, text)
        with cond:
            if not self.over(turn):
                self.usage()
        return went_on

    def run(self, turn):
        while True:
            if not self.read(turn):
                with cond:
                    if self.over(turn):
                        return
                    if self.unread:
                        continue
                    self.usage()
                    self.finish()
                    return

    def finish(self):
        self.turn = 0
        for req_id in self.open:
            self.answer(req_id, "end_turn")
        self.open = []
        if self.backlog:
            self.prompt(*self.backlog.pop(0))

    def fail(self, turn, line):
        with cond:
            if self.over(turn):
                return
            self.usage()
            self.say("\n\u26a0 " + line + "\n")
            self.told_usage = True
            if self.unread:
                # The message still to be read keeps its prompt open.
                self.turn = 0
                if self.commands:
                    threading.Thread(target=self.end_commands, daemon=True).start()
            else:
                self.finish()

    def end_commands(self):
        while not marked("ended"):
            time.sleep(0.005)
        with cond:
            for command in self.commands:
                self.end_command(command)
            self.commands = []

    def end_command(self, name):
        self.update({"sessionUpdate": "tool_call_update", "toolCallId": name, "status": "completed", "rawOutput": {"output": "done"}})

    def wait(self, turn, name, reads):
        while not marked(name):
            with cond:
                if self.over(turn):
                    return False
                if not (reads and self.unread):
                    cond.wait(0.005)
                    continue
            if not self.read(turn):
                return False
        return True

    def steps(self, turn, text):
        if not text.startswith(("banner", "hush")):
            self.say("(" + text.split()[0] + ")")
        for word in text.split():
            kind, _, name = word.partition(":")
            with cond:
                if self.over(turn):
                    return False
            if kind == "say":
                self.say(name)
            elif kind in ("wait", "idle", "hush"):
                if not self.wait(turn, name, kind == "idle"):
                    return False
            elif kind in ("cmd", "daemon", "timer", "cron", "ask"):
                if not self.command(turn, name, kind):
                    return False
            elif kind == "done":
                with cond:
                    self.commands.remove(name)
                    self.end_command(name)
            elif kind == "warn":
                self.say("\n\u26a0 This is only a warning.\n")
            elif kind == "fail":
                self.fail(turn, "The response was blocked by content safety filters.")
                return False
            elif kind == "banner":
                with open(os.path.join(HERE, "limited"), encoding="utf-8") as fh:
                    limited = fh.read().split()
                if any(login == "*" or login in LOGIN for login in limited):
                    self.fail(turn, "Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 115h46m36s.")
                    return False
                self.say("went through")
            elif kind == "exit":
                sys.stderr.write("synthetic exit\n")
                sys.stderr.flush()
                os._exit(9)
        return True

    def command(self, turn, name, kind):
        call = {"toolCallId": name, "title": "sleep 90", "kind": "execute", "rawInput": {"CommandLine": "sleep 90", "WaitMsBeforeAsync": 100}}
        if kind == "daemon":
            call["rawInput"]["IsDaemon"] = True
        elif kind in ("timer", "cron"):
            when = {"DurationSeconds": 90} if kind == "timer" else {"CronExpression": "*/5 * * * *", "IsDaemon": False}
            call = {"toolCallId": name, "title": kind, "kind": "other", "rawInput": {**when, "Prompt": "look again"}}
        with cond:
            self.update({"sessionUpdate": "tool_call", "status": "in_progress", **call})
            self.commands.append(name)
            if kind != "ask":
                return True
            self.update({"sessionUpdate": "tool_call_update", "toolCallId": name, "status": "pending"})
            self.asking = "ask-" + name
            options = [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}, {"optionId": "deny", "name": "Deny", "kind": "reject_once"}]
            put({"id": self.asking, "method": "session/request_permission", "params": {"sessionId": self.sid, "toolCall": call, "options": options}})
            while self.asking:
                cond.wait(0.005)
                if self.over(turn):
                    return False
            self.update({"sessionUpdate": "tool_call_update", "toolCallId": name, "status": "in_progress"})
            return True


def main():
    session = None
    heard = 0
    for raw in sys.stdin:
        if not raw.strip():
            continue
        message = json.loads(raw)
        method, req_id, params = message.get("method"), message.get("id"), message.get("params") or {}
        if method is None:
            with cond:
                if session and session.asking == req_id:
                    session.asking = None
                    cond.notify_all()
        elif method == "initialize":
            info = {"name": "agy", "version": read_mark("version", "1.6.7")}
            put({"id": req_id, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}, "agentInfo": info}})
        elif method in ("session/new", "session/load"):
            session = Session(params.get("sessionId") or "agy-%d" % os.getpid())
            put({"id": req_id, "result": {"sessionId": session.sid, "configOptions": session.options(), "modes": session.modes()}})
        elif method == "session/set_mode":
            log("mode", mode=params["modeId"])
            session.mode = params["modeId"]
            put({"id": req_id, "result": {}})
        elif method == "session/set_config_option":
            log("config", option=params["configId"], value=params["value"])
            session.values[params["configId"]] = params["value"]
            put({"id": req_id, "result": {"configOptions": session.options()}})
        elif method == "session/prompt":
            session.prompt(req_id, "".join(block.get("text", "") for block in params["prompt"]))
            heard += 1
            if heard == int(read_mark("deaf_after", "0")):
                os.close(0)
                log("deaf")
                threading.Event().wait()
            if heard == int(read_mark("full_after", "0")):
                fill_input()
                log("full")
                while not marked("reads_on"):
                    time.sleep(0.005)
        elif method == "session/cancel":
            session.cancel()
        elif req_id is not None:
            put({"id": req_id, "result": {}})


main()
