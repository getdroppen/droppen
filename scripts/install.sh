#!/bin/sh
# Droppen server installer for macOS and Linux: https://github.com/getdroppen/droppen
#
# This installs the Droppen server, to run in the background or on a device
# with no screen. For everyday use on a Mac the Droppen desktop App, on the
# same releases page, is the recommended way.
#
#   curl -fsSL https://droppen.app/install.sh | sh                          install or upgrade
#   curl -fsSL https://droppen.app/install.sh | DROPPEN_CODE=<code> sh      ... and join your account
#   curl -fsSL https://droppen.app/install.sh | sh -s -- --code -           (the same, typing the code)
#   curl -fsSL https://droppen.app/install.sh | sh -s -- --system           Linux: a system service
#   curl -fsSL https://droppen.app/install.sh | sh -s -- --uninstall        uninstall (stops running sessions, keeps your data)
#
# What it does, for the user who runs it:
#   1. downloads the latest release (or $DROPPEN_VERSION) for this OS and CPU from
#      github.com/getdroppen/droppen/releases over https, and checks it against
#      the release's checksums: SHA256SUMS-server, whose signature it checks
#      with the release key written below (SUMS_KEY) and openssl, once that
#      key is set; until then, SHA256SUMS;
#   2. creates the first account for the server's local page (you choose the
#      password; without a terminal one is generated and shown once, or saved
#      to a file only you can read when nobody is watching the output);
#   3. with a one-time code from my.droppen.app (my devices → add a device,
#      choose a device that runs AI if it asks, then show a one-time code),
#      joins this device to your Droppen account (`droppen agent enroll`), so
#      it can be used from my.droppen.app with no browser here at all;
#   4. installs the server to ~/.local/share/remote-hand/bin/remote-hand-server,
#      with the command `droppen` beside it (a link to the same file),
#      and runs it as a service on 127.0.0.1:8700 or the next free port,
#      restarted if it stops: a launchd user agent (app.droppen.server) on macOS,
#      a systemd user service (droppen.service) on Linux, or — with --system
#      and sudo — a system service that starts at boot and runs as you;
#   5. waits until its own server answers and refuses visitors without a login,
#      then opens the local page when there is a screen to open it on (macOS,
#      or a Linux desktop) and nothing to enrol.
#
# Steps 2 and 3 run the downloaded server before it replaces the installed
# one, so a step that fails leaves the device as it was. Running it again
# upgrades in place and keeps your data. It never touches a Droppen
# (remote-hand) server it did not install itself: it lists what it found and
# leaves it alone. It does not run as root: the server runs AI agents and
# shells as the user it runs as.
#
# The code is a one-time secret. Give it in DROPPEN_CODE, or type it after
# `--code -`; it is never accepted on the command line, which other users of a
# shared device can read. It reaches the server on standard input, never on a
# command line either.
#
# Settings, all optional:
#   DROPPEN_CODE=<code>        join the account the code is from
#   DROPPEN_HUB=wss://...      the Droppen hub to join (default wss://api.droppen.app)
#   DROPPEN_VERSION=v0.2.120   install this release instead of the latest
#   DROPPEN_PORT=8700          the first port to try on a new install
#   DROPPEN_USER=name          the first local account's name (default: your user name)
#   DROPPEN_NO_OPEN=1          do not open the browser
#   DROPPEN_SERVICE_PATH=...   the PATH the server runs with (default: your
#                              current PATH, then common tool directories)
#   DROPPEN_RELEASE_BASE=...   where releases come from
#                              (default https://github.com/getdroppen/droppen/releases;
#                              https only, or http on this device for a test server:
#                              http://127.0.0.1, http://localhost or http://[::1])
#   DROPPEN_ALLOW_UNSIGNED=1   install a release whose checksums carry no
#                              signature (one published before they were
#                              signed), or without openssl: checked against its
#                              SHA256SUMS only
#   DROPPEN_LABEL=...          the launchd label or systemd unit name
#                              (default app.droppen.server / droppen)
#
# The command is `droppen` (<data>/bin/droppen, also on the release as
# droppen-<version>-<os>-<arch>.tar.gz). The binary the service runs and its
# data directory keep the remote-hand name: the plist or unit this script
# writes, one written by an earlier install, a running `up` and its `.prev`
# rollback binary all name those paths as absolute text, so a new spelling
# would start a second install beside the one that is already running. Logs
# live under Droppen's own folder, with the old folder's logs copied over and
# kept for an uninstall from this release.

set -eu

RELEASES_URL=https://github.com/getdroppen/droppen
INSTALL_CMD="curl -fsSL https://droppen.app/install.sh | sh"
BASE=${DROPPEN_RELEASE_BASE:-$RELEASES_URL/releases}
HUB=${DROPPEN_HUB:-wss://api.droppen.app}
# The instance this installer owns: `default`, the name a server takes when
# nothing says otherwise. Two servers on one device need different instances.
INSTANCE=default
# The binary the service runs and the supervisor, self-update and rollback
# manage: never renamed.
BIN_NAME=remote-hand-server
# The command people type: a link to it, beside it.
CMD_NAME=droppen
# The oldest glibc the Linux builds run on.
GLIBC_MIN=2.28
# The public key (ECDSA P-256) the release's SHA256SUMS-server is signed with:
# its private half is held by the release workflow's approved `release` job
# alone (docs/releasing.md, "The release key"), never by the place the files
# are downloaded from. The installer checks SHA256SUMS-server's signature
# (SHA256SUMS-server.sig) with it before it trusts a checksum. Empty: no key
# yet, and the release's SHA256SUMS is used unsigned.
SUMS_KEY='-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEKiXmd8sCxPhHUEj7l8xW4trDDzmA
vQUo/A0its92E59ESxQu3XmYy8OpeVOYANxJqvWXFY5ndAA5WVrfAi35aw==
-----END PUBLIC KEY-----'
# Where my.droppen.app shows a one-time code.
WHERE_CODES="my devices → add a device, choose a device that runs AI if it asks, then show a one-time code"

say() { printf '%s\n' "$*"; }
step() { printf '\n==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() { printf '\nerror: %s\n' "$*" >&2; exit 1; }

# Follow POSIX message-locale precedence (LC_ALL > LC_MESSAGES > LANG): show
# Chinese notes only under a zh* locale; everywhere else stay in English.
is_zh_locale() {
  case "${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}" in
    [zZ][hH]*) return 0 ;;
    *) return 1 ;;
  esac
}

say_zh() {
  if is_zh_locale; then say "$*"; fi
}

usage() {
  cat <<'EOF'
Droppen server installer for macOS and Linux, for background and headless use.
On a Mac, the Droppen desktop App is the recommended way for everyday use:
https://github.com/getdroppen/droppen/releases/latest

  curl -fsSL https://droppen.app/install.sh | sh                        install or upgrade
  curl -fsSL https://droppen.app/install.sh | DROPPEN_CODE=<code> sh    ... and join your account
  curl -fsSL https://droppen.app/install.sh | sh -s -- --code -         (the same, typing the code)
  curl -fsSL https://droppen.app/install.sh | sh -s -- --system         Linux: a system service (sudo)
  curl -fsSL https://droppen.app/install.sh | sh -s -- --uninstall      uninstall (stops running sessions, keeps your data)

Options:
  --code -      ask for the one-time code on the terminal, without echo
  --system      Linux: a system service that starts at boot and runs as you
  --uninstall   stop the service and any running terminals/agent sessions/code-server for this instance, remove the server; keep the data
  -h, --help    this text

Settings (environment):
  DROPPEN_CODE=<code>       join the account the code is from
                            (my.droppen.app: my devices → add a device, choose
                            a device that runs AI if it asks, then show a
                            one-time code)
  DROPPEN_HUB=wss://...     the Droppen hub to join (default wss://api.droppen.app)
  DROPPEN_VERSION=v...      install this release instead of the latest
  DROPPEN_PORT=8700         the first port to try on a new install
  DROPPEN_USER=name         the first local account's name
  DROPPEN_NO_OPEN=1         do not open the browser
  DROPPEN_SERVICE_PATH=...  the PATH the server runs with
  DROPPEN_RELEASE_BASE=...  where releases come from (https)
  DROPPEN_ALLOW_UNSIGNED=1  accept checksums without a signature
  DROPPEN_LABEL=...         the launchd label or systemd unit name

More: https://github.com/getdroppen/droppen#readme
EOF
}

# ---------------------------------------------------------------- places

# The service's logs live under Droppen's own folder. Older installers wrote
# them under `remote-hand`; their files are carried over once, without moving
# the old ones (a service from before the update may still be writing them).
log_dirs() {
  case "$OS" in
    macos)
      LOG_DIR=$HOME/Library/Logs/Droppen/server
      OLD_LOG_DIR=$HOME/Library/Logs/remote-hand
      ;;
    *)
      LOG_DIR=${XDG_STATE_HOME:-$HOME/.local/state}/droppen
      OLD_LOG_DIR=${XDG_STATE_HOME:-$HOME/.local/state}/remote-hand
      ;;
  esac
}

# The log paths an uninstall keeps, for its closing note: the new folder, and
# the old one while it is still there.
log_paths_note() {
  printf '%s' "$LOG_DIR"
  if [ -n "$OLD_LOG_DIR" ] && [ "$OLD_LOG_DIR" != "$LOG_DIR" ] && [ -d "$OLD_LOG_DIR" ]; then
    printf '\n    %s (logs from before this release)' "$OLD_LOG_DIR"
  fi
}

set_paths() {
  case "${HOME:-}" in
    /*) ;;
    *) die "HOME is not set to an absolute path" ;;
  esac
  DATA_DIR=$HOME/.local/share/remote-hand
  CONFIG_DIR=$HOME/.config/remote-hand
  BIN_DIR=$DATA_DIR/bin
  BIN=$BIN_DIR/$BIN_NAME
  CMD=$BIN_DIR/$CMD_NAME
  # The binary the steps run: the downloaded one until it is installed.
  RUN_BIN=$BIN
  # What this installer writes to recognise its own install on the next run.
  MARKER=$CONFIG_DIR/droppen-install.env
  LOCK=$DATA_DIR/instances/$INSTANCE/lock
  ME=$(id -un)
  case "$(uname -s)" in
    Darwin)
      OS=macos
      LABEL=${DROPPEN_LABEL:-app.droppen.server}
      SERVICE=launchd
      PLIST=$HOME/Library/LaunchAgents/$LABEL.plist
      APPS_DIR=/Applications
      DOMAIN=gui/$(id -u)
      ;;
    Linux)
      OS=linux
      LABEL=${DROPPEN_LABEL:-droppen}
      USER_UNIT_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
      SYSTEM_UNIT_DIR=/etc/systemd/system
      ;;
    *) OS=other ;;
  esac
  log_dirs
  # A launchd label and a systemd unit name: no spaces, slashes or quotes.
  printf '%s\n' "${LABEL:-x}" | grep -Eq '^[A-Za-z0-9][A-Za-z0-9:_.@-]*$' || die "DROPPEN_LABEL may hold only letters, digits and : _ . @ -"
}

marker_get() { # key
  [ -f "$MARKER" ] || return 0
  sed -n "s/^$1=//p" "$MARKER" | head -n 1
}

# This installer made this data directory (and still owns it after an
# uninstall, which keeps the data): the marker says so.
ours() { [ -f "$MARKER" ]; }

# The server binary, run the way the service runs it: from $HOME, with nothing
# of this shell's environment (an APP_INSTANCE or APP_HOME_DIR here must not
# redirect it).
run_bin() {
  (cd "$HOME" && env -i HOME="$HOME" PATH=/usr/bin:/bin:/usr/sbin:/sbin LANG="${LANG:-C.UTF-8}" DROPPEN_RUN_AS="$CMD_NAME" "$RUN_BIN" "$@")
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | awk '{ print $1 }'; else shasum -a 256 "$1" | awk '{ print $1 }'; fi
}

has_display() {
  [ "$OS" = macos ] && return 0
  [ -n "${DISPLAY:-}" ] || [ -n "${WAYLAND_DISPLAY:-}" ]
}

# DROPPEN_RELEASE_BASE: https, or plain http to this device only (a test
# server on 127.0.0.1, localhost or [::1]); nothing else is downloaded from.
check_base() {
  printf '%s\n' "$BASE" | grep -Eq '^https://[^/?#@[:space:]]+(/[^?#[:space:]]*)?$' && return 0
  printf '%s\n' "$BASE" | grep -Eq '^http://(127\.0\.0\.1|localhost|\[::1\])(:[0-9]{1,5})?(/[^?#@[:space:]]*)?$' && return 0
  die "DROPPEN_RELEASE_BASE must be an https:// address (or http:// on this device, for a test server): not $BASE. Nothing was installed."
}

# curl for the release files: https only, TLS 1.2 or newer, unless
# DROPPEN_RELEASE_BASE is a test server on this device (check_base).
fetch() {
  case "$BASE" in
    https://*) curl -fsSL --proto '=https' --tlsv1.2 --retry 3 "$@" ;;
    *) curl -fsSL --retry 3 "$@" ;;
  esac
}

# ---------------------------------------------------------------- checks

check_platform() {
  case "$OS" in
    macos)
      case "$(uname -m)" in
        arm64) ARCH=aarch64 ;;
        x86_64)
          # A shell under Rosetta reports x86_64 on Apple silicon; install the native one.
          if [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then ARCH=aarch64; else ARCH=x86_64; fi ;;
        *) die "unsupported Mac architecture: $(uname -m)" ;;
      esac
      for tool in curl shasum tar cmp launchctl plutil sed awk; do
        command -v "$tool" >/dev/null 2>&1 || die "missing $tool"
      done ;;
    linux)
      case "$(uname -m)" in
        x86_64 | amd64) ARCH=x86_64 ;;
        aarch64 | arm64) ARCH=aarch64 ;;
        *) die "unsupported Linux architecture: $(uname -m) (x86_64 and aarch64 are supported)" ;;
      esac
      for tool in curl tar cmp sed awk ps; do
        command -v "$tool" >/dev/null 2>&1 || die "missing $tool"
      done
      command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 || die "missing sha256sum"
      check_glibc ;;
    *) die "this installer supports macOS and Linux (found $(uname -s))" ;;
  esac
  if [ -n "$SUMS_KEY" ] && [ "${DROPPEN_ALLOW_UNSIGNED:-}" != 1 ]; then
    command -v openssl >/dev/null 2>&1 \
      || die "missing openssl, which checks the signature over the release's checksums (install it, e.g. apt install openssl; or set DROPPEN_ALLOW_UNSIGNED=1 to go by SHA256SUMS alone)"
  fi
  [ "$(id -u)" -ne 0 ] || die "run this as the user Droppen should run as, not as root: it runs AI agents and shells as that user (for a boot-time service, use --system, which asks sudo for the service file only)"
}

check_glibc() {
  have=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{ print $2 }' || true)
  if [ -z "$have" ]; then
    die "this Linux has no glibc (musl, as on Alpine?); the Linux builds need glibc $GLIBC_MIN or newer"
  fi
  newest=$(printf '%s\n%s\n' "$GLIBC_MIN" "$have" | sort -t. -k1,1n -k2,2n | tail -n 1)
  [ "$newest" = "$have" ] || die "glibc $have is too old; Droppen needs glibc $GLIBC_MIN or newer (Debian 10, Ubuntu 20.04, RHEL 8 or later)"
}

user_bus() { command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; }

no_user_bus() { # what was being attempted
  die "$1: this needs your systemd user manager, which this session cannot reach (no XDG_RUNTIME_DIR or user bus). Run it from a login session: an SSH login, or 'machinectl shell $ME@' from root, not 'sudo -u' or 'su'. Nothing was changed."
}

choose_service() {
  if [ "$OS" != linux ]; then
    [ "$SYSTEM" = 0 ] || die "--system is for Linux; on a Mac the server runs as a launchd user agent"
    return 0
  fi
  PREVIOUS=$(marker_get service)
  case "$PREVIOUS" in
    systemd-user)
      # Ours, but only reachable through the user manager: never mistake that
      # for somebody else's install, and never start a second one beside it.
      [ "$SYSTEM" = 0 ] || die "Droppen is installed here as a systemd user service; uninstall it first (from a login session) to switch to --system"
      user_bus || no_user_bus "Droppen is installed here as the systemd user service $(marker_get label).service"
      SERVICE=systemd-user
      LABEL=$(marker_get label)
      UNIT_FILE=$USER_UNIT_DIR/$LABEL.service ;;
    systemd-system)
      SERVICE=systemd-system
      LABEL=$(marker_get label)
      UNIT_FILE=/etc/systemd/system/$LABEL.service
      command -v sudo >/dev/null 2>&1 || die "Droppen is installed here as a system service; updating it needs sudo" ;;
    *)
      if [ "$SYSTEM" = 1 ]; then
        command -v systemctl >/dev/null 2>&1 || die "--system needs systemd"
        command -v sudo >/dev/null 2>&1 || die "--system needs sudo, to write the service file"
        SERVICE=systemd-system
        LABEL=${DROPPEN_LABEL:-droppen-$ME}
        UNIT_FILE=/etc/systemd/system/$LABEL.service
      elif user_bus; then
        SERVICE=systemd-user
        UNIT_FILE=$USER_UNIT_DIR/$LABEL.service
      else
        SERVICE=none
      fi ;;
  esac
  printf '%s\n' "$LABEL" | grep -Eq '^[A-Za-z0-9][A-Za-z0-9:_.@-]*$' || die "the unit name $LABEL is not one systemd takes"
}

# Every other Droppen (remote-hand) server this user has: launchd jobs and
# agent plists on macOS, systemd units on Linux. Sets OTHERS (a printable list)
# and CONFLICT (why this install would touch one of them; empty when not).
find_others() {
  OTHERS=""
  CONFLICT=""
  if [ "$OS" = macos ]; then
    for job in $(launchctl list 2>/dev/null | awk 'NR > 1 { print $3 }' | grep -iE 'remote-hand|droppen' || true); do
      [ "$job" = "$LABEL" ] && continue
      info=$(launchctl print "$DOMAIN/$job" 2>/dev/null || true)
      program=$(printf '%s\n' "$info" | sed -n 's/^[[:space:]]*program = //p' | head -n 1)
      port=$(printf '%s\n' "$info" | sed -n 's/^[[:space:]]*APP_SERVER__PORT => //p' | head -n 1)
      OTHERS="$OTHERS
    $job (launchd, port ${port:-8700}, ${program:-unknown program})"
      if [ "$program" = "$BIN" ]; then
        CONFLICT="the launchd job $job runs $BIN, which this installer would replace"
      fi
    done
    unit_files=$(ls "$HOME"/Library/LaunchAgents/*.plist 2>/dev/null || true)
    ours_file=$PLIST
  else
    unit_files=$(ls "$USER_UNIT_DIR"/*.service /etc/systemd/system/*.service 2>/dev/null || true)
    ours_file=${UNIT_FILE:-}
  fi
  for file in $unit_files; do
    [ -f "$file" ] || continue
    [ "$file" = "$ours_file" ] && continue
    grep -qE 'remote-hand|droppen' "$file" 2>/dev/null || continue
    job=$(basename "$file")
    job=${job%.plist}
    case "$OTHERS" in *"    $job "*) ;; *) OTHERS="$OTHERS
    $job ($file)" ;; esac
    if grep -qF "$BIN" "$file"; then
      CONFLICT="$file runs $BIN, which this installer would replace"
    fi
  done
  if [ -z "$CONFLICT" ] && ! ours; then
    if [ -e "$BIN" ]; then
      CONFLICT="$BIN exists, but this installer did not put it there"
    elif [ -d "$DATA_DIR/instances" ]; then
      CONFLICT="$DATA_DIR already holds the data of a Droppen server this installer did not create"
    fi
  fi
}

report_others() {
  [ -n "$OTHERS" ] || return 0
  say ""
  say "Other Droppen (remote-hand) servers here, left alone:$OTHERS"
}

refuse_conflict() {
  report_others
  say ""
  say "Found an existing install: $CONFLICT."
  say_zh "发现已有的安装，本脚本不会改动它。"
  say "Nothing was changed. This installer only manages a server it installed itself"
  say "($LABEL). Keep using the existing one, or remove it first."
  exit 1
}

# ---------------------------------------------------------------- download

resolve_version() {
  check_base
  if [ -n "${DROPPEN_VERSION:-}" ]; then
    VERSION=$DROPPEN_VERSION
    case "$VERSION" in v*) ;; *) VERSION=v$VERSION ;; esac
  else
    # GitHub answers /releases/latest with a redirect to /releases/tag/<tag>.
    url=$(fetch -I -o /dev/null -w '%{url_effective}' "$BASE/latest") \
      || die "could not reach $BASE/latest to find the latest release"
    VERSION=${url##*/tag/}
    [ "$VERSION" != "$url" ] || die "could not find the latest release at $BASE/latest"
  fi
  printf '%s\n' "$VERSION" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$' \
    || die "not a release version: $VERSION"
}

