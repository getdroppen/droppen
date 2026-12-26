#!/usr/bin/env bash
# Run an apt-backed install with a per-attempt timeout and one retry after
# recovering dpkg and dropping the priority:1 mirror from apt-mirrors.txt.
#   apt-install.sh [--timeout <secs>] <pkg>...
#   apt-install.sh [--timeout <secs>] --run <cmd> [<arg>...]
set -euo pipefail

TIMEOUT=180
MODE=apt
while [ "$#" -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT=${2:?--timeout needs seconds}; shift 2 ;;
    --run) MODE=run; shift; break ;;
    *) break ;;
  esac
done
[ "$#" -ge 1 ] || { echo "usage: apt-install.sh [--timeout <secs>] (<pkg>... | --run <cmd>...)" >&2; exit 2; }
MIRRORS="${APT_MIRRORS_FILE:-/etc/apt/apt-mirrors.txt}"

run_root() {
  if command -v sudo >/dev/null 2>&1; then sudo env "PATH=$PATH" "$@"; else "$@"; fi
}

drop_primary_mirror() {
  [ -r "$MIRRORS" ] || return 0
  local rest
  rest=$(awk 'NF && !/[[:space:]]priority:1([[:space:]]|$)/' "$MIRRORS")
  [ -n "$rest" ] && [ "$rest" != "$(awk 'NF' "$MIRRORS")" ] || return 0
  echo "apt-install: dropping priority:1 mirror from $MIRRORS" >&2
  printf '%s\n' "$rest" | run_root tee "$MIRRORS" >/dev/null || true
}

run_once() {
  if [ "$MODE" = run ]; then
    run_root timeout -k 10 "$TIMEOUT" "$@"
  else
    run_root timeout -k 10 "$TIMEOUT" bash -c 'DEBIAN_FRONTEND=noninteractive apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@"' _ "$@"
  fi
}

rc=0
run_once "$@" || rc=$?
if [ "$rc" -ne 0 ]; then
  echo "apt-install: failed (exit $rc); recovering and retrying once" >&2
  command -v dpkg >/dev/null 2>&1 && run_root timeout -k 10 30 dpkg --configure -a || true
  drop_primary_mirror || true
  run_once "$@"
fi
