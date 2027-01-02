//! End-to-end coverage for the GitHub Projects tab: the board of the first
//! open project, moving a card, editing another field, the flat table, the
//! project picker and the missing-scope error.
//!
//! The mock `gh` serves `tests/fixtures/gh_projects.json` (project 7
//! "Roadmap Q4" with nine cards over Todo, In progress and Done, then project
//! 3 "Bug triage") and, per project number, `gh_project_<n>.json`,
//! `gh_project_<n>_fields.json` and `gh_project_<n>_items.json`. Every
//! `item-edit` answers with nothing, as `gh` does without `--format`.
//! `TEST_GH_PROJECT_SCOPE_ERROR` makes every `gh project` call fail like a
//! token without the project scopes.
//!
//! Icons are ASCII, so the Done column's check is `+`.

use crate::{Sandbox, TestSession};

const OWNER: &str = "test-owner";
const BOARD_SETTLE_MS: u64 = 400;

fn projects_session(is_github: bool, envs: &[(&str, &str)]) -> TestSession {
    let sandbox = Sandbox::new(is_github).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(
        conf_dir.join("config.toml"),
        "icons = \"ascii\"\nactive_tab = \"projects\"\n",
    )
    .unwrap();
    TestSession::launch(sandbox, 40, 160, envs)
}

fn open_board() -> TestSession {
    let mut session = projects_session(true, &[]);
    session
        .wait_for_screen_contains("#402 Rate limiter", 30000)
        .expect("the Projects tab draws the first open project's board");
    session
}

fn calls_starting_with(session: &TestSession, prefix: &str) -> Vec<String> {
    session
        .get_cli_calls()
        .lines()
        .filter(|call| call.starts_with(prefix))
        .map(str::to_string)
        .collect()
}

/// Presses `keys` one at a time, then waits until `shown` is drawn.
fn press_until_shown(session: &mut TestSession, keys: &[u8], shown: &str) {
    session.press_keys(keys);
    session
        .wait_for_screen_contains(shown, 5000)
        .unwrap_or_else(|err| panic!("the screen should show `{shown}`: {err}"));
}

#[test]
fn board_shows_status_columns_with_cards_and_their_fields() {
    let mut session = open_board();
    session
        .wait_for_screen_contains("Done", 5000)
        .expect("the last status column is drawn");
    session.settle(BOARD_SETTLE_MS);
    let screen = session.emulator.get_text();
    for expected in [
        "Roadmap Q4 \u{b7} project #7 \u{b7} view: Board \u{b7} 9 items",
        "p pick project",
        "Todo 3",
        "In progress 3",
        "Done 3",
        "#410 ANSI sanitize",
        "P1 \u{b7} @ana",
        "#381 v0.10.0 features",
        "P0 \u{b7} @rc \u{b7} 3 pts",
        "P1 \u{b7} @ana \u{b7} 5 pts",
        "+ #350 Theme loader",
        "@sam",
        "[/] column",
        "j/k card",
        "move",
        "table",
    ] {
        assert!(
            screen.contains(expected),
            "the board does not show `{expected}`:\n{screen}"
        );
    }
}

#[test]
fn board_reads_the_owners_first_project_through_four_gh_project_calls() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    let calls = session.get_cli_calls();
    let project_calls: Vec<&str> = calls
        .lines()
        .filter(|call| call.starts_with("gh project"))
        .collect();
    assert_eq!(
        project_calls[0],
        format!("gh project list --owner {OWNER} --format json --limit 100")
    );
    let mut rest: Vec<&str> = project_calls[1..].to_vec();
    rest.sort_unstable();
    assert_eq!(
        rest,
        [
            format!("gh project field-list 7 --owner {OWNER} --format json --limit 100"),
            format!("gh project item-list 7 --owner {OWNER} --format json --limit 1000"),
            format!("gh project view 7 --owner {OWNER} --format json"),
        ]
    );
}

#[test]
fn gitlab_has_no_projects_tab() {
    let mut session = projects_session(false, &[]);
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("the app lands on an available tab");
    session.settle(BOARD_SETTLE_MS);
    let screen = session.emulator.get_text();
    assert!(
        !screen.contains("Projects"),
        "GitLab shows the Projects tab:\n{screen}"
    );
}

