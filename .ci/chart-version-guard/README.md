# chart-version-guard

`chart-version-guard` enforces the GitOps rule that Helm chart behavior changes must bump the chart version.

It watches chart-local `templates/`, `values.yaml`, `values.yml`, `values-*.yaml`, and `values-*.yml` files. If any of those files change, the same chart's top-level `Chart.yaml` `version` must change between the base and head refs.

## Usage

Check a local branch:

```sh
chart-version-guard check --base origin/main --head HEAD --repo .
```

Check from Woodpecker:

```sh
chart-version-guard check --ci woodpecker --repo .
```

Patch-bump missing chart versions locally:

```sh
chart-version-guard bump --base origin/main --head HEAD --repo . --write
```

Patch-bump missing chart versions from Woodpecker:

```sh
chart-version-guard bump --ci woodpecker --repo . --write
```

Skip chart roots that the repository does not release, such as upstream
copies in a fork (repeatable; `path.Match` globs, and a trailing `/**`
matches the whole subtree):

```sh
chart-version-guard check --ci woodpecker --repo . --ignore 'charts/**'
```

## Rules

- Chart roots are discovered by `Chart.yaml`.
- Vendored dependency charts under a chart's `charts/` directory are ignored.
- Charts matching an `--ignore` pattern are skipped, and their files are not attributed to a parent chart.
- Dependency version changes inside `Chart.yaml` do not satisfy or require a chart version bump.
- New charts pass when their new `Chart.yaml` has a top-level `version`.
- Deleted charts pass.
- `bump --write` only handles strict `x.y.z` versions.
- With `--ci infra`, a chart may keep its version if every commit that changed it was made by
  Argo CD Image Updater and changed nothing but image tags in existing values files. A repository
  change, `latest`, any other value, a template or one other commit still needs a version bump.

## Maintenance

Imported from [the standalone guard](https://git.m0sh1.cc/isityael/chart-version-guard/src/commit/21b5acd7505b929310bd0b97e6b2ea3fc7e635ec).
Run `cargo test --locked` in this directory. The Rust CLI uses Git to inspect committed trees
and the staged index. Build the image with this directory as its context. The release helper
packages the same binary and invokes Crane only in protected publication steps.
On main, increase `CANDIDATE` to build an unprivileged Linux AMD64 image.
Check the binary checksum, CLI behavior and vulnerability scan. In a separate
signed commit update `RELEASE` with the version, candidate tag and verified
manifest digest. The version must be fresh across both repositories and the
registry. The protected push promotes the exact image without rebuilding.
Keep callers pinned until the registry digest matches. For rollback, retain
the prior pin and publish a fresh version for any correction.

## Existing pre-commit and Go users

Keep the standalone repository available for hooks pinned to its Git revisions
and for installs using its original Go module path. Changing only the pre-commit repository URL would break installation.
The existing hook invokes `chart-version-guard check --staged --repo .` from the
consumer checkout. Test that invocation with the packaged binary before moving
any callers. Keep the existing image name and release tags during the handover.
