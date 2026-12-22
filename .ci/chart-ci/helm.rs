use super::*;
use std::{collections::BTreeSet, io::Write, os::unix::fs::DirBuilderExt};

pub struct Work(pub PathBuf);
impl Work {
    pub fn new() -> Result<Self> {
        for attempt in 0..64 {
            let path = env::temp_dir().join(format!("chart-ci-{}-{attempt}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err("cannot allocate private workspace".into())
    }
}
impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Dependency builds repackage charts in place. Only stage the inputs for
// dependency validation. Lint and render always read the committed archives.
fn stage(src: &Path, dest: &Path) -> Result<()> {
    let kind = fs::symlink_metadata(src)?.file_type();
    if kind.is_file() {
        fs::copy(src, dest)?;
    } else if kind.is_dir() {
        fs::create_dir_all(dest)?;
        for p in files(src)? {
            stage(&p, &dest.join(p.file_name().unwrap()))?;
        }
    } else {
        return Err(format!("invalid dependency input {}", src.display()).into());
    }
    Ok(())
}

fn metadata(chart: &str) -> Result<String> {
    Ok(fs::read_to_string(format!("{chart}/Chart.yaml"))?)
}
fn has_dependencies(text: &str) -> bool {
    text.lines()
        .any(|l| l.trim_start().starts_with("dependencies:"))
}
fn repositories(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .filter_map(|s| {
            s.trim_start()
                .strip_prefix("repository:")?
                .split_whitespace()
                .next()
        })
        .map(|s| s.trim_matches(['\'', '"']))
}
fn credentials() -> Option<(String, String)> {
    let user = env::var("DHI_USERNAME").ok()?;
    let pass = env::var("DHI_PASSWORD").ok()?;
    (!user.is_empty() && !pass.is_empty()).then_some((user, pass))
}
fn configure(charts: &[String]) -> Result<()> {
    let mut urls = BTreeSet::new();
    let mut dhi = false;
    for chart in charts {
        for url in repositories(&metadata(chart)?) {
            if url.starts_with("https://") || url.starts_with("http://") {
                urls.insert(url.to_owned());
            }
            if url.starts_with("oci://dhi.io") {
                dhi = true;
            }
        }
    }
    if !urls.is_empty() {
        let mut names = BTreeSet::new();
        let list = Command::new("helm").args(["repo", "list"]).output()?;
        if list.status.success() {
            for row in std::str::from_utf8(&list.stdout)?.lines().skip(1) {
                let mut fields = row.split_whitespace();
                if let (Some(name), Some(url)) = (fields.next(), fields.next()) {
                    names.insert(name.to_owned());
                    urls.remove(url);
                }
            }
        }
        let mut i = 0;
        for url in urls {
            while names.contains(&format!("repo-{i}")) {
                i += 1;
            }
            run(Command::new("helm").args(["repo", "add", &format!("repo-{i}"), &url]))?;
            i += 1;
        }
    }
    if dhi && let Some((user, pass)) = credentials() {
        let mut login = Command::new("helm")
            .args([
                "registry",
                "login",
                "dhi.io",
                "-u",
                &user,
                "--password-stdin",
            ])
            .stdin(Stdio::piped())
            .spawn()?;
        writeln!(login.stdin.take().ok_or("missing login pipe")?, "{pass}")?;
        if !login.wait()?.success() {
            return Err("DHI login failed".into());
        }
    }
    Ok(())
}

fn lock(path: &Path) -> Result<Option<Vec<u8>>> {
    if path.try_exists()? {
        Ok(Some(fs::read(path)?))
    } else {
        Ok(None)
    }
}
fn list(chart: &str) -> Result<String> {
    output(Command::new("helm").args(["dependency", "list", chart]))
}
pub fn valid_dependencies(report: &str) -> bool {
    report
        .lines()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .all(|row| {
            let fields: Vec<_> = row.split_whitespace().collect();
            matches!(fields.as_slice(), [.., "ok"] | [_, _, "unpacked"])
        })
}

pub fn check(charts: &[String]) -> Result<()> {
    let work = Work::new()?;
    let mut failed = false;
    let mut refreshed = false;
    for chart in charts {
        let text = metadata(chart)?;
        if !has_dependencies(&text) {
            continue;
        }
        if credentials().is_none() && repositories(&text).any(|s| s.starts_with("oci://dhi.io")) {
            println!("Skipping dependency check for {chart}; DHI credentials are not available.");
            continue;
        }
        if !refreshed {
            let _ = Command::new("helm").args(["repo", "update"]).output()?;
            refreshed = true;
        }
        let report = list(chart)?;
        if !valid_dependencies(&report) {
            eprintln!("{report}");
            failed = true
        }
        let dest = work.0.join(chart);
        fs::create_dir_all(&dest)?;
        for input in ["Chart.yaml", "Chart.lock", "charts"] {
            let src = Path::new(chart).join(input);
            if src.try_exists()? {
                stage(&src, &dest.join(input))?;
            }
        }
        let before = lock(&dest.join("Chart.lock"))?;
        if run(Command::new("helm").current_dir(&work.0).args([
            "dependency",
            "build",
            chart,
            "--skip-refresh",
        ]))
        .is_err()
        {
            failed = true;
            continue;
        }
        if before != lock(&dest.join("Chart.lock"))? {
            eprintln!("Helm lock for {chart} changed during dependency build");
            failed = true;
        }
    }
    if failed {
        return Err("Helm dependency validation failed".into());
    }
    Ok(())
}

fn stale(chart: &str) -> Result<bool> {
    if !has_dependencies(&metadata(chart)?) {
        return Ok(false);
    }
    let dir = Path::new(chart).join("charts");
    if !dir.is_dir() || !Path::new(chart).join("Chart.lock").is_file() {
        return Ok(true);
    }
    let entries = files(&dir)?;
    let mut any = false;
    for row in list(chart)?
        .lines()
        .skip(1)
        .filter(|s| !s.trim().is_empty())
    {
        let mut fields = row.split_whitespace();
        let name = fields.next().ok_or("missing name")?;
        let version = fields.next().ok_or("missing version")?;
        any = true;
        let prefix = format!("{name}-{version}");
        if !dir.join(name).is_dir()
            && !entries.iter().any(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|s| s.starts_with(&prefix) && s.ends_with(".tgz"))
            })
        {
            return Ok(true);
        }
    }
    Ok(!any)
}
pub fn update() -> Result<()> {
    if let Some(dir) = env::var_os("HELM_CHARTS_ROOT") {
        env::set_current_dir(dir)?;
    }
    let mut built = 0;
    let mut skipped = 0;
    for c in selection::all()? {
        let chart = format!("{c}/");
        if stale(&chart)? {
            run(Command::new("helm").args(["dependency", "update", &chart]))?;
            built += 1;
        } else {
            skipped += 1;
        }
    }
    println!("  done: {built} built, {skipped} skipped (up-to-date)");
    Ok(())
}

fn render(chart: &str, dir: &Path) -> Result<()> {
    let name = chart
        .strip_prefix("charts/")
        .ok_or("invalid chart directory")?;
    let ci = Path::new(chart).join("ci");
    let mut values = vec![];
    if ci.try_exists()? {
        for path in files(&ci)? {
            if path.symlink_metadata()?.is_file()
                && path.extension().is_some_and(|s| s == "yaml")
                && path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains("values")
            {
                values.push(Some(path));
            }
        }
    }
    if values.is_empty() {
        values.push(None)
    }
    for value in values {
        let mut label = name.to_owned();
        if let Some(path) = &value {
            let stem = path
                .file_stem()
                .and_then(|n| n.to_str())
                .ok_or("invalid values path")?;
            let suffix: String = stem
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            label.push('-');
            label.push_str(suffix.trim_matches('-'));
        }
        let out = fs::File::create_new(dir.join(format!("{label}.yaml")))?;
        let mut cmd = Command::new("helm");
        cmd.args([
            "template",
            &format!("ci-{label}"),
            chart,
            "--namespace",
            &format!("ci-{name}"),
        ])
        .stdout(out);
        if let Some(path) = value {
            cmd.arg("-f").arg(path);
        }
        run(&mut cmd)?;
    }
    Ok(())
}
pub fn lint(args: &[String]) -> Result<()> {
    let charts = match args {
        [] => selection::changed()?,
        [opt] if opt == "--staged" => selection::staged()?,
        _ => selection::explicit(args)?,
    };
    let dir = Path::new(".ci/rendered");
    if dir.try_exists()? {
        fs::remove_dir_all(dir)?
    }
    if charts.is_empty() {
        println!("No charts changed; nothing to lint.");
        return Ok(());
    }
    configure(&charts)?;
    check(&charts)?;
    fs::create_dir_all(dir)?;
    for chart in &charts {
        run(Command::new("helm").args(["lint", "--with-subcharts", chart]))?;
    }
    for chart in &charts {
        render(chart, dir)?;
    }
    Ok(())
}
#[test]
fn statuses() {
    assert!(valid_dependencies(
        "name version repo status\nfoo 1.0 repo ok\nbar 2 unpacked"
    ));
    assert!(!valid_dependencies(
        "name version repo status\nfoo 1.0 repo wrong version"
    ));
    assert!(!valid_dependencies(
        "name version repo status\nfoo 1.0 repo unpacked"
    ));
}
