#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
build_workflow="${repo_root}/.woodpecker/build.yaml"
release_workflow="${repo_root}/.woodpecker/release-all.yaml"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

[[ "$(yq -r '[.when[] | select(.event == "manual")] | length' "$build_workflow")" -eq 1 ]] \
  || fail "manual releases must include the build workflow"

[[ "$(yq -r '.depends_on | length' "$release_workflow")" -eq 1 ]] \
  && [[ "$(yq -r '.depends_on[0]' "$release_workflow")" == "build" ]] \
  || fail "release-all must depend on successful build validation"

[[ "$(yq -r '[.when[] | select(.event == "push" and .branch == "main") | .path.include[] | select(. == ".woodpecker/build.yaml")] | length' "$release_workflow")" -eq 1 ]] \
  || fail "build workflow repairs must retrigger release-all for previously blocked chart changes"

[[ "$(yq -r '[.steps[] | select(.name == "repository-contracts") | .commands[] | select(. == ".ci/bin/chart-ci contracts")] | length' "$build_workflow")" -eq 1 ]] \
  || fail "build validation must execute the repository contract suite"

[[ "$(yq -r '[.steps[] | select(.name == "basic-memory-sessions") | .entrypoint[] | select(. == ".ci/tests/basic-memory-mcp-shim-sessions.ts")] | length' "$build_workflow")" -eq 1 ]] \
  || fail "rendered Basic Memory sessions require the Deno runtime step"

[[ "$(yq -r '[.steps[] | select(.name == "repository-contracts") | .commands[] | select(test("(^| )apk add( |$)"))] | length' "$build_workflow")" -eq 0 ]] \
  || fail "repository contract tools must come from prebuilt images"

[[ "$(yq -r '[.steps[] | select(.name == "repository-contracts")] | length' "$build_workflow")" -eq 1 ]] \
  || fail "build workflow must define exactly one repository-contracts step"
repository_contract_image="$(yq -r '.steps[] | select(.name == "repository-contracts") | .image' "$build_workflow")"
[[ "$repository_contract_image" =~ ^git\.m0sh1\.cc/isityael/k8s-lint-tools:v[0-9]+\.[0-9]+\.[0-9]+$ ]] \
  || fail "repository contract image must use an explicit released Forgejo version tag"

echo "Woodpecker release gating contract passed"