# The SHA-256 the checksums ($TMP/SHA256SUMS) list for a file, or nothing.
# Lines are `<sha256>  ./<file>` (or without the ./, or with a * for binary mode).
listed_sha256() { # file
  awk -v f="$1" '{ n = $2; sub(/^\*/, "", n); sub(/^\.\//, "", n); if (n == f) { print $1; exit } }' "$TMP/SHA256SUMS"
}

# Whether $TMP/SHA256SUMS carries a good signature, $TMP/SHA256SUMS.sig, by SUMS_KEY.
sums_signed() {
  printf '%s\n' "$SUMS_KEY" >"$TMP/sums-key.pem"
  openssl dgst -sha256 -verify "$TMP/sums-key.pem" -signature "$TMP/SHA256SUMS.sig" "$TMP/SHA256SUMS" >/dev/null 2>&1
}

# The checksums to go by, as $TMP/SHA256SUMS: the release's SHA256SUMS-server
# (the server's tarballs) once its signature checks out with SUMS_KEY. Without
# a key, or with DROPPEN_ALLOW_UNSIGNED=1 for a release that has no signature,
# its SHA256SUMS. A signature that does not check out is never overridden.
fetch_sums() {
  at=$BASE/download/$VERSION
  if [ -n "$SUMS_KEY" ]; then
    if [ "${DROPPEN_ALLOW_UNSIGNED:-}" = 1 ] && ! command -v openssl >/dev/null 2>&1; then
      warn "no openssl: the checksums' signature is not checked (DROPPEN_ALLOW_UNSIGNED=1)"
    elif fetch -o "$TMP/SHA256SUMS" "$at/SHA256SUMS-server" && fetch -o "$TMP/SHA256SUMS.sig" "$at/SHA256SUMS-server.sig"; then
      sums_signed || die "the signature over SHA256SUMS-server of $VERSION does not check out with the release key: these files are not the release's. Nothing was installed."
      say "Signature verified: SHA256SUMS-server of $VERSION, signed with the release key"
      return 0
    elif [ "${DROPPEN_ALLOW_UNSIGNED:-}" = 1 ]; then
      warn "$VERSION has no signed checksums (SHA256SUMS-server.sig): going by its SHA256SUMS alone (DROPPEN_ALLOW_UNSIGNED=1)"
    elif [ -n "${DROPPEN_VERSION:-}" ]; then
      # A release named on purpose may be one from before they were signed.
      die "could not download the signed checksums of $VERSION ($at/SHA256SUMS-server and .sig). A release published before they were signed has none: to install it anyway, checked against its SHA256SUMS alone, run this again with DROPPEN_ALLOW_UNSIGNED=1. Nothing was installed."
    else
      die "the release $VERSION has no signature over its checksums ($at/SHA256SUMS-server and .sig could not be downloaded). Nothing was installed."
    fi
  fi
  fetch -o "$TMP/SHA256SUMS" "$at/SHA256SUMS" || die "could not download $at/SHA256SUMS"
}

download_and_verify() {
  step "Downloading Droppen $VERSION for $OS $ARCH"
  fetch_sums

  # The release's tarball under its new name, holding `droppen` (and the same
  # file as `remote-hand-server`); else, for a release from before it had one
  # or a download that fails, the one under the old name, holding
  # `remote-hand-server`. Only a file SHA256SUMS lists is downloaded.
  ASSET=""
  tried=""
  for candidate in "$CMD_NAME:$CMD_NAME-$VERSION-$OS-$ARCH.tar.gz" "$BIN_NAME:remote-hand-$VERSION-$OS-$ARCH.tar.gz"; do
    member=${candidate%%:*}
    file=${candidate#*:}
    tried="$tried${tried:+ or }$file"
    expected=$(listed_sha256 "$file")
    printf '%s\n' "$expected" | grep -Eq '^[0-9a-f]{64}$' || continue
    if fetch -o "$TMP/$file" "$BASE/download/$VERSION/$file"; then
      ASSET=$file
      MEMBER=$member
      break
    fi
    warn "could not download $BASE/download/$VERSION/$file"
  done
  [ -n "$ASSET" ] || die "the checksums of $VERSION list no $tried that could be downloaded; nothing was installed"
  actual=$(sha256_of "$TMP/$ASSET")
  [ "$actual" = "$expected" ] || die "checksum mismatch for $ASSET (expected $expected, got $actual); nothing was installed"
  say "SHA-256 verified: $actual ($ASSET)"

  mkdir "$TMP/x"
  tar -xzf "$TMP/$ASSET" -C "$TMP/x" "$MEMBER" || die "$ASSET does not contain $MEMBER"
  # Run from beside the installed binary, not from $TMP: a /tmp mounted
  # noexec runs nothing. Keep the basename `droppen` so the binary picks its
  # Droppen name (and `droppen:` error prefix) from argv[0]. Not a .staging-*
  # name, which a starting server sweeps.
  mkdir -p "$BIN_DIR"
  STAGED_DIR=$(mktemp -d "$BIN_DIR/.installer-new.XXXXXX")
  NEW=$STAGED_DIR/$CMD_NAME
  STAGED=$STAGED_DIR
  cp "$TMP/x/$MEMBER" "$NEW"
  chmod 755 "$NEW"
  [ "$OS" != macos ] || xattr -d com.apple.quarantine "$NEW" 2>/dev/null || true
  NEW_VERSION=$(env -i PATH=/usr/bin:/bin "$NEW" --version 2>/dev/null) || die "the downloaded server does not run on this device"
}

# ---------------------------------------------------------------- install

# Something is listening on 127.0.0.1:<port> unless curl cannot connect at all (7).
port_busy() { # port
  rc=0
  curl -s -o /dev/null --max-time 2 "http://127.0.0.1:$1/" || rc=$?
  [ "$rc" -ne 7 ]
}

choose_port() {
  PORT=$(marker_get port)
  if [ -n "$PORT" ] && { [ -z "${DROPPEN_PORT:-}" ] || [ "$DROPPEN_PORT" = "$PORT" ]; }; then
    return 0 # keep the address the browser already knows
  fi
  first=${DROPPEN_PORT:-8700}
  case "$first" in '' | *[!0-9]*) die "DROPPEN_PORT must be a number" ;; esac
  PORT=$first
  while port_busy "$PORT"; do
    PORT=$((PORT + 1))
    [ "$PORT" -lt $((first + 50)) ] || die "no free port between $first and $PORT"
  done
}

# Remove any staged binaries left behind by this or an earlier interrupted run.
cleanup_old_staged() {
  rm -rf "$BIN_DIR/.installer-new" "$BIN_DIR"/.installer-new.*
  STAGED=""
}

# Make the downloaded binary the installed one. A changed binary leaves
# `restart=1` in the marker until the service has restarted into it, so a run
# that stops in between still restarts on the next one.
install_binary() {
  mkdir -p "$BIN_DIR"
  if [ -f "$BIN" ] && cmp -s "$NEW" "$BIN"; then
    cleanup_old_staged
    say "Already installed: $NEW_VERSION"
    return 0
  fi
  OLD_VERSION=""
  if [ -f "$BIN" ]; then
    OLD_VERSION=$(env -i PATH=/usr/bin:/bin "$BIN" --version 2>/dev/null || echo unknown)
    # Keep the one being replaced as .prev, the supervisor's rollback.
    cp -p "$BIN" "$BIN_DIR/.installer-prev"
    mv -f "$BIN_DIR/.installer-prev" "$BIN.prev"
  fi
  RESTART_PENDING=1
  write_marker
  # Staged beside it, then renamed: the installed path is never half written.
  mv -f "$NEW" "$BIN"
  cleanup_old_staged
  if [ -n "$OLD_VERSION" ]; then
    say "Upgraded $OLD_VERSION -> $NEW_VERSION"
  else
    say "Installed $NEW_VERSION to $BIN"
  fi
}

# Whether `droppen` beside the installed binary is the link this installer makes.
our_link() { [ -L "$CMD" ] && [ "$(readlink "$CMD")" = "$BIN_NAME" ]; }

# `droppen` beside the installed binary: a relative link, so it follows every
# upgrade (the installer's, or a self-update's rename) and the directory if it
# moves. Never over anything else already there, a link included.
link_command() {
  our_link && return 0
  if [ -e "$CMD" ] || [ -L "$CMD" ]; then
    warn "$CMD is not the link this installer makes, so it was left alone; run $BIN instead"
    CMD=$BIN
    return 0
  fi
  ln -sf "$BIN_NAME" "$BIN_DIR/.installer-link"
  mv -f "$BIN_DIR/.installer-link" "$CMD"
}

default_user() {
  name=${DROPPEN_USER:-}
  [ -n "$name" ] || name=$(printf '%s' "$ME" | LC_ALL=C tr '[:upper:]' '[:lower:]')
  if printf '%s\n' "$name" | grep -Eq '^[a-z0-9._-]{1,32}$'; then
    printf '%s\n' "$name"
  elif [ -n "${DROPPEN_USER:-}" ]; then
    die "DROPPEN_USER must be 1-32 characters of a-z, 0-9, '.', '_' or '-'"
  else
    printf 'droppen\n'
  fi
}

# What a failed step leaves: the server as it was, running or not.
nothing_changed() {
  if service_running; then
    printf 'Nothing was changed: the Droppen server already here keeps running as before.'
  else
    printf 'Droppen was not started.'
  fi
}

has_tty() {
  (: </dev/tty) 2>/dev/null
}

run_user_add_tty() { # username
  run_bin user add "$1" --instance "$INSTANCE" </dev/tty
}

# The local page has its own login (accounts of this server, kept in its
# instance). Enrolling refuses an instance without one, and the page would
# otherwise wait in its setup state, so the first one is made before the
# server is ever started.
ensure_account() {
  CREATED_USER=""
  step "Local login"
  listing=$(run_bin user list --instance "$INSTANCE") || die "could not read this server's accounts. $(nothing_changed)"
  case "$listing" in
    "no accounts"*) ;;
    *)
      USERS=$(printf '%s\n' "$listing" | sed 1d | cut -f1 | tr '\n' ' ' | sed 's/ $//')
      say "Sign in with your existing account: $USERS"
      ACCOUNT_NOTE="your existing account ($USERS)"
      return 0 ;;
  esac
  USER_NAME=$(default_user)
  if has_tty; then
    say "Choose a password for this server's local page (user: $USER_NAME, at least 12 characters)."
    say_zh "为这台设备上的 Droppen 本地页面设置密码（用户名 ${USER_NAME}，至少 12 个字符）。"
    tries=0
    until run_user_add_tty "$USER_NAME"; do
      tries=$((tries + 1))
      [ "$tries" -lt 3 ] || die "no account was created (the page would wait in its setup state, and adding this device to Droppen needs one). $(nothing_changed) Run the installer again."
      if is_zh_locale; then
        say "Try again. / 请重试。"
      else
        say "Try again."
      fi
    done
    CREATED_USER=$USER_NAME
    ACCOUNT_NOTE="$USER_NAME, with the password you just chose"
    return 0
  fi
  # No terminal (an unattended run): generate one.
  password=$(LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom | head -c 24)
  [ "${#password}" -eq 24 ] || die "could not generate a password"
  printf '%s\n' "$password" | run_bin user add "$USER_NAME" --instance "$INSTANCE" >/dev/null \
    || die "could not create the first account. $(nothing_changed)"
  CREATED_USER=$USER_NAME
  if [ -t 1 ]; then
    say "No terminal to ask for a password on, so one was generated. It is shown only this once:"
    say ""
    say "    user:     $USER_NAME"
    say "    password: $password"
    say ""
    ACCOUNT_NOTE="$USER_NAME, with the generated password above"
  else
    # Output that goes to a log is not the place for a password.
    mkdir -p "$CONFIG_DIR"
    (umask 077 && printf 'user: %s\npassword: %s\n' "$USER_NAME" "$password" > "$CONFIG_DIR/initial-password")
    say "No terminal to ask for a password on, so one was generated and saved, readable only by you, in"
    say "    $CONFIG_DIR/initial-password"
    say "Read it, keep it somewhere safe, and delete that file."
    ACCOUNT_NOTE="$USER_NAME, with the password in $CONFIG_DIR/initial-password"
  fi
  say "Change it later with: $CMD user passwd $USER_NAME --instance $INSTANCE"
}

# `instance default: enrolled`, `...: not enrolled (...)`, `...: enrolling (...)`.
agent_standing() {
  run_bin agent status --instance "$INSTANCE" 2>/dev/null | head -n 1 | sed -n 's/^instance [^:]*: //p'
}

