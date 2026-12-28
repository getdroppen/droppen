#!/usr/bin/env bash
# Tests for release-web-macos.sh: `bash .github/scripts/release-web-macos.test.sh`.
# Offline, with a stand-in gh that answers from files, a page at a time.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
TMP=$(mktemp -d "${TMPDIR:-/tmp}/release-web-macos-test.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
PASSED=0
FAILED=0
pass() { PASSED=$((PASSED + 1)); }
fail() { FAILED=$((FAILED + 1)); echo "FAIL: $*" >&2; }
command -v jq >/dev/null || { echo "release-web-macos.test: needs jq" >&2; exit 2; }

COMMIT=1234567890123456789012345678901234567890
mkdir -p "$TMP/bin"
# gh api --paginate <endpoint> --jq <filter>: the filter over each page of the
# endpoint's file. FAIL_FIRST calls fail first, as does every call for FAIL_ON;
# a failure writes GitHub's JSON to stdout, as gh does.
cat >"$TMP/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[ "$1 $2 $4" = "api --paginate --jq" ] || { echo "unexpected gh $*" >&2; exit 3; }
calls=$(cat "$DATA/calls" 2>/dev/null || echo 0)
echo $((calls + 1)) >"$DATA/calls"
case "$3" in
  "repos/o/r/actions/workflows/macos-nightly.yml/runs?head_sha=$COMMIT&per_page=100") file=runs ;;
  "repos/o/r/actions/runs/"*"/jobs?filter=all&per_page=100") file=${3#repos/o/r/actions/runs/}; file=jobs-${file%%/*} ;;
  *) echo "unexpected endpoint $3" >&2; exit 3 ;;
esac
if [ "$calls" -lt "${FAIL_FIRST:-0}" ] || [ "$file" = "${FAIL_ON:-}" ]; then
  echo '{"message":"Server Error","status":"502"}'
  echo "gh: Server Error (HTTP 502)" >&2
  exit 1
fi
for page in "$DATA/$file".*.json; do jq -r "$5" "$page"; done
EOF
chmod +x "$TMP/bin/gh"
export COMMIT

