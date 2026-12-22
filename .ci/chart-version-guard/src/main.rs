mod guard;
mod infra;
mod updater;

use clap::{Args, Parser, Subcommand, ValueEnum};
use guard::{Result, display, git};
use std::{env, path::PathBuf, process::ExitCode};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Require a top-level version change for each modified chart.
    Check {
        #[command(flatten)]
        options: Options,
        #[arg(long)]
        staged: bool,
        #[arg(long, default_value = "text")]
        format: Format,
    },
    /// Suggest strict patch updates. Only write when explicitly requested.
    Bump {
        #[command(flatten)]
        options: Options,
        #[arg(long)]
        write: bool,
    },
}

#[derive(Clone, ValueEnum)]
enum Format {
    Text,
    Json,
}

#[derive(Args)]
struct Options {
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    #[arg(long)]
    base: Option<String>,
    #[arg(long, default_value = "HEAD")]
    head: String,
    #[arg(long)]
    ignore: Vec<String>,
    #[arg(long,value_parser=["woodpecker", "infra"])]
    ci: Option<String>,
}

fn woodpecker(
    event: &str,
    target: &str,
    default: &str,
    previous: &str,
) -> Result<Option<(String, String)>> {
    let fetch = if target.is_empty() { default } else { target };
    let base = match event {
        "pull_request" if fetch.is_empty() => {
            return Err("missing Woodpecker target and default branch".into());
        }
        "pull_request" => format!("origin/{fetch}"),
        "push" if !previous.trim_matches('0').is_empty() => previous.to_owned(),
        "push" if !default.is_empty() => format!("origin/{default}"),
        "push" => "HEAD~1".into(),
        _ => return Ok(None),
    };
    Ok(Some((base, fetch.to_owned())))
}

fn run() -> Result<bool> {
    let (opts, staged, format, write) = match Cli::parse().command {
        Action::Check {
            options,
            staged,
            format,
        } => (options, staged, Some(format), false),
        Action::Bump { options, write } => (options, false, None, write),
    };
    let var = |name: &str| env::var(name).unwrap_or_default();
    let base = if opts.ci.as_deref() == Some("infra") {
        if staged || opts.base.is_some() || opts.head != "HEAD" || format.is_none() {
            return Err("infra mode checks the checked-out HEAD and selects its own base".into());
        }
        infra::base(&opts.repo, &var)?
    } else if opts.ci.is_some() {
        let Some((base, target)) = woodpecker(
            &var("CI_PIPELINE_EVENT"),
            &var("CI_COMMIT_TARGET_BRANCH"),
            &var("CI_REPO_DEFAULT_BRANCH"),
            &var("CI_COMMIT_PREV_SHA"),
        )?
        else {
            println!("chart version guard skipped for this CI event");
            return Ok(true);
        };
        if !target.is_empty() {
            git(&opts.repo, &["fetch", "--no-tags", "--", "origin", &target])?;
        }
        base
    } else {
        opts.base
            .or_else(|| staged.then(|| "HEAD".into()))
            .ok_or("base and head refs are required")?
    };
    let head = if staged { ":index" } else { opts.head.as_str() };
    let mut failures = guard::check(&opts.repo, &base, head, &opts.ignore)?;
    if opts.ci.as_deref() == Some("infra") {
        failures = updater::unexplained(&opts.repo, &base, head, failures)?;
    }
    match format {
        None => {
            guard::bump(&opts.repo, &failures, write)?;
            return Ok(true);
        }
        Some(Format::Json) => {
            #[derive(serde::Serialize)]
            struct Report<'a> {
                failures: Option<&'a [guard::Failure]>,
            }
            let result = Report {
                failures: (!failures.is_empty()).then_some(&failures),
            };
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        Some(Format::Text) if failures.is_empty() => {
            println!("all changed Helm chart behavior has a chart version bump")
        }
        Some(Format::Text) => {
            for error in &failures {
                println!(
                    "{}: watched chart files changed without a top-level Chart.yaml version bump ({:?} -> {:?})",
                    display(&error.chart),
                    error.base_version,
                    error.head_version
                );
                for file in &error.files {
                    println!("  - {file}")
                }
                println!(
                    "  suggested: chart-version-guard bump --base <base> --head HEAD --repo . --write"
                );
            }
        }
    }
    Ok(failures.is_empty())
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}

#[test]
fn ci_selection() {
    let resolve = |event, target, default, prev| woodpecker(event, target, default, prev).unwrap();
    assert_eq!(
        resolve("pull_request", "fork/main", "main", ""),
        Some(("origin/fork/main".into(), "fork/main".into()))
    );
    assert_eq!(
        resolve("pull_request", "", "main", ""),
        Some(("origin/main".into(), "main".into()))
    );
    assert!(woodpecker("pull_request", "", "", "").is_err());
    assert_eq!(
        resolve("push", "", "main", "abc123"),
        Some(("abc123".into(), "main".into()))
    );
    assert_eq!(
        resolve("push", "", "main", "000"),
        Some(("origin/main".into(), "main".into()))
    );
    assert_eq!(
        resolve("push", "", "", ""),
        Some(("HEAD~1".into(), "".into()))
    );
    assert_eq!(resolve("manual", "", "main", ""), None);
}