# Join the account the one-time code is from: the existing CLI enrolment, with
# the code on stdin. It waits until the my.droppen.app page that showed the code
# adds this device, which it does by itself; up to the code's ten minutes.
enroll() {
  ENROLLED=""
  standing=$(agent_standing)
  case "$standing" in
    enrolled*)
      ENROLLED=1
      [ -z "$CODE" ] || say "This device is already in a Droppen account; the code was not used."
      return 0 ;;
  esac
  if [ -z "$CODE" ]; then
    case "$standing" in
      enrolling*) warn "this device is still waiting to join an account with an earlier code; to try again, get a new code ($WHERE_CODES) and run the installer with DROPPEN_CODE" ;;
    esac
    return 0
  fi
  step "Joining your Droppen account"
  HALTED=""
  if service_running; then
    # `agent enroll` takes the instance lock so a running server cannot race
    # on `state.json`; halt the service first, and restart it afterwards.
    case "$standing" in
      enrolling*) say "Stopping the running server (waiting on an earlier code) to enroll..." ;;
      *) say "Stopping the running server to enroll..." ;;
    esac
    # Mark halted before calling service_halt so `on_exit` brings the service
    # back even if stopping it fails partway through.
    HALTED=1
    service_halt
  fi
  say "Keep the my.droppen.app page that showed the code open: it adds this device by itself. Waiting up to 10 minutes..."
  say_zh "请保持显示该代码的 my.droppen.app 页面打开，它会自动添加这台设备（最多等待 10 分钟）。"
  # The command's exit status says how it ended (`agent enroll --help`): 0 the
  # device is added, 76 the hub took the code and the page has not added the
  # device yet, 75 another process holds this instance's lock (the code was
  # never sent), anything else the code did not take. The state on disk cannot
  # tell 76 from a refused code: a refused code leaves an earlier attempt as it was.
  rc=0
  printf '%s\n' "$CODE" | run_bin agent enroll - --hub "$HUB" --instance "$INSTANCE" || rc=$?
  case "$rc" in
    0)
      ENROLLED=1
      ENROLLED_NOW=1
      say "Joined. This device is now in your Droppen account." ;;
    75)
      resume_halted
      die "another server or process is already using instance $INSTANCE (exit $rc; the message above says which). $(nothing_changed) Stop the other running server or app, then run the installer again with the same code (the code was not used)." ;;
    76)
      warn "the page has not added this device yet: if it is still open, the server finishes joining by itself once it does"
      ENROLLED_NOW=1 ;;
    *)
      resume_halted
      why="the message above says why"
      [ "$rc" -le 128 ] || why="it was stopped by signal $((rc - 128))"
      die "this device did not join the account with that code (exit $rc; $why). $(nothing_changed) Get a new code ($WHERE_CODES) and run the installer again." ;;
  esac
}

# The server stopped for a new code, started again as it was: after a code
# that did not take, or a stop (Ctrl-C) before the new server is started.
resume_halted() {
  [ -n "${HALTED:-}" ] || return 0
  HALTED=""
  service_resume
}

