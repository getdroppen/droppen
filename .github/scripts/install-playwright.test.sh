#!/usr/bin/env bash
# Unit tests for .github/scripts/install-playwright.sh (no network, no sudo).
set -euo pipefail

SCRIPT="$(cd "$(dirname "$0")/../.." && pwd -P)/.github/scripts/install-playwright.sh"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
assert_eq() { [ "$2" = "$3" ] || fail "$1: expected '$2', got '$3'"; }

setup_case() {
  local dir="$TMP/$1"
  mkdir -p "$dir/bin"
  cat > "$dir/bin/sudo" <<'EOF'
#!/usr/bin/env bash
shift 2; printf 'sudo %s\n' "$*" >> "$LOG"; exec "$@"
EOF
  cat > "$dir/bin/timeout" <<'EOF'
#!/usr/bin/env bash
printf 'timeout %s %s %s %s\n' "$1" "$2" "$3" "$4" >> "$LOG"; shift 3; exec "$@"
EOF
  cat > "$dir/bin/dpkg" <<'EOF'
#!/usr/bin/env bash
printf 'dpkg %s\n' "$*" >> "$LOG"
EOF
  cat > "$dir/bin/playwright" <<'EOF'
#!/usr/bin/env bash
printf 'pw %s\n' "$*" >> "$LOG"
if [ "$1" = "install-deps" ] && [ "${FAIL_DEPS:-0}" -gt 0 ]; then
  n=$(cat "$COUNT"); n=$((n + 1)); echo "$n" > "$COUNT"
  [ "$n" -le "$FAIL_DEPS" ] && exit "${DEPS_RC:-124}"
fi
[ "$1" = "install" ] && [ "${INSTALL_RC:-0}" -ne 0 ] && exit "$INSTALL_RC"
exit 0
EOF
  chmod +x "$dir/bin/"*
  echo 0 > "$dir/count"
  printf 'http://azure.archive.ubuntu.com/ubuntu/\tpriority:1\nhttps://archive.ubuntu.com/ubuntu/\tpriority:2\nhttps://security.ubuntu.com/ubuntu/\tpriority:3\n' > "$dir/mirrors"
}

run_case() {
  local dir="$TMP/$1"; shift
  env LOG="$dir/log" COUNT="$dir/count" PLAYWRIGHT_APT_MIRRORS_FILE="$dir/mirrors" \
    PATH="$dir/bin:$PATH" "$@" bash "$SCRIPT" chromium webkit
}

# 1. Happy path: sudo only on install-deps, mirrors & dpkg untouched.
setup_case happy; run_case happy
assert_eq "happy pw calls" $'pw install-deps chromium webkit\npw install chromium webkit' "$(grep '^pw ' "$TMP/happy/log")"
grep -q '^sudo timeout -k 10 120 playwright install-deps' "$TMP/happy/log" || fail "install-deps needs sudo+timeout"
! grep -q '^sudo .* playwright install ' "$TMP/happy/log" || fail "install must not use sudo"
! grep -q '^dpkg ' "$TMP/happy/log" || fail "happy path must not call dpkg"
grep -q 'azure\.archive\.ubuntu\.com' "$TMP/happy/mirrors" || fail "happy path must keep mirrors"

# 2. Timeout on install-deps: dpkg recovery, drop priority:1 mirror, retry once.
setup_case retry; run_case retry FAIL_DEPS=1 DEPS_RC=124 2>/dev/null
assert_eq "retry calls" $'pw install-deps chromium webkit\ndpkg --configure -a\npw install-deps chromium webkit\npw install chromium webkit' "$(grep -E '^(pw|dpkg) ' "$TMP/retry/log")"
! grep -q 'azure\.archive\.ubuntu\.com' "$TMP/retry/mirrors" || fail "priority:1 mirror must be dropped"
assert_eq "remaining mirrors" $'https://archive.ubuntu.com/ubuntu/\tpriority:2\nhttps://security.ubuntu.com/ubuntu/\tpriority:3' "$(cat "$TMP/retry/mirrors")"

# 3. Single priority:1 line is never deleted to an empty file.
setup_case single; printf 'http://azure.archive.ubuntu.com/ubuntu/\tpriority:1\n' > "$TMP/single/mirrors"
run_case single FAIL_DEPS=1 DEPS_RC=100 2>/dev/null
assert_eq "single mirror kept" $'http://azure.archive.ubuntu.com/ubuntu/\tpriority:1' "$(cat "$TMP/single/mirrors")"

# 4. Persistent install-deps failure stops after 1 retry; install timeout skips deps retry.
setup_case fail2; rc=0; run_case fail2 FAIL_DEPS=2 DEPS_RC=42 2>/dev/null || rc=$?
assert_eq "fail2 rc" "42" "$rc"
assert_eq "fail2 calls" $'pw install-deps chromium webkit\npw install-deps chromium webkit' "$(grep '^pw ' "$TMP/fail2/log")"

setup_case btimeout; rc=0; run_case btimeout INSTALL_RC=124 2>/dev/null || rc=$?
assert_eq "browser timeout rc" "124" "$rc"
assert_eq "browser timeout calls" $'pw install-deps chromium webkit\npw install chromium webkit' "$(grep '^pw ' "$TMP/btimeout/log")"

echo "all install-playwright tests passed"
