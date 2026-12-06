//! End-to-end coverage for the diff view's open-in-editor key (`o`) and the
//! MR/PR worktree action (`add_worktree`, unbound by default), on both hosts.
//!
//! The editor is a script that writes the arguments it was given to a file.
//! Worktrees are added beside the sandbox repository, which already holds the
//! head commit, and `GIT_SSH_COMMAND=false` fails any fetch from the fake
//! `origin`, so no test reaches the network.

use crate::pr_diff_fallback::{
    clone_state, commit_pr, git, move_cursor_to, open_pr_diff, press_keys, write,
};
use crate::{Sandbox, TestSession};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MR_TITLE: &str = "Feature: Add pagination support";

/// Installs `arg-editor`, which writes one argument per line to `received`,
/// and returns the `EDITOR` value that runs it.
fn install_argument_editor(sandbox: &Sandbox, received: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;

    let editor = sandbox.bin_dir.join("arg-editor");
    std::fs::write(
        &editor,
        "#!/bin/sh\n[ \"$1\" = \"--into\" ] || exit 2\nout=$2\nshift 2\nprintf '%s\\n' \"$@\" > \"$out.tmp\" && mv \"$out.tmp\" \"$out\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).unwrap();
    format!("arg-editor --into {}", received.display())
}

fn write_config(sandbox: &Sandbox, toml: &str) {
    let dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), toml).unwrap();
}

/// Waits for `path` to exist, for files the app writes from a background task
/// or a terminal handoff.
fn wait_for_path(session: &mut TestSession, path: &Path) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        if path.exists() {
            return;
        }
        session.settle(200);
    }
    panic!(
        "{} never appeared:\n{}",
        path.display(),
        session.emulator.get_text()
    );
}

/// The worktree glab-tui adds beside the sandbox repository, by the path git
/// reports for the checkout.
fn worktree_beside(repo: &Path, name: &str) -> PathBuf {
    std::fs::canonicalize(repo).unwrap().with_file_name(name)
}

/// Launch on GitLab, switch to the MRs tab and open the fixture MR's diff.
fn open_mr_diff(session: &mut TestSession) {
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    session
        .wait_for_screen_contains(MR_TITLE, 15000)
        .expect("MRs tab should list the fixture MR");
    session.send_input(b"D");
    session
        .wait_for_screen_contains("Merge Request Diff #2", 15000)
        .expect("D should open the MR diff");
}

#[test]
fn open_in_editor_key_opens_the_checkout_file_at_the_cursor_line() {
    let sandbox = Sandbox::new(false).unwrap();
    write(&sandbox.repo_dir, "src/lib.rs", "pub fn paginate() {}\n");
    let received = sandbox.temp_dir.path().join("editor_args.txt");
    let editor = install_argument_editor(&sandbox, &received);
    let checkout = std::fs::canonicalize(&sandbox.repo_dir).unwrap();
    let mut session = TestSession::launch(sandbox, 40, 140, &[("EDITOR", &editor)]);

    open_mr_diff(&mut session);
    // The diff pane shows the file selected in the tree: src/lib.rs sits
    // below docs/, readme.md and src/.
    press_keys(&mut session, b"jjj\t");
    move_cursor_to(&mut session, "anchored_call();");
    press_keys(&mut session, b"o");
    wait_for_path(&mut session, &received);

    assert_eq!(
        std::fs::read_to_string(&received).unwrap(),
        format!("+3\n{}\n", checkout.join("src/lib.rs").display())
    );
}

#[test]
fn open_in_editor_key_refuses_a_file_the_checkout_lacks() {
    let sandbox = Sandbox::new(false).unwrap();
    let received = sandbox.temp_dir.path().join("editor_args.txt");
    let editor = install_argument_editor(&sandbox, &received);
    let mut session = TestSession::launch(sandbox, 40, 160, &[("EDITOR", &editor)]);

    open_mr_diff(&mut session);
    session.send_input(b"\t");
    move_cursor_to(&mut session, "Documents page_size.");
    press_keys(&mut session, b"o");

    session
        .wait_for_screen_contains("Cannot open the file: docs/readme.md is not in", 5000)
        .expect("a file missing from the checkout is refused with a toast");
    assert!(!received.exists(), "the editor must not start");
}