xml() { printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g'; }

service_path() {
  if [ -n "${DROPPEN_SERVICE_PATH:-}" ]; then
    printf '%s\n' "$DROPPEN_SERVICE_PATH"
    return 0
  fi
  # A service does not read your shell profile: without this, `claude`,
  # `codex`, `node` and `git` would be missing from every session it starts.
  # Your PATH first, so the server runs the `node` and `claude` your terminal
  # runs (nvm's, say, rather than Homebrew's); then the usual places, as a
  # fallback, whether or not they exist yet. Each directory once, where it
  # first appears. The desktop app builds its server's PATH the same way
  # (desktop/core/src/env_path.rs).
  path=""
  old_ifs=$IFS
  IFS=:
  set -f
  for dir in ${PATH:-}; do
    case "$dir" in
      /*) ;;
      *) continue ;;
    esac
    case ":$path:" in *":$dir:"*) continue ;; esac
    case "$dir" in */remote-hand/instances/*) continue ;; esac # a session's own bin dir
    [ -d "$dir" ] && path="${path:+$path:}$dir"
  done
  for dir in "$HOME/.local/bin" "$HOME/.npm-global/bin" "$HOME/.cargo/bin" "$HOME/.bun/bin" "$HOME/.volta/bin" \
    /opt/homebrew/bin /usr/local/bin /usr/bin /bin /usr/sbin /sbin; do
    case ":$path:" in *":$dir:"*) continue ;; esac
    path="${path:+$path:}$dir"
  done
  set +f
  IFS=$old_ifs
  printf '%s\n' "$path"
}

# Written before anything is installed, so a run that stops halfway (a
# password refused three times, a closed terminal) is still recognised as ours.
# `service` is empty once uninstalled; `restart=1` until the service has
# restarted into a newly installed binary.
write_marker() {
  mkdir -p "$CONFIG_DIR"
  cat > "$MARKER" <<EOF
# Written by the Droppen installer ($RELEASES_URL), which reads it to
# recognise its own install. Deleting it makes the installer treat the server
# below as somebody else's.
label=$LABEL
service=$MARKER_SERVICE
instance=$INSTANCE
port=$PORT
version=$VERSION
restart=$RESTART_PENDING
EOF
}

# ------------------------------------------------ services: macOS (launchd)

launchd_loaded() { launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1; }

# Bring this instance's logs over from the folder older installers used. Copy,
# never move: the old service may still be writing them until it restarts
# below, and an uninstall from this release still names that folder. Nothing
# here overwrites a log this install already has.
migrate_logs() {
  [ -n "$OLD_LOG_DIR" ] && [ -d "$OLD_LOG_DIR" ] || return 0
  mkdir -p "$LOG_DIR"
  chmod 700 "$LOG_DIR" 2>/dev/null || true
  for name in "$INSTANCE.log" "$INSTANCE.err.log"; do
    [ -f "$OLD_LOG_DIR/$name" ] || continue
    [ -e "$LOG_DIR/$name" ] && continue
    (umask 077 && cp -p "$OLD_LOG_DIR/$name" "$LOG_DIR/$name") 2>/dev/null || true
    chmod 600 "$LOG_DIR/$name" 2>/dev/null || true
  done
}

# The server's logs, readable by this user alone: they say where the setup
# code is and what the server did, which is nobody else's business on a shared
# device. Made before anything writes them, so they never exist wider.
private_logs() {
  migrate_logs
  mkdir -p "$LOG_DIR"
  chmod 700 "$LOG_DIR" 2>/dev/null || true
  for log in "$@"; do
    (umask 077 && : >>"$log")
    chmod 600 "$log" 2>/dev/null || true
  done
}

launchd_write() {
  mkdir -p "$HOME/Library/LaunchAgents"
  private_logs "$LOG_DIR/$INSTANCE.log" "$LOG_DIR/$INSTANCE.err.log"
  cat > "$TMP/service" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Droppen server, written by $(xml "$INSTALL_CMD"). Rerun it to upgrade. -->
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>$(xml "$LABEL")</string>
    <!-- The supervisor: restarts into self-updates, rolls back a binary that will not stay up. -->
    <key>ProgramArguments</key>
    <array>
        <string>$(xml "$BIN")</string>
        <string>up</string>
        <string>--</string>
        <string>serve</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <!-- Terminals and agent runs outlive a server restart; launchd must not kill them with it. -->
    <key>AbandonProcessGroup</key>
    <true/>
    <key>WorkingDirectory</key>
    <string>$(xml "$HOME")</string>
    <key>EnvironmentVariables</key>
    <dict>
        <key>HOME</key>
        <string>$(xml "$HOME")</string>
        <!-- Loopback only. Reach it from elsewhere through Droppen, an SSH tunnel or Tailscale. -->
        <key>APP_SERVER__HOST</key>
        <string>127.0.0.1</string>
        <key>APP_SERVER__PORT</key>
        <string>$PORT</string>
        <key>APP_INSTANCE</key>
        <string>$INSTANCE</string>
        <key>LANG</key>
        <string>$(xml "${LANG:-en_US.UTF-8}")</string>
        <key>PATH</key>
        <string>$(xml "$(service_path)")</string>
    </dict>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>StandardOutPath</key>
    <string>$(xml "$LOG_DIR/$INSTANCE.log")</string>
    <key>StandardErrorPath</key>
    <string>$(xml "$LOG_DIR/$INSTANCE.err.log")</string>
</dict>
</plist>
EOF
  plutil -lint "$TMP/service" >/dev/null || die "the launchd agent file did not come out valid"
  if [ -f "$PLIST" ] && cmp -s "$TMP/service" "$PLIST"; then
    SERVICE_CHANGED=0
  else
    SERVICE_CHANGED=1
    cp "$TMP/service" "$PLIST"
  fi
}

launchd_wait_gone() {
  i=0
  while launchd_loaded; do
    i=$((i + 1))
    [ "$i" -lt 100 ] || die "launchd did not stop $LABEL"
    sleep 0.1
  done
}

launchd_start() {
  launchctl enable "$DOMAIN/$LABEL" 2>/dev/null || true
  if launchd_loaded; then
    if [ "$SERVICE_CHANGED" = 1 ]; then
      launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
      launchd_wait_gone
      launchctl bootstrap "$DOMAIN" "$PLIST" || die "launchctl bootstrap failed for $PLIST"
      launchctl kickstart "$DOMAIN/$LABEL" 2>/dev/null || true
      say "Restarted $LABEL with its new settings"
    elif [ "$RESTART" = 1 ]; then
      launchctl kickstart -k "$DOMAIN/$LABEL" || die "launchctl kickstart failed for $LABEL"
      say "Restarted $LABEL"
    else
      launchctl kickstart "$DOMAIN/$LABEL" 2>/dev/null || true
      say "$LABEL is running"
    fi
  else
    launchctl bootstrap "$DOMAIN" "$PLIST" || die "launchctl bootstrap failed for $PLIST"
    # RunAtLoad may be held back as a "speculative" spawn on a busy Mac: start it now.
    launchctl kickstart "$DOMAIN/$LABEL" 2>/dev/null || true
    say "Started $LABEL (starts at login, restarts if it stops)"
  fi
}

launchd_stop() {
  if launchd_loaded; then
    launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
    launchd_wait_gone
    say "Stopped $LABEL"
  fi
  rm -f "$PLIST"
}

# ------------------------------------------------ services: Linux (systemd)

# Systemd quoting: one double-quoted word, with \ and " escaped and % as %%.
unit_quote() { printf '"%s"' "$(printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/%/%%/g')"; }
# ExecStart= also expands $VAR, so a $ there is $$; Environment= takes it as it is.
unit_exec_quote() { unit_quote "$(printf '%s' "$1" | sed -e 's/\$/$$/g')"; }
unit_env() { printf 'Environment=%s\n' "$(unit_quote "$1=$2")"; }

systemd_unit() { # wanted-by, extra [Service] lines
  cat <<EOF
# Droppen server, written by $INSTALL_CMD. Rerun it to upgrade.
[Unit]
Description=Droppen server (remote-hand-server, instance $INSTANCE)
Documentation=$RELEASES_URL

[Service]
Type=simple
$2
WorkingDirectory=~
ExecStart=$(unit_exec_quote "$BIN") up -- serve
$(unit_env HOME "$HOME")
$(unit_env APP_SERVER__HOST 127.0.0.1)
$(unit_env APP_SERVER__PORT "$PORT")
$(unit_env APP_INSTANCE "$INSTANCE")
$(unit_env LANG "${LANG:-C.UTF-8}")
$(unit_env PATH "$(service_path)")
# The supervisor ("up") restarts into self-updates and forwards a stop to the
# server only: terminals and agent runs it started outlive a restart, so
# systemd must not kill them with it.
KillMode=process
Restart=always
RestartSec=2

[Install]
WantedBy=$1
EOF
}

sctl() { # systemctl for the service's scope
  if [ "$SERVICE" = systemd-system ]; then sudo systemctl "$@"; else systemctl --user "$@"; fi
}

systemd_write() {
  if [ "$SERVICE" = systemd-system ]; then
    systemd_unit multi-user.target "User=$ME
Group=$(id -gn)" > "$TMP/service"
    if sudo test -f "$UNIT_FILE" && sudo cmp -s "$TMP/service" "$UNIT_FILE"; then
      SERVICE_CHANGED=0
    else
      SERVICE_CHANGED=1
      say "Writing $UNIT_FILE (sudo)"
      sudo install -m 0644 "$TMP/service" "$UNIT_FILE" || die "could not write $UNIT_FILE"
    fi
  else
    mkdir -p "$USER_UNIT_DIR"
    systemd_unit default.target "" > "$TMP/service"
    if [ -f "$UNIT_FILE" ] && cmp -s "$TMP/service" "$UNIT_FILE"; then
      SERVICE_CHANGED=0
    else
      SERVICE_CHANGED=1
      cp "$TMP/service" "$UNIT_FILE"
    fi
  fi
  [ "$SERVICE_CHANGED" = 0 ] || sctl daemon-reload || die "systemctl daemon-reload failed"
}

systemd_start() {
  sctl enable "$LABEL.service" >/dev/null 2>&1 || die "systemctl enable $LABEL.service failed"
  if sctl is-active --quiet "$LABEL.service"; then
    if [ "$SERVICE_CHANGED" = 1 ] || [ "$RESTART" = 1 ]; then
      sctl restart "$LABEL.service" || die "systemctl restart $LABEL.service failed"
      say "Restarted $LABEL.service"
    else
      say "$LABEL.service is running"
    fi
  else
    sctl start "$LABEL.service" || die "systemctl start $LABEL.service failed"
    say "Started $LABEL.service (restarts if it stops)"
  fi
}

systemd_stop() {
  if [ "$SERVICE" = systemd-user ]; then
    user_bus || no_user_bus "Uninstalling $LABEL.service"
  fi
  if [ -f "$UNIT_FILE" ] || sctl cat "$LABEL.service" >/dev/null 2>&1; then
    sctl disable --now "$LABEL.service" >/dev/null 2>&1 || die "could not stop $LABEL.service (systemctl disable --now failed); nothing was removed"
    if sctl is-active --quiet "$LABEL.service"; then die "$LABEL.service is still running; nothing was removed"; fi
  fi
  if [ "$SERVICE" = systemd-system ]; then sudo rm -f "$UNIT_FILE"; else rm -f "$UNIT_FILE"; fi
  sctl daemon-reload || true
  say "Stopped and removed $LABEL.service"
}

linger_note() {
  [ "$SERVICE" = systemd-user ] || return 0
  linger=$(loginctl show-user "$ME" --property=Linger --value 2>/dev/null || true)
  [ "$linger" != yes ] || return 0
  LINGER_NOTE=1
}

# ------------------------------------------------ services: none

# The pid in this instance's lock, if that process is alive: the server that owns it.
lock_owner() {
  pid=$(cat "$LOCK" 2>/dev/null | tr -dc '0-9')
  [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null && printf '%s\n' "$pid"
}

# The supervisor of a server started by hand: the parent of the lock's owner,
# if that is this binary's `up`.
manual_supervisor() {
  pid=$(lock_owner) || return 1
  parent=$(ps -o ppid= -p "$pid" 2>/dev/null | tr -dc '0-9')
  [ -n "$parent" ] || return 1
  case "$(ps -o args= -p "$parent" 2>/dev/null)" in
    "$BIN up"*) printf '%s\n' "$parent" ;;
    *) return 1 ;;
  esac
}

stop_manual() { # pid of the supervisor
  # The supervisor passes the stop on to the server and exits after it.
  kill -TERM "$1" 2>/dev/null || true
  i=0
  while kill -0 "$1" 2>/dev/null && [ "$i" -lt 100 ]; do i=$((i + 1)); sleep 0.1; done
}

manual_command() {
  printf 'cd ~ && APP_SERVER__HOST=127.0.0.1 APP_SERVER__PORT=%s APP_INSTANCE=%s nohup %s up -- serve >>%s 2>&1 &' \
    "$PORT" "$INSTANCE" "$BIN" "$LOG_DIR/$INSTANCE.log"
}

# What manual_command does, for a server this installer stopped and puts back.
manual_start() {
  private_logs "$LOG_DIR/$INSTANCE.log"
  (cd "$HOME" && APP_SERVER__HOST=127.0.0.1 APP_SERVER__PORT="$PORT" APP_INSTANCE="$INSTANCE" \
    nohup "$BIN" up -- serve >>"$LOG_DIR/$INSTANCE.log" 2>&1 </dev/null &)
}

# ------------------------------------------------ services: dispatch

service_running() {
  case "$SERVICE" in
    launchd) launchd_loaded && [ -n "$(lock_owner || true)" ] ;;
    systemd-user) user_bus && systemctl --user is-active --quiet "$LABEL.service" ;;
    systemd-system) systemctl is-active --quiet "$LABEL.service" 2>/dev/null ;;
    none) manual_supervisor >/dev/null ;;
  esac
}

# Stop the server for a moment, keeping its service: for a new enrolment.
service_halt() {
  case "$SERVICE" in
    launchd) launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true; launchd_wait_gone ;;
    systemd-user | systemd-system) sctl stop "$LABEL.service" || die "could not stop $LABEL.service" ;;
    none) if sup=$(manual_supervisor); then stop_manual "$sup"; fi ;;
  esac
}

# Start it again as it was, after service_halt.
service_resume() {
  case "$SERVICE" in
    launchd) [ ! -f "$PLIST" ] || { launchctl bootstrap "$DOMAIN" "$PLIST" 2>/dev/null || true; launchctl kickstart "$DOMAIN/$LABEL" 2>/dev/null || true; } ;;
    systemd-user | systemd-system) sctl start "$LABEL.service" || true ;;
    none) manual_supervisor >/dev/null || manual_start ;;
  esac
  # Until it holds its instance: what is said next asks whether it runs.
  i=0
  while ! service_running && [ "$i" -lt 50 ]; do i=$((i + 1)); sleep 0.2; done
  say "Started the server again, as it was."
}

service_write() {
  case "$SERVICE" in
    launchd) launchd_write ;;
    systemd-user | systemd-system) systemd_write ;;
    none) private_logs "$LOG_DIR/$INSTANCE.log"; SERVICE_CHANGED=0 ;;
  esac
}

service_start() {
  # A server this installer once left for you to start by hand, now that a
  # service takes over: stop it first, or the two would fight over the instance.
  if [ "$SERVICE" != none ] && [ "${PREVIOUS:-}" = none ] && sup=$(manual_supervisor); then
    stop_manual "$sup"
    say "Stopped the server you had started by hand (pid $sup); the service runs it from now on."
  fi
  case "$SERVICE" in
    launchd) launchd_start ;;
    systemd-user | systemd-system) systemd_start ;;
    none)
      if [ -n "${HALTED:-}" ] && ! manual_supervisor >/dev/null; then
        # Stopped for the new code: put back, now on the installed binary.
        manual_start
        say "Started the server you had started by hand again."
        RUNNING_BY_HAND=1
      elif sup=$(manual_supervisor); then
        if [ "$RESTART" = 1 ]; then
          stop_manual "$sup"
          say "Stopped the server you started by hand (pid $sup); start it again with the command below."
        else
          say "The server you started by hand is running (pid $sup)."
          RUNNING_BY_HAND=1
        fi
      fi ;;
  esac
}

service_stop() {
  case "$SERVICE" in
    launchd) launchd_stop ;;
    systemd-user | systemd-system) systemd_stop ;;
    none) if sup=$(manual_supervisor); then stop_manual "$sup"; say "Stopped the server (pid $sup)"; fi ;;
  esac
}

service_describe() {
  case "$SERVICE" in
    launchd) printf 'launchd %s, starts at login' "$LABEL" ;;
    systemd-user) printf 'systemd user service %s.service (systemctl --user status %s)' "$LABEL" "$LABEL" ;;
    systemd-system) printf 'systemd service %s.service, starts at boot, runs as %s' "$LABEL" "$ME" ;;
    none) printf 'none (start it yourself: the command above)' ;;
  esac
}

service_logs() {
  case "$SERVICE" in
    launchd | none) printf '%s' "$LOG_DIR/$INSTANCE.log" ;;
    systemd-user) printf 'journalctl --user -u %s' "$LABEL" ;;
    systemd-system) printf 'journalctl -u %s' "$LABEL" ;;
  esac
}

# The pids listening on the port, where lsof or ss can tell; nothing where
# neither is installed (or they cannot see the owner).
port_listeners() {
  if command -v lsof >/dev/null 2>&1; then
    lsof -nP -t -iTCP:"$PORT" -sTCP:LISTEN 2>/dev/null || true
  elif command -v ss >/dev/null 2>&1; then
    ss -ltnp "sport = :$PORT" 2>/dev/null | grep -o 'pid=[0-9]*' | cut -d= -f2 || true
  fi
}

# The server answering on the port is ours: it owns this instance's lock, runs
# the installed binary and, where that can be seen, holds the listening
# socket, rather than being anything else that happens to listen there.
ours_answering() {
  pid=$(lock_owner) || return 1
  case "$(ps -o args= -p "$pid" 2>/dev/null)" in
    "$BIN serve"* | "$BIN"*" serve"*) ;;
    *) return 1 ;;
  esac
  listeners=$(port_listeners)
  [ -z "$listeners" ] || printf '%s\n' "$listeners" | grep -qx "$pid"
}

wait_healthy() {
  step "Waiting for Droppen on 127.0.0.1:$PORT"
  i=0
  status=""
  while [ "$i" -lt 120 ]; do
    if status=$(curl -fsS -m 2 "$URL/api/auth/status" 2>/dev/null) && ours_answering; then break; fi
    status=""
    i=$((i + 1))
    sleep 0.5
  done
  if [ -z "$status" ]; then
    case "$SERVICE" in
      launchd) say "The last lines of $LOG_DIR/$INSTANCE.err.log:"; tail -n 20 "$LOG_DIR/$INSTANCE.err.log" 2>/dev/null || true ;;
      systemd-*) sctl status --no-pager "$LABEL.service" 2>/dev/null | tail -n 20 || true ;;
    esac
    die "this device's Droppen server did not answer on 127.0.0.1:$PORT within a minute"
  fi
  case "$status" in
    *'"authRequired":true'*) say "Healthy, and the local page asks for a login" ;;
    *)
      # Never leave it open: stop it rather than serve anyone who can reach the port.
      service_stop
      die "the server answered without requiring a login, so it was stopped ($status)" ;;
  esac
}

# RFC 3986 percent-encoding for a query parameter value (bytes outside
# unreserved `[A-Za-z0-9._~-]`). Passed via ENVIRON so `=` or `\` stays literal.
url_encode() {
  URL_ENC_IN="$1" LC_ALL=C awk '
    BEGIN {
      for (i = 1; i < 256; i++) ord[sprintf("%c", i)] = i
      s = ENVIRON["URL_ENC_IN"]
      out = ""
      n = length(s)
      for (i = 1; i <= n; i++) {
        c = substr(s, i, 1)
        if (c ~ /^[A-Za-z0-9._~-]$/) out = out c
        else out = out sprintf("%%%02X", ord[c])
      }
      printf "%s", out
      exit
    }
  '
}

# Wrap a string as a JSON string literal so TanStack Router's default
# JSON-based query parser keeps numeric-looking usernames (`1e5`, `1.0`,
# 18-digit numbers, `null`, `true`) verbatim as strings.
json_string() {
  JSON_STR_IN="$1" LC_ALL=C awk '
    BEGIN {
      s = ENVIRON["JSON_STR_IN"]
      gsub(/\\/, "\\\\", s)
      gsub(/"/, "\\\"", s)
      printf "\"%s\"", s
      exit
    }
  '
}

# The local page URL to open after install: prefill the newly created account
# on `/login?user=%22<name>%22` when this run created one and did not enrol via code.
open_url() {
  if [ -n "${CREATED_USER:-}" ] && [ -z "${CODE:-}" ] && [ -z "${ENROLLED:-}" ]; then
    printf '%s/login?user=%s' "$URL" "$(url_encode "$(json_string "$CREATED_USER")")"
  else
    printf '%s/' "$URL"
  fi
}

# Leaving, however it ends: a server stopped for a new code is started again
# (after a Ctrl-C, a kill or a failed step before the new one starts), and the
# download is removed.
on_exit() {
  trap '' INT TERM HUP
  resume_halted || true
  rm -rf "$TMP"
  [ -z "${STAGED:-}" ] || rm -rf "$STAGED"
}

do_install() {
  check_platform
  choose_service
  find_others
  [ -z "$CONFLICT" ] || refuse_conflict
  resolve_version
  TMP=$(mktemp -d "${TMPDIR:-/tmp}/droppen-install.XXXXXX")
  HALTED=""
  STAGED=""
  trap on_exit EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  trap 'exit 129' HUP
  download_and_verify
  choose_port
  URL=http://127.0.0.1:$PORT
  step "Installing"
  MARKER_SERVICE=$SERVICE
  RESTART_PENDING=$(marker_get restart)
  write_marker
  # The local login and the enrolment run the downloaded server, before it
  # replaces anything: a step that fails leaves the device as it was.
  RUN_BIN=$NEW
  ensure_account
  ENROLLED_NOW=""
  enroll
  install_binary
  link_command
  RUN_BIN=$BIN
  step "Starting the server"
  RESTART=0
  if [ "${RESTART_PENDING:-}" = 1 ] || [ -n "$ENROLLED_NOW" ]; then RESTART=1; fi
  RUNNING_BY_HAND=""
  service_write
  service_start
  HALTED=""
  if [ "$SERVICE" != none ] || [ -n "$RUNNING_BY_HAND" ]; then
    wait_healthy
  fi
  # Whatever runs now runs the installed binary. With no service: one started
  # by hand was restarted or stopped above, and one started later starts it.
  RESTART_PENDING=""
  write_marker
  LINGER_NOTE=""
  [ "$OS" != linux ] || linger_note
  # The local page, opened only where there is a screen and nothing to enrol.
  if [ "$SERVICE" != none ] && has_display && [ -z "$CODE" ] && [ -z "$ENROLLED" ] && [ "${DROPPEN_NO_OPEN:-}" != 1 ]; then
    target_url=$(open_url)
    if [ "$OS" = macos ]; then
      open "$target_url" >/dev/null 2>&1 || true
    elif command -v xdg-open >/dev/null 2>&1; then
      xdg-open "$target_url" >/dev/null 2>&1 || true
    fi
  fi
  report_others
  say ""
  if [ "$SERVICE" = none ] && [ -z "$RUNNING_BY_HAND" ]; then
    say "Droppen $VERSION is installed. There is no systemd user session here, so nothing starts it."
    say_zh "Droppen $VERSION 已安装；这里没有 systemd 用户会话，需要你自己启动它。"
    say "Start it now, and from your init system at boot:"
    say ""
    say "    $(manual_command)"
  else
    say "Droppen $VERSION is running on 127.0.0.1:$PORT."
    say_zh "Droppen $VERSION 已在 127.0.0.1:$PORT 运行。"
  fi
  say ""
  if [ -n "$ENROLLED" ]; then
    say "  Use it:     on my.droppen.app, from any device signed in to your account"
    if has_display; then say "  Local page: $URL (signing in as $ACCOUNT_NOTE)"; fi
  elif has_display; then
    say "  Local page: $URL"
    say "  Sign in:    $ACCOUNT_NOTE"
    say "  Next:       choose \"Sign in to Droppen\" on that page to add this device to your Droppen account"
  else
    say "  Join:       on my.droppen.app, $WHERE_CODES; then run the installer again with DROPPEN_CODE=<code>"
    say "  Local page: on this device only; from elsewhere, an SSH tunnel to port $PORT, signing in as $ACCOUNT_NOTE"
  fi
  say "  Command:    $CMD (the server; $BIN_NAME is the same program)"
  say "  Service:    $(service_describe), port $PORT"
  say "  Data:       $DATA_DIR (instance $INSTANCE), $CONFIG_DIR"
  say "  Logs:       $(service_logs)"
  say "  Upgrade:    $INSTALL_CMD"
  say "  Uninstall:  $INSTALL_CMD -s -- --uninstall"
  if [ -n "$LINGER_NOTE" ]; then
    say ""
    say "A systemd user service stops when you log out. To keep Droppen running, and start it at boot:"
    say "    sudo loginctl enable-linger $ME"
  fi
  if [ "$OS" = macos ]; then
    say ""
    say "This is the server, for background and headless use. For everyday use, the"
    say "Droppen desktop App is recommended: $RELEASES_URL/releases/latest"
    say_zh "这是后台/无界面使用的服务端；日常使用推荐 Droppen 桌面 App（同一发布页）。"
  fi
}

# ---------------------------------------------------------------- uninstall

# Canonical directory path, POSIX-portable (no `readlink -f`).
real_dir() {
  [ -d "$1" ] || return 1
  (cd "$1" 2>/dev/null && pwd -P)
}

UNINSTALL_TMP=""

cleanup_uninstall_tmp() {
  [ -z "${UNINSTALL_TMP:-}" ] || rm -rf "$UNINSTALL_TMP"
  UNINSTALL_TMP=""
}

uninstall_on_exit() {
  trap '' INT TERM HUP
  cleanup_uninstall_tmp
}

# Process table snapshot: pid ppid uid pgid args (untruncated where supported).
# Deliberately does NOT set LC_ALL=C so non-ASCII paths in args are not escaped.
list_procs() {
  ps -ww -eo pid=,ppid=,uid=,pgid=,args= 2>/dev/null || ps -eo pid=,ppid=,uid=,pgid=,args= 2>/dev/null || true
}

# Executable path from /proc on Linux, if readable. Uses `-L` so a binary
# replaced while a shim stayed running ("... (deleted)") is still read.
proc_exe() { # pid
  [ "$OS" = linux ] && [ -L "/proc/$1/exe" ] || return 1
  readlink "/proc/$1/exe" 2>/dev/null
}

# Path to Linux /proc/<pid>/stat (separated so unit tests can feed synthetic stat lines).
proc_stat_file() { # pid
  printf '/proc/%s/stat' "$1"
}

# Path to Linux /proc/<pid>/cmdline (separated so unit tests can feed synthetic cmdlines).
proc_cmdline_file() { # pid
  printf '/proc/%s/cmdline' "$1"
}

# Process start-time token:
# - Linux: field 22 of /proc/<pid>/stat (ticks since boot, immune to wall-clock
#   steps, matching droppen-base's procs::start_token), parsed after the last
#   ')' so process names containing spaces or parentheses do not shift fields.
#   Falls back to `LC_ALL=C ps -o lstart=` when /proc/<pid>/stat is absent.
# - macOS: `LC_ALL=C ps -o lstart=` (queried separately from `list_procs` so
#   lstart formatting stays locale-independent without escaping args paths).
proc_start() { # pid
  if [ "$OS" = linux ]; then
    ps_stat=$(proc_stat_file "$1")
    if [ -r "$ps_stat" ]; then
      awk '
        {
          s = $0
          last = 0
          for (i = length(s); i >= 1; i--) {
            if (substr(s, i, 1) == ")") { last = i; break }
          }
          if (last == 0) next
          rest = substr(s, last + 1)
          sub(/^[ \t]+/, "", rest)
          n = split(rest, f, /[ \t]+/)
          if (n >= 20 && f[20] ~ /^[0-9]+$/) print f[20]
        }
      ' "$ps_stat" 2>/dev/null
      return 0
    fi
  fi
  LC_ALL=C ps -o lstart= -p "$1" 2>/dev/null | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//'
}

# Live ppid and pgid of `pid`, as "<ppid> <pgid>".
proc_ppid_pgid() { # pid
  ps -o ppid=,pgid= -p "$1" 2>/dev/null | awk 'NR == 1 { print $1, $2 }'
}

# Live pgid of `pid`.
proc_pgid() { # pid
  ps -o pgid=,ppid= -p "$1" 2>/dev/null | awk 'NR == 1 { print $1 }'
}

# Live args of `pid` (untruncated even when COLUMNS is exported, trimmed
# identically to the awk snapshot: ASCII spaces/tabs only).
proc_args() { # pid
  (ps -o args= -p "$1" -ww 2>/dev/null || ps -o args= -p "$1" 2>/dev/null) | awk '{ sub(/^[ \t]+/, ""); sub(/[ \t]+$/, ""); print }'
}

# Verify a Linux code-server process's live /proc/<pid>/cmdline NUL-delimited
# argv: executable must be code-server (or node/nodejs/sh/bash/dash running a
# code-server path) before the first `--` option, with `--auth none`,
# `--bind-addr 127.0.0.1:<port>`, and `--user-data-dir <inst>/apps/<id>`.
verify_cs_cmdline() { # cmdline_file, inst1, inst2
  [ -r "$1" ] || return 1
  tr '\0\n' '\n\037' <"$1" 2>/dev/null | VCS_INST1="$2" VCS_INST2="$3" awk '
    function valid_udd(v, p,    t) {
      if (p == "" || substr(v, 1, length(p)) != p) return 0
      t = substr(v, length(p) + 1)
      return (t != "" && t != "." && t != ".." && index(t, "/") == 0 && index(t, "\037") == 0)
    }
    BEGIN {
      p1 = ENVIRON["VCS_INST1"] "/apps/"
      p2 = (ENVIRON["VCS_INST2"] != "" && ENVIRON["VCS_INST2"] != ENVIRON["VCS_INST1"]) ? (ENVIRON["VCS_INST2"] "/apps/") : ""
    }
    { argv[++argc] = $0 }
    END {
      if (argc < 2) exit 1
      for (k = 1; k <= argc && argv[k] !~ /^--/; k++) ;
      if (k < 2 || k > 3 || k > argc) exit 1
      base = argv[1]; sub(/^.*\//, "", base)
      if (k == 2) { if (base != "code-server") exit 1 }
      else if (base !~ /^(node|nodejs|code-server|sh|bash|dash)$/ || argv[2] !~ /(^|[\/._-])code-server([\/._-]|$)/) exit 1
      auth = 0; bind = 0; inst = 0
      for (i = k; i <= argc && argv[i] != "--"; i++) {
        a = argv[i]
        if (a == "--auth") { auth = (++i <= argc && argv[i] == "none") ? 1 : 0 }
        else if (substr(a, 1, 7) == "--auth=") { auth = (a == "--auth=none") ? 1 : 0 }
        else if (a == "--bind-addr") { bind = (++i <= argc && argv[i] ~ /^127\.0\.0\.1:[0-9]+$/) ? 1 : 0 }
        else if (substr(a, 1, 12) == "--bind-addr=") { bind = (substr(a, 13) ~ /^127\.0\.0\.1:[0-9]+$/) ? 1 : 0 }
        else if (a == "--user-data-dir" || substr(a, 1, 16) == "--user-data-dir=") {
          val = (a == "--user-data-dir") ? (++i <= argc ? argv[i] : "") : substr(a, 17)
          inst = (valid_udd(val, p1) || valid_udd(val, p2)) ? 1 : 0
        }
      }
      exit (auth && bind && inst) ? 0 : 1
    }
  '
}

# Whether `path` names the executable this installer's server runs (including
# the `droppen` link, `.prev`/`.bad` rollback copies, canonicalized HOME, and
# Linux's ` (deleted)` suffix).
is_our_shim_exe() { # path
  shim_exe=${1% (deleted)}
  case "$shim_exe" in
    "$BIN" | "$CMD" | "$BIN.prev" | "$BIN.bad" | "$REAL_BIN" | "$REAL_CMD" | "$REAL_BIN.prev" | "$REAL_BIN.bad")
      return 0 ;;
    *) return 1 ;;
  esac
}

shim_count_label() { # pty_count, session_count
  parts=""
  if [ "$1" -gt 0 ]; then
    if [ "$1" -eq 1 ]; then parts="1 terminal"; else parts="$1 terminals"; fi
  fi
  if [ "$2" -gt 0 ]; then
    if [ "$2" -eq 1 ]; then ses="1 agent session"; else ses="$2 agent sessions"; fi
    parts="${parts:+$parts and }$ses"
  fi
  printf '%s' "$parts"
}

shim_kind_label() { # pty | session
  if [ "$1" = pty ]; then printf 'terminal'; else printf 'agent session'; fi
}

# Whether a pid is still running (not gone and not a zombie waiting to be reaped).
pid_alive() { # pid
  kill -0 "$1" 2>/dev/null || return 1
  case "$(ps -o stat= -p "$1" 2>/dev/null | tr -d '[:space:]')" in
    "" | Z*) return 1 ;;
    *) return 0 ;;
  esac
}

# Strict fail-closed identity check (same contract as droppen-base's
# is_same_process_strict): true ONLY when pid > 1 is live (non-zombie) AND both
# recorded and current start-time tokens are non-empty and identical.
same_proc_strict() { # pid, recorded_start
  sp_pid=$1; sp_rec=$2
  [ -n "$sp_pid" ] && [ "$sp_pid" -gt 1 ] && [ "$sp_pid" != "$$" ] || return 1
  [ -n "$sp_rec" ] || return 1
  pid_alive "$sp_pid" || return 1
  sp_now=$(proc_start "$sp_pid" || true)
  [ -n "$sp_now" ] && [ "$sp_now" = "$sp_rec" ]
}

# Signal a verified child (its process group ONLY while the recorded group
# leader itself still passes same_proc_strict; never signal -pgid once the
# leader is gone or its pid has been reused). Appends to SIGNALED_GROUPS when
# a process group was signalled so same-group members are not signalled twice,
# and increments SIGNALS_SENT whenever a signal is issued.
signal_verified_child() { # signal, cpid, cpgid, cstart, my_pgid
  sv_sig=$1; sv_pid=$2; sv_pgid=$3; sv_start=$4; sv_my_pg=$5
  same_proc_strict "$sv_pid" "$sv_start" || return 0
  if [ -n "$sv_pgid" ] && [ "$sv_pgid" = "$sv_pid" ] && [ "$sv_pgid" -gt 1 ] && [ "$sv_pgid" != "$sv_my_pg" ]; then
    kill "-$sv_sig" "-$sv_pgid" 2>/dev/null || true
    SIGNALED_GROUPS="${SIGNALED_GROUPS} ${sv_pgid} "
    SIGNALS_SENT=$((SIGNALS_SENT + 1))
  else
    kill "-$sv_sig" "$sv_pid" 2>/dev/null || true
    SIGNALS_SENT=$((SIGNALS_SENT + 1))
  fi
}

# Signal one verified process (shim or recorded group member).
signal_verified_pid() { # signal, pid, recorded_start
  same_proc_strict "$2" "$3" || return 0
  kill "-$1" "$2" 2>/dev/null || true
  SIGNALS_SENT=$((SIGNALS_SENT + 1))
}

# Whether any recorded process across the given 3-column (pid, pgid, start)
# files (optionally prefixed with `group:` or `pid:`) is still alive with its
# original start-time identity.
any_verified_alive() { # [group:|pid:]file...
  ava_tab=$(printf '\t')
  for ava_arg in "$@"; do
    case "$ava_arg" in
      group:* | pid:*) ava_path=${ava_arg#*:} ;;
      *) ava_path=$ava_arg ;;
    esac
    while IFS="$ava_tab" read -r ava_pid ava_pgid ava_start; do
      [ -n "$ava_pid" ] || continue
      same_proc_strict "$ava_pid" "$ava_start" && return 0
    done <"$ava_path"
  done
  return 1
}

# Record verified children and group members of `parent_pid` into 3-column
# (pid, pgid, start) files. Re-checks live ppid/pgid AFTER reading each start
# time, and only records group members whose group leader passed verification.
record_family() { # parent_pid, children_spec, members_spec, children_file, members_file, initial_groups
  rf_parent=$1; rf_children=$2; rf_members=$3; rf_cfile=$4; rf_mfile=$5; rf_groups=$6
  if [ -n "$rf_children" ]; then
    rf_old_ifs=$IFS
    IFS=,
    for rf_spec in $rf_children; do
      [ -n "$rf_spec" ] || continue
      rf_cpid=${rf_spec%%:*}
      rf_cpgid=${rf_spec#*:}
      rf_cstart=$(proc_start "$rf_cpid" || true)
      [ -n "$rf_cstart" ] || continue
      # Re-verify parent and process group AFTER reading start time.
      rf_pair=$(proc_ppid_pgid "$rf_cpid" || true)
      if [ "$rf_pair" = "$rf_parent $rf_cpgid" ]; then
        printf '%s\t%s\t%s\n' "$rf_cpid" "$rf_cpgid" "$rf_cstart" >>"$rf_cfile"
        if [ -n "$rf_cpgid" ] && [ "$rf_cpgid" = "$rf_cpid" ] && [ "$rf_cpgid" -gt 1 ] && [ "$rf_cpgid" != "$MY_PGID" ]; then
          rf_groups="${rf_groups} ${rf_cpgid} "
        fi
      fi
    done
    IFS=$rf_old_ifs
  fi
  if [ -n "$rf_members" ]; then
    rf_old_ifs=$IFS
    IFS=,
    for rf_mspec in $rf_members; do
      [ -n "$rf_mspec" ] || continue
      rf_mpid=${rf_mspec%%:*}
      rf_mpgid=${rf_mspec#*:}
      # Only record group members whose group leader passed verification.
      case "$rf_groups" in *" $rf_mpgid "*) ;; *) continue ;; esac
      rf_mstart=$(proc_start "$rf_mpid" || true)
      [ -n "$rf_mstart" ] || continue
      # Re-verify process group AFTER reading start time.
      rf_cur_pgid=$(proc_pgid "$rf_mpid" || true)
      if [ "$rf_cur_pgid" = "$rf_mpgid" ]; then
        printf '%s\t%s\t%s\n' "$rf_mpid" "$rf_mpgid" "$rf_mstart" >>"$rf_mfile"
      fi
    done
    IFS=$rf_old_ifs
  fi
}

# One signal pass (TERM or KILL) over tagged 3-column files (`group:<file>`
# signals verified group leaders as `-pgid`, `pid:<file>` signals individual
# pids while skipping groups already signalled in this pass).
signal_recorded_pass() { # signal, tagged_file...
  srp_sig=$1
  shift
  srp_tab=$(printf '\t')
  SIGNALED_GROUPS=""
  for srp_spec in "$@"; do
    srp_mode=${srp_spec%%:*}
    srp_path=${srp_spec#*:}
    while IFS="$srp_tab" read -r srp_pid srp_pgid srp_start; do
      [ -n "$srp_pid" ] || continue
      case "$SIGNALED_GROUPS" in *" $srp_pgid "*) continue ;; esac
      if [ "$srp_mode" = group ]; then
        signal_verified_child "$srp_sig" "$srp_pid" "$srp_pgid" "$srp_start" "$MY_PGID"
      else
        signal_verified_pid "$srp_sig" "$srp_pid" "$srp_start"
      fi
    done <"$srp_path"
  done
}

warn_cs_left_running() { # pids, note
  wcl_note=${2:+; $2}
  warn "VS Code (code-server) is still running (pid $1$wcl_note) and has no password: anyone using this computer can open it. Stop it with: kill $1"
}

warn_cs_unverified() { # pid, reason
  warn "Left pid $1 running: it may be VS Code opened from Droppen, but this could not be confirmed ($2). Check it with: ps -ww -o pid,args -p $1"
}

warn_cs_check_failed() { # reason
  warn "VS Code opened from Droppen may still be running ($1) and has no password; find it with: ps -ww -eo pid,args | grep code-server"
}

# Stop recorded processes in the caller-supplied order: TERM, wait up to 2s,
# escalate to KILL if any verified process remains, wait up to 1s, and report.
stop_recorded() { # desc, kind(shim|code-server), tagged_file...
  sr_desc=$1; sr_kind=$2
  shift 2
  say "Stopping $sr_desc from instance $INSTANCE..."
  SIGNALS_SENT=0

  signal_recorded_pass TERM "$@"

  sr_i=0
  while [ "$sr_i" -lt 20 ]; do
    any_verified_alive "$@" || break
    sr_i=$((sr_i + 1))
    sleep 0.1
  done

  if any_verified_alive "$@"; then
    signal_recorded_pass KILL "$@"
    sr_i=0
    while [ "$sr_i" -lt 10 ]; do
      any_verified_alive "$@" || break
      sr_i=$((sr_i + 1))
      sleep 0.1
    done
  fi

  sr_tab=$(printf '\t')
  still_alive=""
  for sr_spec in "$@"; do
    sr_path=${sr_spec#*:}
    while IFS="$sr_tab" read -r sr_pid sr_pgid sr_start; do
      [ -n "$sr_pid" ] || continue
      if same_proc_strict "$sr_pid" "$sr_start"; then still_alive="${still_alive:+$still_alive }$sr_pid"; fi
    done <"$sr_path"
  done
  if [ -n "$still_alive" ]; then
    if [ "$sr_kind" = code-server ]; then
      warn_cs_left_running "$still_alive" ""
    else
      warn "some processes from instance $INSTANCE did not exit (pids: $still_alive)"
    fi
  elif [ "$SIGNALS_SENT" -eq 0 ]; then
    warn "could not verify or signal $sr_desc from instance $INSTANCE (already exited or changed identity)"
  else
    say "Stopped $sr_desc from instance $INSTANCE"
  fi
}

# Stop detached `pty-shim` (terminals) and `session-shim` (agent sessions) that
# outlive the service by design (`KillMode=process` on systemd,
# `AbandonProcessGroup` on launchd) — only for THIS user, THIS binary, and THIS
# instance. Processes whose ownership cannot be proven are left alone and
# reported. Best-effort: internal failures warn and let uninstall finish.
# Never prompts, so unattended `--uninstall` runs to completion.
stop_instance_shims() {
  command -v ps >/dev/null 2>&1 || return 0
  MY_UID=$(id -u)
  MY_PGID=$(ps -o pgid= -p "$$" 2>/dev/null | tr -dc '0-9' || true)
  REAL_BIN_DIR=$(real_dir "$BIN_DIR" || printf '%s' "$BIN_DIR")
  REAL_BIN=$REAL_BIN_DIR/$BIN_NAME
  REAL_CMD=$REAL_BIN_DIR/$CMD_NAME
  INSTANCE_DIR=$DATA_DIR/instances/$INSTANCE
  REAL_DATA_DIR=$(real_dir "$DATA_DIR" || printf '%s' "$DATA_DIR")
  REAL_INSTANCE_DIR=$REAL_DATA_DIR/instances/$INSTANCE

  UNINSTALL_TMP=$(mktemp -d "${TMPDIR:-/tmp}/droppen-uninstall.XXXXXX" 2>/dev/null || true)
  if [ -z "$UNINSTALL_TMP" ] || [ ! -d "$UNINSTALL_TMP" ]; then
    UNINSTALL_TMP=""
    warn "could not create a temporary directory to check running terminals/sessions; continuing uninstall"
    return 0
  fi

  shim_tmp=$UNINSTALL_TMP/classified
  shims_file=$UNINSTALL_TMP/shims
  children_file=$UNINSTALL_TMP/children
  members_file=$UNINSTALL_TMP/members
  uncertain_tmp=$UNINSTALL_TMP/uncertain
  self_tmp=$UNINSTALL_TMP/self
  # Use `printf ''` rather than `:` (a POSIX special built-in whose redirection
  # error aborts dash immediately even inside `if` / `||`).
  if ! (printf '' >"$shims_file" && printf '' >"$children_file" && printf '' >"$members_file" && printf '' >"$uncertain_tmp" && printf '' >"$self_tmp") 2>/dev/null; then
    warn "could not create temporary files to check running terminals/sessions; continuing uninstall"
    cleanup_uninstall_tmp
    return 0
  fi

  # Pass paths via ENVIRON rather than `awk -v` so backslashes in HOME stay literal.
  if ! list_procs | \
    SHIM_MY_UID="$MY_UID" \
    SHIM_MY_PID="$$" \
    SHIM_CONFLICT="${CONFLICT:-}" \
    SHIM_BIN1="$BIN" \
    SHIM_BIN2="$CMD" \
    SHIM_BIN3="$REAL_BIN" \
    SHIM_BIN4="$REAL_CMD" \
    SHIM_INST1="$INSTANCE_DIR" \
    SHIM_INST2="$REAL_INSTANCE_DIR" \
    SHIM_INSTANCE="$INSTANCE" \
    awk '
    function strip_known(str, p1, p2,    pos) {
      if (p1 != "") {
        while ((pos = index(str, p1)) > 0) {
          str = substr(str, 1, pos - 1) substr(str, pos + length(p1))
        }
      }
      if (p2 != "" && p2 != p1) {
        while ((pos = index(str, p2)) > 0) {
          str = substr(str, 1, pos - 1) substr(str, pos + length(p2))
        }
      }
      return str
    }
    BEGIN {
      my_uid = ENVIRON["SHIM_MY_UID"]
      my_pid = ENVIRON["SHIM_MY_PID"]
      conflict = ENVIRON["SHIM_CONFLICT"]
      bin1 = ENVIRON["SHIM_BIN1"]
      bin2 = ENVIRON["SHIM_BIN2"]
      bin3 = ENVIRON["SHIM_BIN3"]
      bin4 = ENVIRON["SHIM_BIN4"]
      inst1 = ENVIRON["SHIM_INST1"]
      inst2 = ENVIRON["SHIM_INST2"]
      inst_name = ENVIRON["SHIM_INSTANCE"]

      bins[bin1] = 1
      if (bin2 != "") bins[bin2] = 1
      if (bin3 != "") bins[bin3] = 1
      if (bin4 != "") bins[bin4] = 1
      bins[bin1 ".prev"] = 1
      bins[bin1 ".bad"] = 1
      if (bin3 != "") {
        bins[bin3 ".prev"] = 1
        bins[bin3 ".bad"] = 1
      }
    }
    {
      if (NF < 5) next
      pid = $1; ppid = $2; uid = $3; pgid = $4
      if (pid !~ /^[0-9]+$/ || ppid !~ /^[0-9]+$/ || uid !~ /^[0-9]+$/ || pgid !~ /^[0-9]+$/) next
      all_ppid[pid] = ppid
      all_pgid[pid] = pgid
      if (uid != my_uid) next
      args = $0
      sub(/^[ \t]*[0-9]+[ \t]+[0-9]+[ \t]+[0-9]+[ \t]+[0-9]+[ \t]+/, "", args)
      n_mine++
      mine_pid[n_mine] = pid
      mine_args[pid] = args
    }
    END {
      cur = my_pid
      hops = 0
      while (cur != "" && cur != "0" && cur != "1" && hops < 128) {
        if (cur in ancestors) break
        ancestors[cur] = 1
        cur = all_ppid[cur]
        hops++
      }
      my_pgid = all_pgid[my_pid]

      for (i = 1; i <= n_mine; i++) {
        pid = mine_pid[i]
        if (pid == my_pid) continue
        args = mine_args[pid]

        exe_ok = 0
        kind = ""
        rest = ""
        exe_head = ""
        for (b in bins) {
          if (b == "") continue
          p_pty = b " pty-shim"
          p_ses = b " session-shim"
          if (args == p_pty || substr(args, 1, length(p_pty) + 1) == p_pty " ") {
            exe_ok = 1; kind = "pty"; exe_head = b; rest = substr(args, length(p_pty) + 2); break
          }
          if (args == p_ses || substr(args, 1, length(p_ses) + 1) == p_ses " ") {
            exe_ok = 1; kind = "session"; exe_head = b; rest = substr(args, length(p_ses) + 2); break
          }
        }
        if (!exe_ok) {
          clean_args = strip_known(args, inst1, inst2)
          sep = index(clean_args, " -- ")
          # Inspect before the command separator so shells/commands mentioning
          # pty-shim after `--` are never misread.
          head_limit = (sep > 0) ? index(args, " -- ") : 0
          head = (head_limit > 0) ? substr(args, 1, head_limit - 1) : args
          idx_pty = index(head, " pty-shim ")
          idx_ses = index(head, " session-shim ")
          if (idx_pty > 0 && (idx_ses == 0 || idx_pty < idx_ses)) {
            kind = "pty"; exe_head = substr(args, 1, idx_pty - 1); rest = substr(args, idx_pty + length(" pty-shim "))
          } else if (idx_ses > 0) {
            kind = "session"; exe_head = substr(args, 1, idx_ses - 1); rest = substr(args, idx_ses + length(" session-shim "))
          } else {
            continue
          }
        }

        sub_dir = (kind == "pty") ? "/pty-shims/" : "/session-shims/"
        pref1 = inst1 sub_dir
        pref2 = (inst2 != "") ? (inst2 sub_dir) : ""

        # Locate --exit-file before the `--` command separator. Match our exact
        # instance prefix first so a HOME containing ` --` still parses cleanly.
        exit_file = ""
        inst_ok = 0
        padded = " " rest
        ef_pos = index(padded, " --exit-file ")
        ef_len = length(" --exit-file ")
        if (ef_pos == 0) {
          ef_pos = index(padded, " --exit-file=")
          ef_len = length(" --exit-file=")
        }
        if (ef_pos > 0) {
          before_ef = substr(padded, 1, ef_pos - 1)
          before_ef_clean = strip_known(before_ef, inst1, inst2)
          if (index(before_ef_clean, " -- ") == 0) {
            after = substr(padded, ef_pos + ef_len)
            if (substr(after, 1, length(pref1)) == pref1) {
              tail = substr(after, length(pref1) + 1)
              sub(/[ \t].*$/, "", tail)
              exit_file = pref1 tail
              if (tail != "" && index(tail, "/") == 0 && index(exit_file, "/../") == 0 && substr(exit_file, length(exit_file) - 2) != "/..") {
                inst_ok = 1
              }
            } else if (pref2 != "" && substr(after, 1, length(pref2)) == pref2) {
              tail = substr(after, length(pref2) + 1)
              sub(/[ \t].*$/, "", tail)
              exit_file = pref2 tail
              if (tail != "" && index(tail, "/") == 0 && index(exit_file, "/../") == 0 && substr(exit_file, length(exit_file) - 2) != "/..") {
                inst_ok = 1
              }
            } else {
              sep = index(after, " -- ")
              ef_chunk = (sep > 0) ? substr(after, 1, sep - 1) : after
              next_opt = index(ef_chunk, " --")
              exit_file = (next_opt > 0) ? substr(ef_chunk, 1, next_opt - 1) : ef_chunk
              sub(/[ \t]+$/, "", exit_file)
            }
          }
        }

        if (exe_ok && inst_ok && conflict == "") {
          is_self = (pid in ancestors) ? 1 : 0
          children = ""
          delete child_seen
          delete child_pgids
          for (j = 1; j <= n_mine; j++) {
            cpid = mine_pid[j]
            if (all_ppid[cpid] != pid) continue
            if (cpid in ancestors || (my_pgid != "" && all_pgid[cpid] == my_pgid)) {
              is_self = 1
            }
            cpg = all_pgid[cpid]
            child_seen[cpid] = 1
            if (cpg == cpid && cpg != "" && cpg != "0" && cpg != "1" && cpg != my_pgid) {
              child_pgids[cpg] = 1
            }
            entry = cpid ":" cpg
            children = (children == "") ? entry : (children "," entry)
          }
          members = ""
          for (j = 1; j <= n_mine; j++) {
            mpid = mine_pid[j]
            if (mpid == pid || mpid == my_pid || (mpid in child_seen)) continue
            if (!(all_pgid[mpid] in child_pgids)) continue
            if (mpid in ancestors) {
              is_self = 1
              continue
            }
            mentry = mpid ":" all_pgid[mpid]
            members = (members == "") ? mentry : (members "," mentry)
          }
          if (is_self) {
            printf "SELF\t%s\t%s\n", kind, pid
          } else {
            clean_snap = args
            sub(/^[ \t]+/, "", clean_snap)
            sub(/[ \t]+$/, "", clean_snap)
            c_out = (children == "") ? "-" : children
            m_out = (members == "") ? "-" : members
            printf "MATCH\t%s\t%s\t%s\t%s\t%s\n", kind, pid, c_out, m_out, clean_snap
          }
        } else if (exe_ok && inst_ok && conflict != "") {
          printf "UNCERTAIN\t%s\t%s\t%s\n", kind, pid, conflict
        } else if (exe_ok && exit_file == "") {
          printf "UNCERTAIN\t%s\t%s\tcould not confirm its instance directory\n", kind, pid
        } else if (!exe_ok && inst_ok) {
          printf "UNCERTAIN\t%s\t%s\tstarted by a different binary\n", kind, pid
        } else if (!exe_ok && !inst_ok && exit_file != "") {
          # Under LC_ALL=C with a non-ASCII HOME, ps may mangle the leading HOME
          # bytes while leaving the fixed suffix intact: warn instead of ignoring.
          rel_suf = "/.local/share/remote-hand/instances/" inst_name sub_dir
          suf_pos = index(exit_file, rel_suf)
          if (suf_pos > 0) {
            suf_tail = substr(exit_file, suf_pos + length(rel_suf))
            if (suf_tail != "" && index(suf_tail, "/") == 0 && (exe_head ~ /\/\.local\/share\/remote-hand\/bin\/(remote-hand-server(\.(prev|bad))?|droppen)$/)) {
              printf "UNCERTAIN\t%s\t%s\tcould not verify full path\n", kind, pid
            }
          }
        }
      }
    }
  ' >"$shim_tmp"; then
    warn "could not inspect running terminals/sessions; continuing uninstall"
    cleanup_uninstall_tmp
    return 0
  fi

  pty_count=0
  ses_count=0
  TAB=$(printf '\t')
  while IFS="$TAB" read -r tag kind pid children_spec members_spec snap_args; do
    [ -n "$tag" ] || continue
    case "$tag" in
      MATCH)
        [ "$children_spec" != - ] || children_spec=""
        [ "$members_spec" != - ] || members_spec=""
        # Record start time FIRST, then re-verify identity against the live
        # process so a pid reused between the snapshot and here is never
        # recorded under its new owner's start time.
        sstart=$(proc_start "$pid" || true)
        if [ -z "$sstart" ]; then
          if pid_alive "$pid"; then
            printf '%s\t%s\tcould not read start time\n' "$kind" "$pid" >>"$uncertain_tmp"
          fi
          continue
        fi
        if [ "$OS" = linux ]; then
          exe=$(proc_exe "$pid" || true)
          if [ -z "$exe" ]; then
            if pid_alive "$pid"; then
              printf '%s\t%s\tcould not verify /proc/%s/exe\n' "$kind" "$pid" "$pid" >>"$uncertain_tmp"
            fi
            continue
          fi
          if ! is_our_shim_exe "$exe"; then
            printf '%s\t%s\texecutable %s does not match %s\n' "$kind" "$pid" "$exe" "$BIN" >>"$uncertain_tmp"
            continue
          fi
        else
          cur_args=$(proc_args "$pid" || true)
          if [ -z "$cur_args" ] || [ "$cur_args" != "$snap_args" ]; then
            if pid_alive "$pid"; then
              printf '%s\t%s\tcommand line no longer matches snapshot\n' "$kind" "$pid" >>"$uncertain_tmp"
            fi
            continue
          fi
        fi
        printf '%s\t0\t%s\n' "$pid" "$sstart" >>"$shims_file"
        record_family "$pid" "$children_spec" "$members_spec" "$children_file" "$members_file" ""
        if [ "$kind" = pty ]; then
          pty_count=$((pty_count + 1))
        else
          ses_count=$((ses_count + 1))
        fi ;;
      SELF)
        printf '%s\t%s\n' "$kind" "$pid" >>"$self_tmp" ;;
      UNCERTAIN)
        printf '%s\t%s\t%s\n' "$kind" "$pid" "$children_spec" >>"$uncertain_tmp" ;;
    esac
  done <"$shim_tmp"

  if [ -s "$shims_file" ]; then
    desc=$(shim_count_label "$pty_count" "$ses_count")
    # Signal verified children first (while shims are still alive and before any
    # reparenting), then recorded group members ONLY when their group leader was
    # not signalled as a group, then the shims themselves so they do not linger 15s.
    stop_recorded "$desc" shim "group:$children_file" "pid:$members_file" "pid:$shims_file"
  fi

  while IFS="$TAB" read -r kind pid; do
    [ -n "$pid" ] || continue
    warn "left $(shim_kind_label "$kind") pid $pid running (this uninstall is running inside it)"
  done <"$self_tmp"

  while IFS="$TAB" read -r kind pid reason; do
    [ -n "$pid" ] || continue
    warn "left unverified $(shim_kind_label "$kind") process pid $pid running ($reason); stop it manually if it belongs to this install"
  done <"$uncertain_tmp"

  cleanup_uninstall_tmp
}

# Stop detached `code-server` (VS Code) instances that outlive the service by
# design (`process_group(0)` + `kill_on_drop(false)` in droppen-workbench) —
# only for THIS user and THIS instance (`--user-data-dir <inst>/apps/<id>`,
# `--auth none`, `--bind-addr 127.0.0.1:<port>`). User-run `code-server`
# instances, other Droppen instances, and anything whose ownership cannot be
# proven are left alone (and unverified matches for this instance are reported
# via warning). Best-effort and non-interactive, matching `stop_instance_shims`.
stop_instance_code_servers() {
  if ! command -v ps >/dev/null 2>&1; then
    warn_cs_check_failed "ps is not available"
    return 0
  fi
  MY_UID=$(id -u)
  MY_PGID=$(ps -o pgid= -p "$$" 2>/dev/null | tr -dc '0-9' || true)
  INSTANCE_DIR=$DATA_DIR/instances/$INSTANCE
  REAL_DATA_DIR=$(real_dir "$DATA_DIR" || printf '%s' "$DATA_DIR")
  REAL_INSTANCE_DIR=$REAL_DATA_DIR/instances/$INSTANCE
  CS_HOME1=${HOME:-}
  CS_HOME2=$(real_dir "$CS_HOME1" 2>/dev/null || true)
  CS_HOME3=""
  case "$DATA_DIR" in
    */.local/share/remote-hand) CS_HOME3=${DATA_DIR%/.local/share/remote-hand} ;;
  esac

  UNINSTALL_TMP=$(mktemp -d "${TMPDIR:-/tmp}/droppen-uninstall-apps.XXXXXX" 2>/dev/null || true)
  if [ -z "$UNINSTALL_TMP" ] || [ ! -d "$UNINSTALL_TMP" ]; then
    UNINSTALL_TMP=""
    warn_cs_check_failed "could not create a temporary directory"
    return 0
  fi

  ps_snap=$UNINSTALL_TMP/ps
  cs_tmp=$UNINSTALL_TMP/classified
  leaders_file=$UNINSTALL_TMP/leaders
  children_file=$UNINSTALL_TMP/children
  members_file=$UNINSTALL_TMP/members
  uncertain_tmp=$UNINSTALL_TMP/uncertain
  self_tmp=$UNINSTALL_TMP/self
  if ! (printf '' >"$leaders_file" && printf '' >"$children_file" && printf '' >"$members_file" && printf '' >"$uncertain_tmp" && printf '' >"$self_tmp") 2>/dev/null; then
    warn_cs_check_failed "could not create temporary files"
    cleanup_uninstall_tmp
    return 0
  fi

  if ! list_procs >"$ps_snap" || [ ! -s "$ps_snap" ]; then
    warn_cs_check_failed "could not inspect running processes"
    cleanup_uninstall_tmp
    return 0
  fi

  if ! \
    CS_MY_UID="$MY_UID" \
    CS_MY_PID="$$" \
    CS_CONFLICT="${CONFLICT:-}" \
    CS_INST1="$INSTANCE_DIR" \
    CS_INST2="$REAL_INSTANCE_DIR" \
    CS_INSTANCE="$INSTANCE" \
    CS_HOME1="$CS_HOME1" \
    CS_HOME2="$CS_HOME2" \
    CS_HOME3="$CS_HOME3" \
    awk '
    function valid_tail(after, pref,    t) {
      if (pref == "" || substr(after, 1, length(pref)) != pref) return 0
      t = substr(after, length(pref) + 1); sub(/[ \t].*$/, "", t)
      return (t != "" && t != "." && t != ".." && index(t, "/") == 0)
    }
    function add_uncertain(p, msg) { uncertain[p] = msg; uncertain_order[++n_uncertain] = p }
    function replace_prefix(str, pref,    pos, p, out) {
      if (pref == "" || pref == "/") return str
      p = pref; sub(/\/+$/, "", p)
      if (p == "") return str
      p = p "/"
      out = ""
      while ((pos = index(str, p)) > 0) {
        out = out substr(str, 1, pos - 1) "/H/"
        str = substr(str, pos + length(p))
      }
      return out str
    }
    BEGIN {
      my_uid = ENVIRON["CS_MY_UID"]
      my_pid = ENVIRON["CS_MY_PID"]
      conflict = ENVIRON["CS_CONFLICT"]
      inst1 = ENVIRON["CS_INST1"]
      inst2 = ENVIRON["CS_INST2"]
      inst_name = ENVIRON["CS_INSTANCE"]
      home1 = ENVIRON["CS_HOME1"]
      home2 = ENVIRON["CS_HOME2"]
      home3 = ENVIRON["CS_HOME3"]
      pref1 = inst1 "/apps/"
      pref2 = (inst2 != "" && inst2 != inst1) ? (inst2 "/apps/") : ""
      rel_suf = "/.local/share/remote-hand/instances/" inst_name "/apps/"
    }
    {
      if (NF < 5) next
      pid = $1; ppid = $2; uid = $3; pgid = $4
      if (pid !~ /^[0-9]+$/ || ppid !~ /^[0-9]+$/ || uid !~ /^[0-9]+$/ || pgid !~ /^[0-9]+$/) next
      all_ppid[pid] = ppid
      all_pgid[pid] = pgid
      if (uid != my_uid) next
      args = $0
      sub(/^[ \t]*[0-9]+[ \t]+[0-9]+[ \t]+[0-9]+[ \t]+[0-9]+[ \t]+/, "", args)
      n_mine++
      mine_pid[n_mine] = pid
      mine_args[pid] = args
    }
    END {
      cur = my_pid
      hops = 0
      while (cur != "" && cur != "0" && cur != "1" && hops < 128) {
        if (cur in ancestors) break
        ancestors[cur] = 1
        cur = all_ppid[cur]
        hops++
      }
      my_pgid = all_pgid[my_pid]

      for (i = 1; i <= n_mine; i++) {
        pid = mine_pid[i]
        if (pid == my_pid) continue
        args = mine_args[pid]
        padded = " " args " "

        udd_pos = index(padded, " --user-data-dir ")
        udd_len = length(" --user-data-dir ")
        if (udd_pos == 0) {
          udd_pos = index(padded, " --user-data-dir=")
          udd_len = length(" --user-data-dir=")
        }
        if (udd_pos == 0) continue

        after = substr(padded, udd_pos + udd_len)
        inst_ok = (valid_tail(after, pref1) || valid_tail(after, pref2)) ? 1 : 0
        mangled_inst = 0
        if (!inst_ok) {
          next_opt = index(after, " --")
          udd_chunk = (next_opt > 0) ? substr(after, 1, next_opt - 1) : after
          sub(/[ \t]+$/, "", udd_chunk)
          suf_pos = index(udd_chunk, rel_suf)
          if (suf_pos > 0 && valid_tail(substr(udd_chunk, suf_pos), rel_suf)) mangled_inst = 1
        }
        if (!inst_ok && !mangled_inst) continue

        # Strip HOME prefixes before finding the first ` --` option so a HOME
        # with spaces or ` --` still parses as at most two leading tokens.
        norm_args = replace_prefix(args, home1)
        norm_args = replace_prefix(norm_args, home2)
        norm_args = replace_prefix(norm_args, home3)
        norm_padded = " " norm_args " "
        opt_pos = index(norm_padded, " --")
        head = (opt_pos > 0) ? substr(norm_padded, 1, opt_pos - 1) : norm_padded
        sub(/^[ \t]+/, "", head)
        sub(/[ \t]+$/, "", head)
        n_head = split(head, htok, /[ \t]+/)
        has_cs_name = 0
        if (n_head == 1 || n_head == 2) {
          base = htok[1]
          sub(/^.*\//, "", base)
          if (n_head == 1) {
            if (base == "code-server") has_cs_name = 1
          } else if ((base == "node" || base == "nodejs" || base == "code-server" || base == "sh" || base == "bash" || base == "dash") && htok[2] ~ /(^|[\/._-])code-server([\/._-]|$)/) {
            has_cs_name = 1
          }
        }
        has_auth_none = (index(padded, " --auth none ") > 0 || index(padded, " --auth=none ") > 0) ? 1 : 0
        has_loopback = (padded ~ /[ \t]--bind-addr([ \t]+|=)127\.0\.0\.1:[0-9]+[ \t]/) ? 1 : 0
        flags_ok = (has_auth_none && has_loopback) ? 1 : 0

        if (inst_ok && has_cs_name && flags_ok && conflict == "") {
          matched[pid] = 1; matched_order[++n_matched] = pid
        } else if (inst_ok && has_cs_name && flags_ok && conflict != "") {
          add_uncertain(pid, conflict)
        } else if (inst_ok && has_cs_name && !flags_ok) {
          add_uncertain(pid, "missing expected --bind-addr 127.0.0.1:<port> or --auth none flags")
        } else if (inst_ok && !has_cs_name && flags_ok) {
          add_uncertain(pid, "could not confirm code-server executable")
        } else if (mangled_inst) {
          add_uncertain(pid, "could not verify full path")
        }
      }

      for (k = 1; k <= n_matched; k++) {
        pid = matched_order[k]
        # Skip child/worker processes whose parent or group leader is already matched.
        if (all_ppid[pid] in matched) continue
        spgid = all_pgid[pid]
        if (spgid != pid && (spgid in matched)) continue

        is_self = (pid in ancestors || (my_pgid != "" && spgid == my_pgid)) ? 1 : 0
        children = ""
        delete child_seen
        delete child_pgids
        if (spgid == pid && spgid != "" && spgid != "0" && spgid != "1" && spgid != my_pgid) {
          child_pgids[spgid] = 1
        }
        for (j = 1; j <= n_mine; j++) {
          cpid = mine_pid[j]
          if (all_ppid[cpid] != pid) continue
          if (cpid in ancestors || (my_pgid != "" && all_pgid[cpid] == my_pgid)) {
            is_self = 1
          }
          cpg = all_pgid[cpid]
          child_seen[cpid] = 1
          if (cpg == cpid && cpg != "" && cpg != "0" && cpg != "1" && cpg != my_pgid) {
            child_pgids[cpg] = 1
          }
          entry = cpid ":" cpg
          children = (children == "") ? entry : (children "," entry)
        }
        members = ""
        for (j = 1; j <= n_mine; j++) {
          mpid = mine_pid[j]
          if (mpid == pid || mpid == my_pid || (mpid in child_seen)) continue
          if (!(all_pgid[mpid] in child_pgids)) continue
          if (mpid in ancestors) {
            is_self = 1
            continue
          }
          mentry = mpid ":" all_pgid[mpid]
          members = (members == "") ? mentry : (members "," mentry)
        }
        if (is_self) {
          printf "SELF\t%s\n", pid
        } else {
          clean_snap = mine_args[pid]
          sub(/^[ \t]+/, "", clean_snap)
          sub(/[ \t]+$/, "", clean_snap)
          c_out = (children == "") ? "-" : children
          m_out = (members == "") ? "-" : members
          printf "MATCH\t%s\t%s\t%s\t%s\t%s\n", pid, spgid, c_out, m_out, clean_snap
        }
      }

      for (k = 1; k <= n_uncertain; k++) {
        pid = uncertain_order[k]
        if ((all_ppid[pid] in matched) || (all_pgid[pid] in matched)) continue
        if ((all_ppid[pid] in uncertain) || (all_pgid[pid] != pid && (all_pgid[pid] in uncertain))) continue
        printf "UNCERTAIN\t%s\t%s\n", pid, uncertain[pid]
      }
    }
  ' <"$ps_snap" >"$cs_tmp"; then
    warn_cs_check_failed "could not inspect running processes"
    cleanup_uninstall_tmp
    return 0
  fi

  cs_count=0
  TAB=$(printf '\t')
  while IFS="$TAB" read -r tag pid f3 f4 f5 f6; do
    [ -n "$tag" ] || continue
    case "$tag" in
      MATCH)
        spgid=$f3
        children_spec=$f4
        members_spec=$f5
        snap_args=$f6
        [ "$children_spec" != - ] || children_spec=""
        [ "$members_spec" != - ] || members_spec=""
        # Record start time FIRST, then re-verify live command line (and NUL-
        # delimited /proc/<pid>/cmdline on Linux) and pgid so a pid reused
        # between the snapshot and here is never signalled.
        sstart=$(proc_start "$pid" || true)
        if [ -z "$sstart" ]; then
          if pid_alive "$pid"; then
            printf '%s\tcould not read start time\n' "$pid" >>"$uncertain_tmp"
          fi
          continue
        fi
        if [ "$OS" = linux ]; then
          cs_cmdline=$(proc_cmdline_file "$pid")
          if [ -r "$cs_cmdline" ]; then
            if ! verify_cs_cmdline "$cs_cmdline" "$INSTANCE_DIR" "$REAL_INSTANCE_DIR"; then
              if pid_alive "$pid"; then
                printf '%s\tcould not confirm code-server executable from /proc/%s/cmdline\n' "$pid" "$pid" >>"$uncertain_tmp"
              fi
              continue
            fi
          elif [ "$cs_cmdline" = "/proc/$pid/cmdline" ] && [ -e "/proc/$pid" ]; then
            if pid_alive "$pid"; then
              printf '%s\tcould not read /proc/%s/cmdline\n' "$pid" "$pid" >>"$uncertain_tmp"
            fi
            continue
          fi
        fi
        cur_args=$(proc_args "$pid" || true)
        if [ -z "$cur_args" ] || [ "$cur_args" != "$snap_args" ]; then
          if pid_alive "$pid"; then
            printf '%s\tcommand line no longer matches snapshot\n' "$pid" >>"$uncertain_tmp"
          fi
          continue
        fi
        cur_pgid=$(proc_pgid "$pid" || true)
        if [ -z "$cur_pgid" ] || [ "$cur_pgid" != "$spgid" ]; then
          if pid_alive "$pid"; then
            printf '%s\tprocess group changed since snapshot\n' "$pid" >>"$uncertain_tmp"
          fi
          continue
        fi
        printf '%s\t%s\t%s\n' "$pid" "$spgid" "$sstart" >>"$leaders_file"
        leader_group=""
        if [ -n "$spgid" ] && [ "$spgid" = "$pid" ] && [ "$spgid" -gt 1 ] && [ "$spgid" != "$MY_PGID" ]; then
          leader_group=" ${spgid} "
        fi
        record_family "$pid" "$children_spec" "$members_spec" "$children_file" "$members_file" "$leader_group"
        cs_count=$((cs_count + 1)) ;;
      SELF)
        printf '%s\n' "$pid" >>"$self_tmp" ;;
      UNCERTAIN)
        printf '%s\t%s\n' "$pid" "$f3" >>"$uncertain_tmp" ;;
    esac
  done <"$cs_tmp"

  if [ -s "$leaders_file" ]; then
    desc="$cs_count VS Code (code-server) instances"
    [ "$cs_count" -ne 1 ] || desc="1 VS Code (code-server) instance"
    # Signal code-server leaders first (signalling their process group when
    # they lead one), then children, then any unreached group members.
    stop_recorded "$desc" code-server "group:$leaders_file" "group:$children_file" "pid:$members_file"
  fi

  while IFS="$TAB" read -r pid; do
    [ -n "$pid" ] || continue
    warn_cs_left_running "$pid" "this uninstall is running inside it"
  done <"$self_tmp"

  while IFS="$TAB" read -r pid reason; do
    [ -n "$pid" ] || continue
    pid_alive "$pid" || continue
    warn_cs_unverified "$pid" "$reason"
  done <"$uncertain_tmp"

  cleanup_uninstall_tmp
}

