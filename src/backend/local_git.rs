//! Reads of the checkout glab-tui runs in, shared by both backends.

use anyhow::{Context, Result};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;

use super::bounded_output::{CapturedStdout, output_bounded};
use super::cli_runner::CliRunner;
use super::logged_command::LoggedCommand;
use crate::command_log::{Invocation, Program};
use crate::domain::mr::{MR_DIFF_MAX_BYTES, ensure_complete_diff};
use crate::event::Event;

pub(crate) async fn list_branches(cli: &CliRunner) -> Result<Vec<String>> {
    let raw = cli
        .git()
        .run(&["branch", "--format=%(refname)"], "Listing Local Branches")
        .await?;
    Ok(branch_names(&raw))
}

pub(crate) async fn list_tags(cli: &CliRunner) -> Result<Vec<String>> {
    let raw = cli.git().run(&["tag"], "Listing Local Tags").await?;
    Ok(distinct_lines(raw.lines()))
}

/// The recently used clone whose `origin` is `project`.
pub(crate) async fn find_checkout(project: &str) -> Result<Option<String>> {
    let project = project.to_string();
    tokio::task::spawn_blocking(move || crate::utils::cache::find_local_checkout(&project))
        .await
        .context("looking up a local clone")
}

/// Which commits a local diff compares.
pub(crate) enum DiffRange {
    /// Changes of `head` since it left `base`'s history: `base...head`.
    SinceMergeBase,
    /// The two commits as they are: `base head`.
    Between,
}

/// A diff of two commits of a pull or merge request, built in a clone.
pub(crate) struct CommitDiff<'a> {
    pub base: &'a str,
    pub head: &'a str,
    pub range: DiffRange,
    /// The ref `origin` serves the request's head commit under, fetched along
    /// with `base` when the clone lacks either commit.
    pub head_ref: &'a str,
    /// Names the request in errors, e.g. `PR #7`.
    pub subject: &'a str,
    pub fetch_label: &'a str,
    pub diff_label: &'a str,
}

/// A full SHA-1 or SHA-256 object name. Anything else is refused before it
/// reaches a git command line, where it could be read as an option.
pub(crate) fn is_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `git -C <checkout>` that can never prompt: the TUI owns the terminal.
fn git_in(checkout: &str) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(checkout)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null());
    command
}

async fn has_commit(checkout: &str, oid: &str) -> bool {
    git_in(checkout)
        .args(["cat-file", "-e", &format!("{oid}^{{commit}}")])
        .output()
        .await
        .is_ok_and(|output| output.status.success())
}

async fn run_git_command(
    tx: Option<&UnboundedSender<Event>>,
    checkout: &str,
    args: &[&str],
    desc: &str,
    max_stdout_bytes: Option<usize>,
) -> Result<CapturedStdout> {
    let git_args: Vec<&str> = ["-C", checkout]
        .into_iter()
        .chain(args.iter().copied())
        .collect();
    let logged = LoggedCommand::start(desc, Invocation::new(Program::Git, &git_args));
    let output = output_bounded(git_in(checkout).args(args), max_stdout_bytes)
        .await
        .with_context(|| format!("Failed to execute: {}", logged.command_line()))?;
    if output.succeeded() {
        logged.finish(tx, "Success".to_string(), output.child_output());
        Ok(output.stdout)
    } else {
        let child_output = output.child_output();
        let reason = logged.failure_reason(&child_output);
        logged.finish(tx, format!("Failed: {reason}"), child_output);
        anyhow::bail!("git command failed: {reason}")
    }
}

/// Diffs two commits with git in `checkout`, fetching them from `origin` only
/// when the clone lacks them. Fetching without a destination ref writes
/// nothing but `FETCH_HEAD`, so the clone's branches, index and working tree
/// are left as they were.
pub(crate) async fn diff_commits(
    tx: Option<&UnboundedSender<Event>>,
    checkout: &str,
    commits: &CommitDiff<'_>,
) -> Result<String> {
    for oid in [commits.base, commits.head] {
        if !is_object_id(oid) {
            anyhow::bail!("unexpected commit id {oid:?} for {}", commits.subject);
        }
    }
    if !(has_commit(checkout, commits.base).await && has_commit(checkout, commits.head).await) {
        run_git_command(
            tx,
            checkout,
            &[
                "fetch",
                "--no-tags",
                "origin",
                commits.base,
                commits.head_ref,
            ],
            commits.fetch_label,
            None,
        )
        .await?;
    }
    let merge_base_range = format!("{}...{}", commits.base, commits.head);
    let revisions: Vec<&str> = match commits.range {
        DiffRange::SinceMergeBase => vec![&merge_base_range],
        DiffRange::Between => vec![commits.base, commits.head],
    };
    // Pinned flags keep user diff config (colour, external drivers, textconv,
    // prefixes, octal-quoted paths) out of the text the diff view parses.
    let mut args = vec![
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ];
    args.extend(revisions);
    let diff = run_git_command(
        tx,
        checkout,
        &args,
        commits.diff_label,
        Some(MR_DIFF_MAX_BYTES),
    )
    .await?;
    ensure_complete_diff(diff.is_truncated, commits.subject)?;
    // Local files can be in any encoding; the diff view only needs text.
    Ok(String::from_utf8_lossy(&diff.bytes).into_owned())
}

/// The checkout's own branches. `origin/*` refs are left out: the host lists them.
fn branch_names(raw: &str) -> Vec<String> {
    distinct_lines(
        raw.lines()
            .filter_map(|line| line.trim().strip_prefix("refs/heads/")),
    )
}

