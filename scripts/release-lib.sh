# shellcheck shell=bash
# What every release script shares: the say/die/usage lines, the free-space
# guard and its process-group cleanup, the watched long step, the rustup
# targets, and the pnpm shim and web environment.
# Sourced by desktop/build.sh, scripts/release-public.sh, desktop/notarise.sh,
# desktop/updater-artifacts.sh and scripts/publish-release.sh; not run on its
# own.
#
# A caller sets RELEASE_DIE_NAME before sourcing (the prefix its error lines
# have always carried), and the globals the functions it uses read: WORK,
# MIN_FREE_GB, KEEP_WORK, WATCHED (and LINUX_PID, for the Linux build),
# TARGETS, SRC, COMMIT_TIME. Every function prints, exits and returns exactly
# as the copy it replaces did.
#
# release.yml also runs the steps that only read and repack what a Mac built
# on Linux (its stage, desktop, verify and publish jobs); on_mac, lipo,
# plist_value and builder_home are where the two differ.

say() { printf '\n== %s\n' "$*"; }

die() { printf '%s: %s\n' "$RELEASE_DIE_NAME" "$*" >&2; exit 1; }

# The usage text: the comment block at the top of the script, from its second
# line to the line matching $1 (which is dropped), without the leading "# ".
release_usage() { sed -n "2,${1:-/^set -euo/}p" "$0" | sed '$d' | sed 's/^# \{0,1\}//' >&2; exit 2; }

on_mac() { [ "$(uname -s)" = Darwin ]; }

# Off a Mac, `lipo` is LLVM's, which takes the options used here (-create,
# -thin, -archs, -info, -verify_arch) and writes the same bytes. release.yml
# takes it from .github/release-tools.lock; nothing else stands in for it.
# (Its -archs ends in a space, Apple's does not.)
if ! on_mac; then
  lipo() { if [ "${1:-}" = -archs ]; then llvm-lipo "$@" | sed 's/ $//'; else llvm-lipo "$@"; fi; }
fi

# A top-level value of a property list, by the key's whole name (true or false
# for a boolean); fails when there is none.
plist_value() { # file, key
  if on_mac; then
    plutil -extract "${2//./\\.}" raw "$1"
  else
    python3 -I -c '
import plistlib, sys
with open(sys.argv[1], "rb") as f:
    value = plistlib.load(f).get(sys.argv[2])
if value is None:
    sys.exit(f"{sys.argv[1]} has no {sys.argv[2]}")
print(str(value).lower() if isinstance(value, bool) else value)
' "$1" "$2"
  fi
}

# The first builder's home directory that file $1 still names, or nothing:
# this machine's, and those of GitHub's macOS and Linux runners, because the
# job that checks a program may not be the kind of machine that built it.
builder_home() {
  local home
  # (No home, or `/`, is nobody's: it would be in every file.)
  for home in "${HOME%/}/" /Users/runner/ /home/runner/; do
    [ "$home" != / ] || continue
    if LC_ALL=C grep -aqF "$home" "$1"; then
      printf '%s\n' "$home"
      return 0
    fi
  done
}

# Whether program $1 is, by its own text, version $2 built from commit $3 of
# repository $4: `<version>+g<short commit>`, as the server is built to say.
# For a program this machine cannot run. The commit is compared as a commit:
# git's short form is as long as the clone that made it needed. What follows
# it in the file may look like more of it, so what counts is how far it is
# this commit, and whether that much of it names this commit alone.
names_commit() { # file, version, commit, repository
  local text n
  while IFS= read -r text; do
    n=40
    while [ "$n" -ge 7 ] && [ "${text:0:n}" != "${3:0:n}" ]; do n=$((n - 1)); done
    [ "$n" -ge 7 ] || continue
    [ "$(git -C "$4" rev-parse --verify --quiet "${3:0:n}^{commit}" 2>/dev/null)" != "$3" ] || return 0
  done < <(LC_ALL=C grep -aoE "${2//./\\.}\+g[0-9a-f]{7,40}" "$1" | sed 's/^.*+g//' | LC_ALL=C sort -u)
  return 1
}

free_gb() { df -Pk "$1" | awk 'NR == 2 { print int($4 / 1048576) }'; }

# At exit: stop the long steps this script started — the watched one, by its
# process group's id WATCHED; release-public's Linux build, LINUX_PID; each
# only while it runs — then remove the scratch directory unless KEEP_WORK says
# to keep it.
cleanup() {
  local status=$?
  if [ -n "${WATCHED:-}" ] && kill -0 "$WATCHED" 2>/dev/null; then kill -TERM -- "-$WATCHED" 2>/dev/null || kill -TERM "$WATCHED" 2>/dev/null || true; fi
  if [ -n "${LINUX_PID:-}" ] && kill -0 "$LINUX_PID" 2>/dev/null; then
    kill -TERM -- "-$LINUX_PID" 2>/dev/null || kill -TERM "$LINUX_PID" 2>/dev/null || true
    wait "$LINUX_PID" 2>/dev/null || true
  fi
  if [ "$KEEP_WORK" = 1 ]; then
    echo "kept the build directory: $WORK" >&2
  else
    rm -rf "$WORK"
  fi
  exit "$status"
}

# Run a long step in its own process group (the caller's `set -m`), and stop
# that group (by its id) if the volume falls under the floor: other builds
# share this disk. RELEASE_WATCH_NICE=1 nices the step, as build.sh's builds
# have always done.
run_watched() {
  if [ "${RELEASE_WATCH_NICE:-0}" = 1 ]; then
    nice -n 10 "$@" &
  else
    "$@" &
  fi
  WATCHED=$!
  while kill -0 "$WATCHED" 2>/dev/null; do
    if [ "$(free_gb "$WORK")" -lt "$MIN_FREE_GB" ]; then
      echo "free space fell below ${MIN_FREE_GB} GB; stopping this step (process group $WATCHED)" >&2
      kill -TERM -- "-$WATCHED" 2>/dev/null || kill -TERM "$WATCHED" 2>/dev/null || true
      wait "$WATCHED" 2>/dev/null || true
      WATCHED=
      return 1
    fi
    sleep 5
  done
  local status=0
  wait "$WATCHED" || status=$?
  WATCHED=
  return "$status"
}

# The rust targets a macOS build needs, installed if missing, under the step
# title both callers printed.
install_rust_targets() {
  say "rust targets"
  local installed target
  installed=$(rustup target list --installed)
  for target in "$@"; do
    grep -qx "$target" <<<"$installed" || rustup target add "$target"
  done
}

# The pnpm the package manager field pins, when the caller's is not that one,
# and the environment a web build runs in: the shim first on PATH and a
# reproducible timestamp. Sets the globals PNPM_VERSION and web_env.
pnpm_web_env() { # the exported ref (its package.json names the pnpm)
  PNPM_VERSION=$(sed -n 's/.*"packageManager": *"pnpm@\([^"]*\)".*/\1/p' "$1/package.json")
  mkdir -p "$WORK/shims"
  if ! command -v pnpm >/dev/null || [ "$(pnpm --version 2>/dev/null)" != "$PNPM_VERSION" ]; then
    printf '#!/bin/sh\nexec npx -y pnpm@%s "$@"\n' "$PNPM_VERSION" > "$WORK/shims/pnpm"
    chmod +x "$WORK/shims/pnpm"
  fi
  web_env=(env PATH="$WORK/shims:$PATH" SOURCE_DATE_EPOCH="$COMMIT_TIME")
}