# Warn before service_stop disconnects the page when --uninstall runs inside
# this instance's VS Code or terminal. Read-only; silent otherwise or on ps
# error. Skips code-server installed under a path with spaces (the end warning
# still reports it).
warn_if_inside_droppen() {
  command -v ps >/dev/null 2>&1 || return 0
  wi_inst1=$DATA_DIR/instances/$INSTANCE
  wi_inst2=$(real_dir "$DATA_DIR" || printf '%s' "$DATA_DIR")/instances/$INSTANCE
  wi_real_bin_dir=$(real_dir "$BIN_DIR" || printf '%s' "$BIN_DIR")
  REAL_BIN=$wi_real_bin_dir/$BIN_NAME; REAL_CMD=$wi_real_bin_dir/$CMD_NAME
  wi_cur=$$; wi_hops=0; wi_cs=""; wi_pty=""
  while [ "$wi_hops" -lt 32 ]; do
    wi_cur=$(ps -o ppid= -p "$wi_cur" 2>/dev/null | tr -dc '0-9' || true)
    [ -n "$wi_cur" ] && [ "$wi_cur" -gt 1 ] || break
    wi_hops=$((wi_hops + 1))
    wi_args=$(ps -ww -o args= -p "$wi_cur" 2>/dev/null || ps -o args= -p "$wi_cur" 2>/dev/null || true)
    wi_head=${wi_args%% --*}
    case "$wi_head" in
      *code-server*)
        set -f; set -- $wi_head; set +f
        if [ "$wi_head" != "$wi_args" ] && [ "$#" -le 2 ]; then
          case "$wi_args" in *"$wi_inst1/apps/"* | *"$wi_inst2/apps/"*) wi_cs=$wi_cur ;; esac
        fi ;;
    esac
    case "$wi_args" in
      *" pty-shim "*)
        wi_exe=${wi_args%% pty-shim *}; wi_exe=${wi_exe#"${wi_exe%%[![:space:]]*}"}
        if is_our_shim_exe "$wi_exe"; then
          case "$wi_args" in *"$wi_inst1/"* | *"$wi_inst2/"*) wi_pty=$wi_cur ;; esac
        fi ;;
    esac
  done
  if [ -n "$wi_cs" ]; then
    warn "This is running in a VS Code opened from Droppen. Its page disconnects as soon as Droppen stops, but the uninstall goes on. This VS Code (pid $wi_cs) stays open and has no password. When the uninstall is done, stop it from another terminal: kill $wi_cs"
  elif [ -n "$wi_pty" ]; then
    warn "This is running in a terminal opened from Droppen. Its page disconnects as soon as Droppen stops, but the uninstall goes on. This terminal (pid $wi_pty) stays open; when the uninstall is done, stop it from another terminal: kill $wi_pty"
  else
    return 0
  fi
  # Give the VS Code or terminal WebSocket a moment to flush the warning to the
  # browser page before service_stop cuts off Droppen's proxy connection.
  sleep 1
}

