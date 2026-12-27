#!/usr/bin/env bash
# Tests for what release-lib.sh does differently off a Mac, and for what
# release-public.sh and desktop/build.sh refuse to do there:
# `bash scripts/release-lib.test.sh`. Offline; `uname` and `llvm-lipo` are
# stand-ins, so it is the same test on a Mac and on Linux.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
TMP=$(mktemp -d "${TMPDIR:-/tmp}/release-lib-test.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
PASSED=0
FAILED=0
pass() { PASSED=$((PASSED + 1)); }
fail() { FAILED=$((FAILED + 1)); echo "FAIL: $*" >&2; }
is() { if [ "$2" = "$3" ]; then pass; else fail "$1: want [$2], got [$3]"; fi; }

# A Linux machine with an llvm-lipo that says what it was asked, as LLVM's
# prints architectures (with a space at the end), and fails on file "bad".
mkdir -p "$TMP/bin"
printf '#!/bin/sh\necho Linux\n' >"$TMP/bin/uname"
cat >"$TMP/bin/llvm-lipo" <<'EOF'
#!/bin/sh
for last; do :; done
[ "$last" != bad ] || { echo "llvm-lipo: error: bad" >&2; exit 1; }
case "$1" in -archs) echo "x86_64 arm64 " ;; *) echo "asked: $*" ;; esac
EOF
chmod +x "$TMP/bin/uname" "$TMP/bin/llvm-lipo"
linux() { PATH=$TMP/bin:$PATH bash -c 'set -euo pipefail; RELEASE_DIE_NAME=test; . "$1"; shift; "$@"' test "$ROOT/scripts/release-lib.sh" "$@"; }

is "lipo -archs, as Apple's prints it" "x86_64 arm64" "$(linux lipo -archs a)"
is "lipo is llvm-lipo off a Mac" "asked: -thin arm64 -output out in" "$(linux lipo -thin arm64 -output out in)"
if linux lipo -archs bad >/dev/null 2>&1; then fail "lipo -archs hides llvm-lipo's failure"; else pass; fi
if linux lipo -create bad >/dev/null 2>&1; then fail "lipo hides llvm-lipo's failure"; else pass; fi

# A property list: a whole key's name, dots included; a boolean; no such key.
cat >"$TMP/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>app.example</string>
<key>com.apple.security.device.audio-input</key><true/>
<key>Empty</key><string></string>
</dict></plist>
EOF
values() { # the wrapper to run plist_value with
  "$1" plist_value "$TMP/Info.plist" CFBundleIdentifier
  "$1" plist_value "$TMP/Info.plist" com.apple.security.device.audio-input
  "$1" plist_value "$TMP/Info.plist" Missing 2>/dev/null || echo "(none)"
}
WANT=$(printf 'app.example\ntrue\n(none)')
is "plist_value off a Mac" "$WANT" "$(values linux)"
echo "not a plist" >"$TMP/broken.plist"
if linux plist_value "$TMP/broken.plist" CFBundleIdentifier >/dev/null 2>&1; then fail "plist_value reads a broken file"; else pass; fi
if [ "$(/usr/bin/uname -s 2>/dev/null || uname -s)" = Darwin ]; then
  here() { bash -c 'set -euo pipefail; . "$1"; shift; "$@"' test "$ROOT/scripts/release-lib.sh" "$@"; }
  is "plist_value on a Mac" "$WANT" "$(values here)"
fi

# The home directory of whoever built a program: any of the runners', whatever
# this machine's is.
printf 'x\0/droppen/src/main.rs\0y' >"$TMP/clean"
printf 'x\0/Users/runner/work/src/main.rs\0y' >"$TMP/mac"
printf 'x\0/home/runner/work/src/main.rs\0y' >"$TMP/linux"
printf 'x\0%s/src/main.rs\0y' "$TMP/me" >"$TMP/mine"
export HOME=$TMP/me
is "no builder's home" "" "$(linux builder_home "$TMP/clean")"
is "a macOS runner's home" /Users/runner/ "$(linux builder_home "$TMP/mac")"
is "a Linux runner's home" /home/runner/ "$(linux builder_home "$TMP/linux")"
is "this machine's home" "$TMP/me/" "$(linux builder_home "$TMP/mine")"

# Off a Mac the scripts do only what was asked of them that way, option by
# option.
mkdir -p "$TMP/prebuilt" "$TMP/dist" "$TMP/site" "$TMP/App.app/Contents"
echo html >"$TMP/dist/index.html"
echo html >"$TMP/site/404.html"
echo notices >"$TMP/notices"
echo plist >"$TMP/App.app/Contents/Info.plist"
refused() { # description, reason, command...
  local what=$1 why=$2
  shift 2
  if PATH=$TMP/bin:$PATH "$@" >"$TMP/out" 2>&1; then fail "$what: not refused"; return; fi
  if grep -qF -- "$why" "$TMP/out"; then pass; else fail "$what: not for \"$why\": $(tail -n 2 "$TMP/out")"; fi
}
PUBLIC=$ROOT/scripts/release-public.sh
PRE=(v0.0.0 --out "$TMP/out-dir" --no-linux-smoke)
ELSEWHERE=(--prebuilt "$TMP/prebuilt" --web-dist "$TMP/dist" --site-dist "$TMP/site" --notices "$TMP/notices")
refused "a release built off a Mac" "needs a Mac (or --prebuilt, --web-dist and --notices)" "$PUBLIC" "${PRE[@]}" --no-macos-smoke
refused "the web app built off a Mac" "needs a Mac (or --prebuilt, --web-dist and --notices)" "$PUBLIC" "${PRE[@]}" --prebuilt "$TMP/prebuilt" --notices "$TMP/notices" --no-macos-smoke
refused "the macOS smoke tests left out in silence" "the macOS smoke tests need a Mac (or pass --no-macos-smoke" "$PUBLIC" "${PRE[@]}" "${ELSEWHERE[@]}"
BUILD=$ROOT/desktop/build.sh
refused "an app built off a Mac" "needs a Mac (only --from-apps" "$BUILD" --out "$TMP/out-dir"
refused "a DMG made off a Mac" "needs a Mac (only --from-apps" "$BUILD" --out "$TMP/out-dir" --sidecar "$TMP/clean" --notices "$TMP/notices" --from-apps "$TMP/App.app" "$TMP/App.app"

echo "release-lib: $PASSED passed, $FAILED failed"
[ "$FAILED" = 0 ]
