use super::*;
use std::{
    env,
    os::unix::fs::{DirBuilderExt, symlink},
    path::{Path, PathBuf},
};

struct Case(PathBuf);
impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Case {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("helm-contract-{}-{name}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let this = Self(dir);
        this.write("test.marker", "");
        fs::create_dir(this.0.join("bin")).unwrap();
        this
    }
    fn mock(&self, name: &str) {
        symlink(
            fs::canonicalize(".ci/bin/chart-fixture").unwrap(),
            self.0.join("bin").join(name),
        )
        .unwrap();
    }
    fn write(&self, file: &str, contents: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap()
    }
    fn git(&self, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        cmd.current_dir(&self.0)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        output(cmd)
    }
    fn initial(&self) {
        self.git(&["init", "-q"]);
        self.git(&["add", "charts"]);
        self.git(&[
            "-c",
            "user.name=Chart Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ]);
    }
    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        let path = env::join_paths(
            std::iter::once(self.0.join("bin"))
                .chain(env::split_paths(&env::var_os("PATH").unwrap())),
        )
        .unwrap();
        cmd.current_dir(&self.0)
            .env("CHART_FIXTURE", &self.0)
            .env("PATH", path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        for key in [
            "DHI_USERNAME",
            "DHI_PASSWORD",
            "COSIGN_PRIVATE_KEY",
            "COSIGN_PASSWORD",
            "HELM_CHARTS_ROOT",
            "ORAS_BIN",
            "OCI_NAMESPACE",
            "OCI_REGISTRY",
            "ARTIFACTHUB_PUBLISHED_REFS_FILE",
            "ARTIFACTHUB_METADATA_FILE",
        ] {
            cmd.env_remove(key);
        }
        cmd
    }
    fn cli(&self, args: &[&str]) -> Command {
        let mut cmd = self.command(&fs::canonicalize(".ci/bin/chart-ci").unwrap());
        cmd.args(args);
        cmd
    }
    fn publish(&self, action: &str, mode: &str) -> Command {
        let mut cmd = self.cli(&[action]);
        cmd.env("FIXTURE_MODE", mode)
            .env("FORGEJO_PACKAGE_USERNAME", "test-user")
            .env("FORGEJO_PACKAGE_TOKEN", "fixture");
        cmd
    }
    fn chart(&self, name: &str, version: &str, body: &str) {
        self.write(
            &format!("charts/{name}/Chart.yaml"),
            &format!("apiVersion: v2\nname: {name}\nversion: {version}\n{body}"),
        );
    }
    fn dependency(&self, name: &str, repo: &str) {
        self.chart(
            name,
            "0.1.0",
            &format!(
                "dependencies:\n  - name: child\n    version: 1.0.0\n    repository: {repo}\n"
            ),
        );
        self.write(&format!("charts/{name}/Chart.lock"), "digest: test\n");
        self.write(&format!("charts/{name}/charts/child-1.0.0.tgz"), "vendored");
    }
}
fn fails(cmd: &mut Command, expected: &str) {
    let result = cmd.output().unwrap();
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains(expected),
        "missing diagnostic {expected}"
    );
}

#[test]
fn patch_bump_stages_every_packaged_change() {
    for (i, key) in [
        "values.yaml",
        "templates/deployment.yaml",
        "values.schema.json",
        "Chart.yaml",
        "charts/child/values.yaml",
        "deleted",
        "README.md",
        "ci/test-values.yaml",
        "already",
        "prefixed",
        "unstaged",
    ]
    .iter()
    .enumerate()
    {
        let t = Case::new(&format!("bump-{i}"));
        let old = if *key == "prefixed" {
            "v1.2.3"
        } else {
            "1.2.3"
        };
        let path = format!(
            "charts/demo/{}",
            match *key {
                "deleted" => "templates/deployment.yaml",
                "already" | "prefixed" | "unstaged" => "values.yaml",
                s => s,
            }
        );
        t.write(&path, "original");
        t.chart("demo", old, "appVersion: 1.0.0\n");
        t.initial();
        match *key {
            "deleted" => fs::remove_file(t.0.join(&path)).unwrap(),
            "Chart.yaml" => t.chart("demo", old, "appVersion: 1.0.1\n"),
            _ => t.write(&path, "changed"),
        }
        if *key == "already" {
            t.chart("demo", "1.2.9", "appVersion: 1.0.0\n")
        }
        t.git(&["add", "charts"]);
        if *key == "unstaged" {
            t.chart("demo", "2.0.0", "appVersion: 1.0.0\n");
            fails(&mut t.cli(&["bump"]), "unstaged");
            assert!(t.read("charts/demo/Chart.yaml").contains("version: 2.0.0"));
            continue;
        }
        output(t.cli(&["bump"]));
        let version = match *key {
            "already" => "1.2.9",
            "prefixed" => "v1.2.4",
            _ => "1.2.4",
        };
        let staged = t.git(&["show", ":charts/demo/Chart.yaml"]);
        assert!(staged.contains(&format!("version: {version}\n")), "{key}");
        assert_eq!(staged, t.read("charts/demo/Chart.yaml"));
    }
}

#[test]
fn isolated_dependencies() {
    for mode in [
        "wrong",
        "lock",
        "archive",
        "current",
        "no-git",
        "dhi",
        "authenticated",
    ] {
        let t = Case::new(mode);
        let dhi = matches!(mode, "dhi" | "authenticated");
        t.mock("helm");
        t.dependency(
            "demo",
            if dhi {
                "oci://dhi.io"
            } else {
                "https://example.invalid/charts"
            },
        );
        t.initial();
        if mode == "no-git" {
            t.mock("git")
        }
        let mut cmd = t.cli(&["deps-check"]);
        cmd.env("FIXTURE_MODE", mode);
        if mode == "authenticated" {
            cmd.env("DHI_USERNAME", "test-user")
                .env("DHI_PASSWORD", "fixture");
        }
        match mode {
            "wrong" => fails(&mut cmd, "wrong version"),
            "lock" => fails(&mut cmd, "changed during dependency build"),
            "dhi" => {
                assert!(output(cmd).contains("Skipping dependency check for charts/demo"));
                assert!(!t.0.join("calls").exists());
            }
            _ => {
                output(cmd);
                let calls = t.read("calls");
                assert!(
                    calls
                        .lines()
                        .any(|l| l == "helm dependency list charts/demo")
                );
                assert!(
                    calls
                        .lines()
                        .any(|l| l == "helm dependency build charts/demo --skip-refresh")
                );
            }
        }
        assert_eq!(t.read("charts/demo/charts/child-1.0.0.tgz"), "vendored");
        assert_eq!(t.read("charts/demo/Chart.lock"), "digest: test\n");
    }
}

#[test]
fn lint_staged() {
    for dhi in [true, false] {
        let t = Case::new(if dhi { "lint-dhi" } else { "lint" });
        t.mock("helm");
        t.dependency(
            "demo",
            if dhi {
                "oci://dhi.io"
            } else {
                "https://charts.christianhuth.de"
            },
        );
        t.initial();
        t.write("charts/demo/templates/configmap.yaml", "kind: ConfigMap");
        t.git(&["add", "charts"]);
        let mut cmd = t.cli(&["lint", "--staged"]);
        cmd.env("FIXTURE_MODE", "archive");
        output(cmd);
        let calls = t.read("calls");
        assert!(calls.contains("helm lint --with-subcharts charts/demo"));
        assert_ne!(calls.contains("dependency build"), dhi);
        if !dhi {
            assert!(calls.contains("repo add repo-1 https://charts.christianhuth.de"))
        }
        assert_eq!(t.read("charts/demo/charts/child-1.0.0.tgz"), "vendored");
    }
}

#[test]
fn updates_only_stale_dependencies() {
    let tasks = fs::read_to_string("mise.toml").unwrap();
    assert!(tasks.contains("[tasks.\"helm:deps-update\"]"));
    assert!(
        tasks
            .replace(' ', "")
            .contains("task.run_auto_install=true")
    );
    assert!(!tasks.contains("task_run_auto_install"));
    let t = Case::new("deps-update");
    t.mock("helm");
    t.chart("no-dependencies", "0.1.0", "");
    for name in ["current", "stale"] {
        t.dependency(name, "https://example.invalid/charts")
    }
    fs::remove_file(t.0.join("charts/stale/charts/child-1.0.0.tgz")).unwrap();
    let mut cmd = t.cli(&["deps-update"]);
    cmd.env("HELM_CHARTS_ROOT", &t.0);
    assert!(
        output(cmd)
            .lines()
            .any(|line| line == "  done: 1 built, 2 skipped (up-to-date)")
    );
    assert_eq!(
        t.read("calls")
            .lines()
            .filter(|s| s.starts_with("helm dependency update"))
            .collect::<Vec<_>>(),
        ["helm dependency update charts/stale/"]
    );
}

#[test]
fn immutable_oci_releases() {
    for mode in ["publish", "sign", "password", "denied", "existing"] {
        let t = Case::new(mode);
        t.chart("demo", "1.2.3", "");
        t.mock("helm");
        t.mock("cosign");
        let mut cmd = t.publish("publish", mode);
        if mode == "password" || mode == "sign" {
            cmd.env("COSIGN_PRIVATE_KEY", "fixture");
        }
        if mode == "password" {
            cmd.env("FORGEJO_PACKAGE_TOKEN", " ".repeat(65536));
            fails(&mut cmd, "COSIGN_PASSWORD is required");
            continue;
        }
        if mode == "sign" {
            cmd.env("COSIGN_PASSWORD", "fixture");
        }
        if mode == "denied" {
            fails(&mut cmd, "Unable to verify");
            assert!(!t.read("calls").contains("helm push"));
            continue;
        }
        output(cmd);
        let calls = t.read("calls");
        assert!(!calls.contains("dependency build"));
        let refs = t.read(".ci/published-oci-refs.txt");
        if mode == "existing" {
            assert!(refs.is_empty() && !calls.contains("helm push"));
            continue;
        }
        let reference = format!(
            "git.m0sh1.cc/isityael/charts/demo@sha256:{}",
            "a".repeat(64)
        );
        assert_eq!(refs, format!("{reference}\n"));
        assert!(calls.contains("helm push"));
        assert_eq!(
            calls
                .lines()
                .any(|s| s
                    == format!("cosign sign --yes --key env://COSIGN_PRIVATE_KEY {reference}")),
            mode == "sign"
        );
    }
}

#[test]
fn artifacthub() {
    for mode in ["all", "one", "empty", "private"] {
        let t = Case::new(&format!("metadata-{mode}"));
        t.mock("oras");
        t.chart("alpha", "1.0.0", "");
        t.chart("bravo", "2.0.0", "maintainers:\n  - name: maintainer\n");
        t.chart("kded-catalog", "0.1.0", "");
        let payload = "owners:\n  - name: test-owner\n    email: owner@example.com\n";
        t.write(
            "artifacthub-repo.yml",
            &format!("repositoryID: legacy\n{payload}"),
        );
        let mut cmd = t.publish("artifacthub", mode);
        if mode == "empty" {
            t.write("artifacthub-repo.yml", "");
            fails(&mut cmd, "metadata file is missing or empty");
            continue;
        }
        if mode == "one" || mode == "private" {
            let name = if mode == "one" {
                "alpha"
            } else {
                "kded-catalog"
            };
            t.write(
                "refs",
                &format!(
                    "git.m0sh1.cc/isityael/charts/{name}@sha256:{}\n",
                    "a".repeat(64)
                ),
            );
            cmd.env("ARTIFACTHUB_PUBLISHED_REFS_FILE", "refs");
        }
        output(cmd);
        let calls = t.read("calls");
        assert!(calls.contains("oras login git.m0sh1.cc --username test-user --password-stdin"));
        assert!(!calls.contains("kded-catalog"));
        for name in ["alpha", "bravo"] {
            let expected = mode == "all" || mode == "one" && name == "alpha";
            let push = format!(
                "oras push git.m0sh1.cc/isityael/charts/{name}:artifacthub.io --config /dev/null:application/vnd.cncf.artifacthub.config.v1+yaml ./.artifacthub-repo-oci."
            );
            assert_eq!(calls.contains(&push), expected);
            if expected {
                assert!(calls.contains(
                    ":application/vnd.cncf.artifacthub.repository-metadata.layer.v1.yaml"
                ));
                assert_eq!(t.read(&format!("{name}:artifacthub.io.yml")), payload);
            }
        }
    }
}

const HARBOR: &str = "apiVersion: v1\nname: harbor\nversion: 1.19.7\nappVersion: v2.15.1\n";

fn commit(t: &Case) -> String {
    t.git(&["add", "."]);
    t.git(&[
        "-c",
        "user.name=Chart Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        "fixture",
    ]);
    t.git(&["rev-parse", "HEAD"]).trim().into()
}

#[test]
fn harbor_root_hook() {
    for (i, key) in [
        "values.yaml",
        "values-prod.yml",
        "templates/service.yaml",
        "already",
        "prefixed",
        "docs",
        "deleted",
        "unstaged",
        "bad",
    ]
    .iter()
    .enumerate()
    {
        let t = Case::new(&format!("root-bump-{i}"));
        let path = match *key {
            "already" | "prefixed" | "unstaged" | "bad" | "deleted" => "values.yaml",
            "docs" => "README.md",
            s => s,
        };
        t.write(path, "original");
        let chart = match *key {
            "prefixed" => HARBOR.replace("1.19.7", "\"v1.19.7\""),
            "bad" => HARBOR.replace("1.19.7", "1.19.7-alpha"),
            _ => HARBOR.into(),
        };
        t.write("Chart.yaml", &chart);
        t.git(&["init", "-q"]);
        commit(&t);
        if *key == "deleted" {
            fs::remove_file(t.0.join(path)).unwrap()
        } else {
            t.write(path, "changed")
        };
        if *key == "already" {
            t.write("Chart.yaml", &chart.replace("1.19.7", "1.19.9"));
        }
        t.git(&["add", "."]);
        let mut cmd = t.cli(&["bump", "--root"]);
        if *key == "unstaged" {
            t.write("Chart.yaml", &chart.replace("1.19.7", "2.0.0"));
            fails(&mut cmd, "unstaged");
            assert_eq!(t.read("Chart.yaml"), chart.replace("1.19.7", "2.0.0"));
            continue;
        }
        if *key == "bad" {
            fails(&mut cmd, "unsupported chart version");
            continue;
        }
        output(cmd);
        output(t.cli(&["bump", "--root"]));
        let next = match *key {
            "already" => "1.19.9",
            "docs" | "deleted" => "1.19.7",
            _ => "1.19.8",
        };
        assert_eq!(
            t.git(&["show", ":Chart.yaml"]),
            chart.replace("1.19.7", next),
            "{key}"
        );
        assert_eq!(t.read("Chart.yaml"), chart.replace("1.19.7", next));
    }
}

#[test]
fn harbor_protected_release() {
    let t = Case::new("root-tags");
    t.write("Chart.yaml", HARBOR);
    t.git(&["init", "-q"]);
    let first = commit(&t);
    t.git(&["tag", "v1.19.7"]);
    // No remote or token is available in this test. All cases stop locally.
    let release = |before: &str, head: &str| {
        let mut cmd = t.cli(&["harbor-tag"]);
        cmd.env_remove("FORGEJO_TOKEN")
            .env("EVENT_NAME", "push")
            .env("FORGEJO_REPOSITORY", "isityael/harbor-helm")
            .env("FORGEJO_API_URL", "https://git.m0sh1.cc/api/v1")
            .env("GITHUB_REF", "refs/heads/isityael/main")
            .env("GITHUB_SHA", head)
            .env("BEFORE_SHA", before);
        cmd
    };
    assert!(output(release("", &first)).contains("v1.19.7 already releases"));
    t.write("README.md", "docs");
    let docs = commit(&t);
    assert!(output(release(&first, &docs)).contains("No chart source changed"));
    for (key, val) in [
        ("EVENT_NAME", "pull_request"),
        ("GITHUB_REF", "refs/heads/main"),
        ("FORGEJO_REPOSITORY", "wrong"),
        ("FORGEJO_API_URL", "https://invalid"),
        ("GITHUB_SHA", &first),
    ] {
        fails(
            release(&first, &docs).env(key, val),
            "expected protected release checkout",
        );
    }
    let mut before = docs;
    for key in [
        "values.yaml",
        "values.schema.json",
        "templates/service.yaml",
        "Chart.yaml",
    ] {
        t.write(
            key,
            if key == "Chart.yaml" {
                "name: harbor\nversion: 1.19.7\n"
            } else {
                "change"
            },
        );
        let head = commit(&t);
        fails(&mut release(&before, &head), "refusing to move v1.19.7");
        before = head;
    }
}

#[test]
fn cnpg_preserves_existing_credentials() {
    let t = Case::new("cnpg-roles");
    t.mock("psql");
    t.mock("pg_isready");
    t.write("secrets/ci-role/password", "fixture-password");
    let chart = render(
        "cnpg-stack",
        &[
            "--set-json",
            r#"cnpg.roles=[{"enabled":true,"name":"ci_app","passwordSecret":{"name":"ci-role"}},{"enabled":true,"name":"ci_nopassword","login":false}]"#,
            "--set-json",
            r#"cnpg.databases=[{"enabled":true,"name":"ci_app","owner":"ci_app"}]"#,
        ],
    );
    let script=chart.query(r#"select(.kind == "Job" and .metadata.name == "cnpg-main-init-roles") | .spec.template.spec.containers[0].command[2]"#);
    assert!(script.contains("/secrets/"));
    t.write(
        "bootstrap",
        &script.replace("/secrets/", &format!("{}/secrets/", t.0.display())),
    );
    for _ in 0..3 {
        let mut cmd = t.command(Path::new("sh"));
        cmd.arg("bootstrap").stdout(Stdio::null());
        assert!(cmd.status().unwrap().success());
    }
    let actions = t.read("actions");
    for (action, times) in [
        ("create-password", 1),
        ("create-role", 2),
        ("create-database", 1),
        ("pooler-auth", 15),
    ] {
        assert_eq!(
            actions.lines().filter(|s| *s == action).count(),
            times,
            "{action}"
        );
    }
}

#[test]
fn cnpg_stable_database_names() {
    let key = r#"select(.kind == "Database") | .metadata.name"#;
    let databases = |s: &str| {
        render(
            "cnpg-stack",
            &["--set-json", &format!("cnpg.databases={s}")],
        )
    };
    let valid = |name: &str| {
        assert!(
            !name.is_empty() && name.len() <= 63 && !name.starts_with('-') && !name.ends_with('-')
        );
        assert!(
            name.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        );
    };
    let demo = databases(r#"[{"enabled":true,"name":"ci_app","owner":"app"}]"#);
    valid(&demo.query(key));
    demo.check(r#"select(.kind == "Database") | .spec.name"#, "ci_app");
    let long = databases(
        r#"[{"enabled":true,"name":"this_is_a_very_long_database_name_with_a_shared_prefix_for_collision_a","owner":"app"},{"enabled":true,"name":"this_is_a_very_long_database_name_with_a_shared_prefix_for_collision_b","owner":"app"}]"#,
    );
    let names = long.query(key);
    let lines = names.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 2);
    assert_ne!(lines[0], lines[1]);
    lines.iter().for_each(|s| valid(s));
    let live = databases(
        r#"[{"enabled":false,"ensure":"absent","name":"mautrix_discord","owner":"x"},{"enabled":true,"name":"zipline","owner":"zipline"}]"#,
    );
    let names = live.query(key);
    let mut existing = names.lines().collect::<Vec<_>>();
    existing.sort();
    assert_eq!(existing, ["cnpg-main-mautrix-discord", "cnpg-main-zipline"]);
}

#[test]
fn cnpg_dependencies() {
    let chart = Manifest(fs::read_to_string("charts/cnpg-stack/Chart.yaml").unwrap());
    let version =
        chart.query(r#".dependencies[] | select(.name == "cloudnative-pg-chart") | .version"#);
    let mut tar = Command::new("tar");
    tar.args([
        "-xOf",
        &format!("charts/cnpg-stack/charts/cloudnative-pg-chart-{version}.tgz"),
        "cloudnative-pg-chart/Chart.yaml",
    ]);
    let upstream = Manifest(output(tar));
    chart.check(".appVersion", &upstream.query(".appVersion"));
    let t = Case::new("cnpg-parent");
    let path = fs::canonicalize("charts/cnpg-stack").unwrap();
    t.write("Chart.yaml",&format!("apiVersion: v2\nname: parent\nversion: 0.0.0\ndependencies:\n  - name: cnpg-stack\n    version: \"{}\"\n    repository: file://{}\n",chart.query(".version"),path.display()));
    let mut helm = t.command(Path::new("helm"));
    helm.args(["dependency", "build", "."]);
    output(helm);
    let mut helm = t.command(Path::new("helm"));
    helm.args(["template", "parent", "."]);
    let doc = Manifest(output(helm));
    assert!(
        !doc.query(r#"select(.kind == "ConfigMap") | .metadata.name"#)
            .lines()
            .any(|name| name == "cnpg-grafana-dashboard")
    );
}

#[test]
fn cnpg_pooler_and_metrics() {
    for (args, pdb) in [
        ("cnpg.pgbouncer.replicas=1", 0),
        ("cnpg.pgbouncer.replicas=2", 1),
        (
            "cnpg.pgbouncer.replicas=2,cnpg.pgbouncer.pdb.enabled=false",
            0,
        ),
    ] {
        let chart = render("cnpg-stack", &["--set", args]);
        assert_eq!(
            chart
                .query(r#"select(.kind == "PodDisruptionBudget") | .kind"#)
                .lines()
                .count(),
            pdb
        );
    }
    let chart = render(
        "cnpg-stack",
        &[
            "--set",
            "cnpg.metrics.clusterScrape.name=cnpg-cluster-metrics,cnpg.metrics.clusterScrape.instancesOnly=false,cnpg.metrics.releaseLabel=kube-prometheus-stack",
        ],
    );
    let scrape = r#"select(.metadata.name == "cnpg-cluster-metrics")"#;
    chart.check(&format!("{scrape} | .kind"), "VMPodScrape");
    chart.check(
        &format!(r#"{scrape} | .spec.selector.matchLabels | has("cnpg.io/podRole")"#),
        "false",
    );
    chart.check(
        &format!("{scrape} | .metadata.labels.release"),
        "kube-prometheus-stack",
    );
    render(
        "cnpg-stack",
        &["--set", "cnpg.metrics.scrapeKind=PodMonitor"],
    )
    .check(
        r#"select(.metadata.name == "cnpg-main-metrics") | .kind"#,
        "PodMonitor",
    );
}

#[test]
fn valkey_readiness_and_primary_routing() {
    for primary in [false, true] {
        let mut cmd = Command::new("helm");
        cmd.args([
            "template",
            "cache",
            "charts/valkey-ha",
            "--namespace",
            "default",
            "-f",
            "charts/valkey-ha/ci/test-values.yaml",
            "--show-only",
            "templates/prestop-configmap.yaml",
        ]);
        let (key, scenarios) = if primary {
            cmd.args(["--set","replicaCount=2,sentinel.witness.enabled=true,sentinel.allowUnreplicatedWrites=true"]);
            (
                "primary-check.sh",
                ["good", "minority", "stale", "replica", "unavailable"],
            )
        } else {
            ("ready.sh", ["good", "stale", "down", "primary", "quorum"])
        };
        let manifest = Manifest(output(cmd));
        let probe = manifest.query(&format!(r#".data["{key}"]"#));
        assert!(probe.starts_with("#!/bin/sh"));
        let t = Case::new(if primary { "route" } else { "ready" });
        t.write("probe", &probe);
        t.mock("valkey-cli");
        t.mock("nc");
        for scenario in scenarios {
            let mut cmd = t.command(Path::new("sh"));
            cmd.arg("probe").env("FIXTURE_MODE", scenario);
            if primary {
                cmd.args(["unused", "unused", "10.0.0.1", "6379"])
                    .env("HAPROXY_SERVER_NAME", "cache-valkey-ha-0");
            }
            assert_eq!(
                cmd.output().unwrap().status.success(),
                scenario == "good",
                "{key} {scenario}"
            );
        }
    }
}