# Shell single-quoting for a path printed in a copy-pasteable command.
# Passes the escape sequence as a %s argument rather than in the format string
# so dash and bash (including macOS bash 3.2) produce identical output.
sh_quote() {
  sq_rest=$1
  sq_q="'"
  sq_esc="'\\''"
  printf "'"
  while :; do
    case "$sq_rest" in
      *"$sq_q"*)
        printf '%s%s' "${sq_rest%%"$sq_q"*}" "$sq_esc"
        sq_rest=${sq_rest#*"$sq_q"} ;;
      *)
        printf "%s'" "$sq_rest"
        return 0 ;;
    esac
  done
}

# Check whether another Droppen server process (up / serve) owned by this user
# is running right now (e.g. started manually with a different DROPPEN_DATA_DIR
# while sharing ~/.config/remote-hand).
# Returns 0 if found, 1 if verified none, 2 if ps cannot be inspected (fail safe).
other_server_process_running() {
  command -v ps >/dev/null 2>&1 || return 2
  ospr_uid=$(id -u 2>/dev/null || true)
  [ -n "$ospr_uid" ] || return 2
  ospr_out=$(ps -ww -u "$ospr_uid" -o pid=,args= 2>/dev/null || ps -u "$ospr_uid" -o pid=,args= 2>/dev/null) || return 2
  ospr_found=0
  while IFS= read -r ospr_line; do
    [ -n "$ospr_line" ] || continue
    ospr_line=${ospr_line#"${ospr_line%%[![:space:]]*}"}
    ospr_pid=${ospr_line%%[[:space:]]*}
    case "$ospr_pid" in '' | *[!0-9]*) continue ;; esac
    [ "$ospr_pid" = "$$" ] && continue
    ospr_args=${ospr_line#"$ospr_pid"}
    ospr_args=${ospr_args#"${ospr_args%%[![:space:]]*}"}
    if [ -r "/proc/$ospr_pid/cmdline" ]; then
      ospr_cmd=$(tr '\0' '\n' <"/proc/$ospr_pid/cmdline" 2>/dev/null || true)
      ospr_a0=$(printf '%s\n' "$ospr_cmd" | sed -n '1p')
      ospr_a1=$(printf '%s\n' "$ospr_cmd" | sed -n '2p')
      ospr_a2=$(printf '%s\n' "$ospr_cmd" | sed -n '3p')
      ospr_b0=${ospr_a0##*/}
      ospr_b1=${ospr_a1##*/}
      case "$ospr_b0" in
        remote-hand-server | droppen | droppen-server)
          case "$ospr_a1" in
            up | serve) ospr_found=1; break ;;
          esac ;;
        sh | dash | bash)
          case "$ospr_b1" in
            remote-hand-server | droppen | droppen-server)
              case "$ospr_a2" in
                up | serve) ospr_found=1; break ;;
              esac ;;
          esac ;;
      esac
      continue
    fi
    ospr_a0=${ospr_args%%[[:space:]]*}
    ospr_rest=${ospr_args#"$ospr_a0"}
    ospr_rest=${ospr_rest#"${ospr_rest%%[![:space:]]*}"}
    ospr_a1=${ospr_rest%%[[:space:]]*}
    ospr_b0=${ospr_a0##*/}
    case "$ospr_b0" in
      remote-hand-server | droppen | droppen-server)
        case "$ospr_a1" in
          up | serve) ospr_found=1; break ;;
        esac ;;
    esac
    case "$ospr_args" in
      /*/remote-hand-server\ up | /*/remote-hand-server\ up\ * | \
      /*/remote-hand-server\ serve | /*/remote-hand-server\ serve\ * | \
      /*/droppen-server\ up | /*/droppen-server\ up\ * | \
      /*/droppen-server\ serve | /*/droppen-server\ serve\ * | \
      /*/droppen\ up | /*/droppen\ up\ * | \
      /*/droppen\ serve | /*/droppen\ serve\ *)
        ospr_found=1
        break ;;
    esac
  done <<EOF
