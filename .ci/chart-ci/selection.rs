use super::*;
use std::collections::BTreeSet;

pub fn explicit(charts: &[String]) -> Result<Vec<String>> {
    if charts.is_empty() {
        return all();
    }
    let mut out = vec![];
    for arg in charts {
        let path = arg.trim_end_matches('/').trim_start_matches("./");
        let name = path
            .strip_prefix("charts/")
            .ok_or("expected charts/<name>")?;
        if name.is_empty()
            || name.contains('/')
            || name.starts_with('.')
            || name.chars().any(char::is_control)
        {
            return Err("invalid chart path".into());
        }
        let dir = Path::new(path);
        if dir.is_symlink() {
            return Err("linked chart directory".into());
        }
        if dir.join("Chart.yaml").is_file() {
            out.push(path.to_owned())
        }
    }
    Ok(out)
}

pub fn all() -> Result<Vec<String>> {
    let mut charts = vec![];
    for chart in files(Path::new("charts"))? {
        if chart.join("Chart.yaml").is_file() {
            if chart.is_symlink() {
                return Err("linked chart directory".into());
            }
            charts.push(
                chart
                    .into_os_string()
                    .into_string()
                    .map_err(|_| "invalid chart directory")?,
            );
        }
    }
    Ok(charts)
}

fn git(args: &[&str]) -> Result<String> {
    output(Command::new("git").args(args))
}

fn range() -> Option<String> {
    match env::var("CI_PIPELINE_EVENT").ok()?.as_str() {
        "push" => {
            let previous = env::var("CI_PREV_COMMIT_SHA").ok()?;
            if !matches!(previous.len(), 40 | 64)
                || !previous.bytes().all(|c| c.is_ascii_hexdigit())
            {
                return None;
            }
            git(&["merge-base", "--is-ancestor", &previous, "HEAD"]).ok()?;
            Some(previous)
        }
        "pull_request" => {
            let target = env::var("CI_COMMIT_TARGET_BRANCH")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or("main".into());
            git(&["check-ref-format", "--branch", &target]).ok()?;
            if target.starts_with('-') || target.contains("@{") {
                return None;
            }
            git(&[
                "fetch",
                "--quiet",
                "--no-tags",
                "--",
                "origin",
                &format!("{target}:refs/remotes/origin/{target}"),
            ])
            .ok()?;
            Some(
                git(&["merge-base", "HEAD", &format!("origin/{target}")])
                    .ok()?
                    .trim()
                    .into(),
            )
        }
        _ => None,
    }
}

fn paths(changes: &str, shared: bool) -> Option<BTreeSet<String>> {
    let mut selected = BTreeSet::new();
    for file in changes.split_terminator('\0') {
        if file.starts_with(".ci/chart-version-guard/")
            || (file.starts_with(".woodpecker/chart-version-guard") && file.ends_with(".yaml"))
        {
            continue;
        }
        if shared
            && (file.starts_with(".ci/")
                || file.starts_with(".woodpecker/")
                || matches!(file, "mise.toml" | ".kube-linter.yaml"))
        {
            return None;
        }
        if let Some((name, _)) = file.strip_prefix("charts/").and_then(|f| f.split_once('/')) {
            selected.insert(format!("charts/{name}"));
        }
    }
    Some(selected)
}
pub fn select(changes: &str, shared: bool) -> Result<Vec<String>> {
    match paths(changes, shared) {
        None => all(),
        Some(s) if s.is_empty() => Ok(vec![]),
        Some(s) => explicit(&s.into_iter().collect::<Vec<_>>()),
    }
}
pub fn changed() -> Result<Vec<String>> {
    let Some(base) = range() else { return all() };
    select(
        &git(&[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            &base,
            "HEAD",
            "--",
        ])?,
        true,
    )
}
pub fn staged() -> Result<Vec<String>> {
    select(
        &git(&[
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--diff-filter=ACM",
            "--",
        ])?,
        false,
    )
}

