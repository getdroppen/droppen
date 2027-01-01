#!/usr/bin/env bash
# The checks only a Mac can make, one per call:
#
#   mac-checks.sh web-reproducible <web-dist.tar> <sha256> <web-site.tar> <sha256>
#       the web app and the site's build of it, built here, are the Linux
#       builds in those two artifacts, every file byte for byte
#       (docs/web-integrity.md)
#   mac-checks.sh install-launchd [<server tar> <sha256>]
#       scripts/install.sh with a real launchd service: install, open a
#       terminal, uninstall (scripts/install-service.test.mjs), with the
#       server in that artifact, or with a debug build of this commit
#   mac-checks.sh fs-guard
#       the ACP file guard and transcript move tests, and the hosted MCP servers' process tests
#
# release.yml runs all three at the end of `mac-build`, after the last upload,
# and in `mac-checks` when a failure is tried again; macos-checks.yml runs
# them by hand. No pull request does: hosted Macs are scarce.
#
# A check works in $RUNNER_TEMP/mac-checks, on a checkout and a target
# directory of its own, and on copies: it writes to nothing it was given.
#
# A failure ends with an ::error:: that names the check and what it was
# doing. A job that never got a Mac has no such line, nor any other.
set -euo pipefail

CHECK=${1:-}
ROOT=$(cd "$(dirname "$0")/../.." && pwd -P)
WORK=${RUNNER_TEMP:-${TMPDIR:-/tmp}}/mac-checks
SRC=$WORK/src

usage() { sed -n '4,13p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }
case "$CHECK:$#" in
  web-reproducible:5 | install-launchd:1 | install-launchd:3 | fs-guard:1) shift ;;
  *) usage ;;
esac

doing=starting
trap 'status=$?; [ "$status" = 0 ] || echo "::error title=$CHECK failed on macOS::$CHECK failed on macOS while $doing (exit $status)"' EXIT
step() { doing=$1; echo "== $CHECK: $doing =="; }
die() { echo "mac-checks: $*" >&2; exit 1; }

[ "$(uname -s)" = Darwin ] || die "$CHECK needs a Mac"

step "making a checkout of its own"
mkdir -p "$WORK"
[ -e "$SRC/.git" ] || git -C "$ROOT" worktree add --quiet --detach "$SRC" HEAD
[ "$(git -C "$SRC" rev-parse HEAD)" = "$(git -C "$ROOT" rev-parse HEAD)" ] || die "$SRC is not at this commit"
df -h "$WORK" | tail -n 1

# The Node the web app is built and the installer tested with everywhere else.
use_node() {
  step "looking for Node $(cat "$SRC/.nvmrc")"
  [ "$(node --version)" = "v$(cat "$SRC/.nvmrc")" ] || die "this is Node $(node --version)"
}

# The Rust a release is built with, from the workflow that builds it.
use_rust() {
  RUST=$(sed -n 's/^  RUST_TOOLCHAIN: "\([0-9.]*\)"$/\1/p' "$SRC/.github/workflows/release.yml")
  [ -n "$RUST" ] || die "no RUST_TOOLCHAIN in release.yml"
  step "installing Rust $RUST"
  rustup toolchain install "$RUST" --profile minimal --no-self-update
  export CARGO_TARGET_DIR="$WORK/target" CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only
}

# An artifact, only if it is the file its job put out.
unpack() { "$ROOT/.github/scripts/unpack-artifact.sh" "$@"; }

# APFS has its own directory order, and esbuild, rollup and Tailwind other
# native binaries here.
web_reproducible() { # web-dist.tar, sha256, web-site.tar, sha256
  local pnpm
  step "unpacking the Linux builds"
  unpack "$1" "$2" "$WORK/linux/web" '^dist(/[^/]+)*$'
  unpack "$3" "$4" "$WORK/linux/site" '^dist(/[^/]+)*$'
  use_node
  cd "$SRC"
  node scripts/web-manifest.mjs "$WORK/linux/web/dist" --site "$WORK/linux/site/dist" --commit "$(git rev-parse HEAD)" --out "$WORK/linux/web-manifest.json"
  pnpm=$(sed -n 's/.*"packageManager": *"pnpm@\([^"]*\)".*/\1/p' package.json)
  # npm takes `pnpm@` for whatever is newest.
  [[ "$pnpm" =~ ^[0-9]+\.[0-9]+\.[0-9]+ ]] || die "package.json's packageManager pins no pnpm version ('$pnpm')"
  step "installing pnpm $pnpm and the web app's packages"
  npm install --silent --no-fund --no-audit --prefix "$WORK/pnpm" "pnpm@$pnpm"
  export PATH="$WORK/pnpm/node_modules/.bin:$PATH" TZ=UTC
  SOURCE_DATE_EPOCH=$(git log -1 --format=%ct); export SOURCE_DATE_EPOCH
  pnpm install --frozen-lockfile --filter "@droppen/web..."
  step "building the web app"
  pnpm --filter @droppen/web build
  step "building the site"
  DROPPEN_WEB_MODE=cloud DROPPEN_WEB_ROLE=site pnpm --filter @droppen/web build --outDir "$WORK/site"
  step "comparing both builds with the Linux ones"
  node scripts/web-manifest.mjs web/dist --site "$WORK/site" --check "$WORK/linux/web-manifest.json"
}

