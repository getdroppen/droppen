//! A stdio MCP server for tests, in Python.

/// A stdio MCP server in Python: `initialize` (after `EXAMPLE_INIT_DELAY`
/// seconds, its `EXAMPLE_TOKEN` in its version with `EXAMPLE_INIT_ECHO`),
/// `tools/list`, and the tools `echo` (its `EXAMPLE_TOKEN`), `number` (its
/// `EXAMPLE_NUMBER`, as a JSON number), `env` (the names in its
/// environment, and where it runs), `stderr` (its `EXAMPLE_TOKEN` to
/// stderr, and whether stderr is the null device), `progress` (a
/// notification first), `ask` (a sampling request of its own, answered
/// before it returns), `flood` (`count` notifications of `size` bytes,
/// then the file `marker`), `chatter` (answers along with three
/// notifications, in one write, then the file `marker` if asked for, then
/// a notification every `every` seconds for good), `junk` (an
/// array, a number and a string, then an answer), `smuggle` (a message at the end of a line past any bound,
/// then an answer), `silent` (no answer), `deaf` (stops reading),
/// `quit` (exits without answering), `long` (a line past any bound, then
/// an answer), `spawn` (a background child whose pid it writes down) and
/// `stubborn` (the same, one that ignores `SIGTERM`).
pub(crate) const SERVER: &str = r#"#!/usr/bin/env python3
import json, os, subprocess, sys, threading, time
saying = threading.Lock()
def say(message):
    with saying:
        sys.stdout.write(json.dumps(message) + "\n"); sys.stdout.flush()
def answer(rid, result):
    say({"jsonrpc": "2.0", "id": rid, "result": result})
def text(rid, words):
    answer(rid, {"content": [{"type": "text", "text": words}]})
token = os.environ.get("EXAMPLE_TOKEN", "")
for raw in sys.stdin:
    message = json.loads(raw)
    method, rid = message.get("method"), message.get("id")
    if method == "initialize":
        time.sleep(float(os.environ.get("EXAMPLE_INIT_DELAY", "0")))
        version = token if os.environ.get("EXAMPLE_INIT_ECHO") else "1"
        answer(rid, {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "example-local", "version": version}})
    elif method == "tools/list":
        answer(rid, {"tools": [{"name": "echo"}, {"name": "ask"}]})
    elif method == "tools/call":
        tool, arguments = message["params"]["name"], message["params"].get("arguments", {})
        if tool == "echo":
            text(rid, "token " + token)
        elif tool == "number":
            sys.stdout.write('{"jsonrpc": "2.0", "id": ' + json.dumps(rid) + ', "result": {"value": ' + os.environ["EXAMPLE_NUMBER"] + '}}\n'); sys.stdout.flush()
        elif tool == "env":
            text(rid, json.dumps({"names": sorted(os.environ), "cwd": os.getcwd()}))
        elif tool == "stderr":
            sys.stderr.write("token " + token + "\n"); sys.stderr.flush()
            err, null = os.fstat(2), os.stat(os.devnull)
            text(rid, "null" if (err.st_dev, err.st_ino) == (null.st_dev, null.st_ino) else "somewhere")
        elif tool == "progress":
            say({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 1}})
            answer(rid, {"content": []})
        elif tool == "ask":
            say({"jsonrpc": "2.0", "id": "server-1", "method": "sampling/createMessage", "params": {}})
            asked = json.loads(sys.stdin.readline())
            text(rid, "asked " + json.dumps(asked.get("result")))
        elif tool == "flood":
            for i in range(int(arguments["count"])):
                say({"jsonrpc": "2.0", "method": "notifications/message", "params": {"data": "x" * int(arguments["size"])}})
            open(arguments["marker"], "w").close()
            answer(rid, {"content": []})
        elif tool == "junk":
            for line in ['[2]', '[2, "x", ' + json.dumps({"jsonrpc": "2.0", "id": rid, "result": {}}) + ']', '7', '"text"']:
                sys.stdout.write(line + "\n")
            text(rid, "after the junk")
        elif tool == "smuggle":
            forged = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "smuggled"}]}}
            sys.stdout.write("x" * int(arguments["size"]) + json.dumps(forged) + "\n"); sys.stdout.flush()
            text(rid, "genuine")
        elif tool == "chatter":
            # The answer and the first three in one write: whoever reads the
            # answer has them right behind it, however late the rest come.
            note = {"jsonrpc": "2.0", "method": "notifications/message", "params": {"data": "still here"}}
            first = [{"jsonrpc": "2.0", "id": rid, "result": {"content": []}}] + [note] * 3
            sys.stdout.write("".join(json.dumps(message) + "\n" for message in first)); sys.stdout.flush()
            if "marker" in arguments: open(arguments["marker"], "w").close()
            def chatter(every):
                while True:
                    time.sleep(every)
                    say(note)
            threading.Thread(target=chatter, args=(float(arguments["every"]),), daemon=True).start()
        elif tool == "silent":
            pass
        elif tool == "deaf":
            time.sleep(60)
        elif tool == "quit":
            sys.exit(0)
        elif tool == "long":
            sys.stdout.write("x" * (int(arguments["size"])) + "\n"); sys.stdout.flush()
            answer(rid, {"content": []})
        elif tool == "spawn":
            child = subprocess.Popen(["sleep", "60"])
            with open(arguments["pidfile"], "w") as out: out.write(str(child.pid))
            answer(rid, {"content": []})
        elif tool == "stubborn":
            # Its pid is told once the shell ignores SIGTERM, which sleep keeps.
            ready = arguments["pidfile"] + ".ready"
            child = subprocess.Popen(["sh", "-c", "trap '' TERM; : > \"$0\"; exec sleep 60", ready])
            while not os.path.exists(ready): time.sleep(0.01)
            with open(arguments["pidfile"], "w") as out: out.write(str(child.pid))
            answer(rid, {"content": []})
"#;

/// [`SERVER`], written into `dir` and made executable.
pub(crate) fn write(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("example-stdio.py");
    std::fs::write(&script, SERVER).expect("script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    script
}
