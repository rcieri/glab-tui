//! Local `git` calls shared by both backends: reads of the checkout glab-tui
//! runs in, and calls in another checkout (`git -C`) that never prompt and
//! are logged to the Terminal tab like every `glab`/`gh` call.
//!
//! A diff in a clone (`diff_commits`) only fetches, skipped when both commits
//! are local, and diffs: no checkout, no branch, no index or working-tree
//! change. Without a known clone (`find_checkout`) the caller's error says a
//! local clone is needed. Review comments are unaffected: they go through the
//! API with the same path/line anchors.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use tokio::process::Command;

use super::WorktreeCheckout;
use super::bounded_output::{CapturedStdout, output_bounded};
use super::cli_runner::CliRunner;
use super::logged_command::{CommandFailed, LoggedCommand};
use crate::command_log::{Invocation, Program, TerminalCommandSender};
use crate::domain::mr::{MR_DIFF_MAX_BYTES, ensure_complete_diff};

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
    tx: Option<&TerminalCommandSender>,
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
        Err(CommandFailed(format!("git command failed: {reason}")).into())
    }
}

/// Diffs two commits with git in `checkout`, fetching them from `origin` only
/// when the clone lacks them. Fetching with an empty `--refmap` and no
/// destination ref writes nothing but `FETCH_HEAD` (without it, git maps
/// fetched refs through the configured `remote.origin.fetch` refspecs), so
/// the clone's branches, index and working tree are left as they were.
pub(crate) async fn diff_commits(
    tx: Option<&TerminalCommandSender>,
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
                "--refmap=",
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
    // submodule format, prefixes, octal-quoted paths, context width) out of
    // the text the diff view parses. The context is the hosts' (git's default
    // of 3 lines, no inter-hunk context), so a line this diff shows is one
    // GitLab and GitHub accept a comment on.
    let mut args = vec![
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--unified=3",
        "--inter-hunk-context=0",
        "--ignore-submodules=none",
        "--submodule=short",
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

/// Checks `head`, an MR/PR head commit, out detached at `worktree`: adds the
/// worktree when the path is free, else moves the existing one, which must be
/// a worktree of `checkout`, to `head`. The commit is fetched from `head_ref`
/// only when `checkout` lacks it. A fetch with an empty `--refmap` and no
/// destination ref writes nothing but `FETCH_HEAD`: without `--refmap=` git
/// still maps the fetched ref through the configured `remote.<name>.fetch`
/// refspecs. The worktree has its own `HEAD` and index, so the branches,
/// index and working tree of `checkout` are left as they were. `git switch`
/// refuses to move a worktree whose uncommitted edits the head would
/// overwrite, and, with `--no-overwrite-ignore`, whose ignored files it
/// would: by default it replaces those silently.
pub(crate) async fn check_out_detached_worktree(
    tx: Option<&TerminalCommandSender>,
    checkout: &str,
    project: &str,
    head_ref: &str,
    head: &str,
    worktree: &str,
) -> Result<WorktreeCheckout> {
    if !is_object_id(head) {
        anyhow::bail!("unexpected head commit id {head:?}");
    }
    let exists = tokio::fs::try_exists(worktree)
        .await
        .with_context(|| format!("reading {worktree}"))?;
    if exists && !is_worktree_of(tx, checkout, worktree).await? {
        anyhow::bail!("{worktree} exists and is not a worktree of {checkout}");
    }
    ensure_commit(tx, checkout, project, head_ref, head).await?;
    if exists {
        run_git_command(
            tx,
            worktree,
            &["switch", "--detach", "--no-overwrite-ignore", head],
            "Moving Worktree",
            None,
        )
        .await?;
        return Ok(WorktreeCheckout::Moved);
    }
    run_git_command(
        tx,
        checkout,
        &["worktree", "add", "--detach", "--", worktree, head],
        "Adding Worktree",
        None,
    )
    .await?;
    Ok(WorktreeCheckout::Added)
}

/// Fetches `head` from `head_ref` when `checkout` lacks it. The fetch goes to
/// the remote whose URL names `project`, else to `origin`: in a clone of a
/// fork `origin` is the fork, while MR/PR head refs live only on the project
/// the MR/PR was opened against.
async fn ensure_commit(
    tx: Option<&TerminalCommandSender>,
    checkout: &str,
    project: &str,
    head_ref: &str,
    head: &str,
) -> Result<()> {
    if has_commit(checkout, head).await {
        return Ok(());
    }
    let remote = remote_of_project(checkout, project)
        .await
        .unwrap_or_else(|| "origin".to_string());
    run_git_command(
        tx,
        checkout,
        &["fetch", "--no-tags", "--refmap=", &remote, head_ref],
        "Fetching Head Commit",
        None,
    )
    .await?;
    if !has_commit(checkout, head).await {
        anyhow::bail!("{remote}'s {head_ref} has moved past {head}; refresh and retry");
    }
    Ok(())
}

async fn remote_of_project(checkout: &str, project: &str) -> Option<String> {
    let output = git_in(checkout)
        .args(["config", "--get-regexp", r"^remote\..*\.url$"])
        .output()
        .await
        .ok()?;
    crate::git_helpers::remote_for_project(&String::from_utf8_lossy(&output.stdout), project)
}

async fn is_worktree_of(
    tx: Option<&TerminalCommandSender>,
    checkout: &str,
    path: &str,
) -> Result<bool> {
    let listed = run_git_command(
        tx,
        checkout,
        &["worktree", "list", "--porcelain"],
        "Listing Worktrees",
        None,
    )
    .await?;
    let listed = String::from_utf8_lossy(&listed.bytes).into_owned();
    let (checkout, path) = (PathBuf::from(checkout), PathBuf::from(path));
    tokio::task::spawn_blocking(move || lists_linked_worktree(&listed, &checkout, &path))
        .await
        .context("comparing worktree paths")
}

/// The rule of `is_worktree_of`, for the UI thread: over a local, unlogged
/// `git worktree list` read, `false` when git cannot list the worktrees.
pub(crate) fn is_linked_worktree_of(checkout: &Path, path: &Path) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(["worktree", "list", "--porcelain"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && lists_linked_worktree(&String::from_utf8_lossy(&output.stdout), checkout, path)
        })
}

/// Whether `path` is one of the linked worktrees in `listed`, the output of
/// `git worktree list --porcelain` in `checkout`. The main worktree, which
/// git always lists first, and `checkout` itself never count, even through a
/// symlink: moving either would move a checkout's own branch. Paths are
/// compared canonicalized, so this reads the filesystem.
fn lists_linked_worktree(listed: &str, checkout: &Path, path: &Path) -> bool {
    let Ok(path) = std::fs::canonicalize(path) else {
        return false;
    };
    if std::fs::canonicalize(checkout).is_ok_and(|checkout| checkout == path) {
        return false;
    }
    listed
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .skip(1)
        .any(|worktree| std::fs::canonicalize(worktree).is_ok_and(|worktree| worktree == path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    /// The project the MR/PR heads belong to. No remote of the test clones
    /// names it unless a test adds one, so fetches fall back to `origin`.
    const PROJECT: &str = "acme/app";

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

    /// Everything adding a worktree promises not to touch in the clone.
    fn clone_state(clone: &std::path::Path) -> [String; 5] {
        [
            git(clone, &["symbolic-ref", "HEAD"]),
            git(clone, &["for-each-ref"]),
            git(clone, &["status", "--porcelain=v1"]),
            git(clone, &["diff", "--cached"]),
            git(clone, &["diff"]),
        ]
    }

    /// A bare `origin` holding `main` and one head commit under `head_ref`,
    /// and a clone of it with a staged and an unstaged edit, which lacks
    /// that commit. Returns the clone and the head commit id.
    fn clone_without_head(root: &std::path::Path, head_ref: &str) -> (std::path::PathBuf, String) {
        let origin = root.join("origin.git");
        let author = root.join("author");
        let clone = root.join("clone");
        std::fs::create_dir_all(&author).unwrap();
        git(
            root,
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
        std::fs::write(author.join("kept.txt"), "base\n").unwrap();
        git(&author, &["add", "."]);
        git(&author, &["commit", "-q", "-m", "base"]);
        git(&author, &["push", "-q", "origin", "main"]);
        std::fs::write(author.join("kept.txt"), "head\n").unwrap();
        git(&author, &["commit", "-q", "-am", "head"]);
        let head = git(&author, &["rev-parse", "HEAD"]).trim().to_string();
        git(
            &author,
            &["push", "-q", "origin", &format!("HEAD:{head_ref}")],
        );

        git(
            root,
            &[
                "clone",
                "-q",
                "--config",
                "core.autocrlf=false",
                origin.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        std::fs::write(clone.join("kept.txt"), "staged local edit\n").unwrap();
        git(&clone, &["add", "kept.txt"]);
        std::fs::write(clone.join("kept.txt"), "unstaged local edit\n").unwrap();
        (clone, head)
    }

    #[rstest]
    #[case::github("refs/pull/7/head")]
    #[case::gitlab("refs/merge-requests/7/head")]
    #[tokio::test]
    async fn worktree_of_a_github_or_gitlab_head_leaves_the_clone_untouched(
        #[case] head_ref: &str,
    ) {
        let root = tempfile::tempdir().unwrap();
        let (clone, head) = clone_without_head(root.path(), head_ref);
        let before = clone_state(&clone);
        let worktree = root.path().join("clone-review-7");

        let checked_out = check_out_detached_worktree(
            None,
            clone.to_str().unwrap(),
            PROJECT,
            head_ref,
            &head,
            worktree.to_str().unwrap(),
        )
        .await
        .unwrap();

        assert_eq!(checked_out, WorktreeCheckout::Added);

        assert_eq!(git(&worktree, &["rev-parse", "HEAD"]).trim(), head);
        assert_eq!(
            std::fs::read_to_string(worktree.join("kept.txt")).unwrap(),
            "head\n"
        );
        assert_eq!(clone_state(&clone), before, "{head_ref}");
    }

    #[tokio::test]
    async fn head_fetch_writes_no_ref_a_configured_fetch_refspec_maps_it_to() {
        let root = tempfile::tempdir().unwrap();
        let head_ref = "refs/pull/7/head";
        let (clone, head) = clone_without_head(root.path(), head_ref);
        git(
            &clone,
            &[
                "config",
                "--add",
                "remote.origin.fetch",
                "+refs/pull/*/head:refs/heads/review/*",
            ],
        );
        let before = clone_state(&clone);
        let worktree = root.path().join("clone-pr-7");

        check_out_detached_worktree(
            None,
            clone.to_str().unwrap(),
            PROJECT,
            head_ref,
            &head,
            worktree.to_str().unwrap(),
        )
        .await
        .unwrap();

        assert_eq!(git(&worktree, &["rev-parse", "HEAD"]).trim(), head);
        assert_eq!(clone_state(&clone), before);
    }

    #[tokio::test]
    async fn worktree_is_refused_when_origin_no_longer_has_the_head() {
        let root = tempfile::tempdir().unwrap();
        let (clone, _head) = clone_without_head(root.path(), "refs/pull/7/head");
        let stale = "0123456789abcdef0123456789abcdef01234567";
        let worktree = root.path().join("clone-pr-7");

        let error = check_out_detached_worktree(
            None,
            clone.to_str().unwrap(),
            PROJECT,
            "refs/pull/7/head",
            stale,
            worktree.to_str().unwrap(),
        )
        .await
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("origin's refs/pull/7/head has moved past {stale}; refresh and retry")
        );
        assert!(!worktree.exists());
    }

    /// Commits `path` with `contents` in the author repository beside the
    /// clone and pushes it to `head_ref`, as a push to the MR/PR would.
    fn push_to_head(root: &std::path::Path, head_ref: &str, path: &str, contents: &str) -> String {
        let author = root.join("author");
        std::fs::write(author.join(path), contents).unwrap();
        git(&author, &["add", path]);
        git(&author, &["commit", "-q", "-m", "push"]);
        git(
            &author,
            &["push", "-q", "origin", &format!("HEAD:{head_ref}")],
        );
        git(&author, &["rev-parse", "HEAD"]).trim().to_string()
    }

    #[tokio::test]
    async fn existing_worktree_moves_to_a_newer_head_keeping_its_edits() {
        let root = tempfile::tempdir().unwrap();
        let head_ref = "refs/pull/7/head";
        let (clone, first) = clone_without_head(root.path(), head_ref);
        let worktree = root.path().join("clone-pr-7");
        let (clone_path, worktree_path) = (clone.to_str().unwrap(), worktree.to_str().unwrap());
        check_out_detached_worktree(None, clone_path, PROJECT, head_ref, &first, worktree_path)
            .await
            .unwrap();
        let second = push_to_head(root.path(), head_ref, "pushed.txt", "pushed\n");
        std::fs::write(worktree.join("kept.txt"), "edit in the worktree\n").unwrap();
        std::fs::write(worktree.join("notes.txt"), "review notes\n").unwrap();
        let before = clone_state(&clone);

        let checked_out = check_out_detached_worktree(
            None,
            clone_path,
            PROJECT,
            head_ref,
            &second,
            worktree_path,
        )
        .await
        .unwrap();

        assert_eq!(checked_out, WorktreeCheckout::Moved);
        assert_eq!(git(&worktree, &["rev-parse", "HEAD"]).trim(), second);
        assert_eq!(
            std::fs::read_to_string(worktree.join("pushed.txt")).unwrap(),
            "pushed\n"
        );
        assert_eq!(
            std::fs::read_to_string(worktree.join("kept.txt")).unwrap(),
            "edit in the worktree\n"
        );
        assert_eq!(
            std::fs::read_to_string(worktree.join("notes.txt")).unwrap(),
            "review notes\n"
        );
        assert_eq!(clone_state(&clone), before);
    }

    #[tokio::test]
    async fn worktree_is_not_moved_over_edits_the_newer_head_would_overwrite() {
        let root = tempfile::tempdir().unwrap();
        let head_ref = "refs/merge-requests/7/head";
        let (clone, first) = clone_without_head(root.path(), head_ref);
        let worktree = root.path().join("clone-mr-7");
        let (clone_path, worktree_path) = (clone.to_str().unwrap(), worktree.to_str().unwrap());
        check_out_detached_worktree(None, clone_path, PROJECT, head_ref, &first, worktree_path)
            .await
            .unwrap();
        let second = push_to_head(root.path(), head_ref, "kept.txt", "pushed\n");
        std::fs::write(worktree.join("kept.txt"), "edit in the worktree\n").unwrap();

        check_out_detached_worktree(None, clone_path, PROJECT, head_ref, &second, worktree_path)
            .await
            .unwrap_err();

        assert_eq!(git(&worktree, &["rev-parse", "HEAD"]).trim(), first);
        assert_eq!(
            std::fs::read_to_string(worktree.join("kept.txt")).unwrap(),
            "edit in the worktree\n"
        );
    }

    #[tokio::test]
    async fn worktree_is_not_moved_over_an_ignored_file_the_newer_head_tracks() {
        let root = tempfile::tempdir().unwrap();
        let head_ref = "refs/pull/7/head";
        let (clone, first) = clone_without_head(root.path(), head_ref);
        let worktree = root.path().join("clone-pr-7");
        let (clone_path, worktree_path) = (clone.to_str().unwrap(), worktree.to_str().unwrap());
        check_out_detached_worktree(None, clone_path, PROJECT, head_ref, &first, worktree_path)
            .await
            .unwrap();
        let second = push_to_head(root.path(), head_ref, "secret.env", "pushed\n");
        std::fs::create_dir_all(clone.join(".git/info")).unwrap();
        std::fs::write(clone.join(".git/info/exclude"), "secret.env\n").unwrap();
        std::fs::write(worktree.join("secret.env"), "local secret\n").unwrap();

        check_out_detached_worktree(None, clone_path, PROJECT, head_ref, &second, worktree_path)
            .await
            .unwrap_err();

        assert_eq!(git(&worktree, &["rev-parse", "HEAD"]).trim(), first);
        assert_eq!(
            std::fs::read_to_string(worktree.join("secret.env")).unwrap(),
            "local secret\n"
        );
    }

    /// Runs from the main checkout and from a linked worktree of it, with
    /// the MR/PR worktree path a symlink to the main checkout or to the
    /// checkout glab-tui runs in.
    #[cfg(unix)]
    #[rstest]
    #[case::main_checkout_to_itself(false, false)]
    #[case::linked_worktree_to_the_main_checkout(true, false)]
    #[case::linked_worktree_to_itself(true, true)]
    #[tokio::test]
    async fn symlink_to_the_checkout_or_its_main_worktree_is_not_moved(
        #[case] runs_in_linked: bool,
        #[case] links_to_linked: bool,
    ) {
        let root = tempfile::tempdir().unwrap();
        let head_ref = "refs/pull/7/head";
        let (clone, head) = clone_without_head(root.path(), head_ref);
        let linked = root.path().join("linked");
        git(
            &clone,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                linked.to_str().unwrap(),
            ],
        );
        let link = root.path().join("clone-pr-7");
        let checkout = if runs_in_linked { &linked } else { &clone };
        let target = if links_to_linked { &linked } else { &clone };

        std::os::unix::fs::symlink(target, &link).unwrap();
        let before = git(target, &["rev-parse", "HEAD"]);
        let (checkout_path, link_path) = (checkout.to_str().unwrap(), link.to_str().unwrap());

        let error =
            check_out_detached_worktree(None, checkout_path, PROJECT, head_ref, &head, link_path)
                .await
                .unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("{link_path} exists and is not a worktree of {checkout_path}")
        );
        assert_eq!(git(target, &["rev-parse", "HEAD"]), before);
    }

    #[tokio::test]
    async fn directory_that_is_no_worktree_of_the_clone_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let head_ref = "refs/pull/7/head";
        let (clone, head) = clone_without_head(root.path(), head_ref);
        let directory = root.path().join("clone-pr-7");
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("mine.txt"), "mine\n").unwrap();
        let (clone_path, directory_path) = (clone.to_str().unwrap(), directory.to_str().unwrap());

        let error =
            check_out_detached_worktree(None, clone_path, PROJECT, head_ref, &head, directory_path)
                .await
                .unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("{directory_path} exists and is not a worktree of {clone_path}")
        );
        assert_eq!(
            std::fs::read_dir(&directory).unwrap().count(),
            1,
            "nothing is checked out into the directory"
        );
        assert_eq!(
            std::fs::read_to_string(directory.join("mine.txt")).unwrap(),
            "mine\n"
        );
    }

    /// A clone of a fork: `origin` is the fork, which holds no MR/PR head
    /// ref, and `upstream` names `PROJECT`. `insteadOf` sends `upstream` to
    /// the bare repository holding the head, so the test stays off the network.
    #[tokio::test]
    async fn worktree_head_is_fetched_from_the_remote_of_the_project_in_a_fork_clone() {
        let root = tempfile::tempdir().unwrap();
        let head_ref = "refs/pull/7/head";
        let (clone, head) = clone_without_head(root.path(), head_ref);
        let fork = root.path().join("fork.git");
        let upstream_url = "https://github.com/acme/app.git";
        git(
            root.path(),
            &["init", "-q", "--bare", "-b", "main", fork.to_str().unwrap()],
        );
        git(
            &clone,
            &["remote", "set-url", "origin", fork.to_str().unwrap()],
        );
        git(&clone, &["remote", "add", "upstream", upstream_url]);
        let insteadof = format!("url.{}.insteadOf", root.path().join("origin.git").display());
        git(&clone, &["config", &insteadof, upstream_url]);
        let before = clone_state(&clone);
        let worktree = root.path().join("clone-pr-7");

        let checked_out = check_out_detached_worktree(
            None,
            clone.to_str().unwrap(),
            PROJECT,
            head_ref,
            &head,
            worktree.to_str().unwrap(),
        )
        .await
        .unwrap();

        assert_eq!(checked_out, WorktreeCheckout::Added);
        assert_eq!(git(&worktree, &["rev-parse", "HEAD"]).trim(), head);
        assert_eq!(clone_state(&clone), before);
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
    async fn diff_context_matches_the_hosts_whatever_the_clone_config() {
        let root = tempfile::tempdir().unwrap();
        let clone = root.path();
        git(clone, &["init", "-q", "-b", "main"]);
        let lines = |edited: &[usize]| -> String {
            (1..=20)
                .map(|n| {
                    if edited.contains(&n) {
                        format!("{n} edited\n")
                    } else {
                        format!("{n}\n")
                    }
                })
                .collect()
        };
        std::fs::write(clone.join("lines.txt"), lines(&[])).unwrap();
        git(clone, &["add", "."]);
        git(clone, &["commit", "-q", "-m", "base"]);
        let base = git(clone, &["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(clone.join("lines.txt"), lines(&[5, 13])).unwrap();
        git(clone, &["commit", "-q", "-am", "head"]);
        let head = git(clone, &["rev-parse", "HEAD"]).trim().to_string();
        git(clone, &["config", "diff.context", "10"]);
        git(clone, &["config", "diff.interHunkContext", "10"]);

        let diff = diff_commits(
            None,
            clone.to_str().unwrap(),
            &CommitDiff {
                base: &base,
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

        let hunk_headers: Vec<&str> = diff.lines().filter(|line| line.starts_with("@@")).collect();
        assert_eq!(hunk_headers, ["@@ -2,7 +2,7 @@", "@@ -10,7 +10,7 @@"]);
    }

    #[tokio::test]
    async fn a_submodule_pointer_change_stays_a_unified_hunk_whatever_the_clone_config() {
        let root = tempfile::tempdir().unwrap();
        let clone = root.path();
        git(clone, &["init", "-q", "-b", "main"]);
        let gitlink = |oid: &str| {
            git(
                clone,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("160000,{oid},sub"),
                ],
            );
            git(clone, &["commit", "-q", "-m", oid]);
            git(clone, &["rev-parse", "HEAD"]).trim().to_string()
        };
        let before = gitlink(&"1".repeat(40));
        let after = gitlink(&"2".repeat(40));
        git(clone, &["config", "diff.ignoreSubmodules", "all"]);
        git(clone, &["config", "diff.submodule", "log"]);
        git(clone, &["config", "core.abbrev", "7"]);

        let diff = diff_commits(
            None,
            clone.to_str().unwrap(),
            &CommitDiff {
                base: &before,
                head: &after,
                range: DiffRange::Between,
                head_ref: "pull/7/head",
                subject: "PR #7",
                fetch_label: "Fetching PR Commits",
                diff_label: "Diffing Since Last Review",
            },
        )
        .await
        .unwrap();

        let (old, new) = ("1".repeat(40), "2".repeat(40));
        assert_eq!(
            diff,
            format!(
                "diff --git a/sub b/sub\nindex {}..{} 160000\n--- a/sub\n+++ b/sub\n\
                 @@ -1 +1 @@\n-Subproject commit {old}\n+Subproject commit {new}\n",
                &old[..7],
                &new[..7],
            )
        );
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
