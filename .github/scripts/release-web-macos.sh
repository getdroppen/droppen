#!/usr/bin/env bash
# What macos-nightly.yml's web-reproducible-macos said of a commit: whether
# the web app builds to the same bytes on macOS as on Linux. release.yml's
# `meta` runs it, on the commit it releases.
#
#   release-web-macos.sh <owner/repo> <commit> <publish: true|false>
#
# The newest run of the job that came to a verdict counts, `success` or
# `failure`, in any run of macos-nightly.yml on the commit, re-runs included.
# A run that was cancelled (GitHub had no Mac for it), or is not done, says
# nothing: it neither passes the commit nor hides a failure before it.
#
#                                    publishing          a dry run
#   the newest verdict: success      goes on             goes on
#   the newest verdict: failure      stops               warns
#   GitHub cannot be asked           stops               warns
#   no verdict                       warns               warns
#
# Whatever it finds goes to the log and to the run's summary, where whoever
# approves the release reads it. It asks up to four times before it gives up.
#
# Needs gh, with GH_TOKEN (actions: read). DROPPEN_RETRY_SECONDS: the pause
# before the second try, doubled for each one after (5).
set -euo pipefail

REPO=${1:?usage: release-web-macos.sh <owner/repo> <commit> <publish>}
COMMIT=${2:?usage: release-web-macos.sh <owner/repo> <commit> <publish>}
PUBLISH=${3:?usage: release-web-macos.sh <owner/repo> <commit> <publish>}
[[ "$COMMIT" =~ ^[0-9a-f]{40}$ ]] || { echo "release-web-macos: $COMMIT is not a commit" >&2; exit 2; }
case "$PUBLISH" in true | false) ;; *) echo "release-web-macos: publish is '$PUBLISH', not true or false" >&2; exit 2 ;; esac
WORKFLOW=macos-nightly.yml
JOB=web-reproducible-macos

# Every run of the job on the commit: when it started, its conclusion, its
# page. By start: a re-run of other jobs lists this one's old result again,
# under a new id, but with the time it really ran.
verdicts() {
  local runs run
  runs=$(gh api --paginate "repos/$REPO/actions/workflows/$WORKFLOW/runs?head_sha=$COMMIT&per_page=100" \
    --jq '.workflow_runs[].id') || return 1
  for run in $runs; do
    [[ "$run" =~ ^[0-9]+$ ]] || return 1
    gh api --paginate "repos/$REPO/actions/runs/$run/jobs?filter=all&per_page=100" \
      --jq ".jobs[] | select(.name == \"$JOB\") | [.started_at, .conclusion // .status, .html_url] | @tsv" || return 1
  done
}

asked=0
pause=${DROPPEN_RETRY_SECONDS:-5}
for try in 1 2 3 4; do
  if found=$(verdicts); then asked=1; break; fi
  [ "$try" = 4 ] || { echo "cannot ask $REPO for the runs of $WORKFLOW on $COMMIT (try $try of 4)" >&2; sleep "$pause"; pause=$((pause * 2)); }
done

say() { [ -z "${GITHUB_STEP_SUMMARY:-}" ] || printf '%s\n' "$1" >> "$GITHUB_STEP_SUMMARY"; }
# A finding that is not a pass: in the summary, and an error that stops a
# release, or a warning.
finding() { # stop: yes when it stops a release; the finding
  local note=$2
  say "**The web app's macOS build:** $note"
  if [ "$1" = yes ] && [ "$PUBLISH" = true ]; then
    echo "::error::$note"
    exit 1
  fi
  [ "$1" != yes ] || note="$note. A release would stop here"
  echo "::warning::$note"
  exit 0
}

[ "$asked" = 1 ] || finding yes "GitHub could not be asked what $JOB ($WORKFLOW) said of $COMMIT"
[ -z "$found" ] || printf '%s\n' "$found" | LC_ALL=C sort
newest=$(printf '%s\n' "$found" | awk -F'\t' '$2 == "success" || $2 == "failure"' | LC_ALL=C sort | tail -n 1)
IFS=$'\t' read -r _ verdict page <<<"$newest"
case "$verdict" in
  success)
    echo "$JOB passed on $COMMIT: $page"
    say "The web app builds to the same bytes on macOS ([\`$JOB\`]($page) passed on this commit)."
    ;;
  failure) finding yes "[\`$JOB\`]($page) failed on this commit: the web app does not build to the same bytes on macOS" ;;
  *) finding no "not checked. \`$JOB\` has come to no verdict on $COMMIT: run $WORKFLOW on it before a release (docs/releasing.md, \"Cutting a release\")" ;;
esac
