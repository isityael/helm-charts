//! Select the range for the infra repository. CI may check out a queued
//! commit after the upstream branch has already advanced past it.
use crate::guard::{Result, git};
use std::path::Path;

pub fn base(repo: &Path, var: &impl Fn(&str) -> String) -> Result<String> {
    let rev = |name| -> Result<String> {
        Ok(git(repo, &["rev-parse", "--verify", name])?
            .trim()
            .to_owned())
    };
    let head = rev("HEAD")?;
    let main = "main:refs/remotes/origin/main";
    match git(repo, &["rev-parse", "--is-shallow-repository"])?.trim() {
        "true" => git(
            repo,
            &["fetch", "--no-tags", "--unshallow", "origin", &head, main],
        )?,
        "false" => git(repo, &["fetch", "--no-tags", "origin", main])?,
        _ => return Err("cannot determine repository depth".into()),
    };

    let event = var("CI_PIPELINE_EVENT");
    if event == "push" {
        let parent = rev("HEAD^1")?;
        let previous = var("CI_PREV_COMMIT_SHA");
        let branch = var("CI_COMMIT_BRANCH");
        let branch = if branch.is_empty() { "main" } else { &branch };
        // A PR, a rerun or an unrelated branch must never shrink the range.
        if var("CI_PREV_PIPELINE_EVENT") == "push"
            && var("CI_PREV_COMMIT_BRANCH") == branch
            && previous.len() == head.len()
            && previous
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
            && git(repo, &["merge-base", "--is-ancestor", &previous, &parent]).is_ok()
        {
            return Ok(previous);
        }
        return Ok(parent);
    }
    let base = git(repo, &["merge-base", "origin/main", "HEAD"])?;
    if event != "pull_request" && base.trim() == head {
        rev("HEAD^1")
    } else {
        Ok(base.trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    fn setup(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(repo)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .args(["-c", "user.name=CI", "-c", "user.email=ci@example.invalid"])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn queued_range_and_event_history() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let run = |args: &[&str]| setup(repo, args);
        run(&["init", "--bare", "-q"]);
        run(&["remote", "add", "origin", "."]);
        let tree = run(&["mktree"]);
        let first = run(&["commit-tree", &tree, "-m", "first"]);
        let commit = |p, msg| run(&["commit-tree", &tree, "-p", p, "-m", msg]);
        let parent = commit(&first, "parent");
        let tip = commit(&parent, "queued");
        let later = commit(&tip, "later");
        let feature = commit(&parent, "feature");
        run(&["update-ref", "refs/heads/main", &later]);
        let switch = |sha| run(&["update-ref", "--no-deref", "HEAD", sha]);
        switch(&tip);
        let select = |repo: &Path, event: &str, sha: &str, branch: &str, previous: &str| {
            base(repo, &|name| {
                match name {
                    "CI_PIPELINE_EVENT" => event,
                    "CI_PREV_COMMIT_SHA" => sha,
                    "CI_PREV_COMMIT_BRANCH" => branch,
                    "CI_PREV_PIPELINE_EVENT" => previous,
                    _ => "",
                }
                .to_owned()
            })
            .unwrap()
        };
        for sha in [
            "",
            &tip,
            &later,
            &feature,
            "invalid",
            "HEAD^2",
            &"0".repeat(40),
        ] {
            assert_eq!(select(repo, "push", sha, "main", "push"), parent);
        }
        assert_eq!(select(repo, "push", &first, "main", "push"), first);
        assert_eq!(select(repo, "push", &first, "feature", "push"), parent);
        assert_eq!(select(repo, "push", &first, "main", "manual"), parent);
        assert_eq!(select(repo, "manual", "", "", ""), parent);
        assert_eq!(select(repo, "cron", "", "", ""), parent);
        assert_eq!(select(repo, "pull_request", "", "", ""), tip);
        assert_eq!(run(&["rev-parse", "origin/main"]), later);
        switch(&feature);
        assert_eq!(select(repo, "pull_request", "", "", ""), parent);

        // Fetch just the test tip into a fresh empty fixture to exercise
        // unshallowing when main has moved on since checkout.
        let shallow = tempfile::tempdir().unwrap();
        let local = |args: &[&str]| setup(shallow.path(), args);
        local(&["init", "--bare", "-q"]);
        local(&["remote", "add", "origin", repo.to_str().unwrap()]);
        local(&["fetch", "--depth=1", "origin", &tip]);
        local(&["update-ref", "--no-deref", "HEAD", &tip]);
        assert_eq!(local(&["rev-parse", "--is-shallow-repository"]), "true");
        assert_eq!(
            select(shallow.path(), "push", &first, "main", "push"),
            first
        );
        assert_eq!(local(&["rev-parse", "--is-shallow-repository"]), "false");
        assert_eq!(local(&["rev-parse", "HEAD"]), tip);
    }
}
