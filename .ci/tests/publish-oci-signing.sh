#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
publish_script="${repo_root}/.ci/bin/chart-ci"

tmpdir="$(mktemp -d)"
trap 'rm -rf "${tmpdir}"' EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

setup_workdir() {
  local workdir="$1"

  mkdir -p "$workdir/charts/demo/templates" "$workdir/bin"
  cat >"$workdir/charts/demo/Chart.yaml" <<'YAML'
apiVersion: v2
name: demo
version: 1.2.3
YAML
  cat >"$workdir/bin/helm" <<'SH'
#!/usr/bin/env bash
set -euo pipefail

case "$1" in
  registry)
    # Match Helm's --password-stdin behavior and avoid racing the pipe writer.
    cat >/dev/null
    echo "helm registry $*" >>"$HELM_LOG"
    ;;
  show)
    echo "chart not found" >&2
    exit 1
    ;;
  dependency)
    [ "$2" = "list" ] || { echo "publishing must not rebuild dependencies" >&2; exit 1; }
    echo "helm dependency $*" >>"$HELM_LOG"
    ;;
  lint)
    echo "helm lint $*" >>"$HELM_LOG"
    ;;
  package)
    echo "helm package $*" >>"$HELM_LOG"
    printf 'Successfully packaged chart and saved it to: /tmp/demo-1.2.3.tgz\n'
    ;;
  push)
    echo "helm push $*" >>"$HELM_LOG"
    printf 'Pushed: git.m0sh1.cc/isityael/charts/demo:1.2.3\n' >&2
    printf 'Digest: sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n' >&2
    ;;
  *)
    echo "unexpected helm command: $*" >&2
    exit 1
    ;;
esac
SH
  chmod +x "$workdir/bin/helm"
}

test_publish_records_digest_reference_for_signing() {
  local workdir="${tmpdir}/records-ref"
  setup_workdir "$workdir"

  export HELM_LOG="${workdir}/helm.log"
  export PATH="${workdir}/bin:$PATH"
  export FORGEJO_PACKAGE_USERNAME="test-user"
  export FORGEJO_PACKAGE_TOKEN="test-token"
  unset COSIGN_PRIVATE_KEY COSIGN_PASSWORD

  (cd "$workdir" && "$publish_script" publish)

  local refs_file="${workdir}/.ci/published-oci-refs.txt"
  [ -f "$refs_file" ] || fail "expected published refs file"
  grep -qx "git.m0sh1.cc/isityael/charts/demo@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" "$refs_file" \
    || fail "expected immutable digest ref in published refs file"
}

test_publish_signs_digest_reference_when_cosign_key_is_configured() {
  local workdir="${tmpdir}/signs-ref"
  setup_workdir "$workdir"
  cat >"$workdir/bin/cosign" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
echo "$*" >>"$COSIGN_LOG"
SH
  chmod +x "$workdir/bin/cosign"

  export HELM_LOG="${workdir}/helm.log"
  export COSIGN_LOG="${workdir}/cosign.log"
  export PATH="${workdir}/bin:$PATH"
  export FORGEJO_PACKAGE_USERNAME="test-user"
  export FORGEJO_PACKAGE_TOKEN="test-token"
  export COSIGN_PRIVATE_KEY="test-private-key"
  export COSIGN_PASSWORD="test-password"

  (cd "$workdir" && "$publish_script" publish)

  grep -qx "sign --yes --key env://COSIGN_PRIVATE_KEY git.m0sh1.cc/isityael/charts/demo@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" "$COSIGN_LOG" \
    || fail "expected cosign to sign immutable digest ref"
}

test_publish_requires_cosign_password_with_private_key() {
  local workdir="${tmpdir}/requires-password"
  setup_workdir "$workdir"

  export HELM_LOG="${workdir}/helm.log"
  export PATH="${workdir}/bin:$PATH"
  export FORGEJO_PACKAGE_USERNAME="test-user"
  export FORGEJO_PACKAGE_TOKEN="test-token"
  # Exceed the pipe buffer so login must consume stdin before the signing guard runs.
  export FORGEJO_PACKAGE_TOKEN
  FORGEJO_PACKAGE_TOKEN="$(printf '%65536s' '')"
  export COSIGN_PRIVATE_KEY="test-private-key"
  unset COSIGN_PASSWORD

  if (cd "$workdir" && "$publish_script" publish) >"${workdir}/stdout" 2>"${workdir}/stderr"; then
    fail "expected publish to fail when COSIGN_PRIVATE_KEY is set without COSIGN_PASSWORD"
  fi

  grep -q "COSIGN_PASSWORD is required" "${workdir}/stderr" \
    || fail "expected missing COSIGN_PASSWORD error"
}

test_publish_records_digest_reference_for_signing
test_publish_signs_digest_reference_when_cosign_key_is_configured
test_publish_requires_cosign_password_with_private_key

echo "publish-oci signing tests passed"
