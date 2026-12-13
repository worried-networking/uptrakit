#!/usr/bin/env bash
# test_verify_release_plz_workflow.sh — self-test of the TAG_RE action-pin
# check in ci/verify_release_plz_workflow.sh. Each case copies the gate script
# and a (possibly rewritten) release-plz workflow into a private sandbox and
# runs the gate there. Bad copies rewrite BOTH release-plz/action lines to the
# same value, so the count and pins-equal checks pass and only TAG_RE can fail.
# The rejection message is asserted, not just the exit code.
set -euo pipefail

cd "$(dirname "$0")/.."
REPO_ROOT="$(pwd)"
GATE_SCRIPT="$REPO_ROOT/ci/verify_release_plz_workflow.sh"
WORKFLOW="$REPO_ROOT/.github/workflows/release-plz.yml"

for f in "$GATE_SCRIPT" "$WORKFLOW"; do
  if [ ! -f "$f" ]; then
    echo "missing $f" >&2
    exit 1
  fi
done

TMP_ROOT="$(mktemp -d)"
trap 'rm -rf "$TMP_ROOT"' EXIT

fail=0
total=0
case_no=0
OUT=""
RC=0

check() { # description, condition-exit-status
  total=$((total + 1))
  if [ "$2" -eq 0 ]; then
    echo "PASS: $1"
  else
    echo "FAIL: $1"
    fail=$((fail + 1))
  fi
}

# run_gate <workflow-file>: sandbox it, run the gate, set OUT and RC.
run_gate() {
  case_no=$((case_no + 1))
  local sb="$TMP_ROOT/case$case_no"
  mkdir -p "$sb/ci" "$sb/.github/workflows"
  cp "$GATE_SCRIPT" "$sb/ci/verify_release_plz_workflow.sh"
  cp "$1" "$sb/.github/workflows/release-plz.yml"
  RC=0
  OUT="$(bash "$sb/ci/verify_release_plz_workflow.sh" 2>&1)" || RC=$?
}

# Case 1: the real workflow passes.
run_gate "$WORKFLOW"
[ "$RC" -eq 0 ] && s=0 || s=1
check "unmodified workflow: exit 0 (got $RC)" "$s"
case "$OUT" in *"verify_release_plz_workflow: OK"*) s=0 ;; *) s=1 ;; esac
check "unmodified workflow: output contains OK marker" "$s"

NEEDLE='expected match ^release-plz/action@[0-9a-f]{40}$'

# bad_case <label> <bad-ref>
bad_case() {
  local label="$1" bad="$2"
  local copy="$TMP_ROOT/bad$((case_no + 1)).yml"
  sed -E "s|release-plz/action@[0-9a-f]{40} # v[0-9.]+|$bad|" "$WORKFLOW" >"$copy"

  local n=0
  n="$(grep -cF -- "uses: $bad" "$copy" || true)"
  if [ "$n" -eq 2 ] && ! cmp -s "$copy" "$WORKFLOW"; then s=0; else s=1; fi
  check "$label: guard (bad copy differs, has pin twice)" "$s"

  run_gate "$copy"
  [ "$RC" -eq 1 ] && s=0 || s=1
  check "$label: exit 1 (got $RC)" "$s"
  case "$OUT" in *"$NEEDLE"*) s=0 ;; *) s=1 ;; esac
  check "$label: output contains rejection message" "$s"
}

bad_case "tag ref" "release-plz/action@v0.5.149"
bad_case "8-char sha" "release-plz/action@9e6a522c"
bad_case "41-char sha" "release-plz/action@9e6a522cd311cdbedafbbb111a9aa82d2f97f90b0"

echo "---"
echo "$((total - fail))/$total checks passed"
if [ "$fail" -ne 0 ]; then
  exit 1
fi