job() { # name, started_at, status, conclusion
  jq -nc --arg name "$1" --arg at "$2" --arg status "$3" --arg conclusion "$4" \
    '{name: $name, started_at: $at, status: $status, conclusion: (if $conclusion == "" then null else $conclusion end), html_url: "https://example.invalid/\($at)"}'
}
nightly() { job web-reproducible-macos "2026-12-27T$1:00Z" completed "$2"; }
new() { # a commit with no runs yet
  DATA=$(mktemp -d "$TMP/data.XXXXXX")
  export DATA
  echo '{"workflow_runs":[]}' >"$DATA/runs.1.json"
}
runs() { # run ids, two to a page
  local page=0
  rm -f "$DATA"/runs.*
  while [ $# -gt 0 ]; do
    page=$((page + 1))
    printf '%s\n' "$1" ${2+"$2"} | jq -s '{workflow_runs: map({id: .})}' >"$DATA/runs.$page.json"
    shift; [ $# = 0 ] || shift
  done
}
jobs() { # run id, page, jobs...
  local file=$DATA/jobs-$1.$2.json
  shift 2
  printf '%s\n' "$@" | jq -s '{jobs: .}' >"$file"
}
expect() { # description, publish, exit status, what the log and the summary say
  local what=$1 publish=$2 want=$3 says=$4 status=0
  : >"$TMP/summary"
  rm -f "$DATA/calls"
  PATH=$TMP/bin:$PATH GITHUB_STEP_SUMMARY=$TMP/summary DROPPEN_RETRY_SECONDS=0 \
    bash "$HERE/release-web-macos.sh" o/r "$COMMIT" "$publish" >"$TMP/log" 2>&1 || status=$?
  if [ "$status" = "$want" ]; then pass; else fail "$what (publish $publish): exit $status, want $want: $(cat "$TMP/log")"; fi
  if grep -qE "$says" "$TMP/log"; then pass; else fail "$what (publish $publish): the log does not say \"$says\": $(cat "$TMP/log")"; fi
  # Every outcome is in the summary: it is what the approver reads.
  if [ -s "$TMP/summary" ]; then pass; else fail "$what (publish $publish): nothing in the summary"; fi
}
FAILED_LOG='^::error::.*failed on this commit'
WARNED_LOG='^::warning::.*failed on this commit.*A release would stop here'
stops() { expect "$1" true 1 "$FAILED_LOG"; expect "$1" false 0 "$WARNED_LOG"; }
passes() { expect "$1" true 0 '^web-reproducible-macos passed on'; expect "$1" false 0 '^web-reproducible-macos passed on'; }
unchecked() { expect "$1" true 0 '^::warning::not checked'; expect "$1" false 0 '^::warning::not checked'; }

new; unchecked "never ran"
new; runs 1; jobs 1 1 "$(job another 2026-12-27T01:00:00Z completed failure)"
unchecked "a run without the job"
new; runs 1; jobs 1 1 "$(nightly 01:00 success)" "$(job fs-guard-macos 2026-12-27T02:00:00Z completed failure)"
passes "it passed, and another job failed"
new; runs 1; jobs 1 1 "$(nightly 01:00 failure)"
stops "it failed"
if grep -q 'failed on this commit' "$TMP/summary"; then pass; else fail "a dry run's summary does not say it failed: $(cat "$TMP/summary")"; fi

# The newest verdict counts, and only a verdict.
new; runs 1 2; jobs 1 1 "$(nightly 01:00 failure)"; jobs 2 1 "$(nightly 03:00 cancelled)"
stops "it failed, and a later run got no Mac"
new; runs 1 2; jobs 1 1 "$(nightly 01:00 failure)"; jobs 2 1 "$(job web-reproducible-macos 2026-12-27T03:00:00Z in_progress "")"
stops "it failed, and a later run is not done"
new; runs 1 2; jobs 1 1 "$(nightly 01:00 failure)"; jobs 2 1 "$(nightly 03:00 timed_out)"
stops "it failed, and a later run timed out"
new; runs 2 1; jobs 1 1 "$(nightly 01:00 failure)"; jobs 2 1 "$(nightly 03:00 success)"
passes "it failed, then passed"
new; runs 1 2; jobs 1 1 "$(nightly 01:00 success)"; jobs 2 1 "$(nightly 03:00 failure)"
stops "it passed, then failed"
new; runs 1; jobs 1 1 "$(nightly 01:00 cancelled)" "$(nightly 03:00 success)"
passes "a re-run after no Mac came"
new; runs 1 2; jobs 1 1 "$(nightly 01:00 cancelled)"; jobs 2 1 "$(job web-reproducible-macos 2026-12-27T03:00:00Z queued "")"
unchecked "no Mac came, and one is awaited"
# A re-run of the run's other jobs lists the old pass again, after the failure.
new; runs 1 2; jobs 1 1 "$(nightly 01:00 success)" "$(nightly 01:00 success)"; jobs 2 1 "$(nightly 02:00 failure)"
stops "an old pass listed again"

# Every page of the runs, and of a run's jobs.
new; runs 1 2 3; for i in 1 2; do jobs $i 1 "$(nightly 0$i:00 success)"; done; jobs 3 1 "$(nightly 05:00 failure)"
stops "the failure is on the runs' second page"
new; runs 1; jobs 1 1 "$(nightly 01:00 success)"; jobs 1 2 "$(nightly 05:00 failure)"
stops "the failure is on the jobs' second page"

# GitHub does not answer: asked again, and then not taken for a pass.
new; runs 1; jobs 1 1 "$(nightly 01:00 failure)"
FAIL_FIRST=3 expect "GitHub answers the fourth time" true 1 "$FAILED_LOG"
FAIL_FIRST=99 expect "GitHub never answers" true 1 '^::error::GitHub could not be asked'
FAIL_FIRST=99 expect "GitHub never answers" false 0 '^::warning::GitHub could not be asked.*A release would stop here'
new; runs 1 2; jobs 1 1 "$(nightly 01:00 success)"; jobs 2 1 "$(nightly 02:00 failure)"
FAIL_ON=jobs-2 expect "one run cannot be read" true 1 '^::error::GitHub could not be asked'

for args in "o/r short true" "o/r $COMMIT yes" "o/r $COMMIT"; do
  # shellcheck disable=SC2086 # words on purpose
  if PATH=$TMP/bin:$PATH bash "$HERE/release-web-macos.sh" $args >/dev/null 2>&1; then fail "taken: $args"; else pass; fi
done

echo "release-web-macos: $PASSED passed, $FAILED failed"
[ "$FAILED" = 0 ]