#[test]
fn github_diff_adds_a_pr_worktree_and_opens_files_from_it() {
    let sandbox = Sandbox::new(true).unwrap();
    let repo = sandbox.repo_dir.clone();
    let (base, head) = commit_pr(&repo);
    let before = clone_state(&repo);
    write_config(&sandbox, "[keybindings.diff]\nadd_worktree = \"W\"\n");
    let received = sandbox.temp_dir.path().join("editor_args.txt");
    let editor = install_argument_editor(&sandbox, &received);
    let worktree = worktree_beside(&repo, "repo-pr-1");
    let mut session = TestSession::launch(
        sandbox,
        40,
        140,
        &[
            ("MOCK_GH_PR_DIFF_ERROR", "too_large"),
            ("MOCK_GH_BASE_OID", &base),
            ("MOCK_GH_HEAD_OID", &head),
            ("GIT_SSH_COMMAND", "false"),
            ("EDITOR", &editor),
        ],
    );

    open_pr_diff(&mut session);
    session
        .wait_for_screen_contains("Pull Request Diff #1", 15000)
        .expect("D should open the PR diff");
    press_keys(&mut session, b"W");
    wait_for_path(&mut session, &worktree.join("src/new.rs"));
    session
        .wait_for_screen_contains("Checked out PR #1 in", 5000)
        .expect("the worktree is announced");

    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(clone_state(&repo), before);
    assert!(
        session
            .get_cli_calls()
            .contains("gh api /repos/test-owner/test-repo/pulls/1"),
        "the PR's head commit is looked up"
    );

    session.send_input(b"\t");
    move_cursor_to(&mut session, "run();");
    press_keys(&mut session, b"o");
    wait_for_path(&mut session, &received);
    assert_eq!(
        std::fs::read_to_string(&received).unwrap(),
        format!("+2\n{}\n", worktree.join("src/app.rs").display())
    );
}

#[test]
fn gitlab_mrs_tab_adds_an_mr_worktree_without_touching_the_checkout() {
    let sandbox = Sandbox::new(false).unwrap();
    let repo = sandbox.repo_dir.clone();
    let (_base, head) = commit_pr(&repo);
    let before = clone_state(&repo);
    write_config(&sandbox, "[keybindings.mrs]\nadd_worktree = \"W\"\n");
    let worktree = worktree_beside(&repo, "repo-mr-2");
    let mut session = TestSession::launch(
        sandbox,
        40,
        140,
        &[
            ("TEST_GLAB_MR_HEAD_SHA", &head),
            ("GIT_SSH_COMMAND", "false"),
        ],
    );

    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    session
        .wait_for_screen_contains(MR_TITLE, 15000)
        .expect("MRs tab should list the fixture MR");
    press_keys(&mut session, b"W");
    wait_for_path(&mut session, &worktree.join("src/new.rs"));
    session
        .wait_for_screen_contains("Checked out MR !2 in", 5000)
        .expect("the worktree is announced");

    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(clone_state(&repo), before);
    assert!(
        session
            .get_cli_calls()
            .contains("glab mr view 2 --output json -R test-owner/test-repo"),
        "the MR's head commit is looked up"
    );
}

#[test]
fn worktree_action_moves_an_existing_mr_worktree_to_the_head() {
    let sandbox = Sandbox::new(false).unwrap();
    let repo = sandbox.repo_dir.clone();
    let (base, head) = commit_pr(&repo);
    let worktree = worktree_beside(&repo, "repo-mr-2");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            worktree.to_str().unwrap(),
            &base,
        ],
    );
    write(&worktree, "review.txt", "review notes\n");
    let before = clone_state(&repo);
    write_config(&sandbox, "[keybindings.mrs]\nadd_worktree = \"W\"\n");
    let mut session = TestSession::launch(
        sandbox,
        40,
        140,
        &[
            ("TEST_GLAB_MR_HEAD_SHA", &head),
            ("GIT_SSH_COMMAND", "false"),
        ],
    );

    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    session
        .wait_for_screen_contains(MR_TITLE, 15000)
        .expect("MRs tab should list the fixture MR");
    press_keys(&mut session, b"W");
    session
        .wait_for_screen_contains("Moved the MR !2 worktree to its head", 15000)
        .expect("the move is announced");

    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(
        std::fs::read_to_string(worktree.join("src/new.rs")).unwrap(),
        "pub fn run() {}\n"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("review.txt")).unwrap(),
        "review notes\n"
    );
    assert_eq!(clone_state(&repo), before);
}

