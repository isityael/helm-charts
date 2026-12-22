//! Registry credentials exist only in the protected Crane step.
//! A separate reviewed digest record authorizes immutable release tags.
use super::*;

const IMAGE: &str = "git.m0sh1.cc/isityael/chart-ci";
const BASE: &str = "git.m0sh1.cc/isityael/forgejo-job-alpine:v1.0.2055";

fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
fn number(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('0') && s.bytes().all(|c| c.is_ascii_digit())
}

fn release(text: &str) -> Result<(&str, &str, String)> {
    let fields: Vec<_> = text.split_whitespace().collect();
    let [candidate, digest] = fields.as_slice() else {
        return Err("expected candidate and digest".into());
    };
    let (sha, run) = candidate
        .strip_prefix("candidate-")
        .and_then(|s| s.split_once('-'))
        .ok_or("invalid candidate")?;
    if !hex(sha, 8) || !number(run) || !digest.strip_prefix("sha256:").is_some_and(|s| hex(s, 64)) {
        return Err("invalid release pin".into());
    }
    Ok((candidate, digest, format!("v1.0.{run}")))
}

pub fn publish(action: &str) -> Result<()> {
    if env::var("CI_REPO")? != "isityael/helm-charts"
        || env::var("CI_PIPELINE_EVENT")? != "push"
        || env::var("CI_COMMIT_BRANCH")? != "main"
    {
        return Err("requires protected helm-charts push".into());
    }
    let dir = helm::Work::new()?;
    let crane = || {
        let mut cmd = Command::new("crane");
        cmd.env_remove("REGISTRY_PASSWORD")
            .env_remove("REGISTRY_USERNAME")
            .env("DOCKER_CONFIG", &dir.0);
        cmd
    };
    let mut child = crane()
        .args([
            "auth",
            "login",
            "git.m0sh1.cc",
            "-u",
            &env::var("REGISTRY_USERNAME")?,
            "--password-stdin",
        ])
        .stdin(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("missing input pipe")?
        .write_all(env::var("REGISTRY_PASSWORD")?.as_bytes())?;
    if !child.wait()?.success() {
        return Err("cannot authenticate Crane".into());
    }
    let list = crane().args(["ls", IMAGE]).output()?;
    if !(list.status.success()
        || action == "candidate" && String::from_utf8_lossy(&list.stderr).contains("NAME_UNKNOWN"))
    {
        return Err("registry tag listing failed".into());
    }
    let tags = String::from_utf8(list.stdout)?;
    let digest = |tag: &str| -> Result<String> {
        Ok(output(crane().args(["digest", &format!("{IMAGE}:{tag}")]))?
            .trim()
            .to_owned())
    };
    match action {
        "candidate" => {
            let run = env::var("CI_PIPELINE_NUMBER")?;
            let sha = env::var("CI_COMMIT_SHA")?;
            if !hex(&sha, 40) || !number(&run) {
                return Err("invalid build ID".into());
            }
            let tag = format!("candidate-{}-{run}", &sha[..8]);
            if tags.lines().any(|t| t == tag || t == format!("v1.0.{run}")) {
                return Err("candidate already exists".into());
            }
            super::run(crane().args([
                "append",
                "--platform",
                "linux/amd64",
                "--base",
                BASE,
                "--new_layer",
                ".ci/bin/layer.tar",
                "--new_tag",
                &format!("{IMAGE}:{tag}"),
            ]))?;
            println!("{tag} {}", digest(&tag)?);
        }
        "promote" => {
            let text = fs::read_to_string(".ci/chart-ci/RELEASE")?;
            let (candidate, expected, tag) = release(&text)?;
            if digest(candidate)? != expected {
                return Err("candidate digest changed".into());
            }
            if !tags.lines().any(|t| t == tag) {
                run(crane().args(["tag", &format!("{IMAGE}@{expected}"), &tag]))?;
            }
            if digest(&tag)? != expected {
                return Err("release digest mismatch".into());
            }
            println!("Verified {IMAGE}:{tag} {expected}");
        }
        _ => return Err("unknown image action".into()),
    }
    Ok(())
}

#[test]
fn promotion_rejects_mutable_refs() {
    let pin = format!("candidate-deadbeef-321 sha256:{}", "e".repeat(64));
    assert_eq!(release(&pin).unwrap().2, "v1.0.321");
    assert!(release(&pin.replace("321", "latest")).is_err());
    assert!(release(&pin.replace("deadbeef", "..")).is_err());
    assert!(release(&pin.replace("sha256:", "")).is_err());
}