fn distinct_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in lines.map(str::trim).filter(|name| !name.is_empty()) {
        if !names.iter().any(|seen| seen == name) {
            names.push(name.to_string());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names_keep_only_local_heads_without_a_detached_checkout() {
        let raw = "(HEAD detached at abc1234)\nrefs/heads/main\nrefs/heads/feature/x\n\
                   refs/remotes/origin/HEAD\nrefs/remotes/origin/main\n\
                   refs/remotes/origin/release\nrefs/remotes/upstream/other\n";
        assert_eq!(branch_names(raw), ["main", "feature/x"]);
    }

    /// Runs git in `dir` with an identity and no signing, so the developer's
    /// global config cannot break commit creation.
    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=glab-tui",
                "-c",
                "user.email=glab-tui@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// Everything the fallback promises not to touch in a clone.
    fn clone_state(clone: &std::path::Path) -> [String; 4] {
        [
            git(clone, &["symbolic-ref", "HEAD"]),
            git(clone, &["for-each-ref"]),
            git(clone, &["status", "--porcelain=v1"]),
            git(clone, &["diff", "--cached"]),
        ]
    }

    #[tokio::test]
    async fn local_pr_diff_fetches_missing_commits_without_touching_the_clone() {
        let root = tempfile::tempdir().unwrap();
        let origin = root.path().join("origin.git");
        let author = root.path().join("author");
        let clone = root.path().join("clone");
        std::fs::create_dir_all(&author).unwrap();
        git(
            root.path(),
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(&author, &["init", "-q", "-b", "main"]);
        git(
            &author,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        std::fs::write(author.join("kept.txt"), "unchanged\n").unwrap();
        std::fs::write(author.join("edited.txt"), "before\n").unwrap();
        git(&author, &["add", "."]);
        git(&author, &["commit", "-q", "-m", "base"]);
        git(&author, &["push", "-q", "origin", "main"]);
        let base = git(&author, &["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(author.join("edited.txt"), "after\n").unwrap();
        std::fs::write(author.join("added.txt"), "new\n").unwrap();
        git(&author, &["add", "."]);
        git(&author, &["commit", "-q", "-m", "head"]);
        let head = git(&author, &["rev-parse", "HEAD"]).trim().to_string();
        git(&author, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);

        git(
            root.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        std::fs::write(clone.join("kept.txt"), "staged local edit\n").unwrap();
        git(&clone, &["add", "kept.txt"]);
        std::fs::write(clone.join("edited.txt"), "unstaged local edit\n").unwrap();
        let before = clone_state(&clone);

        let diff = diff_commits(
            None,
            clone.to_str().unwrap(),
            &CommitDiff {
                base: &base,
                head: &head,
                range: DiffRange::SinceMergeBase,
                head_ref: "pull/7/head",
                subject: "PR #7",
                fetch_label: "Fetching PR Commits",
                diff_label: "Diffing PR Locally",
            },
        )
        .await
        .unwrap();

        let files: Vec<&str> = diff
            .lines()
            .filter(|line| line.starts_with("diff --git "))
            .collect();
        assert_eq!(
            files,
            [
                "diff --git a/added.txt b/added.txt",
                "diff --git a/edited.txt b/edited.txt",
            ]
        );
        assert_eq!(clone_state(&clone), before);
        git(&clone, &["cat-file", "-e", &format!("{head}^{{commit}}")]);
    }

    #[tokio::test]
    async fn diff_between_two_commits_fetches_them_and_shows_only_the_later_changes() {
        let root = tempfile::tempdir().unwrap();
        let origin = root.path().join("origin.git");
        let author = root.path().join("author");
        let clone = root.path().join("clone");
        std::fs::create_dir_all(&author).unwrap();
        git(
            root.path(),
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(&author, &["init", "-q", "-b", "main"]);
        git(
            &author,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        std::fs::write(author.join("edited.txt"), "base\n").unwrap();
        git(&author, &["add", "."]);
        git(&author, &["commit", "-q", "-m", "base"]);
        git(&author, &["push", "-q", "origin", "main"]);
        git(
            root.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        std::fs::write(author.join("edited.txt"), "reviewed\n").unwrap();
        git(&author, &["commit", "-q", "-am", "reviewed"]);
        let reviewed = git(&author, &["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(author.join("edited.txt"), "head\n").unwrap();
        std::fs::write(author.join("added.txt"), "new\n").unwrap();
        git(&author, &["add", "."]);
        git(&author, &["commit", "-q", "-m", "head"]);
        let head = git(&author, &["rev-parse", "HEAD"]).trim().to_string();
        git(&author, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);

        let diff = diff_commits(
            None,
            clone.to_str().unwrap(),
            &CommitDiff {
                base: &reviewed,
                head: &head,
                range: DiffRange::Between,
                head_ref: "pull/7/head",
                subject: "PR #7",
                fetch_label: "Fetching PR Commits",
                diff_label: "Diffing Since Last Review",
            },
        )
        .await
        .unwrap();

        assert!(diff.contains("-reviewed\n+head\n"), "{diff}");
        assert!(
            diff.contains("diff --git a/added.txt b/added.txt"),
            "{diff}"
        );
        assert!(!diff.contains("-base"), "{diff}");
    }

    #[tokio::test]
    async fn diff_commits_refuses_a_commit_id_that_is_not_an_object_name() {
        let error = diff_commits(
            None,
            "/nonexistent",
            &CommitDiff {
                base: "--output=/tmp/x",
                head: "cccccccccccccccccccccccccccccccccccccccc",
                range: DiffRange::Between,
                head_ref: "pull/7/head",
                subject: "PR #7",
                fetch_label: "Fetching PR Commits",
                diff_label: "Diffing Since Last Review",
            },
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "unexpected commit id \"--output=/tmp/x\" for PR #7"
        );
    }
}
