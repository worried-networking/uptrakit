#!/usr/bin/env bash
# verify_release_plz_workflow.sh: pin the release-plz workflow's action steps and timeouts.
#
# Checks .github/workflows/release-plz.yml for:
#   A. job release-pr: one `release-plz` step with exactly `command: release-pr`,
#      exactly the RELEASE_PLZ_TOKEN env, and a release-plz/action pin by full commit SHA.
#   B. job release-pr: the frontend/asyncapi follow-up steps run only when a PR was opened.
#   C. exactly two release-plz/action uses, with the same pin; no `with.version`.
#   D. timeout-minutes: release-plz 60, release-pr 30.
#   E. job release-plz: one `release-plz` step with exactly `command: release` and
#      exactly the GITHUB_TOKEN + CARGO_REGISTRY_TOKEN env.
#   F. job release-pr: no taiki-e/install-action step and no `run:` step that
#      calls release-plz.
#
# Why: a wrong `command` in the Release PR job publishes crates, and actionlint
# cannot see these values. The pin check needs a 40-character commit SHA, not one
# fixed SHA, so a Dependabot bump of the pin keeps passing.
#
# Needs mikefarah yq v4. Does not use git. Exit codes: 0 = pass, 1 = fail or error.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

WORKFLOW=".github/workflows/release-plz.yml"
TAG_RE='^release-plz/action@[0-9a-f]{40}$'
YQ_RE='mikefarah/yq.* v?4\.'  # `yq --version` of mikefarah yq v4
failures=0

die() {
  printf 'verify_release_plz_workflow: %s\n' "$1" >&2
  exit 1
}

command -v yq >/dev/null 2>&1 || die 'yq (mikefarah v4) is required.'
yq_version="$(yq --version 2>&1 || true)"
[[ "$yq_version" =~ $YQ_RE ]] || die "needs mikefarah yq v4, found: ${yq_version%%$'\n'*}"
[[ -f "$WORKFLOW" ]] || die "$WORKFLOW not found."

q() {  # q <expr>: compact JSON result. A yq error prints a message and gives an empty result, so the check fails
  local out
  out="$(yq -o=json -I=0 "$1" "$WORKFLOW")" || die "yq failed on expression: $1"
  printf '%s' "$out"
}

expect() {  # expect <what> <expected> <got>
  if [[ "$2" != "$3" ]]; then
    printf 'verify_release_plz_workflow: %s expected %s, got %s\n' "$1" "$2" "$3" >&2
    failures=$((failures + 1))
  fi
}

expect_match() {  # expect_match <what> <json-string> ; value must match TAG_RE
  local raw="${2#\"}"
  raw="${raw%\"}"
  if [[ ! "$raw" =~ $TAG_RE ]]; then
    printf 'verify_release_plz_workflow: %s expected match %s, got %s\n' "$1" "$TAG_RE" "$2" >&2
    failures=$((failures + 1))
  fi
}

step() {  # step <job> <jq-ish suffix>: select the release-plz step
  printf '.jobs["%s"].steps[] | select(.id == "release-plz") | %s' "$1" "$2"
}

# A
expect 'release-pr release-plz step count' 1 \
  "$(q '[.jobs["release-pr"].steps[] | select(.id == "release-plz")] | length')"
expect 'release-pr step .with' '{"command":"release-pr"}' "$(q "$(step release-pr '.with')")"
expect 'release-pr step .env' "{\"GITHUB_TOKEN\":\"\${{ secrets.RELEASE_PLZ_TOKEN }}\"}" \
  "$(q "$(step release-pr '.env')")"
expect_match 'release-pr step .uses' "$(q "$(step release-pr '.uses')")"

# B
cond="\"\${{ steps.release-plz.outputs.pr != '' }}\""
expect 'release-pr follow-up step conditions' "[$cond,$cond]" \
  "$(q '[.jobs["release-pr"].steps[] | select(.name == "Bump frontend package.json version" or .name == "Regenerate asyncapi.yaml") | .if]')"

# C
expect 'release-plz/action use count' 2 "$(q '[.jobs[].steps[]? | select(.uses != null) | .uses | select(test("^release-plz/action@"))] | length')"
expect 'release-plz/action pins equal' 'true' \
  "$(q '[.jobs[].steps[]? | select(.uses != null) | .uses | select(test("^release-plz/action@"))] | (.[0] == .[1])')"
for i in 0 1; do
  expect_match "release-plz/action use #$i" "$(q "[.jobs[].steps[]? | select(.uses != null) | .uses | select(test(\"^release-plz/action@\"))] | .[$i]")"
done
expect 'steps with .with.version' 0 "$(q '[.jobs[].steps[]? | select(.with.version != null)] | length')"

# D
expect 'release-plz timeout-minutes' 60 "$(q '.jobs["release-plz"]["timeout-minutes"]')"
expect 'release-pr timeout-minutes' 30 "$(q '.jobs["release-pr"]["timeout-minutes"]')"

# E
expect 'release-plz release-plz step count' 1 \
  "$(q '[.jobs["release-plz"].steps[] | select(.id == "release-plz")] | length')"
expect 'release-plz step .with' '{"command":"release"}' "$(q "$(step release-plz '.with')")"
expect 'release-plz step .env keys' '["CARGO_REGISTRY_TOKEN","GITHUB_TOKEN"]' \
  "$(q "$(step release-plz '.env | keys | sort')")"

# F
expect 'release-pr taiki-e/install-action steps' 0 \
  "$(q '[.jobs["release-pr"].steps[] | select(.uses != null) | select(.uses | test("^taiki-e/install-action@"))] | length')"
expect 'release-pr run steps that call release-plz' 0 \
  "$(q '[.jobs["release-pr"].steps[] | select(.run != null) | select(.run | test("release-plz (release-pr|release|update)"))] | length')"

if (( failures > 0 )); then
  exit 1
fi
echo "verify_release_plz_workflow: OK ($WORKFLOW)"