#[test]
fn worktree_action_starts_one_checkout_while_a_press_is_still_running() {
    let sandbox = Sandbox::new(false).unwrap();
    let repo = sandbox.repo_dir.clone();
    let (_base, head) = commit_pr(&repo);
    write_config(&sandbox, "[keybindings.mrs]\nadd_worktree = \"W\"\n");
    let worktree = worktree_beside(&repo, "repo-mr-2");
    let lookup = "glab mr view 2 --output json -R test-owner/test-repo";
    let mut session = TestSession::launch(
        sandbox,
        40,
        140,
        &[
            ("TEST_GLAB_MR_HEAD_SHA", &head),
            ("GIT_SSH_COMMAND", "false"),
            ("TEST_GLAB_HANG_MATCH", "mr view 2 --output json"),
        ],
    );

    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    session
        .wait_for_screen_contains(MR_TITLE, 15000)
        .expect("MRs tab should list the fixture MR");
    let lookups_before = session.get_cli_calls().matches(lookup).count();
    press_keys(&mut session, b"W");
    session
        .wait_for_cli_call(lookup, 5000)
        .expect("the first press looks the head commit up");
    press_keys(&mut session, b"W");
    session
        .wait_for_screen_contains("Already checking out MR !2 in", 5000)
        .expect("the second press is refused while the first runs");

    assert_eq!(
        session.get_cli_calls().matches(lookup).count(),
        lookups_before + 1,
        "one head lookup for both presses"
    );
    assert!(!worktree.exists());
}

#[test]
fn worktree_action_is_unbound_until_configured() {
    let sandbox = Sandbox::new(false).unwrap();
    let repo = sandbox.repo_dir.clone();
    let (_base, head) = commit_pr(&repo);
    let worktree = worktree_beside(&repo, "repo-mr-2");
    let mut session = TestSession::launch(
        sandbox,
        40,
        140,
        &[
            ("TEST_GLAB_MR_HEAD_SHA", &head),
            ("GIT_SSH_COMMAND", "false"),
        ],
    );

    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    session
        .wait_for_screen_contains(MR_TITLE, 15000)
        .expect("MRs tab should list the fixture MR");
    press_keys(&mut session, b"W");
    session.settle(1500);

    assert!(!worktree.exists(), "no worktree without a binding");
}

#[test]
fn worktree_action_refuses_a_directory_that_is_no_worktree_of_the_checkout() {
    let sandbox = Sandbox::new(false).unwrap();
    let repo = sandbox.repo_dir.clone();
    let (_base, head) = commit_pr(&repo);
    write_config(&sandbox, "[keybindings.mrs]\nadd_worktree = \"W\"\n");
    let directory = worktree_beside(&repo, "repo-mr-2");
    write(&directory, "kept.txt", "not a worktree\n");
    let mut session = TestSession::launch(
        sandbox,
        40,
        220,
        &[
            ("TEST_GLAB_MR_HEAD_SHA", &head),
            ("GIT_SSH_COMMAND", "false"),
        ],
    );

    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    session
        .wait_for_screen_contains(MR_TITLE, 15000)
        .expect("MRs tab should list the fixture MR");
    press_keys(&mut session, b"W");
    session
        .wait_for_screen_contains("Could not check out MR !2 in a worktree:", 15000)
        .expect("the directory is refused with a toast");
    let screen = session.emulator.get_text();
    assert!(
        !screen.contains("Checking out MR !2 in"),
        "the progress notice is taken down with the failure:\n{screen}"
    );
    assert!(
        !screen.contains("Full details in the terminal log below"),
        "a refusal ran no failing command, so the toast does not point at the log:\n{screen}"
    );

    let entries: Vec<_> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["kept.txt"]);
    assert_eq!(
        std::fs::read_to_string(directory.join("kept.txt")).unwrap(),
        "not a worktree\n"
    );
}

#[test]
fn worktree_action_points_a_failed_git_call_at_the_terminal_log() {
    let sandbox = Sandbox::new(false).unwrap();
    let repo = sandbox.repo_dir.clone();
    commit_pr(&repo);
    write_config(&sandbox, "[keybindings.mrs]\nadd_worktree = \"W\"\n");
    let worktree = worktree_beside(&repo, "repo-mr-2");
    let mut session = TestSession::launch(
        sandbox,
        40,
        220,
        &[
            (
                "TEST_GLAB_MR_HEAD_SHA",
                "0123456789abcdef0123456789abcdef01234567",
            ),
            ("GIT_SSH_COMMAND", "false"),
        ],
    );

    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    session
        .wait_for_screen_contains(MR_TITLE, 15000)
        .expect("MRs tab should list the fixture MR");
    press_keys(&mut session, b"W");
    session
        .wait_for_screen_contains("Could not check out MR !2 in a worktree:", 15000)
        .expect("the failed fetch is raised with a toast");
    session
        .wait_for_screen_contains("Full details in the terminal log below", 5000)
        .expect("the fetch ran and failed, so the toast points at its log row");
    assert!(!worktree.exists(), "no worktree is added without the head");
}
