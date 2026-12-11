//! End-to-end coverage for the thread keys of the diff view: `}` / `{` step
//! between threads, `x` resolves, `X` reopens and `R` replies, on the thread
//! under the cursor.
//!
//! On GitLab the anchored thread of `mr_notes.json` (`disc-anchored`, two
//! notes on `src/lib.rs:3`) is the one acted on. The mock `glab` serves it
//! resolved once `mr note resolve` ran, and unresolved again after `mr note
//! reopen`. On GitHub the PR's threads sit in order of their anchor: `203`
//! (resolved, removed line 2), then `201` and `205` (open, both on line 3).
//! Each is resolved through the GraphQL mutations, keyed by the thread node
//! id the `reviewThreads` query printed (`gh_review_threads.json`).

use crate::TestSession;
use std::time::{Duration, Instant};

const CURSOR_MARKER: &str = "❯";
const MR_TITLE: &str = "Feature: Add pagination support";

fn open_diff_view(mut session: TestSession, title: &str, header: &str) -> TestSession {
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app should reach the Issues tab");
    session.send_input(b"l");
    session
        .wait_for_screen_contains(title, 15000)
        .expect("the MRs tab should list the fixture MR");
    session.send_input(b"D");
    session
        .wait_for_screen_contains(header, 15000)
        .expect("D should open the diff");
    session
}

fn gitlab_diff(extra: &[(&str, &str)]) -> TestSession {
    open_diff_view(
        TestSession::with_envs(false, 40, 140, extra),
        MR_TITLE,
        "Merge Request Diff #2",
    )
}

fn github_diff(extra: &[(&str, &str)]) -> TestSession {
    open_diff_view(
        TestSession::with_envs(true, 40, 140, extra),
        "Stack top",
        "Pull Request Diff #11",
    )
}

/// Feeds pending output to the emulator until a screen row satisfies
/// `matches`: a frame reaches the PTY in several reads, so the cells of one
/// row may land after those of another.
fn wait_for_row(
    session: &mut TestSession,
    matches: impl Fn(&str) -> bool,
    timeout_ms: u64,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        session.settle(10);
        let screen = session.emulator.get_text();
        if screen.lines().any(&matches) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("no matching row. Current screen:\n{screen}"));
        }
    }
}

/// Steps to the anchored GitLab thread, which is the only one in the diff.
fn step_to_gitlab_thread(session: &mut TestSession) {
    session.press_keys(b"}");
    wait_for_row(
        session,
        |row| row.contains(CURSOR_MARKER) && row.contains("anchored_call();"),
        5000,
    )
    .expect("} should put the cursor on the thread's line");
    for open in [
        "· unresolved",
        "Anchored question on this call.",
        "x resolve  R reply  t collapse",
    ] {
        session
            .wait_for_screen_contains(open, 5000)
            .unwrap_or_else(|e| panic!("an unresolved thread shows {open:?}: {e}"));
    }
}

#[test]
fn test_x_resolves_the_thread_and_x_reopens_it_on_gitlab() {
    const DIFF_CALL: &str = "glab mr diff 2 -R test-owner/test-repo";
    let mut session = gitlab_diff(&[]);
    step_to_gitlab_thread(&mut session);
    let diff_fetches = session.get_cli_calls().matches(DIFF_CALL).count();

    session.press_keys(b"x");
    session
        .wait_for_cli_call(
            "glab mr note resolve 2 disc-anchored -R test-owner/test-repo",
            5000,
        )
        .expect("x should resolve the discussion through glab");
    session
        .wait_for_screen_contains("· resolved · 2 notes · X reopen  t expand", 5000)
        .expect("a resolved thread collapses to one line that names its reopen key");
    session
        .wait_for_screen_without("Anchored question on this call.", 5000)
        .expect("the collapsed thread hides its notes");
    session
        .wait_for_cli_call_count(DIFF_CALL, diff_fetches + 1, 5000)
        .expect("the accepted resolve refetches the diff, so it is no longer in flight");

    session.press_keys(b"X");
    session
        .wait_for_cli_call(
            "glab mr note reopen 2 disc-anchored -R test-owner/test-repo",
            5000,
        )
        .expect("X should reopen the discussion through glab");
    session
        .wait_for_screen_contains("x resolve  R reply  t collapse", 5000)
        .expect("a reopened thread is open again, still on the cursor's row");
}

#[test]
fn test_a_resolved_thread_shows_its_notes_again_with_t() {
    let mut session = gitlab_diff(&[]);
    step_to_gitlab_thread(&mut session);
    session.press_keys(b"x");
    session
        .wait_for_screen_contains("· resolved · 2 notes", 5000)
        .expect("the thread collapses once resolved");

    session.press_keys(b"t");

    session
        .wait_for_screen_contains("X reopen  R reply  t collapse", 5000)
        .expect("t expands a resolved thread");
    session
        .wait_for_screen_contains("Anchored question on this call.", 5000)
        .expect("an expanded resolved thread shows its notes");
}

