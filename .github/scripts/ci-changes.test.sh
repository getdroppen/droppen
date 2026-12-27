#!/usr/bin/env bash
# Tests for ci-changes.sh, the map from a change set to the jobs of
# .github/workflows/ci.yml: `bash .github/scripts/ci-changes.test.sh`.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
DETECT=$HERE/ci-changes.sh
CI=$HERE/../workflows/ci.yml
TMP=$(mktemp -d "${TMPDIR:-/tmp}/ci-changes-test.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
PASSED=0
FAILED=0
ok() { PASSED=$((PASSED + 1)); }
fail() { FAILED=$((FAILED + 1)); echo "FAIL: $*" >&2; }

# Every area, in the order the script writes them.
ALL="web web_tests ui_audit web_reproducible server fs_guard_macos release_tooling desktop_core update_signer"

want() { # the areas that are true ("all" for every one): the lines the script must write
  local area on
  [ "$*" = all ] && set -- $ALL
  for area in $ALL; do
    on=false
    case " $* " in *" $area "*) on=true ;; esac
    echo "$area=$on"
  done
}

check() { # description, the output, the areas that must be true
  local what=$1 got=$2 expected
  shift 2
  expected=$(want "$@")
  [ "$got" = "$expected" ] && ok || fail "$what: got [$(echo $got)], want [$(echo $expected)]"
}

detect() { # the paths, one per line; runs the script on them
  printf '%s\n' "$1" > "$TMP/paths"
  GITHUB_OUTPUT= bash "$DETECT" --paths "$TMP/paths" 2>/dev/null
}

expect() { # description, the paths (one per line), the areas that must be true
  local what=$1 paths=$2 got
  shift 2
  got=$(detect "$paths") || { fail "$what: exit $?"; return 0; }
  check "$what" "$got" "$@"
}

# What a path runs. fs-guard-macos runs for the ACP file guard, the file
# tools' requests it judges, the state paths it guards and the hosted MCP
# servers' process handling, and for their crates' manifests; not for the root
# Cargo.toml or Cargo.lock (macos-nightly.yml runs it every day, whatever
# changed), nor for the providers that only wire the guard in.
expect "the lock file" "Cargo.lock" server
expect "the root manifest" "Cargo.toml" server desktop_core
expect "the ACP file guard" "crates/droppen-acp/src/client.rs" server fs_guard_macos
expect "the ACP file guard, split" "crates/droppen-acp/src/client/fs_guard.rs" server fs_guard_macos
expect "the ACP file guard's tests" "crates/droppen-acp/src/client/tests.rs" server fs_guard_macos
expect "the file tools' requests" "crates/droppen-acp/src/protocol.rs" server fs_guard_macos
expect "the ACP crate's manifest" "crates/droppen-acp/Cargo.toml" server fs_guard_macos
expect "the instance's paths" "crates/droppen-instance/src/paths.rs" server fs_guard_macos
expect "the hosted MCP servers" "crates/droppen-drive/src/mcp/host.rs" server fs_guard_macos
expect "the hosted MCP servers, split" "crates/droppen-drive/src/mcp/host/stdout.rs" server fs_guard_macos
expect "process handling" "crates/droppen-base/src/procs.rs" server fs_guard_macos
expect "the base crate's manifest" "crates/droppen-base/Cargo.toml" server fs_guard_macos
expect "the ACP crate elsewhere" "crates/droppen-acp/src/launch.rs" server
expect "the ACP provider" "crates/droppen-provider-acp/src/spawn.rs" server
expect "the web app" "web/src/main.tsx" web web_tests ui_audit web_reproducible
expect "the voice upload both sides pin" "crates/droppen-server/src/api/voice_transcribe/contract-request.multipart" web_tests server
expect "the server's side of it" "crates/droppen-server/src/api/voice_transcribe/contract_tests.rs" server
expect "prose the jobs never read" "README.md" ""
expect "the static host's rules the cloud build is tested by" "e2e/server/static.mjs" web_tests
expect "a doc the security page cites" "docs/ci-security.md" web_tests
expect "the install guide read by install.test.mjs" "docs/install.md" web_tests web_reproducible
expect "the enroll timeout message read by install.test.mjs" "crates/droppen-agent/src/enroll.rs" web web_reproducible server
expect "prose and the lock file" "README.md
Cargo.lock" server
expect "the lock file and the file guard" "Cargo.lock
crates/droppen-acp/src/client.rs" server fs_guard_macos
expect "what publishes a DMG" "scripts/dmg-ticket.mjs" web_reproducible
expect "what the release scripts share" "scripts/release-lib.sh" web_reproducible release_tooling
expect "the pins' script" "scripts/update-release-tool-pins.sh" release_tooling
expect "what builds the Mac app" "desktop/build.sh" release_tooling desktop_core
expect "the updater's signer" "desktop/update-signer/src/main.rs" desktop_core update_signer
expect "what runs it" "desktop/update-signer/sign.mjs" desktop_core update_signer
expect "its lock file" "desktop/update-signer/Cargo.lock" desktop_core update_signer
expect "the desktop app" "desktop/src-tauri/src/lib.rs" desktop_core