#[test]
fn moving_a_card_sets_its_status_option_by_id() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    session.send_input(b"m");
    session
        .wait_for_screen_contains("Move #402 Rate limiter", 5000)
        .expect("m opens the move dialog of the highlighted card");
    press_until_shown(&mut session, b"\tj ", "* In progress");
    press_until_shown(&mut session, b"\t", "Enter cancel");
    press_until_shown(&mut session, b"h", "Enter move");
    session.send_input(b"\r");

    session
        .wait_for_cli_call("gh project item-edit", 10000)
        .expect("confirming runs gh project item-edit");
    assert_eq!(
        calls_starting_with(&session, "gh project item-edit"),
        [
            "gh project item-edit --id PVTI_402 --project-id PVT_roadmap --field-id PVTSSF_status --single-select-option-id opt_doing"
        ]
    );
    session
        .wait_for_cli_call_count("gh project item-list 7", 2, 10000)
        .expect("a successful move refetches the board");
}

#[test]
fn editing_a_number_field_sends_the_typed_value() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    session.send_input(b"f");
    session
        .wait_for_screen_contains("Edit Field", 5000)
        .expect("f opens the picker over the editable fields");
    session
        .wait_for_screen_contains("Estimate", 5000)
        .expect("the picker lists the number field");
    session.press_keys(b"j");
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("Set Estimate of #402 Rate limiter", 5000)
        .expect("picking a field opens its dialog");
    session.press_keys(b"8");
    session.send_input(b"\r");

    session
        .wait_for_cli_call("gh project item-edit", 10000)
        .expect("confirming runs gh project item-edit");
    assert_eq!(
        calls_starting_with(&session, "gh project item-edit"),
        [
            "gh project item-edit --id PVTI_402 --project-id PVT_roadmap --field-id PVTF_estimate --number 8"
        ]
    );
}

#[test]
fn a_field_no_card_has_set_sends_the_type_picked_for_it() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    session.send_input(b"f");
    session
        .wait_for_screen_contains("Points", 5000)
        .expect("the picker lists the field no card has set");
    session.press_keys(b"jjjj");
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("Set Points of #402 Rate limiter", 5000)
        .expect("picking Points opens its dialog");
    press_until_shown(&mut session, b"j ", "* Number");
    session.press_keys(b"\t8");
    session.send_input(b"\r");

    session
        .wait_for_cli_call("gh project item-edit", 10000)
        .expect("confirming runs gh project item-edit");
    assert_eq!(
        calls_starting_with(&session, "gh project item-edit"),
        [
            "gh project item-edit --id PVTI_402 --project-id PVT_roadmap --field-id PVTF_points --number 8"
        ]
    );
}

#[test]
fn editing_a_single_select_field_sends_the_option_id() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    session.send_input(b"f");
    session
        .wait_for_screen_contains("Edit Field", 5000)
        .expect("f opens the picker over the editable fields");
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("Set Priority of #402 Rate limiter", 5000)
        .expect("Priority is the first editable field");
    press_until_shown(&mut session, b"\tk ", "* P0");
    press_until_shown(&mut session, b"\t", "Enter cancel");
    press_until_shown(&mut session, b"h", "Enter set");
    session.send_input(b"\r");

    session
        .wait_for_cli_call("gh project item-edit", 10000)
        .expect("confirming runs gh project item-edit");
    assert_eq!(
        calls_starting_with(&session, "gh project item-edit"),
        [
            "gh project item-edit --id PVTI_402 --project-id PVT_roadmap --field-id PVTSSF_priority --single-select-option-id opt_p0"
        ]
    );
}

#[test]
fn a_date_field_refuses_text_that_is_not_a_date() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    session.send_input(b"f");
    session
        .wait_for_screen_contains("Edit Field", 5000)
        .expect("f opens the picker over the editable fields");
    session.press_keys(b"jjj");
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("Set Due of #402 Rate limiter", 5000)
        .expect("picking Due opens its dialog");
    press_until_shown(
        &mut session,
        b"\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f",
        "Type a date",
    );
    session.press_keys(b"soon");
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("soon is not a date, use YYYY-MM-DD", 5000)
        .expect("what is not a date is refused with its reason");
    session.settle(BOARD_SETTLE_MS);
    assert_eq!(
        calls_starting_with(&session, "gh project item-edit"),
        Vec::<String>::new()
    );
}

#[test]
fn the_table_view_lists_every_card_and_flips_back() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    session.send_input(b"v");
    session
        .wait_for_screen_contains("Assignees", 5000)
        .expect("v flips to the table, whose header names the fields");
    session.settle(BOARD_SETTLE_MS);
    let screen = session.emulator.get_text();
    for expected in [
        "Status",
        "Priority",
        "Estimate",
        "#339",
        "Bulk merge",
        "In progress",
        "3 pts",
    ] {
        assert!(
            screen.contains(expected),
            "the table does not show `{expected}`:\n{screen}"
        );
    }
    assert!(
        !screen.contains("[/] column"),
        "the board's keys are still shown:\n{screen}"
    );

    session.press_keys(b"v");
    session
        .wait_for_screen_contains("view: Board", 5000)
        .expect("v flips back to the board");
}

