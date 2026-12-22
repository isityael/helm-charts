//! Accept unversioned chart changes made only by Argo CD Image Updater. It
//! writes image versions to values files and cannot raise a chart version.
//! The commit identity is not proof, so the content rule is the real limit.
use crate::guard::{Failure, Result, git};
use serde_json::Value;
use std::path::Path;

const IDENTITY: &str = "argocd-image-updater\0image-updater@m0sh1.cc";

fn tag(value: &str) -> bool {
    value != "latest"
        && value.len() <= 128
        && value
            .bytes()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

fn same_image(before: &str, after: &str) -> bool {
    match (before.rsplit_once(':'), after.rsplit_once(':')) {
        (Some((old, a)), Some((new, b))) => {
            old == new && old.contains('/') && !old.contains('@') && tag(a) && tag(b)
        }
        _ => false,
    }
}

/// Equal documents, apart from the tags of images that both sides name.
fn only_tags(key: &str, before: &Value, after: &Value) -> bool {
    match (before, after) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, old)| b.get(k).is_some_and(|new| only_tags(k, old, new)))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(old, new)| only_tags("", old, new))
        }
        (a, b) if a == b => true,
        (Value::String(a), Value::String(b)) => match key {
            "tag" => tag(a) && tag(b),
            "image" | "imageName" | "spec" => same_image(a, b),
            _ => false,
        },
        _ => false,
    }
}

fn values_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    !path.split('/').any(|part| part == "templates")
        && (name == "values.yaml" || (name.starts_with("values-") && name.ends_with(".yaml")))
}

fn image_update(repo: &Path, commit: &str) -> Result<bool> {
    let info = git(
        repo,
        &["show", "-s", "--format=%an%x00%ae%n%cn%x00%ce%n%P", commit],
    )?;
    let lines = info.lines().collect::<Vec<_>>();
    // Exactly one parent: a merge can carry changes of its own.
    let [IDENTITY, IDENTITY, parent] = lines[..] else {
        return Ok(false);
    };
    if parent.is_empty() || parent.contains(' ') {
        return Ok(false);
    }
    let changes = git(
        repo,
        &[
            "diff",
            "--raw",
            "--no-renames",
            "--no-abbrev",
            "-z",
            parent,
            commit,
            "--",
        ],
    )?;
    let mut fields = changes.split_terminator('\0');
    let mut changed = false;
    while let Some(status) = fields.next() {
        let path = fields.next().ok_or("invalid git diff output")?;
        let status = status.split(' ').collect::<Vec<_>>();
        let [":100644", "100644", _, _, "M"] = status[..] else {
            return Ok(false);
        };
        if !values_file(path) {
            return Ok(false);
        }
        let read = |reference: &str| -> Result<Value> {
            let text = git(repo, &["show", &format!("{reference}:{path}")])?;
            Ok(serde_saphyr::from_str(&text)?)
        };
        let (Ok(before), Ok(after)) = (read(parent), read(commit)) else {
            return Ok(false);
        };
        if !only_tags("", &before, &after) {
            return Ok(false);
        }
        changed = true;
    }
    Ok(changed)
}

/// Keep every failure, unless each commit behind it is such an image update.
pub fn unexplained(
    repo: &Path,
    base: &str,
    head: &str,
    failures: Vec<Failure>,
) -> Result<Vec<Failure>> {
    let range = format!("{base}..{head}");
    let mut kept = Vec::new();
    for failure in failures {
        let mut args = vec!["--literal-pathspecs", "rev-list", "--full-history"];
        args.extend([range.as_str(), "--"]);
        args.extend(failure.files.iter().map(String::as_str));
        let commits = git(repo, &args)?;
        let mut accepted = !commits.trim().is_empty();
        for commit in commits.lines() {
            accepted = accepted && image_update(repo, commit)?;
        }
        if accepted {
            println!(
                "{}: only Argo CD Image Updater changed image versions, no chart version needed",
                failure.chart
            );
        } else {
            kept.push(failure);
        }
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_image_versions_may_differ() {
        let base = json!({"image": {"repository": "r/a", "tag": "v1"}, "n": 1, "l": [{"tag": "1.0"}],
            "cluster": {"imageName": "g/a/pg:18-1"}, "pool": {"image": "g:5000/a/b:1"}});
        let with = |pointer: &str, value: Value| {
            let mut copy = base.clone();
            *copy.pointer_mut(pointer).unwrap() = value;
            only_tags("", &base, &copy)
        };
        assert!(only_tags("", &base, &base));
        for (pointer, value) in [
            ("/image/tag", "v2"),
            ("/l/0/tag", "1.1"),
            ("/cluster/imageName", "g/a/pg:18-2"),
            ("/pool/image", "g:5000/a/b:2"),
        ] {
            assert!(with(pointer, json!(value)), "{pointer}");
        }
        for (pointer, value) in [
            ("/image/repository", json!("r/b")),
            ("/image/tag", json!("latest")),
            ("/image/tag", json!("")),
            ("/image/tag", json!("v2\nx")),
            ("/image/tag", json!(2)),
            ("/image", json!({"tag": "v2"})),
            ("/n", json!(2)),
            ("/l", json!([])),
            ("/cluster/imageName", json!("g/b/pg:18-2")),
            ("/cluster/imageName", json!("g/a/pg")),
            ("/pool/image", json!("g:5000/a/b:1@sha256:00")),
            ("/pool/image", json!("g:5000/a/b:latest")),
        ] {
            assert!(!with(pointer, value.clone()), "{pointer} {value}");
        }
    }
}
