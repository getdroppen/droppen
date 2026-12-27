#!/usr/bin/env bash
# sign.mjs and the WebAssembly signer it runs, the way the release job uses
# them, with the public test key of tauri-cli's own tests (src/tests.rs):
#
#   DROPPEN_UPDATE_SIGNER_WASM=… DROPPEN_UPDATE_SIGNER_SHA256=… \
#     desktop/update-signer/sign.test.sh <updater-accepts> [<native signer>]
#
# <updater-accepts>  examples/updater-accepts.rs, built: what the Tauri updater
#                    checks before it installs anything
# <native signer>    droppen-update-signer built for this machine: it signs the
#                    same file, and the same key verifies both signatures
#
# .github/workflows/release.yml runs it in `signer` (Linux, with the native
# signer) and in `mac-build`, on the machines `release` signs on.
set -euo pipefail

ACCEPTS=${1:?usage: sign.test.sh <updater-accepts> [<native signer>]}
NATIVE=${2:-}
HERE=$(cd "$(dirname "$0")" && pwd -P)
: "${DROPPEN_UPDATE_SIGNER_WASM:?the signer built as WebAssembly}" "${DROPPEN_UPDATE_SIGNER_SHA256:?its sha256}"
KEY=$(sed -n 's/.*const TAURI_TEST_KEY: &str = "\(.*\)";$/\1/p' "$HERE/src/tests.rs")
[ -n "$KEY" ] || { echo "sign.test: no TAURI_TEST_KEY in src/tests.rs" >&2; exit 2; }
# Its public half, as tauri.conf.json has one.
PUBLIC=dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEZFOUJFNDg1NTU4NUZDQUQKUldTdC9JVlZoZVNiL2tVVG1hSFRETjRIZXE0a0F6d3dSY2ViYzdrSFh2MjBGWm1jM0NoWVFqM1YK
TMP=$(mktemp -d "${TMPDIR:-/tmp}/sign-test.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
PASSED=0
FAILED=0
pass() { PASSED=$((PASSED + 1)); }
fail() { FAILED=$((FAILED + 1)); echo "FAIL: $*" >&2; }

FILE=$TMP/signed/Droppen.app.tar.gz
mkdir -p "$TMP/signed"
head -c 3000000 /dev/urandom >"$FILE"

# The updater accepts what $2 signs, for its version and bytes only.
signs() { # name, signer
  rm -f "$FILE.sig"
  if ! TAURI_SIGNING_PRIVATE_KEY=$KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD="" "$2" sign "$FILE" --version 1.2.3 >"$TMP/out" 2>&1; then
    fail "$1 does not sign: $(cat "$TMP/out")"
    return
  fi
  if "$ACCEPTS" "$FILE" "$FILE.sig" "$PUBLIC" 1.2.3; then pass; else fail "$1: the updater refuses its signature"; fi
  if "$ACCEPTS" "$FILE" "$FILE.sig" "$PUBLIC" 1.2.4 2>/dev/null; then fail "$1: accepted for another version"; else pass; fi
  { cat "$FILE"; echo x; } >"$TMP/changed"
  if "$ACCEPTS" "$TMP/changed" "$FILE.sig" "$PUBLIC" 1.2.3 2>/dev/null; then fail "$1: accepted for other bytes"; else pass; fi
}
signs sign.mjs "$HERE/sign.mjs"
[ -z "$NATIVE" ] || signs "the native signer" "$NATIVE"

# Refused, for the reason given: no signature is left, and nothing printed
# holds the key.
refused() { # description, reason, command...
  local what=$1 why=$2
  shift 2
  rm -f "$FILE.sig"
  if "$@" >"$TMP/out" 2>&1; then fail "$what: signed"; else pass; fi
  if grep -qE "$why" "$TMP/out"; then pass; else fail "$what: not for \"$why\": $(cat "$TMP/out")"; fi
  if [ ! -e "$FILE.sig" ]; then pass; else fail "$what: left a signature"; fi
  if grep -qF "$KEY" "$TMP/out"; then fail "$what: printed the key"; else pass; fi
}
export TAURI_SIGNING_PRIVATE_KEY=$KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
SIGN=$HERE/sign.mjs
refused "a wrong password" 'cannot decrypt the updater key' env TAURI_SIGNING_PRIVATE_KEY_PASSWORD=wrong "$SIGN" sign "$FILE" --version 1.2.3
refused "no key" 'no updater key' env -u TAURI_SIGNING_PRIVATE_KEY "$SIGN" sign "$FILE" --version 1.2.3
refused "a file that is not there" 'no such file' "$SIGN" sign "$FILE.none" --version 1.2.3
refused "a key on the command line" 'usage: sign.mjs' "$SIGN" sign "$FILE" --version 1.2.3 --key-file "$FILE"
# One byte of the program changed, and the sha256 of the one that was built.
cp "$DROPPEN_UPDATE_SIGNER_WASM" "$TMP/changed.wasm"
printf '\377' | dd of="$TMP/changed.wasm" bs=1 seek=100000 conv=notrunc 2>/dev/null
if cmp -s "$TMP/changed.wasm" "$DROPPEN_UPDATE_SIGNER_WASM"; then printf '\376' | dd of="$TMP/changed.wasm" bs=1 seek=100000 conv=notrunc 2>/dev/null; fi
refused "a program with one byte changed" 'not the signer that was built' env DROPPEN_UPDATE_SIGNER_WASM="$TMP/changed.wasm" "$SIGN" sign "$FILE" --version 1.2.3
refused "no sha256 to check the program against" 'must name the program and its sha256' env -u DROPPEN_UPDATE_SIGNER_SHA256 "$SIGN" sign "$FILE" --version 1.2.3
refused "a Node older than the oldest tested" 'Node 20.1.0 is older than' \
  node --import 'data:text/javascript,Object.defineProperty(process,"versions",{value:{...process.versions,node:"20.1.0"}})' "$SIGN" sign "$FILE" --version 1.2.3

echo "sign.test: $PASSED passed, $FAILED failed (Node $(node --version))"
[ "$FAILED" = 0 ]
