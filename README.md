# Helm Charts

Helm charts published as OCI artefacts to `oci://git.m0sh1.cc/isityael/charts`.

## Usage

```bash
# Pull a chart
helm pull oci://git.m0sh1.cc/isityael/charts/<chart-name> --version <version>

# Install directly from OCI
helm install <release-name> oci://git.m0sh1.cc/isityael/charts/<chart-name> --version <version>
```

## Charts

| Chart | Description |
| --- | --- |
| `basic-memory` | Basic Memory MCP server with an optional Obsidian LiveSync integration |
| `cloudflared` | Cloudflare Tunnel connector |
| `cnpg-stack` | CloudNativePG operator, cluster, Barman Cloud plugin, PgBouncer pooler and scrape objects |
| `csi-driver-nfs` | NFS CSI driver (isityael fork with configurable fsGroupPolicy) |
| `csi-s3` | k8s-csi-s3 with an owned driver image and multiple StorageClasses |
| `forgejo` | Forgejo with custom image defaults and an optional runner |
| `forgejo-runner` | Forgejo Actions runner with optional Docker-in-Docker |
| `m0sh1-exporter` | Network exporters for OPNsense, SNMP and Proxmox VE |
| `proxmox-csi-plugin` | Proxmox CSI plugin (isityael fork) |
| `tailscale-webhook-relay` | Relays Tailscale webhook events to ntfy |
| `traefik` | Traefik on Docker Hardened Images with m0sh1 edge defaults |
| `wakapi-dhi` | Wakapi, the WakaTime-compatible coding statistics server, on Docker Hardened Images |

Current versions are in each `charts/<chart>/Chart.yaml` and on
[Forgejo Packages](https://git.m0sh1.cc/isityael/-/packages).
Retired charts are kept outside Git in `charts/deprecated/` (ignored).

## Publishing

On every push to `main` that touches `charts/**`, Woodpecker's `release-all`
pipeline publishes each chart version that isn't on Forgejo yet. It runs only
after the `build` pipeline passes, and it can also be triggered manually.

Forgejo Actions (`.forgejo/workflows/release-tag.yaml`) then tags each
published version as `<chart>-v<version>`. It first waits for both Woodpecker
pipelines to succeed on that commit.

### Artifact Hub OCI metadata

The release pipeline also publishes repository metadata to the `artifacthub.io`
tag of every active chart repository. The OCI payload contains the owners from
`artifacthub-repo.yml`, but deliberately omits its `repositoryID`: that ID
belongs to the legacy HTTP chart repository and is not valid for OCI charts.

Artifact Hub requires one repository registration per OCI chart. Register each
chart in the Artifact Hub control panel with a URL in this form:

```text
oci://git.m0sh1.cc/isityael/charts/<chart-name>
```

Each registration receives a unique repository ID. Add per-chart IDs only if
Verified Publisher status is needed; never reuse the legacy HTTP repository ID.

## Development

The tasks need the `infra` command from
[infra-cli](https://git.m0sh1.cc/isityael/infra-cli/releases).

```bash
# Install the prek hooks (YAML checks, chart version bump, Helm lint)
mise run hooks-install

# Lint, render and validate all charts, or only the ones given
mise run helm-lint
mise run helm-lint charts/<chart-name>

# Run the chart contract tests
mise run contracts
mise run test-shim
```

## Licence

See `LICENSE`.
