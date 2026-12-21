use glob::{MatchOptions, Pattern};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    process::Command,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    pub chart: String,
    pub base_version: String,
    pub head_version: String,
    pub files: BTreeSet<String>,
}

pub fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").current_dir(repo).args(args).output()?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(out.stdout)?)
}

pub fn display(root: &str) -> &str {
    if root.is_empty() { "." } else { root }
}

fn relative<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    if root.is_empty() {
        Some(path)
    } else {
        path.strip_prefix(root)?.strip_prefix('/')
    }
}

fn watched(path: &str) -> bool {
    path.starts_with("templates/")
        || (!path.contains('/')
            && (matches!(path, "values.yaml" | "values.yml")
                || (path.starts_with("values-")
                    && (path.ends_with(".yaml") || path.ends_with(".yml")))))
}

struct Ignore {
    pattern: Pattern,
    subtree: bool,
}
impl Ignore {
    fn parse(value: &str) -> Result<Self> {
        let prefix = value.strip_suffix("/**");
        Ok(Self {
            pattern: Pattern::new(prefix.unwrap_or(value))?,
            subtree: prefix.is_some(),
        })
    }
    fn matches(&self, root: &str) -> bool {
        let options = MatchOptions {
            require_literal_separator: true,
            ..MatchOptions::new()
        };
        if !self.subtree {
            return self.pattern.matches_with(root, options);
        }
        Path::new(root)
            .ancestors()
            .filter_map(Path::to_str)
            .any(|p| !p.is_empty() && self.pattern.matches_with(p, options))
    }
}

fn chart_file(root: &str) -> String {
    if root.is_empty() {
        "Chart.yaml".to_owned()
    } else {
        format!("{root}/Chart.yaml")
    }
}

fn roots(repo: &Path, reference: &str) -> Result<BTreeSet<String>> {
    let output = if reference == ":index" {
        git(repo, &["ls-files", "-z"])?
    } else {
        git(repo, &["ls-tree", "-rz", "--name-only", reference, "--"])?
    };
    Ok(output
        .split_terminator('\0')
        .filter_map(|path| {
            if path
                .split('/')
                .any(|s| matches!(s, "node_modules" | "vendor" | ".git"))
                || path.contains("/.ci/rendered/")
                || path.starts_with(".ci/rendered/")
            {
                return None;
            }
            if path == "Chart.yaml" {
                Some(String::new())
            } else {
                path.strip_suffix("/Chart.yaml").map(str::to_owned)
            }
        })
        .collect())
}

fn version(content: &str) -> Result<String> {
    let yaml: serde_json::Value = serde_saphyr::from_str(content)?;
    Ok(match &yaml["version"] {
        serde_json::Value::String(value) => value.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => String::new(),
    })
}

fn at(repo: &Path, reference: &str, root: &str) -> Result<String> {
    let prefix = if reference == ":index" { "" } else { reference };
    let spec = format!("{prefix}:{}", chart_file(root));
    version(&git(repo, &["show", &spec])?).map_err(|e| format!("{spec}: {e}").into())
}

pub fn check(repo: &Path, base: &str, head: &str, ignore: &[String]) -> Result<Vec<Failure>> {
    for reference in [base, head] {
        if reference.is_empty() || reference.starts_with('-') {
            return Err("invalid git ref".into());
        }
    }
    let patterns = ignore
        .iter()
        .map(|p| Ignore::parse(p))
        .collect::<Result<Vec<_>>>()?;
    let before = roots(repo, base)?;
    let after = roots(repo, head)?;
    let all = before.union(&after).collect::<Vec<_>>();
    let mut charts = all
        .iter()
        .copied()
        .filter(|root| {
            !all.iter()
                .any(|parent| relative(parent, root).is_some_and(|p| p.starts_with("charts/")))
        })
        .collect::<Vec<_>>();
    charts.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let changes = if head == ":index" {
        git(
            repo,
            &["diff", "--name-only", "-z", "-M", "--cached", base, "--"],
        )?
    } else {
        git(repo, &["diff", "--name-only", "-z", "-M", base, head, "--"])?
    };
    let mut grouped: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for file in changes.split_terminator('\0') {
        // Choose the closest owner first. An ignored nested chart never falls back to its parent.
        if let Some((root, path)) = charts
            .iter()
            .find_map(|root| relative(root, file).map(|p| (root.as_str(), p)))
            && watched(path)
            && !patterns.iter().any(|p| p.matches(root))
        {
            grouped.entry(root).or_default().insert(file.to_owned());
        }
    }
    let mut failures = Vec::new();
    for (root, files) in grouped {
        if !after.contains(root) {
            continue;
        }
        let head_version = at(repo, head, root)?;
        let base_version = if before.contains(root) {
            at(repo, base, root)?
        } else {
            String::new()
        };
        if !head_version.is_empty()
            && (!before.contains(root)
                || (!base_version.is_empty() && base_version != head_version))
        {
            continue;
        }
        failures.push(Failure {
            chart: root.into(),
            base_version,
            head_version,
            files,
        });
    }
    Ok(failures)
}

fn next(old: &str) -> Result<String> {
    let parts = old.split('.').collect::<Vec<_>>();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|c| c.is_ascii_digit()))
    {
        return Err(format!("chart version {old:?} is not strict x.y.z semver").into());
    }
    let patch = parts[2]
        .parse::<u64>()?
        .checked_add(1)
        .ok_or("patch overflow")?;
    Ok(format!("{}.{}.{patch}", parts[0], parts[1]))
}

fn replacement(path: &Path, old: &str, new: &str) -> Result<String> {
    if !path.symlink_metadata()?.is_file() {
        return Err("expected regular chart file".into());
    }
    let source = fs::read_to_string(path)?;
    if version(&source)? != old {
        return Err(format!("{} changed since comparison", path.display()).into());
    }
    let mut output = String::new();
    for line in source.split_inclusive('\n') {
        if line.starts_with("version:") {
            output.push_str(&line.replacen(old, new, 1));
        } else {
            output.push_str(line)
        }
    }
    if version(&output)? != new {
        return Err(format!(
            "{}: could not safely update top-level version",
            path.display()
        )
        .into());
    }
    Ok(output)
}

pub fn bump(repo: &Path, failures: &[Failure], write: bool) -> Result<()> {
    if failures.is_empty() {
        println!("no chart versions need bumping");
        return Ok(());
    }
    let mut updates = vec![];
    for failure in failures {
        let root = display(&failure.chart);
        let old = &failure.head_version;
        let new = next(old).map_err(|e| format!("{root}: {e}"))?;
        if write {
            let path = repo.join(chart_file(&failure.chart));
            let content = replacement(&path, old, &new)?;
            updates.push((path, content));
        }
        println!("{root}: {old} -> {new}");
    }
    for (path, output) in updates {
        fs::write(path, output)?
    }
    Ok(())
}