#[test]
fn test_the_thread_resolves_at_once_while_glab_is_still_answering() {
    let mut session = gitlab_diff(&[("TEST_GLAB_HANG_MATCH", "mr note resolve")]);
    step_to_gitlab_thread(&mut session);

    session.press_keys(b"x");

    session
        .wait_for_screen_contains("· resolved · 2 notes · X reopen", 5000)
        .expect("the thread flips before glab answered");
}

#[test]
fn test_a_reopen_while_the_resolve_is_in_flight_is_refused() {
    let mut session = gitlab_diff(&[("TEST_GLAB_HANG_MATCH", "mr note resolve")]);
    step_to_gitlab_thread(&mut session);
    session.press_keys(b"x");
    session
        .wait_for_screen_contains("· resolved · 2 notes · X reopen", 5000)
        .expect("the thread flips before glab answered");

    session.press_keys(b"X");

    session
        .wait_for_screen_contains("Thread is still being updated.", 5000)
        .expect("a second key on a thread in flight is refused");
    assert!(
        !session.get_cli_calls().contains("mr note reopen"),
        "no reopen races the resolve still in flight"
    );
}

#[test]
fn test_a_failed_resolve_puts_the_thread_back_and_raises_one_error() {
    let mut session = gitlab_diff(&[("TEST_GLAB_FAIL_MATCH", "mr note resolve")]);
    step_to_gitlab_thread(&mut session);

    session.press_keys(b"x");

    session
        .wait_for_screen_contains("404 Not Found", 5000)
        .expect("the failure is reported");
    session
        .wait_for_screen_contains("x resolve  R reply  t collapse", 5000)
        .expect("the thread is open again");
    session
        .wait_for_screen_without("· resolved ·", 5000)
        .expect("the thread is no longer shown resolved");
    session
        .wait_for_screen_contains("· unresolved", 5000)
        .expect("the thread is back in its prior state");
}

#[test]
fn test_r_replies_to_the_thread_under_the_cursor() {
    let mut session = gitlab_diff(&[]);
    step_to_gitlab_thread(&mut session);

    session.press_keys(b"R");
    session
        .wait_for_screen_contains("Reply to @reviewer-user", 5000)
        .expect("R should open the reply box");
    session.press_keys(b"Thanks");
    session.send_input(b"\r");

    session
        .wait_for_cli_call(
            "glab mr note create 2 -R test-owner/test-repo --reply disc-anchored -m Thanks",
            5000,
        )
        .expect("the reply goes to the thread's discussion");
}

#[test]
fn test_a_thread_key_with_the_file_tree_focused_says_how_to_focus_the_diff() {
    let mut session = gitlab_diff(&[]);

    session.press_keys(b"x");

    session
        .wait_for_screen_contains("before pressing `x` on a line.", 5000)
        .expect("x with the tree focused names the keys that focus the diff");
    assert!(
        !session.get_cli_calls().contains("mr note resolve"),
        "nothing is resolved"
    );
}

#[test]
fn test_thread_keys_resolve_and_reopen_threads_through_graphql_on_github() {
    let mut session = github_diff(&[]);

    // The first thread is the resolved one on the removed line.
    session.press_keys(b"}");
    session
        .wait_for_screen_contains("· resolved · 2 notes · X reopen  t expand", 5000)
        .expect("a resolved thread is collapsed");
    session.press_keys(b"X");
    session
        .wait_for_cli_call(
            "gh api graphql -f query=mutation($thread:ID!){unresolveReviewThread(input:{threadId:$thread}){thread{id isResolved}}} -f thread=PRRT_thread_203",
            5000,
        )
        .expect("X should reopen the review thread through GraphQL");

    // Then the two open threads on the added line, one after the other.
    session.press_keys(b"}");
    session.press_keys(b"x");
    session
        .wait_for_cli_call(
            "gh api graphql -f query=mutation($thread:ID!){resolveReviewThread(input:{threadId:$thread}){thread{id isResolved}}} -f thread=PRRT_thread_201",
            5000,
        )
        .expect("x should resolve the first open thread through GraphQL");

    session.press_keys(b"}");
    session.press_keys(b"x");
    session
        .wait_for_cli_call("-f thread=PRRT_thread_205", 5000)
        .expect("} steps to the second thread of the same line, and x resolves that one");
}

#[test]
fn test_a_failed_reopen_puts_the_github_thread_back_in_its_resolved_state() {
    let mut session = github_diff(&[("TEST_GH_FAIL_MATCH", "resolveReviewThread")]);
    session.press_keys(b"}");
    session
        .wait_for_screen_contains("· resolved · 2 notes · X reopen  t expand", 5000)
        .expect("a resolved thread is collapsed");

    session.press_keys(b"X");

    session
        .wait_for_screen_contains("404: Not Found", 5000)
        .expect("the failure is reported");
    session
        .wait_for_screen_contains("· resolved · 2 notes · X reopen  t expand", 5000)
        .expect("the thread is collapsed again");
}