/// The line of the first screen row naming `text`.
fn row_of(screen: &str, text: &str) -> usize {
    screen
        .lines()
        .position(|line| line.contains(text))
        .unwrap_or_else(|| panic!("`{text}` is not listed:\n{screen}"))
}

#[test]
fn the_table_sorts_by_a_column_and_reverses() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    session.send_input(b"v");
    session
        .wait_for_screen_contains("Assignees", 5000)
        .expect("v flips to the table");
    session.press_keys(b">");
    session.settle(BOARD_SETTLE_MS);
    let screen = session.emulator.get_text();
    assert!(
        row_of(&screen, "#339") < row_of(&screen, "#402"),
        "sorted by ID, #339 comes before #402:\n{screen}"
    );
    assert!(
        row_of(&screen, "#402") < row_of(&screen, "#415"),
        "sorted by ID, #402 comes before #415:\n{screen}"
    );

    session.press_keys(b"=");
    session.settle(BOARD_SETTLE_MS);
    let screen = session.emulator.get_text();
    assert!(
        row_of(&screen, "#415") < row_of(&screen, "#339"),
        "reversed, #415 comes before #339:\n{screen}"
    );
}

#[test]
fn picking_another_project_shows_its_board() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    session.send_input(b"p");
    session
        .wait_for_screen_contains("#3 Bug triage (2 items)", 5000)
        .expect("p lists the owner's projects");
    session
        .wait_for_screen_contains("#7 Roadmap Q4 (9 items)", 5000)
        .expect("the shown project is listed too");
    session.press_keys(b"j");
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("#88 Crash on startup", 10000)
        .expect("the picked project's board replaces the old one");
    session.settle(BOARD_SETTLE_MS);
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("Bug triage \u{b7} project #3"),
        "the project line names the picked project:\n{screen}"
    );
    assert!(
        screen.contains("draft Flaky test"),
        "a draft card has no number:\n{screen}"
    );
    assert!(
        !screen.contains("Rate limiter"),
        "the old board is still shown:\n{screen}"
    );
    let calls = session.get_cli_calls();
    for expected in [
        format!("gh project view 3 --owner {OWNER} --format json"),
        format!("gh project field-list 3 --owner {OWNER} --format json --limit 100"),
        format!("gh project item-list 3 --owner {OWNER} --format json --limit 1000"),
    ] {
        assert!(
            calls.lines().any(|call| call == expected),
            "missing call `{expected}`:\n{calls}"
        );
    }
}

#[test]
fn board_columns_step_with_brackets_and_cards_with_j_and_k() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    session.press_keys(b"]");
    session.send_input(b"m");
    session
        .wait_for_screen_contains("Move #381 v0.10.0 features", 5000)
        .expect("] moves the cursor to the first card of the next column");
    session.press_keys(b"\x1b");
    session.settle(BOARD_SETTLE_MS);
    session.press_keys(b"j");
    session.send_input(b"m");
    session
        .wait_for_screen_contains("Move #377 Secure files", 5000)
        .expect("j moves the cursor to the next card");
}

#[test]
fn a_token_without_the_project_scope_raises_a_clear_error() {
    let mut session = projects_session(true, &[("TEST_GH_PROJECT_SCOPE_ERROR", "1")]);
    session
        .wait_for_screen_contains("gh auth refresh -s project", 30000)
        .expect("the missing scope is named with the command that adds it");
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("The GitHub token lacks the project scope (read:project)"),
        "the error does not say the scope is missing:\n{screen}"
    );
}

#[test]
fn enter_shows_the_details_of_the_highlighted_card() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("Pace the API calls.", 5000)
        .expect("Enter opens the card's body in the preview pane");
    let screen = session.emulator.get_text();
    for expected in ["test-owner/test-repo", "needs a design", "2026-12-24"] {
        assert!(
            screen.contains(expected),
            "the preview does not show `{expected}`:\n{screen}"
        );
    }
}

#[test]
fn o_opens_the_cards_issue_in_the_browser() {
    let mut session = open_board();
    session.settle(BOARD_SETTLE_MS);
    session.send_input(b"o");
    session
        .wait_for_cli_call(
            "browser https://github.com/test-owner/test-repo/issues/402\n",
            10000,
        )
        .unwrap_or_else(|err| panic!("o should open the issue's page: {err}"));
}
