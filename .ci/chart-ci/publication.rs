//! Release operations for the protected branch. Use stdin for credentials and
//! skip charts already present on Forgejo. Never fetch dependencies here.
use super::*;

const HOST: &str = "git.m0sh1.cc";
const NAMESPACE: &str = "isityael/charts";
const REFS: &str = ".ci/published-oci-refs.txt";

fn configured(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.into())
}
fn required(key: &str) -> Result<String> {
    env::var(key)
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{key} is required").into())
}
fn tool(name: &str) -> Command {
    let mut cmd = Command::new(name);
    for secret in [
        "FORGEJO_PACKAGE_TOKEN",
        "COSIGN_PRIVATE_KEY",
        "COSIGN_PASSWORD",
        "FORGEJO_TOKEN",
    ] {
        cmd.env_remove(secret);
    }
    cmd
}
fn login(cmd: &mut Command, host: &str) -> Result<()> {
    let user = required("FORGEJO_PACKAGE_USERNAME")?;
    let token = required("FORGEJO_PACKAGE_TOKEN")?;
    let mut child = cmd
        .args(["login", host, "--username", &user, "--password-stdin"])
        .stdin(Stdio::piped())
        .spawn()?;
    writeln!(child.stdin.take().ok_or("missing login pipe")?, "{token}")?;
    if !child.wait()?.success() {
        return Err("registry login failed".into());
    }
    Ok(())
}

pub fn metadata(dir: &str) -> Result<(String, String)> {
    let text = fs::read_to_string(format!("{dir}/Chart.yaml"))?;
    let field = |key: &str| -> Result<String> {
        let mut lines = text.lines().filter_map(|s| s.strip_prefix(key));
        let v = lines
            .next()
            .and_then(|s| s.split_whitespace().next())
            .ok_or("missing chart metadata")?
            .trim_matches(['\'', '"']);
        if lines.next().is_some()
            || !v.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !v
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
        {
            return Err(format!("invalid {key} value for {dir}").into());
        }
        Ok(v.into())
    };
    let name = field("name:")?;
    if dir != "." && dir != format!("charts/{name}") {
        return Err(format!("chart name mismatch for {dir}").into());
    }
    Ok((name, field("version:")?))
}

fn digest(log: &str) -> Result<&str> {
    let digest = log
        .lines()
        .find_map(|s| s.strip_prefix("Digest:"))
        .ok_or("missing push digest")?
        .trim();
    if !digest
        .strip_prefix("sha256:")
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return Err("invalid push digest".into());
    }
    Ok(digest)
}

pub fn publish() -> Result<()> {
    let work = helm::Work::new()?;
    let cmd = || {
        let mut cmd = tool("helm");
        cmd.env("HELM_REGISTRY_CONFIG", work.0.join("registry.json"));
        cmd
    };
    login(cmd().arg("registry"), HOST)?;
    let signing = !configured("COSIGN_PRIVATE_KEY", "").is_empty();
    if signing {
        required("COSIGN_PASSWORD")?;
        run(tool("cosign").arg("version"))?;
    }
    fs::create_dir_all(".ci")?;
    let mut refs = fs::File::create_new(REFS)?;
    let repo = format!("{HOST}/{NAMESPACE}");
    for dir in selection::all()? {
        let (name, version) = metadata(&dir)?;
        let show = cmd()
            .args([
                "show",
                "chart",
                &format!("oci://{repo}/{name}"),
                "--version",
                &version,
            ])
            .output()?;
        if show.status.success() {
            println!("SKIP {name}:{version} (already on {repo})");
            continue;
        }
        let error = String::from_utf8_lossy(&show.stderr);
        if ![
            "not found",
            "404 Not Found",
            "MANIFEST_UNKNOWN",
            "NAME_UNKNOWN",
        ]
        .iter()
        .any(|e| error.contains(e))
        {
            return Err(format!("Unable to verify {name}:{version} on Forgejo: {error}").into());
        }
        let report = output(cmd().args(["dependency", "list", &dir]))?;
        if !helm::valid_dependencies(&report) {
            return Err(report.into());
        }
        run(cmd().args(["lint", "--with-subcharts", &dir]))?;
        run(cmd().args(["package", &dir, "-d"]).arg(&work.0))?;
        let pushed = cmd()
            .arg("push")
            .arg(work.0.join(format!("{name}-{version}.tgz")))
            .arg(format!("oci://{repo}"))
            .output()?;
        let log = format!(
            "{}\n{}",
            String::from_utf8(pushed.stdout)?,
            String::from_utf8(pushed.stderr)?
        );
        if !pushed.status.success() {
            return Err(format!("Helm push failed: {log}").into());
        }
        let reference = format!("{repo}/{name}@{}", digest(&log)?);
        println!("Published {reference}");
        writeln!(refs, "{reference}")?;
        if signing {
            run(Command::new("cosign")
                .env_remove("FORGEJO_PACKAGE_TOKEN")
                .args([
                    "sign",
                    "--yes",
                    "--key",
                    "env://COSIGN_PRIVATE_KEY",
                    &reference,
                ]))?;
        }
    }
    Ok(())
}

