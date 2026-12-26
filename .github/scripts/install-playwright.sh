#!/usr/bin/env bash
# Install Playwright OS dependencies (`install-deps`) and browser binaries
# (`install`) with separate per-phase time limits.
#
#   .github/scripts/install-playwright.sh <browser> [<browser>...]
#
# Why two stages instead of `playwright install --with-deps`:
# - On GitHub's ubuntu-latest runners, `install-deps` downloads ~140 MB from
#   Ubuntu's apt mirrors (`http://azure.archive.ubuntu.com/ubuntu`). When that
#   mirror throttles to a trickle (~30 KB/s), apt's socket timeout never fires
#   and a single `--with-deps` step can burn the entire 18-minute job timeout
#   before browsers are even checked (even on a warm browser cache).
# - Running `install-deps` under `sudo ... timeout` lets `timeout` kill a stuck
#   root `apt-get` process tree cleanly, recover interrupted dpkg state, rotate
#   away from a stalled mirror in `/etc/apt/apt-mirrors.txt`, and retry once
#   while keeping any already-fetched `.deb` files in `/var/cache/apt/archives`.
# - Browser binaries (`install`) then run as the runner user (keeping
#   `~/.cache/ms-playwright` owned by the job user) under their own timeout.
# - On the normal path both stages succeed on attempt 1 with no added delay.
set -euo pipefail

if [ "$#" -lt 1 ]; then
  echo "usage: install-playwright.sh <browser> [<browser>...]" >&2
  exit 2
fi

ROOT=$(cd "$(dirname "$0")/../.." && pwd -P)
PW_BIN="${PLAYWRIGHT_BIN:-$ROOT/e2e/node_modules/.bin/playwright}"
DEPS_TIMEOUT_SECS="${PLAYWRIGHT_DEPS_TIMEOUT_SECS:-120}"
BROWSERS_TIMEOUT_SECS="${PLAYWRIGHT_BROWSERS_TIMEOUT_SECS:-120}"
KILL_AFTER_SECS="${PLAYWRIGHT_KILL_AFTER_SECS:-10}"
APT_MIRRORS_FILE="${PLAYWRIGHT_APT_MIRRORS_FILE:-/etc/apt/apt-mirrors.txt}"
DPKG_BIN="${PLAYWRIGHT_DPKG_BIN:-dpkg}"
TIMEOUT_BIN="${PLAYWRIGHT_TIMEOUT_BIN:-timeout}"

if [ "${PLAYWRIGHT_SUDO+x}" = "x" ]; then
  SUDO_BIN="$PLAYWRIGHT_SUDO"
elif [ "$(id -u)" -eq 0 ]; then
  SUDO_BIN=""
elif command -v sudo >/dev/null 2>&1; then
  SUDO_BIN="sudo"
else
  SUDO_BIN=""
fi

if [ ! -x "$PW_BIN" ]; then
  echo "install-playwright: Playwright CLI not found at $PW_BIN" >&2
  exit 1
fi

run_as_root() {
  if [ -n "$SUDO_BIN" ]; then
    "$SUDO_BIN" env "PATH=$PATH" "$@"
  else
    "$@"
  fi
}

rotate_apt_mirrors() {
  [ -r "$APT_MIRRORS_FILE" ] || return 0
  local mirrors=()
  local line
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line%$'\r'}"
    case "$line" in
      ""|\#*) continue ;;
      *) mirrors+=("$line") ;;
    esac
  done < "$APT_MIRRORS_FILE"

  [ "${#mirrors[@]}" -gt 0 ] || return 0

  local updated=()
  if [ "${#mirrors[@]}" -ge 2 ]; then
    local i
    for ((i = 1; i < ${#mirrors[@]}; i++)); do
      updated+=("${mirrors[$i]}")
    done
    updated+=("${mirrors[0]}")
  elif [[ "${mirrors[0]}" == *azure.archive.ubuntu.com* ]]; then
    updated+=("http://archive.ubuntu.com/ubuntu/" "${mirrors[0]}")
  else
    return 0
  fi

  echo "install-playwright: switching apt mirror from ${mirrors[0]} to ${updated[0]}" >&2
  if [ -n "$SUDO_BIN" ]; then
    printf '%s\n' "${updated[@]}" | "$SUDO_BIN" tee "$APT_MIRRORS_FILE" >/dev/null || true
  else
    printf '%s\n' "${updated[@]}" > "$APT_MIRRORS_FILE" || true
  fi
}

recover_apt_before_retry() {
  if command -v "$DPKG_BIN" >/dev/null 2>&1; then
    run_as_root "$TIMEOUT_BIN" -k "$KILL_AFTER_SECS" 30 "$DPKG_BIN" --configure -a || true
  fi
  rotate_apt_mirrors || true
}

install_deps_once() {
  run_as_root "$TIMEOUT_BIN" -k "$KILL_AFTER_SECS" "$DEPS_TIMEOUT_SECS" "$PW_BIN" install-deps "$@"
}

rc=0
install_deps_once "$@" || rc=$?
if [ "$rc" -ne 0 ]; then
  if [ "$rc" -eq 124 ] || [ "$rc" -eq 137 ]; then
    echo "install-playwright: install-deps timed out after ${DEPS_TIMEOUT_SECS}s (exit $rc); retrying once" >&2
  else
    echo "install-playwright: install-deps failed (exit $rc); retrying once" >&2
  fi
  recover_apt_before_retry
  install_deps_once "$@"
fi

rc=0
"$TIMEOUT_BIN" -k "$KILL_AFTER_SECS" "$BROWSERS_TIMEOUT_SECS" "$PW_BIN" install "$@" || rc=$?
if [ "$rc" -ne 0 ]; then
  if [ "$rc" -eq 124 ] || [ "$rc" -eq 137 ]; then
    echo "install-playwright: browser install timed out after ${BROWSERS_TIMEOUT_SECS}s (exit $rc)" >&2
  fi
  exit "$rc"
fi
