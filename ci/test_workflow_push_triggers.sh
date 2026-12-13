#!/usr/bin/env bash
# test_workflow_push_triggers.sh — checks the `push` branch lists of the CI
# workflows that must skip Dependabot branches. A push trigger limited to
# main must be exactly ["main"]. Any other push trigger must be exactly
# ["**","!dependabot/**"]. The order matters: GitHub applies the last matching
# pattern, so the negated pattern must come after "**". If it comes first,
# or if "**" is replaced by "main", Dependabot branches are no longer
# excluded as intended (or other branches stop running CI).
set -euo pipefail

cd "$(dirname "$0")/.."

WORKFLOWS=(
  .github/workflows/ci.yml
  .github/workflows/agent-core-batch-ci.yml
)
MAIN_ONLY='["main"]'
ALL_BUT_DEPENDABOT='["**","!dependabot/**"]'

status=0
for wf in "${WORKFLOWS[@]}"; do
  if [ ! -f "$wf" ]; then
    echo "missing $wf" >&2
    status=1
    continue
  fi
  if ! value="$(yq -o=json -I=0 '.on.push.branches' "$wf")"; then
    echo "yq failed on $wf" >&2
    status=1
    continue
  fi
  if [ "$value" = "$MAIN_ONLY" ] || [ "$value" = "$ALL_BUT_DEPENDABOT" ]; then
    echo "OK $wf push.branches=$value"
  else
    echo "FAIL $wf push.branches=$value; accepted: $MAIN_ONLY or $ALL_BUT_DEPENDABOT" >&2
    status=1
  fi
done
exit "$status"
