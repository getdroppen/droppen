#!/usr/bin/env bash
# Unit tests for .github/scripts/apt-install.sh (no network, no sudo).
set -euo pipefail

SCRIPT="$(cd "$(dirname "$0")/../.." && pwd -P)/.github/scripts/apt-install.sh"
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
  cat > "$dir/bin/apt-get" <<'EOF'
#!/usr/bin/env bash
printf 'apt-get %s\n' "$*" >> "$LOG"
if [ "$1" = "install" ] && [ "${FAIL_APT:-0}" -gt 0 ]; then
  n=$(cat "$COUNT"); n=$((n + 1)); echo "$n" > "$COUNT"
  [ "$n" -le "$FAIL_APT" ] && exit "${APT_RC:-124}"
fi
exit 0
EOF
  chmod +x "$dir/bin/"*
  echo 0 > "$dir/count"
  printf 'http://azure.archive.ubuntu.com/ubuntu/\tpriority:1\nhttps://archive.ubuntu.com/ubuntu/\tpriority:2\nhttps://security.ubuntu.com/ubuntu/\tpriority:3\n' > "$dir/mirrors"
}

run_case() {
  local dir="$TMP/$1"; shift
  env LOG="$dir/log" COUNT="$dir/count" APT_MIRRORS_FILE="$dir/mirrors" \
    PATH="$dir/bin:$PATH" "$@" bash "$SCRIPT" mold xvfb
}

# 1. Happy path: 180s timeout, packages unchanged, mirrors & dpkg untouched.
setup_case happy; run_case happy
assert_eq "happy apt calls" $'apt-get update\napt-get install -y --no-install-recommends mold xvfb' "$(grep '^apt-get ' "$TMP/happy/log")"
grep -q '^sudo timeout -k 10 180 ' "$TMP/happy/log" || fail "apt-install needs sudo+180s timeout"
! grep -q '^dpkg ' "$TMP/happy/log" || fail "happy path must not call dpkg"
grep -q 'azure\.archive\.ubuntu\.com' "$TMP/happy/mirrors" || fail "happy path must keep mirrors"

# 2. First attempt times out: dpkg recovery, drop priority:1 mirror, retry succeeds.
setup_case retry; run_case retry FAIL_APT=1 APT_RC=124 2>/dev/null
assert_eq "retry calls" $'apt-get update\napt-get install -y --no-install-recommends mold xvfb\ndpkg --configure -a\napt-get update\napt-get install -y --no-install-recommends mold xvfb' "$(grep -E '^(apt-get|dpkg) ' "$TMP/retry/log")"
! grep -q 'azure\.archive\.ubuntu\.com' "$TMP/retry/mirrors" || fail "priority:1 mirror must be dropped"
assert_eq "remaining mirrors" $'https://archive.ubuntu.com/ubuntu/\tpriority:2\nhttps://security.ubuntu.com/ubuntu/\tpriority:3' "$(cat "$TMP/retry/mirrors")"

# 3. Single priority:1 line is never deleted to an empty file.
setup_case single; printf 'http://azure.archive.ubuntu.com/ubuntu/\tpriority:1\n' > "$TMP/single/mirrors"
run_case single FAIL_APT=1 APT_RC=100 2>/dev/null
assert_eq "single mirror kept" $'http://azure.archive.ubuntu.com/ubuntu/\tpriority:1' "$(cat "$TMP/single/mirrors")"

# 4. Persistent failure stops after one retry and exits non-zero.
setup_case fail2; rc=0; run_case fail2 FAIL_APT=2 APT_RC=42 2>/dev/null || rc=$?
assert_eq "fail2 rc" "42" "$rc"
assert_eq "fail2 attempts" "2" "$(grep -c '^apt-get install ' "$TMP/fail2/log")"

echo "all apt-install tests passed"
