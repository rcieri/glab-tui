//! End-to-end coverage for excluding values in a column filter.
//!
//! The mock `glab` serves `tests/fixtures/custom_command_issues.json`: #7
//! "Worktree for seven" and #8 "Worktree for eight".

use crate::TestSession;
use std::time::{Duration, Instant};

const SEVEN: &str = "Worktree for seven";
const EIGHT: &str = "Worktree for eight";

/// The screen above the Terminal pane, whose command log can echo arguments
/// back onto the screen.
fn list_pane(session: &TestSession) -> String {
    session
        .emulator
        .get_text()
        .lines()
        .take_while(|row| !row.contains(" Terminal "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn wait_for_list_pane(session: &mut TestSession, what: &str, ready: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let pane = list_pane(session);
        if ready(&pane) {
            return;
        }
        assert!(Instant::now() < deadline, "{what}:\n{pane}");
        session.settle(100);
    }
}

#[test]
fn a_saved_exclusion_hides_its_row_until_x_lifts_it() {
    let config = format!("[issues.column_exclusions]\nTitle = [\"{EIGHT}\"]\n");
    let mut session = TestSession::with_config(false, 40, 160, Some(&config));
    session
        .wait_for_screen_contains(SEVEN, 30000)
        .expect("the issue the exclusion keeps is listed");
    session.settle(300);
    assert!(!list_pane(&session).contains(EIGHT));

    // Configure View, Title column (third row).
    session.press_keys(b",jj");
    session
        .wait_for_screen_contains("Title (-1)", 5000)
        .expect("the column row counts the excluded value");
    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("Filter by Title", 5000)
        .expect("Enter on the Title column opens its value picker");
    session
        .wait_for_screen_contains("x exclude", 5000)
        .expect("the footer names the exclusion key");

    // The first value listed is the excluded one: lift it, confirm, close.
    session.press_keys(b"x\r\x1b");

    wait_for_list_pane(&mut session, "lifting the exclusion shows both", |pane| {
        pane.contains(SEVEN) && pane.contains(EIGHT) && !pane.contains("Filter by")
    });
}