fn owners(text: &str) -> Result<String> {
    let mut lines = text.lines().skip_while(|line| line.trim_end() != "owners:");
    lines.next().ok_or("metadata missing owners")?;
    let fields: Vec<_> = lines
        .take_while(|s| s.is_empty() || s.starts_with([' ', '\t', '#']))
        .collect();
    if !fields.iter().any(|s| {
        s.trim()
            .strip_prefix("- name:")
            .is_some_and(|n| !n.trim().is_empty())
    }) {
        return Err("metadata must contain at least one owner".into());
    }
    Ok(format!("owners:\n{}\n", fields.join("\n")))
}

pub fn artifacthub() -> Result<()> {
    let registry = configured("OCI_REGISTRY", HOST);
    let namespace = configured("OCI_NAMESPACE", NAMESPACE);
    let source = configured("ARTIFACTHUB_METADATA_FILE", "artifacthub-repo.yml");
    let refs = configured("ARTIFACTHUB_PUBLISHED_REFS_FILE", REFS);
    let oras = configured("ORAS_BIN", "oras");
    let text = fs::read_to_string(&source)
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or("metadata file is missing or empty")?;
    let payload = owners(&text)?;
    let published = match fs::read_to_string(refs) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let base = format!("{registry}/{namespace}/");
    let mut dirs = vec![];
    if published.is_empty() {
        dirs = selection::all()?
    } else {
        for r in published.lines().filter_map(|s| s.strip_prefix(&base)) {
            let (name, _) = r.split_once('@').ok_or("invalid published reference")?;
            if name == "kded-catalog" {
                continue;
            }
            let chart = format!("charts/{name}");
            if selection::explicit(std::slice::from_ref(&chart))?.is_empty() {
                return Err("published chart not found".into());
            }
            dirs.push(chart);
        }
    }
    let work = helm::Work::new()?;
    let cmd = || {
        let mut cmd = tool(&oras);
        cmd.env("DOCKER_CONFIG", &work.0);
        cmd
    };
    login(&mut cmd(), &registry)?;
    let path = "./.artifacthub-repo-oci.yaml";
    let mut file = fs::File::create_new(path)?;
    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file("./.artifacthub-repo-oci.yaml");
        }
    }
    let _cleanup = Cleanup;
    file.write_all(payload.as_bytes())?;
    for dir in dirs {
        if dir == "charts/kded-catalog" {
            continue;
        }
        let (name, _) = metadata(&dir)?;
        run(cmd().args([
            "push",
            &format!("{base}{name}:artifacthub.io"),
            "--config",
            "/dev/null:application/vnd.cncf.artifacthub.config.v1+yaml",
            &format!("{path}:application/vnd.cncf.artifacthub.repository-metadata.layer.v1.yaml"),
        ]))?;
    }
    Ok(())
}

#[test]
fn separates_repository_metadata() {
    let raw =
        "repositoryID: id\nowners:\n  - name: team\n    email: my@example.com\nother: extra\n";
    assert_eq!(
        owners(raw).unwrap(),
        "owners:\n  - name: team\n    email: my@example.com\n"
    );
    assert!(owners("owners:\n  - name: \n").is_err());
    assert!(digest("Digest: sha256:abc123").is_err());
}