$ospr_out
EOF
  [ "$ospr_found" = 1 ] && return 0
  return 1
}

# Inspect a log folder and set LOG_DIR_STATUS to:
#   "ours"       does not exist, or holds only this instance's logs (.DS_Store ignored);
#   "other_log"  holds another instance's *.log file (signals another instance);
#   "other_file" holds unrelated non-log files (omit from full purge and inform user);
#   "unreadable" exists but cannot be inspected (fail safe).
check_log_dir() { # dir
  cld_dir=$1
  LOG_DIR_STATUS=ours
  [ -n "$cld_dir" ] || { LOG_DIR_STATUS=unreadable; return 0; }
  if [ ! -e "$cld_dir" ] && [ ! -L "$cld_dir" ]; then
    return 0
  fi
  if ! [ -d "$cld_dir" ] || ! [ -r "$cld_dir" ] || ! [ -x "$cld_dir" ] || ! ls -A "$cld_dir/" >/dev/null 2>&1; then
    LOG_DIR_STATUS=unreadable
    return 0
  fi
  cld_other_file=0
  for cld_entry in "$cld_dir"/* "$cld_dir"/.[!.]* "$cld_dir"/..?*; do
    if [ -e "$cld_entry" ] || [ -L "$cld_entry" ]; then
      cld_name=${cld_entry##*/}
      case "$cld_name" in
        "$INSTANCE.log" | "$INSTANCE.err.log" | .DS_Store) ;;
        *.log)
          LOG_DIR_STATUS=other_log
          return 0 ;;
        *)
          cld_other_file=1 ;;
      esac
    fi
  done
  if [ "$cld_other_file" = 1 ]; then
    LOG_DIR_STATUS=other_file
  fi
}

