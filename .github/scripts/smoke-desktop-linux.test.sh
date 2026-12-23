#!/usr/bin/env bash
# Tests for smoke-desktop-linux.sh's start of the app, against a stand-in app:
# `bash .github/scripts/smoke-desktop-linux.test.sh` (Linux: it reads /proc;
# needs setsid, pgrep, curl and python3).
#
# The stand-in is what the smoke looks for in the app: a process named Droppen
# that starts a droppen-server answering /api/auth/status as the desktop app's
# and logs in to it, and quits on SIGTERM, from when $STUB_SIGTERM says:
#   now     at once
#   late    2s after the login, as the app on a slow start (a SIGTERM before
#           then kills it, 143)
#   never   not at all
#   exit    not at all: it stops its server and exits 2s after the login
# On SIGTERM it stops its server, says so as the app does when $STUB_GRACEFUL is
# 1, and exits $STUB_EXIT. Xvfb and the D-Bus session are left out: xvfb-run
# and dbus-run-session here only run the command. Each start has 30s, so a
# smoke that waits too long fails here instead of hanging.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
SMOKE=$HERE/smoke-desktop-linux.sh
TMP=$(mktemp -d "${TMPDIR:-/tmp}/smoke-desktop-linux-test.XXXXXX")
trap 'pkill -KILL -f "$TMP/stub.py" 2>/dev/null || true; rm -rf "$TMP"' EXIT
PASSED=0
FAILED=0
ok() { PASSED=$((PASSED + 1)); }
fail() { FAILED=$((FAILED + 1)); echo "FAIL: $*" >&2; }

mkdir -p "$TMP/bin"
printf '#!/bin/sh\n[ "$1" = -a ] && shift\nexec "$@"\n' >"$TMP/bin/xvfb-run"
printf '#!/bin/sh\n[ "$1" = -- ] && shift\nexec "$@"\n' >"$TMP/bin/dbus-run-session"
chmod +x "$TMP/bin/xvfb-run" "$TMP/bin/dbus-run-session"
cat >"$TMP/stub.py" <<'PY'
import http.server, os, signal, subprocess, sys, time

def name(comm):
    with open("/proc/self/comm", "w") as f:
        f.write(comm)

class Status(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b'{"desktopApp":true}' if self.path == "/api/auth/status" else b"{}"
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass

if sys.argv[1:] == ["server"]:
    name("droppen-server")
    server = http.server.HTTPServer(("127.0.0.1", 0), Status)
    print(server.server_port, flush=True)
    server.serve_forever()

name("Droppen")
server = subprocess.Popen([sys.executable, __file__, "server"], stdout=subprocess.PIPE, text=True)
port = server.stdout.readline().strip()
print(f"INFO  logged in as droppen-app on port {port}; token expires never", flush=True)

def quit(*_):
    server.terminate()
    server.wait()
    if os.environ["STUB_GRACEFUL"] == "1":
        print("INFO  server stopped at quit: Gracefully", flush=True)
    sys.exit(int(os.environ["STUB_EXIT"]))

mode = os.environ["STUB_SIGTERM"]
if mode in ("late", "exit"):
    time.sleep(2)
if mode == "exit":
    server.terminate()
    server.wait()
    sys.exit(1)
if mode != "never":
    signal.signal(signal.SIGTERM, quit)
while True:
    time.sleep(1)
PY

# expect: pass|fail, description, what its output must have, stand-in settings
expect() {
  local want=$1 what=$2 needle=$3 got=pass status=0
  shift 3
  timeout -k 5 30 env "$@" PATH="$TMP/bin:$PATH" LOG="$TMP/app.log" DROPPEN_SMOKE_UP_SECONDS=5 \
    bash "$SMOKE" --start python3 "$TMP/stub.py" >"$TMP/out" 2>&1 || status=$?
  case $status in 0) ;; 124 | 137) got=fail; echo "timed out after 30s" >>"$TMP/out" ;; *) got=fail ;; esac
  pkill -KILL -f "$TMP/stub.py" 2>/dev/null || true
  if [ "$got" != "$want" ]; then
    fail "$what: want $want, got $got: $(tail -n 1 "$TMP/out")"
  elif ! grep -q -- "$needle" "$TMP/out"; then
    fail "$what: no \"$needle\" in: $(tr '\n' ' ' <"$TMP/out")"
  else
    ok
  fi
}

expect pass "catches SIGTERM at once" "ok: down on SIGTERM" STUB_SIGTERM=now STUB_GRACEFUL=1 STUB_EXIT=0
# A SIGTERM as soon as the app has logged in would kill this one (143).
expect pass "catches SIGTERM only 2s after the login" "ok: down on SIGTERM" STUB_SIGTERM=late STUB_GRACEFUL=1 STUB_EXIT=0
expect fail "never catches SIGTERM" "the app does not catch SIGTERM 5s after it logged in" STUB_SIGTERM=never STUB_GRACEFUL=1 STUB_EXIT=0
expect fail "exits before it catches SIGTERM" "the app exited before it caught SIGTERM" STUB_SIGTERM=exit STUB_GRACEFUL=1 STUB_EXIT=0
expect fail "exits 3 on SIGTERM" "the app exited with 3 on SIGTERM" STUB_SIGTERM=now STUB_GRACEFUL=1 STUB_EXIT=3
expect fail "quits without stopping its server gracefully" "the app did not stop its server gracefully" STUB_SIGTERM=now STUB_GRACEFUL=0 STUB_EXIT=0

# Pre-populate the log with a dead port's login line and verify via a DEBUG trap
# that start_app clears $LOG before spawning the background app (a fake setsid
# cannot widen the race because bash opens >"$log" before execing setsid).
printf 'INFO  logged in as droppen-app on port 1; token expires never\n' >"$TMP/app.log"
cat >"$TMP/assert-empty-before-spawn.sh" <<'SH'
set -T
trap 'case $BASH_COMMAND in
  setsid\ *)
    if [ -s "$LOG" ]; then
      echo "smoke-desktop-linux.test: $LOG still has stale content before setsid" >&2
      exit 1
    fi
    : >"$STALE_CHECK_RAN"
    ;;
esac' DEBUG
SH
before_failed=$FAILED
expect pass "ignores a stale login line in the log" "ok: down on SIGTERM" \
  BASH_ENV="$TMP/assert-empty-before-spawn.sh" STALE_CHECK_RAN="$TMP/stale-check-ran" \
  STUB_SIGTERM=now STUB_GRACEFUL=1 STUB_EXIT=0
if [ "$FAILED" = "$before_failed" ] && [ ! -e "$TMP/stale-check-ran" ]; then
  PASSED=$((PASSED - 1))
  fail "ignores a stale login line in the log: pre-spawn check did not run"
fi

echo "smoke-desktop-linux: $PASSED passed, $FAILED failed"
[ "$FAILED" = 0 ]
