//! End-to-end coverage for the lock dialog (`L`) of issues and MRs/PRs: the
//! reason, comment and host picked in the dialog are the calls that run.
//!
//! The mock `gh` finds #7 and #11 locked when `TEST_GH_LOCKED_NUMBERS` names
//! them, the mock `glab` marks the iid in `TEST_GLAB_LOCKED_IID` as a locked
//! discussion.

use crate::{Sandbox, TestSession};

const ASCII_ICONS: &str = "icons = \"ascii\"\n";
const REPO: &str = "test-owner/test-repo";

/// Launches on `is_github`'s fixture repository with `envs` for the CLI
/// mocks, goes to the Issues tab or, with `on_mrs`, the MRs/PRs tab, waits
/// for `row_title` to be listed and opens the dialog titled `dialog_title`.
fn open_lock_dialog(
    is_github: bool,
    on_mrs: bool,
    envs: &[(&str, &str)],
    row_title: &str,
    dialog_title: &str,
) -> TestSession {
    let sandbox = Sandbox::new(is_github).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(conf_dir.join("config.toml"), ASCII_ICONS).unwrap();
    let mut session = TestSession::launch(sandbox, 40, 160, envs);
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    if on_mrs {
        session.send_input(b"l");
    }
    session
        .wait_for_screen_contains(row_title, 15000)
        .expect("the tab should list the fixture row");
    session.send_input(b"L");
    session
        .wait_for_screen_contains(dialog_title, 15000)
        .expect("L should open the lock dialog of the highlighted row");
    session
}

/// The tab's list fetches logged so far: `<cli> <noun> list` calls, leaving
/// out GitHub's `--search is:locked` lookups that run beside each of them.
fn list_fetches(session: &TestSession, list_call: &str) -> usize {
    session
        .get_cli_calls()
        .lines()
        .filter(|call| call.starts_with(list_call) && !call.contains(" --search "))
        .count()
}

/// Confirms the dialog and returns every call that starts with one of
/// `prefixes`, in the order they ran, once `last_call` has run and the tab's
/// list has been refetched. The refetch starts only after the mutation's
/// last call has returned, so no call the mutation makes can still follow.
fn confirmed_calls(session: &mut TestSession, last_call: &str, prefixes: &[&str]) -> Vec<String> {
    let noun_call: Vec<&str> = last_call.split(' ').take(2).collect();
    let list_call = format!("{} list", noun_call.join(" "));
    let fetched = list_fetches(session, &list_call);
    session.send_input(b"\r");
    session
        .wait_for_cli_call(last_call, 10000)
        .expect("confirming should run the lock");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while list_fetches(session, &list_call) <= fetched {
        assert!(
            std::time::Instant::now() < deadline,
            "the lock should be followed by a refetch of `{list_call}`, calls:\n{}",
            session.get_cli_calls()
        );
        session.settle(10);
    }
    session
        .get_cli_calls()
        .lines()
        .filter(|call| prefixes.iter().any(|prefix| call.starts_with(prefix)))
        .map(str::to_string)
        .collect()
}

/// Moves with `keys` to the closing comment and types `comment` into it.
fn type_comment(session: &mut TestSession, keys: &[u8], comment: &str) {
    session.press_keys(keys);
    session.send_input(comment.as_bytes());
    session
        .wait_for_screen_contains(comment, 5000)
        .expect("the comment is drawn as typed");
}

#[test]
fn github_lock_locks_an_issue_with_the_picked_reason_then_posts_the_comment() {
    let mut session = open_lock_dialog(true, false, &[], "Crash on startup", "Lock #7");
    for reason in ["No reason", "Off-topic", "Resolved", "Spam", "Too heated"] {
        session
            .wait_for_screen_contains(reason, 5000)
            .unwrap_or_else(|err| panic!("the dialog should offer `{reason}`: {err}"));
    }
    session.press_keys(b"\tll ");
    type_comment(&mut session, b"\t\t", "Fixed upstream");

    assert_eq!(
        confirmed_calls(
            &mut session,
            "gh issue comment",
            &["gh issue comment", "gh issue lock"]
        ),
        [
            format!("gh issue lock 7 -R {REPO} --reason resolved"),
            format!("gh issue comment 7 -R {REPO} --body Fixed upstream"),
        ]
    );
}

#[test]
fn github_lock_without_input_sends_no_reason_and_no_comment() {
    let mut session = open_lock_dialog(true, false, &[], "Crash on startup", "Lock #7");

    assert_eq!(
        confirmed_calls(
            &mut session,
            "gh issue lock",
            &["gh issue comment", "gh issue lock"]
        ),
        [format!("gh issue lock 7 -R {REPO}")]
    );
}

#[test]
fn github_lock_of_a_pull_request_uses_the_pr_commands() {
    let mut session = open_lock_dialog(true, true, &[], "Stack top", "Lock #11");
    session.press_keys(b"\tlll \t\t\th");

    assert_eq!(
        confirmed_calls(&mut session, "gh pr lock", &["gh pr comment", "gh pr lock"]),
        [format!("gh pr lock 11 -R {REPO} --reason spam")]
    );
}

