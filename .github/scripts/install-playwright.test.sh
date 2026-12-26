#!/usr/bin/env bash
# Unit tests for .github/scripts/install-playwright.sh (no network, no sudo).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd -P)
SCRIPT="$ROOT/.github/scripts/install-playwright.sh"

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

assert_eq() {
  local label=$1 expected=$2 actual=$3
  if [ "$expected" != "$actual" ]; then
    fail "$label: expected '$expected', got '$actual'"
  fi
}

# 1. Happy path: install-deps succeeds once, install runs once, mirrors untouched.
run_happy() {
  local dir="$TMP/happy"
  mkdir -p "$dir"
  local log="$dir/calls.log"
  local mirrors="$dir/apt-mirrors.txt"
  printf 'http://azure.archive.ubuntu.com/ubuntu/\nhttp://archive.ubuntu.com/ubuntu/\n' > "$mirrors"

  cat > "$dir/fake-pw" <<EOF
#!/usr/bin/env bash
echo "pw \$*" >> "$log"
EOF
  chmod +x "$dir/fake-pw"

  cat > "$dir/fake-dpkg" <<EOF
#!/usr/bin/env bash
echo "dpkg \$*" >> "$log"
EOF
  chmod +x "$dir/fake-dpkg"

  PLAYWRIGHT_BIN="$dir/fake-pw" \
  PLAYWRIGHT_SUDO="" \
  PLAYWRIGHT_DPKG_BIN="$dir/fake-dpkg" \
  PLAYWRIGHT_APT_MIRRORS_FILE="$mirrors" \
  PLAYWRIGHT_DEPS_TIMEOUT_SECS=5 \
  PLAYWRIGHT_BROWSERS_TIMEOUT_SECS=5 \
  PLAYWRIGHT_KILL_AFTER_SECS=1 \
    bash "$SCRIPT" chromium webkit

  local expected=$'pw install-deps chromium webkit\npw install chromium webkit'
  assert_eq "happy calls" "$expected" "$(cat "$log")"
  assert_eq "happy mirror first line" "http://azure.archive.ubuntu.com/ubuntu/" "$(head -n 1 "$mirrors")"
  echo "ok 1 - happy path runs install-deps and install once without touching mirrors or dpkg"
}

# 2. Hung install-deps times out, recovers dpkg, rotates mirrors, retries once and succeeds.
run_deps_timeout_retry() {
  local dir="$TMP/deps-timeout"
  mkdir -p "$dir"
  local log="$dir/calls.log"
  local count_file="$dir/deps-count"
  local mirrors="$dir/apt-mirrors.txt"
  printf 'http://azure.archive.ubuntu.com/ubuntu/\nhttp://archive.ubuntu.com/ubuntu/\n' > "$mirrors"
  echo 0 > "$count_file"

  cat > "$dir/fake-pw" <<EOF
#!/usr/bin/env bash
echo "pw \$*" >> "$log"
if [ "\$1" = "install-deps" ]; then
  n=\$(cat "$count_file")
  n=\$((n + 1))
  echo "\$n" > "$count_file"
  if [ "\$n" -eq 1 ]; then
    sleep 10
  fi
fi
EOF
  chmod +x "$dir/fake-pw"

  cat > "$dir/fake-dpkg" <<EOF
#!/usr/bin/env bash
echo "dpkg \$*" >> "$log"
EOF
  chmod +x "$dir/fake-dpkg"

  PLAYWRIGHT_BIN="$dir/fake-pw" \
  PLAYWRIGHT_SUDO="" \
  PLAYWRIGHT_DPKG_BIN="$dir/fake-dpkg" \
  PLAYWRIGHT_APT_MIRRORS_FILE="$mirrors" \
  PLAYWRIGHT_DEPS_TIMEOUT_SECS=1 \
  PLAYWRIGHT_BROWSERS_TIMEOUT_SECS=5 \
  PLAYWRIGHT_KILL_AFTER_SECS=1 \
    bash "$SCRIPT" chromium webkit 2>"$dir/stderr.log"

  local expected=$'pw install-deps chromium webkit\ndpkg --configure -a\npw install-deps chromium webkit\npw install chromium webkit'
  assert_eq "retry calls" "$expected" "$(cat "$log")"
  assert_eq "rotated mirror first line" "http://archive.ubuntu.com/ubuntu/" "$(head -n 1 "$mirrors")"
  assert_eq "rotated mirror second line" "http://azure.archive.ubuntu.com/ubuntu/" "$(tail -n 1 "$mirrors")"
  grep -q "timed out after 1s" "$dir/stderr.log" || fail "missing timeout log message"
  echo "ok 2 - hung install-deps times out, recovers dpkg, rotates mirrors, and succeeds on retry"
}

