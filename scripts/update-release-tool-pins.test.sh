#!/usr/bin/env bash
# Tests for what update-release-tool-pins.sh makes of an attestation:
# `bash scripts/update-release-tool-pins.test.sh`. Offline: `curl` writes the
# address it is asked for as the file, and `gh` answers for it.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
TMP=$(mktemp -d "${TMPDIR:-/tmp}/update-release-tool-pins-test.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
PASSED=0
FAILED=0
pass() { PASSED=$((PASSED + 1)); }
fail() { FAILED=$((FAILED + 1)); echo "FAIL: $*" >&2; }

mkdir -p "$TMP/bin"
cat >"$TMP/bin/curl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
while [ $# -gt 1 ]; do [ "$1" != -o ] || out=$2; shift; done
case "$1" in
  # cargo-about's checksum file, beside the file it is of.
  *.sha256) printf '%s  file\n' "$(printf '%s' "${1%.sha256}" | shasum -a 256 | cut -d' ' -f1)" >"$out" ;;
  *) printf '%s' "$1" >"$out" ;;
esac
EOF
# ATTESTED: the tools' repositories with an attestation; BROKEN: the one whose
# attestation does not verify; SILENT: the one GitHub does not answer for.
cat >"$TMP/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
case "$1 $2" in
  "attestation verify")
    case " ${ATTESTED:-} " in *" $5 "*) [ "${BROKEN:-}" != "$5" ] || { echo "Error: verifying with issuer" >&2; exit 1; } ;; *) echo "Error: no attestations found" >&2; exit 1 ;; esac ;;
  "api repos/"*/attestations/sha256:*)
    repo=${2#repos/}; repo=${repo%/attestations/*}
    [ "${SILENT:-}" != "$repo" ] || { echo "gh: Server Error (HTTP 502)" >&2; exit 1; }
    case " ${ATTESTED:-} " in *" $repo "*) echo '{"attestations":[{}]}' ;; *) echo "gh: Not Found (HTTP 404)" >&2; exit 1 ;; esac ;;
  "api repos/"*/releases/tags/*)
    # The digest GitHub records: of the address, which is the file.
    repo=${2#repos/}; repo=${repo%/releases/*}; name=${4#*name == \"}
    printf 'sha256:%s\n' "$(printf 'https://github.com/%s/releases/download/%s/%s' "$repo" "${2##*/tags/}" "${name%%\"*}" | shasum -a 256 | cut -d' ' -f1)" ;;
  *) echo "unexpected gh $*" >&2; exit 3 ;;
esac
EOF
# The runtime's signature is gpg's to check, which is not what this tests.
printf '#!/bin/sh\nexit 0\n' >"$TMP/bin/gpg"
chmod +x "$TMP/bin/curl" "$TMP/bin/gh" "$TMP/bin/gpg"

pins() { PATH=$TMP/bin:$PATH bash "$ROOT/scripts/update-release-tool-pins.sh" >"$TMP/lines" 2>"$TMP/log"; }
stops() { # description, reason
  if pins; then fail "$1: not stopped"; return; fi
  if grep -qE "$2" "$TMP/log"; then pass; else fail "$1: not for \"$2\": $(tail -n 2 "$TMP/log")"; fi
  if [ -s "$TMP/lines" ]; then fail "$1: lines were printed"; else pass; fi
}

export ATTESTED=llvm/llvm-project
if pins; then pass; else fail "LLVM attested, the others not: $(tail -n 2 "$TMP/log")"; fi
if [ "$(wc -l <"$TMP/lines")" -eq "$(grep -vc '^#' "$ROOT/.github/release-tools.lock")" ]; then pass; else fail "not a line for each tool of the lock"; fi
if grep -q '^ok: attested by llvm/llvm-project' "$TMP/log" && grep -q '^note: tauri-apps/tauri publishes no attestation' "$TMP/log"; then pass; else fail "it does not say who attests"; fi
BROKEN=llvm/llvm-project stops "LLVM's does not verify" "has an attestation, but it does not verify as llvm/llvm-project's"
ATTESTED="llvm/llvm-project tauri-apps/tauri" BROKEN=tauri-apps/tauri stops "another's does not verify" "has an attestation, but it does not verify as tauri-apps/tauri's"
ATTESTED="" stops "LLVM has none" "llvm/llvm-project publishes no attestation"
SILENT=tauri-apps/tauri stops "GitHub does not answer" "cannot ask GitHub whether tauri-apps/tauri attests"

echo "update-release-tool-pins: $PASSED passed, $FAILED failed"
[ "$FAILED" = 0 ]
