//! Release only the committed chart versions from their designated branches.
use super::*;
use std::time::Duration;

const API: &str = "https://git.m0sh1.cc/api/v1";
const HARBOR: &str = "isityael/harbor-helm";
const CHARTS: &str = "isityael/helm-charts";

fn clean(name: &str) -> Command {
    let mut cmd = Command::new(name);
    cmd.env_remove("FORGEJO_TOKEN");
    cmd
}

fn valid_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()) && s.bytes().any(|c| c != b'0')
}

fn previous() -> Option<String> {
    let s = env::var("BEFORE_SHA").ok()?;
    if valid_sha(&s)
        && clean("git")
            .args(["cat-file", "-e", &format!("{s}^{{commit}}")])
            .status()
            .ok()?
            .success()
    {
        Some(s)
    } else {
        None
    }
}

fn source_files(base: &str, paths: &[&str]) -> Result<String> {
    output(
        clean("git")
            .args([
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                base,
                "HEAD",
                "--",
            ])
            .args(paths),
    )
}

fn check_templates(dir: &Path) -> Result<()> {
    for entry in files(dir)? {
        let kind = entry.symlink_metadata()?.file_type();
        if kind.is_dir() {
            check_templates(&entry)?
        } else if !kind.is_file()
            || String::from_utf8_lossy(&fs::read(&entry)?).contains("image: {{ .Values")
        {
            return Err(format!("expected shared image helper in {}", entry.display()).into());
        }
    }
    Ok(())
}

fn verify_images(rendered: &str, digest: &str) -> Result<()> {
    let mut count = 0;
    for line in rendered.lines().filter(|s| s.contains("image: ")) {
        if line.matches("@sha256:").count() > 1 {
            return Err("image has multiple digests".into());
        }
        if line.ends_with(&format!("@{digest}")) {
            count += 1
        }
    }
    if count != 12 {
        return Err(format!("expected all 12 Harbor image digests, got {count}").into());
    }
    Ok(())
}

fn workflow(source: &str) -> Result<()> {
    let rows = source.lines().map(str::trim).collect::<Vec<_>>();
    for (line, count) in [
        ("branches: [isityael/main]", 2),
        ("EVENT_NAME: ${{ github.event_name }}", 2),
        ("BEFORE_SHA: ${{ github.event.before }}", 2),
        ("BASE_BRANCH: ${{ github.base_ref }}", 1),
        ("FORGEJO_API_URL: ${{ github.server_url }}/api/v1", 1),
        ("FORGEJO_REPOSITORY: ${{ github.repository }}", 1),
        ("FORGEJO_TOKEN: ${{ github.token }}", 1),
        ("run: chart-ci harbor-check", 1),
        ("run: chart-ci harbor-tag", 1),
        ("needs: validate", 1),
        ("fetch-depth: 0", 2),
        ("persist-credentials: false", 2),
    ] {
        if rows.iter().filter(|s| **s == line).count() != count {
            return Err(format!(
                "invalid Harbor release workflow, expected {count} lines matching {line}"
            )
            .into());
        }
    }
    let images = rows
        .iter()
        .filter_map(|s| s.strip_prefix("container: git.m0sh1.cc/isityael/chart-ci:v"))
        .collect::<Vec<_>>();
    if images.len() != 2
        || images[0] != images[1]
        || images[0].split('.').count() != 3
        || !images[0]
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
    {
        return Err(
            "Harbor validation and release must use matching versioned chart-ci images".into(),
        );
    }
    if !rows.iter().any(|s| {
        s.starts_with("if: ")
            && s.contains("github.event_name != 'pull_request'")
            && s.contains("github.ref == 'refs/heads/isityael/main'")
            && s.contains("github.repository == 'isityael/harbor-helm'")
    }) {
        return Err("missing Harbor release branch restriction".into());
    }
    Ok(())
}