# It installs a service for this account and removes this account's Droppen
# data when it is done (never data it found: it refuses to start then).
install_launchd() { # [server tar, sha256]
  local server
  [ "${GITHUB_ACTIONS:-}" = true ] || die "install-launchd installs a real service for this account: on a throwaway runner only"
  use_node
  cd "$SRC"
  if [ $# = 2 ]; then
    step "unpacking the server"
    unpack "$1" "$2" "$WORK/server" '^aarch64-apple-darwin(/droppen-server)?$'
    server=$WORK/server/aarch64-apple-darwin/droppen-server
    chmod 755 "$server"
  else
    use_rust
    step "building a debug server"
    DROPPEN_ALLOW_MISSING_WEB_DIST=1 cargo "+$RUST" build --locked -p droppen-server
    server=$CARGO_TARGET_DIR/debug/droppen-server
  fi
  step "looking for this account's launchd session"
  launchctl print "gui/$(id -u)" >/dev/null
  step "installing, using and uninstalling the service"
  DROPPEN_REAL_SERVICE=launchd DROPPEN_TEST_BIN="$server" node --test scripts/install-service.test.mjs
}

# The ACP file guard: a state directory has a second name on macOS (its
# firmlink under /System/Volumes/Data) and /dev/fd/N is a regular file dup'ing
# this process's descriptor; the server job, on Linux, can show neither. The
# hosted MCP servers' process handling has calls of macOS's own too (a process
# group's members, their environment through KERN_PROCARGS2, the boot time).
#
# This is the only place these run on a Mac before a release is signed. cargo
# says ok when a filter finds no test, so each test named here has to be among
# those that passed: every one of the guard's, and for the other two crates,
# whose modules run whole, the ones that mean most on macOS.
GUARD_TESTS=(
  client::fs_guard::tests::the_file_tools_never_reach_droppens_own_state
  client::fs_guard::tests::another_name_for_a_state_directory_or_a_descriptor_is_refused
  client::fs_guard::tests::a_firmlink_or_a_descriptor_of_a_state_file_is_refused_on_macos
  client::fs_guard::tests::an_open_file_says_where_it_really_is
  client::fs_guard::tests::a_fifo_is_refused_without_waiting_for_its_other_end
  client::fs_guard::tests::a_swap_between_judging_and_opening_is_caught_once_open
  client::fs_guard::tests::only_the_uploads_are_reached_even_from_a_state_directory_itself
  client::fs_guard::tests::a_state_file_made_after_the_look_is_refused_through_a_new_link_at_once
  store::tests::archive_file_refuses_to_overwrite_existing_archived_file
  store::tests::unarchive_file_refuses_to_overwrite_existing_active_file
  store::tests::archive_and_unarchive_complete_when_destination_is_same_hard_linked_file
  store::tests::fallback_move_refuses_different_existing_destination_in_both_directions
  store::tests::fallback_move_completes_when_destination_is_same_hard_linked_file_in_both_directions
  store::tests::fallback_move_keeps_both_files_when_source_unlink_fails_and_source_remains
  store::tests::fallback_move_handles_unlink_not_found_and_unlink_error_after_removal
  store::tests::noreplace_unsupported_classifies_all_four_os_errors
)
PROCS_TESTS=(
  procs::tests::a_process_is_dated_by_the_wall_clock
  procs::tests::a_group_is_told_by_a_marker_its_members_were_started_with
)
HOSTED_TESTS=(
  mcp::host::tests::the_next_start_stops_what_a_crash_left_and_nothing_else
)
fs_guard() {
  use_rust
  cd "$SRC"
  step "building and running the ACP file guard and transcript move tests"
  crate_tests droppen-acp "${GUARD_TESTS[@]}"
  passed droppen-acp "${GUARD_TESTS[@]}"
  step "building and running the process handling's tests"
  crate_tests droppen-base procs::
  passed droppen-base "${PROCS_TESTS[@]}"
  step "building and running the hosted MCP servers' process tests"
  crate_tests droppen-drive mcp::host::tests::
  passed droppen-drive "${HOSTED_TESTS[@]}"
}
crate_tests() { # crate, filters...
  cargo "+$RUST" test --locked -p "$1" --lib -- "${@:2}" 2>&1 | tee "$WORK/$1.log"
}
passed() { # crate, tests...
  local name
  for name in "${@:2}"; do
    grep -qxF "test $name ... ok" "$WORK/$1.log" || die "$name of $1 did not run and pass: renamed, moved, or not built on macOS?"
  done
}

case "$CHECK" in
  web-reproducible) web_reproducible "$@" ;;
  install-launchd) install_launchd "$@" ;;
  fs-guard) fs_guard ;;
esac
echo "$CHECK passed on macOS"
