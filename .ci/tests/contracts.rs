//! Run with rustc --test. Render with real Helm and query the resulting YAML
//! using the same yq CLI provided by the pinned lint image.
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

fn output(mut cmd: Command) -> String {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{}: {}",
        cmd.get_program().to_string_lossy(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn render(chart: &str, args: &[&str]) -> Manifest {
    let mut cmd = Command::new("helm");
    cmd.args(["template", chart, &format!("charts/{chart}")])
        .args(args);
    Manifest(output(cmd))
}
struct Manifest(String);
impl Manifest {
    fn query(&self, expr: &str) -> String {
        let mut child = Command::new("yq")
            .args(["eval-all", "-N", "-r", expr, "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(self.0.as_bytes())
            .unwrap();
        let data = child.wait_with_output().unwrap();
        assert!(data.status.success(), "yq failed on {expr}");
        String::from_utf8(data.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    }
    fn check(&self, expr: &str, expected: &str) {
        assert_eq!(self.query(expr), expected, "{expr}");
    }
    fn security(&self, container: &str, uid: &str) {
        for (field, expected) in [
            ("allowPrivilegeEscalation", "false"),
            ("readOnlyRootFilesystem", "true"),
            ("runAsNonRoot", if uid == "0" { "false" } else { "true" }),
            ("runAsUser", uid),
            ("capabilities.drop[]", "ALL"),
        ] {
            self.check(&format!("{container} | .securityContext.{field}"), expected);
        }
    }
}

fn object(kind: &str, name: &str) -> String {
    format!(r#"select(.kind == "{kind}" and .metadata.name == "{name}")"#)
}
fn pod(kind: &str, name: &str) -> String {
    format!("{} | .spec.template.spec", object(kind, name))
}
fn container(pod: &str, name: &str) -> String {
    format!(r#"{pod}.containers[] | select(.name == "{name}")"#)
}

#[test]
fn forgejo_runner() {
    for custom in [false, true] {
        let mut args = vec!["--set", "registryAuthSecret=registry-auth"];
        if custom {
            args.extend([
                "--set-json",
                r#"runner.extraEnv=[{"name":"DOCKER_CONFIG","value":"/custom/docker"}]"#,
            ])
        }
        let doc = render("forgejo-runner", &args);
        let runner = r#"select(.kind == "Deployment") | .spec.template.spec.containers[] | select(.name == "runner")"#;
        let config = doc.query(&format!(
            r#"{runner} | .env[] | select(.name == "DOCKER_CONFIG") | .value"#
        ));
        assert_eq!(config.lines().count(), 1);
        if custom {
            assert_eq!(config, "/custom/docker");
        }
        doc.check(
            &format!(
                r#"{runner} | .volumeMounts[] | select(.name == "registry-auth") | .mountPath"#
            ),
            &format!("{config}/config.json"),
        );
    }
    render("forgejo-runner", &["--set", "replicaCount=0"])
        .check(r#"select(.kind == "Deployment") | .spec.replicas"#, "0");
}

#[test]
fn csi_s3() {
    let chart = Manifest(fs::read_to_string("charts/csi-s3/Chart.yaml").unwrap());
    let values = Manifest(fs::read_to_string("charts/csi-s3/values.yaml").unwrap());
    let mut image = format!(
        "git.m0sh1.cc/isityael/csi-s3-driver:v{}",
        chart.query(".appVersion")
    );
    values.check(
        r#".maintainedImage.repository + ":" + .maintainedImage.tag"#,
        &image,
    );
    let digest = values.query(r#".maintainedImage.digest // """#);
    if !digest.is_empty() {
        image.push('@');
        image.push_str(&digest)
    }
    let readme = fs::read_to_string("charts/csi-s3/README.md").unwrap();
    for suffix in readme.split("--version ").skip(1) {
        let numeric = suffix
            .trim_end_matches(char::is_whitespace)
            .split(|c: char| !c.is_ascii_digit() && c != '.')
            .next()
            .unwrap();
        assert!(
            numeric.split('.').take_while(|s| !s.is_empty()).count() < 3,
            "avoid pinning chart versions in the README"
        );
    }
    let doc = render("csi-s3", &[]);
    let images=doc.query(r#"select(.kind == "DaemonSet" or .kind == "StatefulSet") | .spec.template.spec.containers[] | select(.name == "csi-s3") | .image"#);
    assert!(!images.is_empty() && images.lines().all(|s| s == image));
    let verbs=doc.query(r#"select(.kind == "ClusterRole" and .metadata.name == "csi-s3-external-provisioner-runner") | .rules[] | select(.apiGroups[] == "" and .resources[] == "secrets") | .verbs[]"#);
    assert!(verbs.lines().any(|s| s == "get") && !verbs.lines().any(|s| s == "list"));
    doc.check(
        r#"select(.kind == "StatefulSet") | .spec.serviceName"#,
        "csi-provisioner-s3",
    );
    for name in ["csi-provisioner-s3", "csi-s3-provisioner"] {
        doc.check(
            &format!("{} | .metadata.name", object("Service", name)),
            name,
        );
    }
    doc.check(
        &format!(
            "{} | .automountServiceAccountToken",
            object("ServiceAccount", "csi-s3")
        ),
        "false",
    );
    doc.check(
        &format!(
            "{}.automountServiceAccountToken",
            pod("DaemonSet", "csi-s3")
        ),
        "false",
    );
    doc.check(r#"select((.kind == "ClusterRole" or .kind == "ClusterRoleBinding") and .metadata.name == "csi-s3") | .kind"#,"");
}

#[test]
fn proxmox_hardening() {
    let chart = "proxmox-csi-plugin";
    let defaults = render(chart, &[]);
    let configured = render(
        chart,
        &[
            "--set",
            "existingConfigSecret=proxmox-csi-config",
            "--set",
            "existingConfigSecretKey=cloud-config.yaml",
        ],
    );
    for doc in [&defaults, &configured] {
        doc.check(r#"select(.kind == "Secret") | .metadata.name"#, "")
    }
    let cloud = r#"select(.kind == "Deployment") | .spec.template.spec.volumes[] | select(.name == "cloud-config")"#;
    defaults.check(
        &format!(r#"{cloud} | keys | .[] | select(. != "name")"#),
        "emptyDir",
    );
    configured.check(
        &format!("{cloud} | .secret.secretName"),
        "proxmox-csi-config",
    );
    configured.check(
        &format!("{cloud} | .secret.items[0].key"),
        "cloud-config.yaml",
    );
    configured.check(r#"select(.kind == "Deployment") | .spec.template.spec.containers[] | select(.name | test("-controller$")) | .volumeMounts[] | select(.name == "cloud-config") | .readOnly"#,"true");
    let marker = "PROXMOX_INLINE_SECRET_MUST_NOT_RENDER";
    let failed = Command::new("helm")
        .args([
            "template",
            chart,
            "charts/proxmox-csi-plugin",
            "--set-string",
            "config.clusters[0].url=https://proxmox.example.test:8006/api2/json",
            "--set-string",
            "config.clusters[0].token_id=automation@pve!csi",
            "--set-string",
            &format!("config.clusters[0].token_secret={marker}"),
            "--set-string",
            "config.clusters[0].region=lab",
        ])
        .output()
        .unwrap();
    assert!(!failed.status.success() && !String::from_utf8_lossy(&failed.stdout).contains(marker));
    for kind in ["Deployment", "DaemonSet"] {
        let containers = format!(r#"select(.kind == "{kind}") | .spec.template.spec.containers[]"#);
        let driver = format!(
            r#"{containers} | select(.name | test("-(controller|node)$")) | .livenessProbe.httpGet"#
        );
        configured.check(&format!("{driver}.path"), "/healthz");
        configured.check(&format!("{driver}.port"), "healthz");
        configured.check(&format!(r#"{containers} | select(.name == "liveness-probe") | .args[] | select(test("^--health-port="))"#),"--health-port=9808");
    }
}

#[test]
fn exporter_security() {
    let mut dependency = Command::new("helm");
    dependency.args(["dependency", "list", "charts/m0sh1-exporter"]);
    assert!(
        output(dependency)
            .lines()
            .skip(1)
            .filter(|s| !s.is_empty())
            .all(|s| s.split_whitespace().last() == Some("ok"))
    );
    let doc = render("m0sh1-exporter", &[]);
    for account in ["opnsense-exporter", "prometheus-pve-exporter"] {
        doc.check(
            &format!(
                "{} | .automountServiceAccountToken",
                object("ServiceAccount", account)
            ),
            "false",
        );
    }
    for (name, app, uid) in [
        ("opnsense-exporter", "opnsense-exporter", "65534"),
        ("prometheus-snmp-exporter", "snmp-exporter", "1000"),
        ("prometheus-pve-exporter", "pveexporter", "65534"),
    ] {
        let p = pod("Deployment", name);
        doc.check(
            &format!("{p}.serviceAccountName"),
            if name == "prometheus-pve-exporter" {
                name
            } else {
                "opnsense-exporter"
            },
        );
        if name == "opnsense-exporter" {
            doc.check(&format!("{p}.automountServiceAccountToken"), "false");
            doc.check(&format!("{p}.enableServiceLinks"), "false");
        }
        let app = container(&p, app);
        doc.security(&app, uid);
        doc.check(
            &format!("{app} | .securityContext.seccompProfile.type"),
            "RuntimeDefault",
        );
        for expr in [
            ".livenessProbe and .readinessProbe",
            ".resources.requests.cpu and .resources.requests.memory and .resources.limits.cpu and .resources.limits.memory",
        ] {
            doc.check(
                &format!("{p} | [.containers[] | select({expr})] | length"),
                "1",
            );
        }
    }
    for query in [
        r#".kind == "Service" and .spec.type != "ClusterIP""#,
        r#".kind == "Ingress" or .kind == "HTTPRoute" or .kind == "Route""#,
        r#".kind == "Role" or .kind == "RoleBinding" or .kind == "ClusterRole" or .kind == "ClusterRoleBinding""#,
    ] {
        doc.check(&format!("[select({query})] | length"), "0");
    }
}

#[test]
fn nfs_security() {
    let doc = render(
        "csi-driver-nfs",
        &[
            "--set",
            "externalSnapshotter.enabled=true",
            "--set",
            "externalSnapshotter.customResourceDefinitions.enabled=false",
        ],
    );
    let ctrl = pod("Deployment", "csi-nfs-controller");
    let node = pod("DaemonSet", "csi-nfs-node");
    let snap = pod("Deployment", "snapshot-controller");
    for account in [
        "csi-nfs-controller-sa",
        "csi-nfs-node-sa",
        "snapshot-controller",
    ] {
        doc.check(
            &format!(
                "{} | .automountServiceAccountToken",
                object("ServiceAccount", account)
            ),
            "false",
        );
    }
    for p in [&ctrl, &node, &snap] {
        doc.check(&format!("{p}.automountServiceAccountToken"), "false")
    }
    for p in [&ctrl, &snap] {
        for (key, value) in [
            ("serviceAccountToken.path", "token"),
            ("configMap.items[].path", "ca.crt"),
            ("downwardAPI.items[].path", "namespace"),
        ] {
            let paths = doc.query(&format!(
                r#"{p}.volumes[] | select(.name == "kube-api-access") | .projected.sources[].{key}"#
            ));
            assert!(paths.lines().any(|s| s == value));
        }
    }
    for (p, name) in [
        (&ctrl, "csi-provisioner"),
        (&ctrl, "csi-resizer"),
        (&ctrl, "csi-snapshotter"),
        (&snap, "snapshot-controller"),
    ] {
        let mount = format!(
            r#"{} | .volumeMounts[] | select(.name == "kube-api-access")"#,
            container(p, name)
        );
        doc.check(
            &format!("{mount} | .mountPath"),
            "/var/run/secrets/kubernetes.io/serviceaccount",
        );
        doc.check(&format!("{mount} | .readOnly"), "true");
    }
    for name in ["liveness-probe", "nfs"] {
        doc.check(
            &format!(
                r#"{} | [.volumeMounts[]? | select(.name == "kube-api-access")] | length"#,
                container(&ctrl, name)
            ),
            "0",
        )
    }
    for name in [
        "csi-provisioner",
        "csi-resizer",
        "csi-snapshotter",
        "liveness-probe",
    ] {
        doc.security(&container(&ctrl, name), "0")
    }
    for name in ["liveness-probe", "node-driver-registrar"] {
        doc.security(&container(&node, name), "0")
    }
    doc.security(&container(&snap, "snapshot-controller"), "65532");
    for (p, name) in [
        (&ctrl, "nfs"),
        (&node, "nfs"),
        (&node, "node-driver-registrar"),
    ] {
        doc.check(
            &format!("{} | .livenessProbe.httpGet.path", container(p, name)),
            "/healthz",
        );
        if name == "nfs" {
            doc.check(
                &format!("{} | .securityContext.privileged", container(p, name)),
                "true",
            )
        }
    }
}

#[test]
fn renovate_synchronizes_csi_metadata() {
    let config = Manifest(fs::read_to_string("renovate.json").unwrap());
    let schema = Manifest(fs::read_to_string("charts/csi-s3/values.schema.json").unwrap());
    let repository = schema.query(".properties.maintainedImage.properties.repository.const");
    assert!(
        repository.starts_with("git.m0sh1.cc/isityael/"),
        "{repository}"
    );
    let native = "env -u FORGEJO_TOKEN -u RENOVATE_TOKEN -u RENOVATE_SECRETS -u GIT_CONFIG_COUNT -u GIT_CONFIG_VALUE_0 /usr/local/bin/infra-native ci renovate helm-dependency-update ";
    // Image updates must synchronize metadata for the schema's current registry,
    // and Renovate must keep the resulting Chart.yaml and README.md.
    config.check(
        &format!(
            r#"[.packageRules[] | select(.matchManagers // [] | contains(["helm-values"])) | select(.matchFileNames // [] | contains(["charts/csi-s3/values.yaml"])) | select([(.matchPackageNames // [])[] | select(. == "{repository}")] | length > 0) | .postUpgradeTasks | select((.commands | length) == 1 and .commands[0] == "{native}charts/csi-s3") | .fileFilters[] | select(. == "charts/csi-s3/**")] | length"#
        ),
        "1",
    );
    config.check(
        &format!(
            r#"[.packageRules[] | select(.matchManagers // [] | contains(["helmv3"])) | .postUpgradeTasks.commands // [] | .[] | select(. == "{native}{{{{{{packageFileDir}}}}}}")] | length"#
        ),
        "1",
    );
    config.check(
        r#"[.. | select(tag == "!!map" and has("postUpgradeTasks")) | .postUpgradeTasks.commands[] | select(test("infra-native ci renovate helm-dependency-update ") | not)] | length"#,
        "0",
    );
}

#[test]
fn release_gate() {
    let build = Manifest(fs::read_to_string(".woodpecker/build.yaml").unwrap());
    let release = Manifest(fs::read_to_string(".woodpecker/release-all.yaml").unwrap());
    build.check(r#"[.when[] | select(.event == "manual")] | length"#, "1");
    release.check(".depends_on | length", "1");
    release.check(".depends_on[0]", "build");
    release.check(r#"[.when[] | select(.event == "push" and .branch == "main") | .path.include[] | select(. == ".woodpecker/build.yaml")] | length"#,"1");
    let step = r#".steps[] | select(.name == "repository-contracts")"#;
    build.check(&format!("[{step}] | length"), "1");
    for invocation in [
        ".ci/bin/chart-ci contracts",
        ".ci/bin/chart-contracts --test-threads=1",
        "infra-native ci migration-check --baseline .ci/migration-baseline.json",
    ] {
        build.check(
            &format!(r#"[{step} | .commands[] | select(. == "{invocation}")] | length"#),
            "1",
        );
    }
    build.check(r#"[.steps[] | select(.name == "basic-memory-sessions") | .entrypoint[] | select(. == ".ci/tests/basic-memory-mcp-shim-sessions.ts")] | length"#,"1");
    let commands = build.query(&format!("{step} | .commands[]"));
    assert!(!commands.contains("apk add"));
    let image = build.query(&format!("{step} | .image"));
    let tag = image
        .strip_prefix("git.m0sh1.cc/isityael/k8s-lint-tools:v")
        .unwrap();
    assert_eq!(tag.split('.').count(), 3);
    assert!(
        tag.split('.')
            .all(|segment| !segment.is_empty() && segment.bytes().all(|c| c.is_ascii_digit()))
    );
}

mod automation;

// Render only. This chart stays disabled, and these inert image references
// must never be installed.
#[test]
fn catalog_disabled_and_invalid_config() {
    assert!(render("kded-catalog", &["-n", "apps"]).0.trim().is_empty());
    for (values, message) in [
        (
            "enabled=true,image.spec=example.invalid/catalog:latest",
            "pinned to a verified version tag",
        ),
        (
            "enabled=true,image.spec=example.invalid/kded-catalog:1.0.0,auth.existingSecret=",
            "existingSecret",
        ),
        ("auth.token=not-a-production-token", ""),
        ("networkPolicy.sourceHosts[0]=*.example.org", ""),
    ] {
        let result = Command::new("helm")
            .args([
                "template",
                "kded-catalog",
                "charts/kded-catalog",
                "-n",
                "apps",
                "--set",
                values,
            ])
            .output()
            .unwrap();
        assert!(
            !result.status.success() && String::from_utf8_lossy(&result.stderr).contains(message)
        );
    }
}

#[test]
fn catalog_private_runtime() {
    let doc = render(
        "kded-catalog",
        &[
            "-n",
            "apps",
            "--set",
            "enabled=true,image.spec=example.invalid/kded-catalog:1.0.0,tailscale.enabled=true",
        ],
    );
    let pod = r#"select(.kind == "Deployment") | .spec.template.spec"#;
    doc.check(&format!("{pod}.automountServiceAccountToken"), "false");
    doc.check(&format!("{pod}.securityContext.runAsUser"), "65532");
    for (name, key) in [("postgres-ca", "ca.crt"), ("api-auth", "token")] {
        let volume = format!(r#"{pod}.volumes[] | select(.name == "{name}") | .secret"#);
        doc.check(&format!("{volume}.items | length"), "1");
        doc.check(&format!("{volume}.items[0] | length"), "2");
        for field in ["key", "path"] {
            doc.check(&format!("{volume}.items[0].{field}"), key);
        }
        if name == "api-auth" {
            doc.check(&format!("{volume}.secretName"), "kded-catalog-api-auth");
        }
    }
    let app = format!("{pod}.containers[0]");
    let mount = format!(r#"{app}.volumeMounts[] | select(.name == "api-auth")"#);
    doc.check(&format!("{mount} | .mountPath"), "/run/secrets/api");
    doc.check(&format!("{mount} | .readOnly"), "true");
    doc.check(
        &format!("{app}.securityContext.readOnlyRootFilesystem"),
        "true",
    );
    for (name, value) in [
        ("PGSSLMODE", "verify-full"),
        ("AUTH_TOKEN_FILE", "/run/secrets/api/token"),
        ("AUTH_TOKEN", ""),
        ("PGPASSWORD", ""),
        ("PGUSER", ""),
    ] {
        let expr = format!(r#"{app}.env[] | select(.name == "{name}")"#);
        if value.is_empty() {
            doc.check(&format!("{expr} | .name"), "")
        } else {
            doc.check(&format!("{expr} | .value"), value)
        }
    }
    assert!(!doc.0.contains("ca.key"));
    doc.check(
        r#"select(.kind == "Ingress") | .spec.ingressClassName"#,
        "tailscale",
    );
    let egress = r#"select(.kind == "CiliumNetworkPolicy") | .spec.egress[2]"#;
    doc.check(&format!("{egress}.toFQDNs | length"), "2");
    doc.check(&format!("{egress}.toFQDNs[] | length"), "1\n1");
    doc.check(
        &format!("{egress}.toFQDNs[].matchName"),
        "macked.app\nappstorrent.ru",
    );
    let ports = format!("{egress}.toPorts[0].ports");
    doc.check(&format!("{ports} | length"), "1");
    doc.check(&format!("{ports}[0] | length"), "2");
    doc.check(&format!("{ports}[0].port"), "443");
    doc.check(&format!("{ports}[0].protocol"), "TCP");
    doc.check(
        r#"select(.kind == "PersistentVolumeClaim" or .kind == "Secret") | .kind"#,
        "",
    );
    doc.check(
        r#"select(.kind == "Service") | .spec | has("clusterIP")"#,
        "false",
    );
}

#[test]
fn catalog_browser_fenced() {
    let base = "enabled=true,api.enabled=false,auth.existingSecret=,image.spec=example.invalid/kded-catalog:1.0.0,browser.enabled=true,browser.persistence.storageClass=fixture-retain";
    let doc = render(
        "kded-catalog",
        &[
            "-n",
            "apps",
            "--set",
            base,
            "--set",
            r"browser.replicaCount=0,browser.nodeSelector.kubernetes\.io/hostname=horse03",
        ],
    );
    let names = doc.query(r#"select(.kind == "Deployment") | .metadata.name"#);
    let mut names = names.lines().collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, ["kded-catalog-browser", "kded-catalog-egress"]);
    for name in names {
        let deployment = object("Deployment", name);
        doc.check(&format!("{deployment} | .spec.replicas"), "0");
        doc.check(
            &format!("{deployment} | .spec.template.spec.nodeSelector | length"),
            "1",
        );
        doc.check(
            &format!(
                r#"{deployment} | .spec.template.spec.nodeSelector["kubernetes.io/hostname"]"#
            ),
            "horse03",
        );
    }
    doc.check(
        r#"select(.kind == "Secret" or .kind == "Ingress") | .kind"#,
        "",
    );
    let policy = object("CiliumNetworkPolicy", "kded-catalog-browser");
    doc.check(&format!("{policy} | .spec.ingress"), "[]");
    doc.check(
        &format!("{policy} | .spec.enableDefaultDeny.ingress"),
        "true",
    );
    for secret in ["postgres", "api"] {
        assert!(
            !doc.0
                .contains(&format!("secretName: kded-catalog-{secret}-auth"))
        )
    }
    render(
        "kded-catalog",
        &[
            "-n",
            "apps",
            "--set",
            base,
            "--set",
            "networkPolicy.external=true",
        ],
    )
    .check(r#"select(.kind == "CiliumNetworkPolicy") | .kind"#, "");
}