#[test]
fn shared_and_moved_files() {
    assert!(paths(".ci/new.rs\0", true).is_none());
    assert!(paths("mise.toml\0", true).is_none());
    assert!(paths(".ci/new.rs\0", false).unwrap().is_empty());
    assert_eq!(
        paths(
            ".ci/chart-version-guard/src/main.rs\0charts/demo/values.yaml\0.woodpecker/chart-version-guard.yaml\0charts/demo/Chart.yaml\0",
            true
        ),
        Some(BTreeSet::from(["charts/demo".into()]))
    );
}

fn next_version(text: &str) -> Result<String> {
    let mut fields = text
        .lines()
        .filter_map(|line| line.strip_prefix("version:"));
    let value = fields
        .next()
        .and_then(|line| line.split_whitespace().next())
        .ok_or("missing chart version")?;
    if fields.next().is_some() {
        return Err("duplicate chart version".into());
    }
    let old = value.trim_matches(['\'', '"']);
    let numeric = old.strip_prefix('v').unwrap_or(old);
    let parts: Vec<_> = numeric.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()))
    {
        return Err(format!("unsupported chart version {old}").into());
    }
    let patch = parts[2]
        .parse::<u64>()?
        .checked_add(1)
        .ok_or("chart version overflow")?;
    let new = format!("{}.{patch}", old.rsplit_once('.').unwrap().0);
    Ok(text
        .split_inclusive('\n')
        .map(|line| {
            if line.starts_with("version:") {
                line.replacen(old, &new, 1)
            } else {
                line.to_owned()
            }
        })
        .collect())
}

fn root_source(path: &str) -> bool {
    path.strip_prefix("templates/")
        .is_some_and(|s| !s.is_empty())
        || (!path.contains('/')
            && path.starts_with("values")
            && (path.ends_with(".yaml") || path.ends_with(".yml")))
}

pub fn bump(root: bool) -> Result<()> {
    let paths = if root {
        let changes = git(&[
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--diff-filter=ACMRT",
            "--",
        ])?;
        if !Path::new("Chart.yaml").is_file() || !changes.split_terminator('\0').any(root_source) {
            return Ok(());
        }
        vec!["Chart.yaml".to_owned()]
    } else {
        let changes = git(&[
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "-z",
            "--diff-filter=ACDMRT",
            "--",
        ])?;
        select(&changes, false)?
            .into_iter()
            .map(|chart| format!("{chart}/Chart.yaml"))
            .collect()
    };
    let mut changeset = vec![];
    for path in paths {
        let delta = git(&["diff", "--cached", "--unified=0", "--", &path])?;
        if delta.lines().any(|line| {
            line.strip_prefix(['+', '-'])
                .is_some_and(|s| s.starts_with("version:"))
        }) {
            continue;
        }
        if Path::new(&path).is_symlink() {
            return Err(format!("linked chart metadata: {path}").into());
        }
        let before = fs::read_to_string(&path)?;
        if git(&["show", &format!(":{path}")])? != before {
            return Err(format!("unstaged chart metadata: {path}").into());
        }
        changeset.push((path, next_version(&before)?));
    }
    for (path, text) in changeset {
        fs::write(&path, text)?;
        git(&["add", "--", &path])?;
        println!("patch-bumped {path}");
    }
    Ok(())
}

#[test]
fn root_patterns() {
    for path in [
        "values.yaml",
        "values.yml",
        "values-qa.yaml",
        "valuesProd.yml",
        "templates/sub/one.yaml",
    ] {
        assert!(root_source(path));
    }
    for path in [
        "values.schema.json",
        "values/one.yaml",
        "charts/child/values.yaml",
        "Chart.yaml",
        "docs/values.yaml",
    ] {
        assert!(!root_source(path));
    }
}

#[test]
fn patch_only_top_level_version() {
    assert_eq!(
        next_version("dependencies:\n  - version: 1.0.0\nversion: \"v2.5.9\" # stable\n").unwrap(),
        "dependencies:\n  - version: 1.0.0\nversion: \"v2.5.10\" # stable\n"
    );
    for invalid in [
        "version: 1.0.0-rc",
        "version: 1.0",
        "version: 1.0.0\nversion: 2.0.0",
        "  version: 1.2.3",
    ] {
        assert!(next_version(invalid).is_err());
    }
}