# Anything it cannot place runs every job.
expect "a workflow" ".github/workflows/ci.yml" all
expect "a path no rule knows" "tools/new.sh" all
expect "an empty diff" "" all

# Only a pull request's own diff narrows anything.
run_event() { # event, base, head; runs the script as the workflow does, from $PWD
  GITHUB_OUTPUT="$TMP/output" DROPPEN_CI_EVENT_NAME=$1 DROPPEN_CI_BASE_SHA=$2 DROPPEN_CI_HEAD_SHA=$3 \
    bash "$DETECT" 2>/dev/null
}
for event in push workflow_dispatch schedule; do
  check "a $event" "$(run_event "$event" "" "")" all
done

repo=$TMP/repo
git -c init.defaultBranch=main init -q "$repo"
g() { git -C "$repo" -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false "$@"; }
echo base > "$repo/README.md"
g add README.md && g commit -qm base
base=$(g rev-parse HEAD)
echo lock > "$repo/Cargo.lock"
g add Cargo.lock && g commit -qm head
head=$(g rev-parse HEAD)
: > "$TMP/output"
got=$(cd "$repo" && run_event pull_request "$base" "$head")
check "a pull request's diff" "$got" server
check "a pull request's diff, as \$GITHUB_OUTPUT" "$(cat "$TMP/output")" server
check "a pull request whose base is not there" "$(cd "$repo" && run_event pull_request 1111111111111111111111111111111111111111 "$head")" all
check "a pull request without its commits" "$(cd "$repo" && run_event pull_request "" "")" all

# ci.yml reads exactly the areas the script writes: an area it reads and the
# script never writes would run its job every time, unseen.
read_by_ci=$(grep -o 'steps\.detect\.outputs\.[a-z_]*' "$CI" | sed 's/.*\.//' | sort -u | tr '\n' ' ')
used_by_ci=$(grep -o 'needs\.changes\.outputs\.[a-z_]*' "$CI" | sed 's/.*\.//' | sort -u | tr '\n' ' ')
written=$(printf '%s\n' $ALL | sort | tr '\n' ' ')
[ "$read_by_ci" = "$written" ] && ok || fail "ci.yml's changes job reads [$read_by_ci], the script writes [$written]"
[ "$used_by_ci" = "$written" ] && ok || fail "ci.yml's jobs use [$used_by_ci], the script writes [$written]"

GITHUB_OUTPUT= bash "$DETECT" --paths >/dev/null 2>&1 && fail "--paths without a file: exit 0" || ok
GITHUB_OUTPUT= bash "$DETECT" --other >/dev/null 2>&1 && fail "an unknown argument: exit 0" || ok

echo "ci-changes: $PASSED passed, $FAILED failed"
[ "$FAILED" = 0 ]
