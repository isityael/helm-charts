//! Build a deterministic layer without credentials. Only the two registry
//! actions run with credentials, in separate protected workflows.
use std::{
    env, fs,
    io::Write,
    process::{Command, Stdio},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const REPO: &str = "git.m0sh1.cc/isityael/chart-version-guard";
const BASE: &str = "dhi.io/git:2.47.3-debian13-dev";

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|c| c.is_ascii_digit())
}
fn hex(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
fn valid_candidate(name: &str) -> bool {
    name.strip_prefix("candidate-")
        .and_then(|v| v.split_once('-'))
        .is_some_and(|(sha, n)| hex(sha, 8) && digits(n))
}

fn version(raw: &str, counter: &str) -> Result<String> {
    let raw = raw.trim();
    let n = counter.trim();
    if raw.split('.').count() != 3
        || !raw.split('.').all(digits)
        || !digits(n)
        || n.starts_with('0')
    {
        return Err("invalid version or candidate counter".into());
    }
    Ok(format!("v{raw}-ym.{n}"))
}

fn record<'a>(input: &'a str, expected: &str) -> Result<(&'a str, &'a str)> {
    let fields = input.split_whitespace().collect::<Vec<_>>();
    let [tag, candidate, digest] = fields.as_slice() else {
        return Err("expected version, candidate, digest".into());
    };
    if *tag != expected
        || !valid_candidate(candidate)
        || !digest.strip_prefix("sha256:").is_some_and(|s| hex(s, 64))
    {
        return Err("invalid release record".into());
    }
    Ok((candidate, digest))
}

fn clean(name: &str) -> Command {
    let mut command = Command::new(name);
    for key in [
        "DHI_USERNAME",
        "DHI_PASSWORD",
        "REGISTRY_USERNAME",
        "REGISTRY_PASSWORD",
    ] {
        command.env_remove(key);
    }
    command
}

fn output(command: &mut Command, args: &[&str]) -> Result<String> {
    let result = command.args(args).stderr(Stdio::inherit()).output()?;
    if !result.status.success() {
        return Err(format!(
            "{} failed: {}",
            command.get_program().to_string_lossy(),
            result.status
        )
        .into());
    }
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

fn layer() -> Result<()> {
    let run = |name: &str, args: &[&str]| output(&mut clean(name), args);
    let binary = "target/release/chart-version-guard";
    println!(
        "{}",
        output(
            clean(binary)
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", "safe.directory")
                .env("GIT_CONFIG_VALUE_0", fs::canonicalize("../..")?),
            &["check", "--staged", "--repo", "../.."]
        )?
    );
    let output = "target/layer/usr/local/bin/chart-version-guard";
    fs::create_dir("target/layer")?;
    fs::create_dir_all("target/layer/usr/local/bin")?;
    fs::copy(binary, output)?;
    run(
        "tar",
        &[
            "--owner=0",
            "--group=0",
            "--mtime=@0",
            "-cf",
            "target/guard.tar",
            "-C",
            "target/layer",
            "usr/local/bin/chart-version-guard",
        ],
    )?;
    println!("{}", run("sha256sum", &[output])?);
    Ok(())
}

fn login(config: &std::path::Path, host: &str, prefix: &str) -> Result<()> {
    let user = env::var(format!("{prefix}_USERNAME"))?;
    let password = env::var(format!("{prefix}_PASSWORD"))?;
    if user.is_empty() || password.is_empty() {
        return Err("missing registry credentials".into());
    }
    let mut child = clean("crane")
        .env("DOCKER_CONFIG", config)
        .args(["auth", "login", host, "-u", &user, "--password-stdin"])
        .stdin(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("missing login pipe")?
        .write_all(password.as_bytes())?;
    if !child.wait()?.success() {
        return Err("registry login failed".into());
    }
    Ok(())
}

fn registry(action: &str, tag: &str) -> Result<()> {
    let config = tempfile::tempdir()?;
    login(config.path(), "git.m0sh1.cc", "REGISTRY")?;
    let crane = |args: &[&str]| output(clean("crane").env("DOCKER_CONFIG", config.path()), args);
    let tags = crane(&["ls", REPO])?;
    if action == "publish" {
        login(config.path(), "dhi.io", "DHI")?;
        let sha = env::var("CI_COMMIT_SHA")?;
        let number = env::var("CI_PIPELINE_NUMBER")?;
        let candidate = format!(
            "candidate-{}-{number}",
            sha.get(..8).ok_or("invalid commit")?
        );
        if !valid_candidate(&candidate) || tags.lines().any(|t| t == tag || t == candidate) {
            return Err("invalid candidate or existing registry tag".into());
        }
        let target = format!("{REPO}:{candidate}");
        crane(&[
            "append",
            "--platform",
            "linux/amd64",
            "--base",
            BASE,
            "--new_layer",
            "target/guard.tar",
            "--new_tag",
            &target,
        ])?;
        println!("{tag} {candidate} {}", crane(&["digest", &target])?);
    } else {
        let text = fs::read_to_string("RELEASE")?;
        let (candidate, digest) = record(&text, tag)?;
        if crane(&["digest", &format!("{REPO}:{candidate}")])? != digest {
            return Err("candidate digest changed".into());
        }
        if !tags.lines().any(|t| t == tag) {
            crane(&["tag", &format!("{REPO}@{digest}"), tag])?;
        }
        if crane(&["digest", &format!("{REPO}:{tag}")])? != digest {
            return Err("release digest mismatch".into());
        }
        println!("verified {tag} {digest}");
    }
    Ok(())
}

fn main() -> Result<()> {
    if env::var("CI_REPO")? != "isityael/helm-charts"
        || env::var("CI_PIPELINE_EVENT")? != "push"
        || env::var("CI_COMMIT_BRANCH")? != "main"
    {
        return Err("requires protected helm-charts main push".into());
    }
    env::set_current_dir(".ci/chart-version-guard")?;
    let tag = version(
        &fs::read_to_string("VERSION")?,
        &fs::read_to_string("CANDIDATE")?,
    )?;
    match env::args().nth(1).as_deref() {
        Some("layer") => layer(),
        Some(action @ ("publish" | "promote")) => registry(action, &tag),
        _ => Err("expected layer, publish or promote".into()),
    }
}

#[test]
fn validate_record() {
    let tag = version("0.1.0\n", "30\n").unwrap();
    assert_eq!(tag, "v0.1.0-ym.30");
    let row = format!("{tag} candidate-3dabb52a-2555 sha256:{}", "e".repeat(64));
    assert!(record(&row, &tag).is_ok());
    assert!(record(&row, "v0.1.0-ym.29").is_err());
    assert!(record(&row.replace("candidate-", "release-"), &tag).is_err());
    assert!(record(&row.replace("sha256:", "sha256:0"), &tag).is_err());
    assert!(version("0.1.0", "001").is_err());
}