# Set OTHER_INSTANCES to:
#   "conflict" another service uses the same binary/instance (print no delete command);
#   "yes"      another Droppen (desktop app, another --instance, another service for
#              this user, another running server process, or another instance's log)
#              shares these folders;
#   "unknown"  a directory or process list could not be checked (fail safe);
#   "none"     verified no other Droppen instance is present.
check_other_instances() {
  OTHER_INSTANCES=none
  oip_unknown=0

  if [ -n "${CONFLICT:-}" ]; then
    OTHER_INSTANCES=conflict
    return 0
  fi

  if [ ! -d "$HOME" ] || ! [ -x "$HOME" ]; then
    oip_unknown=1
  fi

  # Desktop app footprints under $HOME (or /Applications on macOS, XDG_* on
  # Linux): catches a desktop app that is running or was installed/opened once.
  if [ "$OS" = macos ]; then
    for oip_parent in \
      "$HOME/Library" \
      "$HOME/Library/Application Support" \
      "$HOME/Library/Logs" \
      "$HOME/Library/Logs/Droppen" \
      "$HOME/Library/LaunchAgents"; do
      if [ -e "$oip_parent" ] && { ! [ -d "$oip_parent" ] || ! [ -x "$oip_parent" ]; }; then
        oip_unknown=1
      fi
    done
    for oip_path in \
      "${APPS_DIR:-/Applications}/Droppen.app" \
      "$HOME/Applications/Droppen.app" \
      "$HOME/Library/Application Support/app.droppen.desktop" \
      "$HOME/Library/Application Support/app.droppen.desktop.e2e" \
      "$HOME/Library/Logs/Droppen/desktop.log" \
      "$HOME/Library/Logs/Droppen/server.log"; do
      if [ -e "$oip_path" ] || [ -L "$oip_path" ]; then
        OTHER_INSTANCES=yes
        return 0
      fi
    done
    # Other launchd plists under $HOME (handles spaces in $HOME safely).
    if [ -d "$HOME/Library/LaunchAgents" ]; then
      if ! [ -r "$HOME/Library/LaunchAgents" ]; then
        oip_unknown=1
      else
        for oip_plist in "$HOME/Library/LaunchAgents"/*.plist; do
          [ -f "$oip_plist" ] || continue
          [ "$oip_plist" = "${PLIST:-}" ] && continue
          if ! [ -r "$oip_plist" ]; then
            case "${oip_plist##*/}" in *droppen* | *remote-hand*) oip_unknown=1 ;; esac
            continue
          fi
          if grep -qE 'remote-hand|droppen' "$oip_plist" 2>/dev/null; then
            OTHER_INSTANCES=yes
            return 0
          fi
        done
      fi
    fi
    if command -v launchctl >/dev/null 2>&1; then
      if oip_jobs=$(launchctl list 2>/dev/null); then
        for oip_job in $(printf '%s\n' "$oip_jobs" | awk 'NR > 1 { print $3 }' | grep -iE 'remote-hand|droppen' || true); do
          [ "$oip_job" = "$LABEL" ] && continue
          OTHER_INSTANCES=yes
          return 0
        done
      fi
    fi
  else
    case "${XDG_DATA_HOME:-}" in /*) oip_xdg_data=$XDG_DATA_HOME ;; *) oip_xdg_data=$HOME/.local/share ;; esac
    case "${XDG_STATE_HOME:-}" in /*) oip_xdg_state=$XDG_STATE_HOME ;; *) oip_xdg_state=$HOME/.local/state ;; esac
    case "${XDG_CONFIG_HOME:-}" in /*) oip_xdg_cfg=$XDG_CONFIG_HOME ;; *) oip_xdg_cfg=$HOME/.config ;; esac
    for oip_parent in "$oip_xdg_data" "$oip_xdg_state" "$oip_xdg_cfg" "$oip_xdg_cfg/autostart"; do
      if [ -e "$oip_parent" ] && { ! [ -d "$oip_parent" ] || ! [ -x "$oip_parent" ]; }; then
        oip_unknown=1
      fi
    done
    for oip_path in \
      "$oip_xdg_data/app.droppen.desktop" \
      "$oip_xdg_data/app.droppen.desktop.e2e" \
      "$oip_xdg_state/app.droppen.desktop" \
      "$oip_xdg_state/app.droppen.desktop.e2e" \
      "$oip_xdg_cfg/autostart/droppen.desktop" \
      "$oip_xdg_cfg/autostart/droppen-e2e.desktop"; do
      if [ -e "$oip_path" ] || [ -L "$oip_path" ]; then
        OTHER_INSTANCES=yes
        return 0
      fi
    done
    # Other systemd user units for this user (handles spaces in $HOME safely).
    if [ -e "$USER_UNIT_DIR" ]; then
      if ! [ -d "$USER_UNIT_DIR" ] || ! [ -r "$USER_UNIT_DIR" ] || ! [ -x "$USER_UNIT_DIR" ]; then
        oip_unknown=1
      else
        for oip_unit in "$USER_UNIT_DIR"/*.service; do
          [ -f "$oip_unit" ] || continue
          [ "$oip_unit" = "${UNIT_FILE:-}" ] && continue
          if ! [ -r "$oip_unit" ]; then
            case "${oip_unit##*/}" in *droppen* | *remote-hand*) oip_unknown=1 ;; esac
            continue
          fi
          if grep -qE 'remote-hand|droppen' "$oip_unit" 2>/dev/null; then
            OTHER_INSTANCES=yes
            return 0
          fi
        done
      fi
    fi
    # Other systemd system units: ignore units whose User= is another system user.
    oip_sys_dir=${SYSTEM_UNIT_DIR:-/etc/systemd/system}
    if [ -d "$oip_sys_dir" ] && [ -r "$oip_sys_dir" ] && [ -x "$oip_sys_dir" ]; then
      for oip_unit in "$oip_sys_dir"/*.service; do
        [ -f "$oip_unit" ] || continue
        [ "$oip_unit" = "${UNIT_FILE:-}" ] && continue
        if ! [ -r "$oip_unit" ]; then
          case "${oip_unit##*/}" in *droppen* | *remote-hand*) oip_unknown=1 ;; esac
          continue
        fi
        grep -qE 'remote-hand|droppen' "$oip_unit" 2>/dev/null || continue
        oip_u=$(sed -n 's/^[[:space:]]*User=[[:space:]]*//p' "$oip_unit" 2>/dev/null | head -n 1 | tr -d '[:space:]')
        if [ -n "$oip_u" ] && [ "$oip_u" != "$ME" ]; then
          continue
        fi
        OTHER_INSTANCES=yes
        return 0
      done
    fi
  fi

  # Check searchability along $HOME/.local/share/remote-hand/instances so an
  # unsearchable parent cannot make instances/ look absent.
  for oip_parent in "$HOME/.local" "$HOME/.local/share"; do
    if [ -e "$oip_parent" ] && { ! [ -d "$oip_parent" ] || ! [ -x "$oip_parent" ]; }; then
      oip_unknown=1
    fi
  done

  if [ -e "$DATA_DIR" ] || [ -L "$DATA_DIR" ]; then
    if ! [ -d "$DATA_DIR" ] || ! [ -r "$DATA_DIR" ] || ! [ -x "$DATA_DIR" ]; then
      oip_unknown=1
    fi
  fi

  # Only directories (or symlinks to directories) count as sibling instances;
  # regular files like Finder's .DS_Store are ignored, while broken symlinks
  # fail safe to unknown.
  oip_inst_dir=$DATA_DIR/instances
  if [ -e "$oip_inst_dir" ] || [ -L "$oip_inst_dir" ]; then
    if ! [ -d "$oip_inst_dir" ] || ! [ -r "$oip_inst_dir" ] || ! [ -x "$oip_inst_dir" ] || ! ls -A "$oip_inst_dir/" >/dev/null 2>&1; then
      oip_unknown=1
    else
      for oip_entry in "$oip_inst_dir"/* "$oip_inst_dir"/.[!.]* "$oip_inst_dir"/..?*; do
        if [ -d "$oip_entry" ]; then
          oip_name=${oip_entry##*/}
          if [ "$oip_name" != "$INSTANCE" ]; then
            OTHER_INSTANCES=yes
            return 0
          fi
        elif [ -L "$oip_entry" ] && [ ! -e "$oip_entry" ]; then
          oip_name=${oip_entry##*/}
          if [ "$oip_name" != "$INSTANCE" ]; then
            oip_unknown=1
          fi
        fi
      done
    fi
  fi

  # Another instance's log in LOG_DIR or OLD_LOG_DIR signals another instance;
  # an unreadable log directory fails safe to unknown.
  check_log_dir "$LOG_DIR"
  LOG_DIR_STATE=$LOG_DIR_STATUS
  case "$LOG_DIR_STATE" in
    other_log) OTHER_INSTANCES=yes; return 0 ;;
    unreadable) oip_unknown=1 ;;
  esac
  if [ -n "$OLD_LOG_DIR" ] && [ "$OLD_LOG_DIR" != "$LOG_DIR" ]; then
    check_log_dir "$OLD_LOG_DIR"
    OLD_LOG_DIR_STATE=$LOG_DIR_STATUS
    case "$OLD_LOG_DIR_STATE" in
      other_log) OTHER_INSTANCES=yes; return 0 ;;
      unreadable) oip_unknown=1 ;;
    esac
  else
    OLD_LOG_DIR_STATE=same
  fi

  # Check whether this user still has another Droppen server process running
  # (for example, started manually with a different DROPPEN_DATA_DIR).
  ospr_rc=0
  other_server_process_running || ospr_rc=$?
  case "$ospr_rc" in
    0) OTHER_INSTANCES=yes; return 0 ;;
    2) oip_unknown=1 ;;
  esac

  if [ "$oip_unknown" = 1 ]; then
    OTHER_INSTANCES=unknown
  fi
}

do_uninstall() {
  check_platform
  trap uninstall_on_exit EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  trap 'exit 129' HUP
  if [ "$OS" = linux ]; then
    SERVICE=$(marker_get service)
    [ -n "$SERVICE" ] || SERVICE=systemd-user
    stored=$(marker_get label)
    [ -z "$stored" ] || LABEL=$stored
    if [ "$SERVICE" = systemd-system ]; then UNIT_FILE=${SYSTEM_UNIT_DIR:-/etc/systemd/system}/$LABEL.service; else UNIT_FILE=$USER_UNIT_DIR/$LABEL.service; fi
  fi
  find_others
  service_file=${PLIST:-${UNIT_FILE:-}}
  if ! ours && [ ! -f "$service_file" ]; then
    report_others
    say ""
    say "Droppen is not installed by this installer for this user (no $LABEL); nothing to do."
    exit 0
  fi
  if [ ! -f "$service_file" ] && [ ! -e "$BIN" ] && [ -z "$(marker_get service)" ]; then
    say "Droppen is not installed here (its data, kept by an earlier uninstall, is): nothing to do."
    exit 0
  fi
  step "Uninstalling $LABEL"
  warn_if_inside_droppen || true
  service_stop
  stop_instance_shims || warn "could not check running terminals/sessions; continuing uninstall"
  stop_instance_code_servers || warn_cs_check_failed "could not inspect running processes"
  if [ -n "$CONFLICT" ] && [ -e "$BIN" ]; then
    say "Kept $BIN: $CONFLICT."
  else
    rm -f "$BIN" "$BIN.prev" "$BIN.bad" "$BIN_DIR"/.staging-* "$BIN_DIR/.installer-link"
    rm -rf "$BIN_DIR"/.installer-new "$BIN_DIR"/.installer-new.*
    removed=$BIN
    # The link, if it is ours (anything else there is not).
    if our_link; then
      rm -f "$CMD"
      removed="$BIN and $CMD"
    fi
    rmdir "$BIN_DIR" 2>/dev/null || true
    say "Removed $removed"
  fi
  # Kept, so the data stays recognised as ours, but with no service: the next
  # install chooses one afresh (a user service, or --system).
  if ours; then
    PORT=$(marker_get port)
    VERSION=$(marker_get version)
    MARKER_SERVICE=""
    RESTART_PENDING=""
    write_marker
  fi
  report_others
  logs_note=$(log_paths_note)
  check_other_instances
  say ""
  say "Droppen is uninstalled. Your data was kept, so installing again picks it up:"
  say_zh "Droppen 已卸载；数据已保留，重新安装即可继续使用："
  cat <<EOF
    $DATA_DIR
    $CONFIG_DIR
    $logs_note
If this device joined a Droppen account, remove it on my.droppen.app too (my devices).
EOF
  case "$OTHER_INSTANCES" in
    conflict)
      say "Another Droppen service here uses the same server or instance ($CONFLICT), so no delete command is shown. Handle or remove that service first before deleting any data."
      say_zh "这台电脑上还有另一个 Droppen 服务共用同一个程序或实例，因此这里不给出删除命令；请先处理或移除那个服务后再删数据。" ;;
    yes | unknown)
      case "${INSTANCE:-}" in
        "" | */* | . | ..)
          say "Could not identify this server's instance folder safely; remove it manually under $DATA_DIR/instances/."
          say_zh "无法安全确认这个服务器的实例目录；请自行到 $DATA_DIR/instances/ 下删除对应目录。" ;;
        *)
          single_purge_args=$(sh_quote "$DATA_DIR/instances/$INSTANCE")
          for sp_file in \
            "$CONFIG_DIR/initial-password" \
            "$LOG_DIR/$INSTANCE.log" \
            "$LOG_DIR/$INSTANCE.err.log"; do
            if [ -e "$sp_file" ] || [ -L "$sp_file" ]; then
              single_purge_args="$single_purge_args $(sh_quote "$sp_file")"
            fi
          done
          if [ -n "$OLD_LOG_DIR" ] && [ "$OLD_LOG_DIR" != "$LOG_DIR" ]; then
            for sp_file in "$OLD_LOG_DIR/$INSTANCE.log" "$OLD_LOG_DIR/$INSTANCE.err.log"; do
              if [ -e "$sp_file" ] || [ -L "$sp_file" ]; then
                single_purge_args="$single_purge_args $(sh_quote "$sp_file")"
              fi
            done
          fi
          if [ "$OTHER_INSTANCES" = yes ]; then
            say "Another Droppen (such as the desktop app) shares these folders on this computer. To delete only this server's data without touching it, run:"
            say_zh "这台电脑上还有别的 Droppen（例如桌面应用）在用同一个文件夹。只删这个服务器的数据、不动其它实例，请运行："
          else
            say "Could not check whether another Droppen (such as the desktop app) shares these folders on this computer. To delete only this server's data without touching anything else, run:"
            say_zh "无法确认这台电脑上是否还有别的 Droppen（例如桌面应用）在用同一个文件夹。为免误删，只删这个服务器的数据，请运行："
          fi
          say "    rm -rf $single_purge_args"
          say "This leaves shared files used by other Droppen instances: AI accounts and their keys ($CONFIG_DIR/state.db), uploaded files ($DATA_DIR/uploads), API chats ($DATA_DIR/api-chats), accounts ($DATA_DIR/accounts), session titles, logs of other instances, and this installer's marker ($CONFIG_DIR/droppen-install.env, kept so reinstalling works). To remove an AI account, delete it in your other Droppen."
          say_zh "说明：与其他 Droppen 共用的文件会保留——AI 账号和密钥（$CONFIG_DIR/state.db）、上传的附件（$DATA_DIR/uploads）、API 聊天（$DATA_DIR/api-chats）、账号目录（$DATA_DIR/accounts）、会话标题、其它实例日志，以及安装标记（$CONFIG_DIR/droppen-install.env，留着以便重新安装）。如需删 AI 账号，请在另一个 Droppen 里删。" ;;
      esac ;;
    *)
      purge_args="$(sh_quote "$DATA_DIR") $(sh_quote "$CONFIG_DIR")"
      skipped_logs=""
      if [ "${LOG_DIR_STATE:-ours}" = ours ]; then
        purge_args="$purge_args $(sh_quote "$LOG_DIR")"
      else
        skipped_logs="$LOG_DIR"
      fi
      if [ -n "$OLD_LOG_DIR" ] && [ "$OLD_LOG_DIR" != "$LOG_DIR" ]; then
        if [ "${OLD_LOG_DIR_STATE:-ours}" = ours ]; then
          purge_args="$purge_args $(sh_quote "$OLD_LOG_DIR")"
        else
          skipped_logs="${skipped_logs:+$skipped_logs, }$OLD_LOG_DIR"
        fi
      fi
      say "To delete the data as well (sessions, accounts, settings, this device's key), run (do not use this command if you install the desktop app later):"
      say_zh "如需一并删除本地数据（会话、账号、设置及本机密钥），请运行（以后如果装了桌面应用，就别再用这条命令）："
      say "    rm -rf $purge_args"
      if [ -n "$skipped_logs" ]; then
        say "Note: left out $skipped_logs because it contains other files."
        say_zh "注：未包含 $skipped_logs，因为里面有其它文件。"
      fi ;;
  esac
}

# `--code -`: the code from the terminal, not echoed.
ask_code() {
  (: </dev/tty) 2>/dev/null || die "--code - needs a terminal to type the code on; set DROPPEN_CODE instead"
  saved=$(stty -g </dev/tty 2>/dev/null || true)
  # The terminal gets its echo back however the prompt ends: a Ctrl-C, a kill
  # or a closed terminal included.
  trap 'code_interrupted 130' INT
  trap 'code_interrupted 143' TERM
  trap 'code_interrupted 129' HUP
  # Echo off before the prompt shows, so nothing typed or pasted is echoed.
  stty -echo </dev/tty 2>/dev/null || true
  printf 'One-time code from my.droppen.app (%s): ' "$WHERE_CODES" >/dev/tty
  IFS= read -r CODE </dev/tty || CODE=""
  echo_back
  # A pasted code may bring a space or a carriage return along.
  CODE=$(printf '%s' "$CODE" | tr -d '[:space:]')
  trap - INT TERM HUP
  printf '\n' >/dev/tty
  [ -n "$CODE" ] || die "no code was typed. Get one on my.droppen.app ($WHERE_CODES) and run the installer again."
}

echo_back() { [ -z "$saved" ] || stty "$saved" </dev/tty 2>/dev/null || true; }

code_interrupted() { # exit status
  echo_back
  printf '\n' >/dev/tty 2>/dev/null || true
  exit "$1"
}

main() {
  action=do_install
  # Taken from the environment and dropped from it: no command this runs
  # (curl, systemctl, the server) inherits the code.
  CODE=${DROPPEN_CODE:-}
  unset DROPPEN_CODE
  SYSTEM=0
  while [ $# -gt 0 ]; do
    case "$1" in
      --uninstall) action=do_uninstall ;;
      --system) SYSTEM=1 ;;
      --code)
        [ "${2:-}" = - ] || die "--code takes no code on the command line (other users of this device can read it): use DROPPEN_CODE=<code>, or --code - to type it"
        ask_code
        shift ;;
      --code=*) die "--code takes no code on the command line (other users of this device can read it): use DROPPEN_CODE=<code>, or --code - to type it" ;;
      -h | --help) usage; exit 0 ;;
      *) usage >&2; die "unknown option: $1" ;;
    esac
    shift
  done
  case "$CODE" in
    *[!A-Za-z0-9-]*) die "that does not look like a one-time code from my.droppen.app" ;;
  esac
  set_paths
  "$action"
}

# Everything above only defines functions, so a download cut short runs nothing.
main "$@"
