#!/usr/bin/env bash
# Whether a release may go on, from what mac-checks.sh's checks said.
# release.yml's `mac-checks` runs it; `release` needs that job.
#
#   mac-checks-verdict.sh first <results> <checked> <attempt>
#       <results>  `<check>=<outcome>` for each check, as GitHub recorded the
#                  steps of `mac-build`
#       <checked>  the attempt of the run they are from
#       <attempt>  this attempt
#   mac-checks-verdict.sh again <checks> <results>
#       the same for the checks that were run again
#
# Only `success` passes: a check that failed, ran out of time, was skipped or
# is not in the list at all does not. A failure of this attempt stops the
# release. One of an earlier attempt means that somebody re-ran the failed
# jobs: `again=<checks>` goes to $GITHUB_OUTPUT, and the job, on a Mac this
# time, runs those before anything else goes on. Nothing is built again.
set -euo pipefail
# The lists are split at their spaces, and only that: no `*` in one is a file.
set -f

CHECKS="web-reproducible install-launchd fs-guard"

MODE=${1:-}
case "$MODE:$#" in
  first:4) asked=$CHECKS results=$2 checked=${3:-1} attempt=$4 ;;
  again:3) asked=$2 results=$3 ;;
  *) echo "usage: mac-checks-verdict.sh first <results> <checked> <attempt> | again <checks> <results>" >&2; exit 2 ;;
esac
if [ "$MODE" = first ] && ! [[ "$checked $attempt" =~ ^[0-9]+\ [0-9]+$ ]]; then
  echo "mac-checks-verdict: '$checked' and '$attempt' are not attempts" >&2
  exit 2
fi
[ -n "${asked// /}" ] || { echo "mac-checks-verdict: no check to judge" >&2; exit 2; }

say() { printf '%s\n' "$1"; [ -z "${GITHUB_STEP_SUMMARY:-}" ] || printf '%s\n' "$1" >> "$GITHUB_STEP_SUMMARY"; }
outcome() { # check
  local pair
  for pair in $results; do
    [ "${pair%%=*}" != "$1" ] || { echo "${pair#*=}"; return; }
  done
}

failed=""
say "| check on macOS | outcome |"
say "|---|---|"
for check in $asked; do
  got=$(outcome "$check")
  say "| \`$check\` | ${got:-not run} |"
  [ "$got" = success ] || failed="$failed $check"
done
failed=${failed# }

if [ -z "$failed" ]; then
  echo "every check passed on macOS"
  exit 0
fi
if [ "$MODE" = first ] && [ "$checked" != "$attempt" ]; then
  [ "${RUNNER_OS:-}" = macOS ] || { echo "::error::$failed: to be run again, on a Mac, and this is ${RUNNER_OS:-not a runner}"; exit 1; }
  say "From attempt $checked; attempt $attempt runs these again: $failed."
  echo "again=$failed" >> "${GITHUB_OUTPUT:?}"
  exit 0
fi
echo "::error title=The release stops here::did not pass on macOS: $failed. This is not a missing Mac: the step's own error, in mac-build or in this job, says what failed. Nothing is signed or published. For a fault of the network or the runner, re-run the failed jobs: that runs these again, on one Mac, and builds nothing again."
exit 1