pub fn harbor_check() -> Result<()> {
    workflow(&fs::read_to_string(".forgejo/workflows/release-tag.yaml")?)?;
    let base = if env::var("EVENT_NAME")? == "pull_request" {
        let branch = env::var("BASE_BRANCH")?;
        if branch != "isityael/main" {
            return Err("unexpected Harbor base branch".into());
        }
        run(clean("git").args(["fetch", "origin", &branch]))?;
        format!("origin/{branch}")
    } else {
        previous().unwrap_or_else(|| "HEAD^".into())
    };
    run(clean("chart-version-guard")
        .args(["check", "--base", &base, "--head", "HEAD", "--repo", "."]))?;
    run(clean("helm").args(["lint", "."]))?;
    let node = "expose.type=nodePort,expose.tls.auto.commonName=127.0.0.1";
    let digest = format!("sha256:{}", "1".repeat(64));
    let mut cmd = clean("helm");
    cmd.args([
        "template",
        "harbor",
        ".",
        "--set",
        node,
        "--set",
        "metrics.enabled=true",
        "--set",
        "enableMigrateHelmHook=true",
    ]);
    for key in [
        "nginx",
        "portal",
        "core",
        "jobservice",
        "registry.registry",
        "registry.controller",
        "trivy",
        "database.internal",
        "redis.internal",
        "exporter",
    ] {
        cmd.args(["--set-string", &format!("{key}.image.digest={digest}")]);
    }
    verify_images(&output(&mut cmd)?, &digest)?;
    check_templates(Path::new("templates"))?;
    for mode in ["expose.type=ingress", node] {
        run(clean("helm")
            .args(["template", "harbor", ".", "--set", mode])
            .stdout(Stdio::null()))?;
    }
    println!("Harbor digest references and both exposure modes verified.");
    Ok(())
}

fn piped(cmd: &mut Command, input: &[u8]) -> Result<String> {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    child
        .stdin
        .take()
        .ok_or("missing input pipe")?
        .write_all(input)?;
    let result = child.wait_with_output()?;
    if !result.status.success() {
        return Err("Forgejo release command failed".into());
    }
    Ok(String::from_utf8(result.stdout)?)
}

fn request(repo: &str, path: &str, payload: Option<&str>) -> Result<String> {
    let mut cmd = clean("curl");
    cmd.args([
        "--disable",
        "--fail",
        "--silent",
        "--show-error",
        "--max-time",
        "30",
        "--header",
        "@-",
        "--url",
        &format!("{API}/repos/{repo}/{path}"),
    ]);
    if let Some(data) = payload {
        cmd.args(["--header", "Content-Type: application/json", "--data", data]);
    }
    let token = env::var("FORGEJO_TOKEN")?;
    if token.is_empty() || token.chars().any(char::is_control) {
        return Err("invalid Forgejo token".into());
    }
    piped(
        &mut cmd,
        format!("Authorization: token {token}\n").as_bytes(),
    )
}

fn ready(rows: &str) -> Result<bool> {
    let mut run = None;
    let mut missing = false;
    for workflow in ["build", "release-all"] {
        let context = format!("ci/woodpecker/push/{workflow}");
        let mut latest = None;
        for row in rows.lines() {
            let cols: Vec<_> = row.split('\t').collect();
            let [id, key, status, url, actor] = cols.as_slice() else {
                return Err("malformed status".into());
            };
            if *key != context {
                continue;
            }
            let id = id.parse::<u64>()?;
            if latest.is_none_or(|(last, _, _, _)| id > last) {
                latest = Some((id, *status, *url, *actor));
            }
        }
        let Some((_, status, url, actor)) = latest else {
            missing = true;
            continue;
        };
        let (pipeline, step) = url
            .strip_prefix("https://ci.m0sh1.cc/repos/150/pipeline/")
            .and_then(|suffix| suffix.split_once('/'))
            .ok_or("invalid pipeline origin")?;
        if actor != "isityael" || pipeline.parse::<u64>()? == 0 || step.parse::<u64>()? == 0 {
            return Err("invalid pipeline identity".into());
        }
        match status {
            "success" => {}
            "pending" | "running" => missing = true,
            _ => return Err(format!("Woodpecker {workflow} did not succeed").into()),
        }
        if run.replace(pipeline).is_some_and(|first| first != pipeline) {
            missing = true
        }
    }
    Ok(!missing)
}