/// The `is:locked` lookup stands in for a lock field in a list cut to the
/// newest `--limit` rows, so it must cut the same way: in search's default
/// best-match order a listed locked row can fall outside it.
#[test]
fn github_locked_lookups_sort_newest_first_like_the_lists() {
    let mut session = TestSession::with_config(true, 40, 160, Some(ASCII_ICONS));
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    for noun in ["issue", "pr"] {
        let lookup = format!("gh {noun} list --search ");
        session
            .wait_for_cli_call(&lookup, 15000)
            .unwrap_or_else(|err| panic!("the {noun} list should look up locked rows: {err}"));
        let calls = session.get_cli_calls();
        let call = calls
            .lines()
            .find(|call| call.starts_with(&lookup))
            .expect("the lookup was logged");
        assert!(
            call.starts_with(&format!(
                "{lookup}is:locked sort:created-desc --json number "
            )),
            "{call}"
        );
    }
}

#[test]
fn github_dialog_reads_unlock_for_a_locked_issue_and_unlocks_it() {
    let mut session = open_lock_dialog(
        true,
        false,
        &[("TEST_GH_LOCKED_NUMBERS", "7")],
        "Crash on startup",
        "Unlock #7",
    );

    assert_eq!(
        confirmed_calls(&mut session, "gh issue unlock", &["gh issue unlock"]),
        [format!("gh issue unlock 7 -R {REPO}")]
    );
}

#[test]
fn github_dialog_reads_unlock_for_a_locked_pull_request_and_unlocks_it() {
    let mut session = open_lock_dialog(
        true,
        true,
        &[("TEST_GH_LOCKED_NUMBERS", "11")],
        "Stack top",
        "Unlock #11",
    );

    assert_eq!(
        confirmed_calls(&mut session, "gh pr unlock", &["gh pr unlock"]),
        [format!("gh pr unlock 11 -R {REPO}")]
    );
}

#[test]
fn gitlab_lock_locks_an_issue_without_a_reason_then_posts_the_comment() {
    let mut session = open_lock_dialog(false, false, &[], "Worktree for seven", "Lock #7");
    session
        .wait_for_screen_without("Reason", 1000)
        .expect("GitLab records no lock reason");
    type_comment(&mut session, b"\t\t", "Fixed upstream");

    assert_eq!(
        confirmed_calls(
            &mut session,
            "glab issue note",
            &["glab issue note", "glab issue update"]
        ),
        [
            format!("glab issue update 7 --lock-discussion -R {REPO}"),
            format!("glab issue note 7 -m Fixed upstream -R {REPO}"),
        ]
    );
}

#[test]
fn gitlab_lock_of_a_merge_request_also_closes_it_when_asked() {
    let mut session = open_lock_dialog(
        false,
        true,
        &[],
        "Feature: Add pagination support",
        "Lock !2",
    );
    session.press_keys(b"\t ");
    session
        .wait_for_screen_contains("+ Also close the MR", 5000)
        .expect("the close option is ticked");
    type_comment(&mut session, b"\t", "Superseded");

    assert_eq!(
        confirmed_calls(
            &mut session,
            "glab mr close",
            &["glab mr note", "glab mr update", "glab mr close"]
        ),
        [
            format!("glab mr update 2 --lock-discussion -R {REPO}"),
            format!("glab mr note create 2 -m Superseded -R {REPO}"),
            format!("glab mr close 2 -R {REPO}"),
        ]
    );
}

#[test]
fn gitlab_lock_whose_close_fails_still_refetches_the_locked_merge_request() {
    let mut session = open_lock_dialog(
        false,
        true,
        &[("TEST_GLAB_FAIL_MATCH", "mr close")],
        "Feature: Add pagination support",
        "Lock !2",
    );
    session.press_keys(b"\t ");
    session
        .wait_for_screen_contains("+ Also close the MR", 5000)
        .expect("the close option is ticked");
    session.press_keys(b"\t");

    assert_eq!(
        confirmed_calls(
            &mut session,
            "glab mr close",
            &["glab mr update", "glab mr close"]
        ),
        [
            format!("glab mr update 2 --lock-discussion -R {REPO}"),
            format!("glab mr close 2 -R {REPO}"),
        ]
    );
}

#[test]
fn gitlab_dialog_reads_unlock_for_a_locked_issue_and_unlocks_it() {
    let mut session = open_lock_dialog(
        false,
        false,
        &[("TEST_GLAB_LOCKED_IID", "7")],
        "Worktree for seven",
        "Unlock #7",
    );

    assert_eq!(
        confirmed_calls(&mut session, "glab issue update", &["glab issue update"]),
        [format!("glab issue update 7 --unlock-discussion -R {REPO}")]
    );
}

#[test]
fn gitlab_dialog_reads_unlock_for_a_locked_merge_request_and_unlocks_it() {
    let mut session = open_lock_dialog(
        false,
        true,
        &[("TEST_GLAB_LOCKED_IID", "2")],
        "Feature: Add pagination support",
        "Unlock !2",
    );

    assert_eq!(
        confirmed_calls(&mut session, "glab mr update", &["glab mr update"]),
        [format!("glab mr update 2 --unlock-discussion -R {REPO}")]
    );
}