# 3. Single azure mirror falls back by prepending archive.ubuntu.com on retry.
run_single_azure_mirror_fallback() {
  local dir="$TMP/single-mirror"
  mkdir -p "$dir"
  local count_file="$dir/deps-count"
  local mirrors="$dir/apt-mirrors.txt"
  printf 'http://azure.archive.ubuntu.com/ubuntu/\n' > "$mirrors"
  echo 0 > "$count_file"

  cat > "$dir/fake-pw" <<EOF
#!/usr/bin/env bash
if [ "\$1" = "install-deps" ]; then
  n=\$(cat "$count_file")
  n=\$((n + 1))
  echo "\$n" > "$count_file"
  if [ "\$n" -eq 1 ]; then
    exit 100
  fi
fi
EOF
  chmod +x "$dir/fake-pw"

  PLAYWRIGHT_BIN="$dir/fake-pw" \
  PLAYWRIGHT_SUDO="" \
  PLAYWRIGHT_DPKG_BIN=/bin/true \
  PLAYWRIGHT_APT_MIRRORS_FILE="$mirrors" \
  PLAYWRIGHT_DEPS_TIMEOUT_SECS=5 \
  PLAYWRIGHT_BROWSERS_TIMEOUT_SECS=5 \
  PLAYWRIGHT_KILL_AFTER_SECS=1 \
    bash "$SCRIPT" chromium 2>/dev/null

  assert_eq "single mirror fallback line 1" "http://archive.ubuntu.com/ubuntu/" "$(sed -n '1p' "$mirrors")"
  assert_eq "single mirror fallback line 2" "http://azure.archive.ubuntu.com/ubuntu/" "$(sed -n '2p' "$mirrors")"
  echo "ok 3 - single azure mirror prepends archive.ubuntu.com on retry"
}

# 4. Persistent install-deps failure stops after 1 retry (2 attempts total) and does not run install.
run_deps_fails_twice() {
  local dir="$TMP/deps-fail2"
  mkdir -p "$dir"
  local log="$dir/calls.log"

  cat > "$dir/fake-pw" <<EOF
#!/usr/bin/env bash
echo "pw \$*" >> "$log"
exit 42
EOF
  chmod +x "$dir/fake-pw"

  local rc=0
  PLAYWRIGHT_BIN="$dir/fake-pw" \
  PLAYWRIGHT_SUDO="" \
  PLAYWRIGHT_DPKG_BIN=/bin/true \
  PLAYWRIGHT_APT_MIRRORS_FILE="$dir/missing" \
  PLAYWRIGHT_DEPS_TIMEOUT_SECS=5 \
  PLAYWRIGHT_BROWSERS_TIMEOUT_SECS=5 \
  PLAYWRIGHT_KILL_AFTER_SECS=1 \
    bash "$SCRIPT" chromium 2>/dev/null || rc=$?

  assert_eq "persistent failure exit code" "42" "$rc"
  local expected=$'pw install-deps chromium\npw install-deps chromium'
  assert_eq "persistent failure calls" "$expected" "$(cat "$log")"
  echo "ok 4 - persistent install-deps failure stops after one retry and skips browser install"
}

# 5. Browser install has its own timeout and does not retry apt.
run_browser_timeout() {
  local dir="$TMP/browser-timeout"
  mkdir -p "$dir"
  local log="$dir/calls.log"

  cat > "$dir/fake-pw" <<EOF
#!/usr/bin/env bash
echo "pw \$*" >> "$log"
if [ "\$1" = "install" ]; then
  sleep 10
fi
EOF
  chmod +x "$dir/fake-pw"

  local rc=0
  PLAYWRIGHT_BIN="$dir/fake-pw" \
  PLAYWRIGHT_SUDO="" \
  PLAYWRIGHT_DPKG_BIN=/bin/true \
  PLAYWRIGHT_APT_MIRRORS_FILE="$dir/missing" \
  PLAYWRIGHT_DEPS_TIMEOUT_SECS=5 \
  PLAYWRIGHT_BROWSERS_TIMEOUT_SECS=1 \
  PLAYWRIGHT_KILL_AFTER_SECS=1 \
    bash "$SCRIPT" chromium 2>"$dir/stderr.log" || rc=$?

  assert_eq "browser timeout exit code" "124" "$rc"
  local expected=$'pw install-deps chromium\npw install chromium'
  assert_eq "browser timeout calls" "$expected" "$(cat "$log")"
  grep -q "browser install timed out after 1s" "$dir/stderr.log" || fail "missing browser timeout message"
  echo "ok 5 - hung browser install fails at its own timeout without re-running install-deps"
}

# 6. Sudo is used only for root steps (install-deps), never for browser install.
run_sudo_scope() {
  local dir="$TMP/sudo-scope"
  mkdir -p "$dir"
  local log="$dir/calls.log"

  cat > "$dir/fake-sudo" <<EOF
#!/usr/bin/env bash
echo "sudo \$*" >> "$log"
shift # env
shift # PATH=...
exec "\$@"
EOF
  chmod +x "$dir/fake-sudo"

  cat > "$dir/fake-pw" <<EOF
#!/usr/bin/env bash
echo "pw \$*" >> "$log"
EOF
  chmod +x "$dir/fake-pw"

  PLAYWRIGHT_BIN="$dir/fake-pw" \
  PLAYWRIGHT_SUDO="$dir/fake-sudo" \
  PLAYWRIGHT_DPKG_BIN=/bin/true \
  PLAYWRIGHT_APT_MIRRORS_FILE="$dir/missing" \
  PLAYWRIGHT_DEPS_TIMEOUT_SECS=5 \
  PLAYWRIGHT_BROWSERS_TIMEOUT_SECS=5 \
  PLAYWRIGHT_KILL_AFTER_SECS=1 \
    bash "$SCRIPT" chromium

  grep -q "^sudo env PATH=.* install-deps chromium$" "$log" || fail "install-deps must run under sudo"
  ! grep -q "^sudo .* install chromium$" "$log" || fail "browser install must not run under sudo"
  grep -q "^pw install chromium$" "$log" || fail "browser install must run as current user"
  echo "ok 6 - sudo wraps install-deps only, leaving browser cache owned by runner user"
}

run_happy
run_deps_timeout_retry
run_single_azure_mirror_fallback
run_deps_fails_twice
run_browser_timeout
run_sudo_scope
echo "all install-playwright tests passed"
