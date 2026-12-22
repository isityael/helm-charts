use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};

struct Repo(TempDir);
impl Repo {
    fn new() -> Self {
        let r = Self(tempdir().unwrap());
        r.git(&["init", "-b", "main"]);
        r
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
    fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(self.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}")
    }
    fn write(&self, file: &str, content: &str) {
        let path = self.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    fn chart(&self, root: &str, version: &str) {
        self.write(&format!("{root}/Chart.yaml"),&format!("apiVersion: v2\nname: app\ndependencies:\n  - name: child\n    version: 1.2.3\nversion: '{version}' # release\n"));
    }
    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-m", "fixture"]);
    }
    fn run(&self, args: &[&str], expected: i32) -> Output {
        let out = Command::new(env!("CARGO_BIN_EXE_chart-version-guard"))
            .current_dir(self.path())
            .args(args)
            .args(["--repo", "."])
            .env("CI_PIPELINE_EVENT", "push")
            .env("CI_COMMIT_PREV_SHA", "HEAD~1")
            .env_remove("CI_REPO_DEFAULT_BRANCH")
            .env_remove("CI_COMMIT_TARGET_BRANCH")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(expected), "{out:?}");
        out
    }
}

#[test]
fn staged_index_ignores_unstaged_bump() {
    let r = Repo::new();
    r.chart("app", "0.1.0");
    r.commit();
    r.write("app/values.yaml", "a: 1");
    r.git(&["add", "app/values.yaml"]);
    r.chart("app", "0.1.1");
    let out = r.run(&["check", "--staged"], 1);
    assert!(String::from_utf8_lossy(&out.stdout).contains("app/values.yaml"));
    r.git(&["add", "app/Chart.yaml"]);
    r.run(&["check", "--staged"], 0);
}

#[test]
fn watched_changes_and_woodpecker_patch() {
    let r = Repo::new();
    for root in ["a", "b", "a/charts/dep"] {
        r.chart(root, "1.2.9")
    }
    r.commit();
    r.write("a/values-prod.yml", "enabled: yes");
    r.write("a/templates/deploy.yaml", "kind: Deployment");
    r.write("a/charts/dep/values.yaml", "enabled: yes");
    r.write("b/values.yaml", "x: 2");
    r.chart("b", "1.3.0");
    r.commit();
    let result = r.run(&["check", "--base", "HEAD~1", "--format", "json"], 1);
    let parsed: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        parsed,
        serde_json::json!({"failures":[{"chart":"a","baseVersion":"1.2.9","headVersion":"1.2.9","files":["a/templates/deploy.yaml","a/values-prod.yml"]}]})
    );
    r.run(&["bump", "--base", "HEAD~1"], 0);
    let path = r.path().join("a/Chart.yaml");
    let before = fs::read_to_string(&path).unwrap();
    assert!(before.contains("1.2.9"));
    r.run(&["bump", "--ci", "woodpecker", "--write"], 0);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before.replace("1.2.9", "1.2.10")
    );
    assert!(
        fs::read_to_string(r.path().join("b/Chart.yaml"))
            .unwrap()
            .contains("1.3.0")
    );
}

#[test]
fn lifecycle_and_unwatched_files() {
    let r = Repo::new();
    r.chart("old", "1.0.0");
    r.write("old/templates/meta", "x");
    r.chart("same", "1.0.0");
    r.commit();
    fs::remove_dir_all(r.path().join("old")).unwrap();
    r.chart("new", "1.0.0");
    r.write("new/templates/meta", "x");
    r.write("same/ci/test-values.yaml", "a: 1");
    r.write(
        "same/Chart.yaml",
        "name: same\nversion: 1.0.0\ndependencies: []",
    );
    r.commit();
    r.run(&["check", "--base", "HEAD~1"], 0);
}

#[test]
fn ignores_and_strict_versions() {
    let r = Repo::new();
    for root in ["charts/v1/app", "charts/latest/app", "other"] {
        r.chart(root, "latest")
    }
    r.commit();
    for root in ["charts/v1/app", "charts/latest/app", "other"] {
        r.write(&format!("{root}/values.yaml"), "x: true")
    }
    r.commit();
    r.run(&["bump", "--base", "HEAD~1", "--write"], 2);
    r.run(
        &[
            "check",
            "--base",
            "HEAD~1",
            "--ignore",
            "charts/**",
            "--ignore",
            "other",
        ],
        0,
    );
    r.run(
        &[
            "check",
            "--base",
            "HEAD~1",
            "--ignore",
            "charts/v*/app",
            "--ignore",
            "other",
        ],
        1,
    );
    r.run(&["check", "--base", "HEAD~1", "--ignore", "charts/[v"], 2);
}

#[test]
fn nested_chart_does_not_fall_back_to_root() {
    let r = Repo::new();
    r.chart(".", "1.0.0");
    r.chart("templates/app", "1.0.0");
    r.commit();
    r.write("templates/app/values.yaml", "x: true");
    r.commit();
    r.run(
        &["check", "--base", "HEAD~1", "--ignore", "templates/**"],
        0,
    );
    r.run(&["check", "--base", "HEAD~1"], 1);
}

#[test]
fn infra_accepts_only_image_updater_versions() {
    const BOT: [&str; 2] = ["argocd-image-updater", "image-updater@m0sh1.cc"];
    const HUMAN: [&str; 2] = ["Test", "test@example.invalid"];
    let values = |tag: &str, replicas: u8| {
        format!("replicas: {replicas}\nimage:\n  repository: r/a\n  tag: \"{tag}\"\nlist:\n  - a\n")
    };
    // Each case is a series of commits after the base: author, file, content.
    let check = |commits: &[([&str; 2], &str, String)], expected: i32| {
        let r = Repo::new();
        r.git(&["remote", "add", "origin", "."]);
        r.chart("app", "0.1.0");
        r.write("app/values.yaml", &values("v1", 1));
        r.write("app/templates/a.yaml", "a: 1\n");
        r.commit();
        r.git(&["branch", "base"]);
        for (who, file, content) in commits {
            r.write(file, content);
            r.git(&["add", "-A"]);
            let (name, email) = (
                format!("user.name={}", who[0]),
                format!("user.email={}", who[1]),
            );
            r.git(&["-c", &name, "-c", &email, "commit", "-m", "update"]);
        }
        r.git(&["checkout", "-q", "-b", "work"]);
        r.git(&["branch", "-f", "main", "base"]);
        let out = Command::new(env!("CARGO_BIN_EXE_chart-version-guard"))
            .current_dir(r.path())
            .args(["check", "--ci", "infra", "--repo", "."])
            .env("CI_PIPELINE_EVENT", "pull_request")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(expected), "{commits:?} {out:?}");
        // The exception belongs to infra mode only.
        r.run(&["check", "--base", "base"], 1);
    };
    let file = "app/values.yaml";
    check(&[(BOT, file, values("v2", 1))], 0);
    check(
        &[
            (BOT, file, values("v2", 1)),
            (BOT, file, values("v3", 1).replace("  - a", "- a")),
        ],
        0,
    );
    check(&[(HUMAN, file, values("v2", 1))], 1);
    check(&[(BOT, file, values("v2", 2))], 1);
    check(&[(BOT, file, values("latest", 1))], 1);
    check(&[(BOT, "app/templates/a.yaml", "a: 2\n".into())], 1);
    check(&[(BOT, "app/values-new.yaml", values("v2", 1))], 1);
    for order in [[HUMAN, BOT], [BOT, HUMAN]] {
        check(
            &[
                (order[0], file, values("v2", 1)),
                (order[1], file, values("v3", 1)),
            ],
            1,
        );
    }
}
