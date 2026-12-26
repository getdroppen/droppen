#!/usr/bin/env bash
# Install Playwright OS deps (`install-deps`) and browsers (`install`) with
# per-phase timeouts and one retry on the apt (`install-deps`) phase.
set -euo pipefail

[ "$#" -ge 1 ] || { echo "usage: install-playwright.sh <browser>..." >&2; exit 2; }
ROOT=$(cd "$(dirname "$0")/../.." && pwd -P)
PATH="$PATH:$ROOT/e2e/node_modules/.bin"
MIRRORS="${PLAYWRIGHT_APT_MIRRORS_FILE:-/etc/apt/apt-mirrors.txt}"

run_root() {
  if command -v sudo >/dev/null 2>&1; then
    sudo env "PATH=$PATH" "$@"
  else
    "$@"
  fi
}

drop_primary_mirror() {
  [ -r "$MIRRORS" ] || return 0
  local rest
  rest=$(awk 'NF && !/[[:space:]]priority:1([[:space:]]|$)/' "$MIRRORS")
  [ -n "$rest" ] || return 0
  [ "$rest" != "$(awk 'NF' "$MIRRORS")" ] || return 0
  echo "install-playwright: dropping priority:1 mirror from $MIRRORS" >&2
  printf '%s\n' "$rest" | run_root tee "$MIRRORS" >/dev/null || true
}

rc=0
run_root timeout -k 10 120 playwright install-deps "$@" || rc=$?
if [ "$rc" -ne 0 ]; then
  echo "install-playwright: install-deps failed (exit $rc); recovering and retrying once" >&2
  command -v dpkg >/dev/null 2>&1 && run_root timeout -k 10 30 dpkg --configure -a || true
  drop_primary_mirror || true
  run_root timeout -k 10 120 playwright install-deps "$@"
fi

timeout -k 10 120 playwright install "$@"