fn wait(sha: &str) -> Result<()> {
    for i in 0..240 {
        if i > 0 {
            std::thread::sleep(Duration::from_secs(15));
        }
        let statuses = request(CHARTS, &format!("statuses/{sha}?limit=100"), None)?;
        let rows = piped(
            clean("jq").args([
                "-r",
                ".[] | [.id,.context,.status,.target_url,.creator.login] | @tsv",
            ]),
            statuses.as_bytes(),
        )?;
        if ready(&rows)? {
            return Ok(());
        }
    }
    Err("timed out waiting for build and release-all".into())
}

fn create(repo: &str, tag: &str, sha: &str) -> Result<()> {
    let reference = format!("refs/tags/{tag}");
    if clean("git")
        .args(["show-ref", "--verify", "--quiet", &reference])
        .status()?
        .success()
    {
        let existing = output(clean("git").args(["rev-list", "-n1", &reference]))?;
        if existing.trim() != sha {
            return Err(format!("refusing to move {tag}").into());
        }
        println!("{tag} already releases {sha}");
        return Ok(());
    }
    let payload = format!(r#"{{"tag_name":"{tag}","target":"{sha}"}}"#);
    request(repo, "tags", Some(&payload))?;
    println!("Tagged {tag} at {sha}");
    Ok(())
}

pub fn release(harbor: bool) -> Result<()> {
    let sha = env::var("GITHUB_SHA")?;
    let (repo, branch) = if harbor {
        (HARBOR, "refs/heads/isityael/main")
    } else {
        (CHARTS, "refs/heads/main")
    };
    let event = env::var("EVENT_NAME")?;
    if env::var("FORGEJO_API_URL")? != API
        || env::var("FORGEJO_REPOSITORY")? != repo
        || !matches!(event.as_str(), "push" | "workflow_dispatch")
        || env::var("GITHUB_REF")? != branch
        || !valid_sha(&sha)
        || output(clean("git").args(["rev-parse", "HEAD"]))?.trim() != sha
    {
        return Err("expected protected release checkout".into());
    }
    let before = previous();
    if harbor {
        if event == "push"
            && let Some(base) = before
            && source_files(
                &base,
                &[
                    "Chart.yaml",
                    "values.yaml",
                    "values.schema.json",
                    "templates/",
                ],
            )?
            .is_empty()
        {
            println!("No chart source changed.");
            return Ok(());
        }
        let (name, version) = publication::metadata(".")?;
        if name != "harbor"
            || version.split('.').count() != 3
            || !version
                .split('.')
                .all(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
        {
            return Err("invalid Harbor version".into());
        }
        return create(repo, &format!("v{version}"), &sha);
    }
    let dirs = selection::select(
        &source_files(before.as_deref().unwrap_or("HEAD^"), &["charts/"])?,
        false,
    )?;
    if dirs.is_empty() {
        return Ok(());
    }
    wait(&sha)?;
    for dir in dirs {
        let (name, version) = publication::metadata(&dir)?;
        create(repo, &format!("{name}-v{version}"), &sha)?;
    }
    Ok(())
}

#[test]
fn same_successful_woodpecker_run_required() {
    let build = "1\tci/woodpecker/push/build\tsuccess\thttps://ci.m0sh1.cc/repos/150/pipeline/51/1\tisityael";
    let release = build.replace("push/build", "push/release-all");
    assert!(!ready(build).unwrap());
    assert!(ready(&format!("{build}\n{release}")).unwrap());
    assert!(!ready(&format!("{build}\n{}", release.replace("/51/", "/52/"))).unwrap());
    assert!(ready(&build.replace("success", "failure")).is_err());
    assert!(ready(&build.replace("150", "151")).is_err());
    assert!(
        ready(&format!(
            "{build}\n{release}\n{}",
            build.replace("1\tci", "2\tci").replace("success", "error")
        ))
        .is_err()
    );
}

#[test]
fn harbor_images() {
    let line = "image: registry/harbor@sha256:123\n";
    assert!(verify_images(&line.repeat(12), "sha256:123").is_ok());
    assert!(verify_images(&line.repeat(11), "sha256:123").is_err());
    assert!(verify_images(&line.replace("@", "@sha256:abc@").repeat(12), "sha256:123").is_err());
}
