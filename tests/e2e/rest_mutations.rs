//! The REST mutations the pinned API descriptions flag, driven through the
//! app: creating a branch on either host. The mocks remember a created branch
//! (`created_branch` next to the call log), so each test also checks what the
//! user then sees.

use crate::TestSession;
use std::time::{Duration, Instant};

const ASCII_ICONS: &str = "icons = \"ascii\"\n";

/// The request bodies `gh api --input -` received, one per line.
fn request_bodies(session: &TestSession) -> String {
    session.sandbox.request_bodies().join("\n")
}

/// Waits for a branch list row naming `name`. The terminal log line of the
/// create call names the branch too, as part of the `api` command.
fn wait_for_branch_row(session: &mut TestSession, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let screen = session.emulator.get_text();
        if screen
            .lines()
            .any(|row| row.contains(name) && !row.contains(" api "))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the refetched branch list shows no row for {name}:\n{screen}"
        );
        session.settle(100);
    }
}

fn session_on_branches(is_github: bool) -> TestSession {
    let mut session = TestSession::with_config_and_args(
        is_github,
        24,
        140,
        Some(ASCII_ICONS),
        &["--tab", "branches"],
    );
    session
        .wait_for_screen_contains("feature/pagination", 30000)
        .expect("the branches are listed");
    session
}

/// Creates `name` from the highlighted branch through the Create Branch form.
fn create_branch(session: &mut TestSession, name: &str) {
    session.press_keys(b"n");
    session
        .wait_for_screen_contains("Create Branch", 5000)
        .expect("n opens the create branch form");
    session.press_keys(b"\r");
    session.press_keys(name.as_bytes());
    session.press_keys(b"\x18"); // Ctrl+X submits the form
}

#[test]
fn github_branch_create_resolves_the_base_then_creates_the_ref() {
    let mut session = session_on_branches(true);
    create_branch(&mut session, "feature/created");
    session
        .wait_for_cli_call(
            "gh api /repos/test-owner/test-repo/git/refs/heads/main\n",
            5000,
        )
        .expect("the base branch is resolved to its commit");
    session
        .wait_for_cli_call(
            "gh api -X POST --input - /repos/test-owner/test-repo/git/refs\n",
            5000,
        )
        .expect("the new ref is created");
    wait_for_branch_row(&mut session, "feature/created");
    let bodies = request_bodies(&session);
    assert!(
        bodies.contains(r#""ref":"refs/heads/feature/created""#)
            && bodies.contains(r#""sha":"a1b2c3d4e5f67890123456789012345678901234""#),
        "the ref is created at the base branch's commit:\n{bodies}"
    );
}

#[test]
fn gitlab_branch_create_sends_branch_and_ref_as_query_parameters() {
    let mut session = session_on_branches(false);
    create_branch(&mut session, "feature/created");
    session
        .wait_for_cli_call(
            "glab api -X POST /projects/test-owner%2Ftest-repo/repository/branches?branch=feature%2Fcreated&ref=main\n",
            5000,
        )
        .expect("the branch is created from the highlighted one");
    wait_for_branch_row(&mut session, "feature/created");
}
