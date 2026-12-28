//! End-to-end coverage for the Issues tab's type, severity, weight and epic:
//! the columns, the `type:` `sev:` `epic:` search qualifiers, the epic tree
//! behind `E`, and the edit menu behind `T` with the exact `glab` / `gh` calls
//! it leads to, on both hosts.
//!
//! `classified_issues.json` (served for `glab issue list` through
//! `TEST_GLAB_ISSUES`) lists incident #118 (S1, weight 5, epic &12), issue
//! #121 (epic &12), task #124 (epic &15), issue #125 and incident #126 without
//! a severity. `gh_issues_classified.json` (`TEST_GH_ISSUES`) lists incident #7
//! (S1, parent #3), task #8, #9 without a type and #10 whose `type::task` label
//! stands in for one.

use crate::TestSession;
use crate::cli_contract::recorded_calls;

const GITLAB_COLUMNS: &str = "icons = \"ascii\"\n[issues]\n\
    columns = [\"ID\", \"State\", \"Type\", \"Severity\", \"Title\", \"Epic\", \"Weight\"]\n";
const GITHUB_COLUMNS: &str = "icons = \"ascii\"\n[issues]\n\
    columns = [\"ID\", \"State\", \"Type\", \"Severity\", \"Title\", \"Epic\"]\n";

fn launch(
    is_github: bool,
    config: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    ready: &str,
) -> TestSession {
    let sandbox = crate::Sandbox::new(is_github).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(conf_dir.join("config.toml"), config).unwrap();
    let mut session = TestSession::launch_with_args(sandbox, 40, 180, args, envs);
    session
        .wait_for_screen_contains(ready, 30000)
        .unwrap_or_else(|e| panic!("{ready} is listed: {e}"));
    session
}

fn gitlab_issues() -> TestSession {
    launch(
        false,
        GITLAB_COLUMNS,
        &[],
        &[("TEST_GLAB_ISSUES", "classified_issues.json")],
        "Pager noise at night",
    )
}

fn github_issues(extra: &[(&str, &str)]) -> TestSession {
    let mut envs = vec![("TEST_GH_ISSUES", "gh_issues_classified.json")];
    envs.extend_from_slice(extra);
    launch(true, GITHUB_COLUMNS, &[], &envs, "Chore tracked by label")
}

/// The screen row that shows `title`, its cells one space apart.
fn row_in(screen: &str, title: &str) -> Option<String> {
    screen
        .lines()
        .find(|line| line.contains(title))
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Feeds output until `ready` holds for the screen. A frame can reach the
/// PTY in several reads, so the cells a test asserts are waited for, not
/// assumed from the one it saw first.
fn wait_until(session: &mut TestSession, what: &str, ready: impl Fn(&str) -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        session.settle(20);
        let screen = session.emulator.get_text();
        if ready(&screen) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timeout waiting for {what}. Current screen:\n{screen}"
        );
    }
}

/// Waits for the row showing `title` to hold `expected` (cells one space apart).
fn wait_for_row(session: &mut TestSession, title: &str, expected: &str) {
    wait_until(session, &format!("{title} to read {expected}"), |screen| {
        row_in(screen, title).is_some_and(|row| row.contains(expected))
    });
}

fn search(session: &mut TestSession, query: &str) {
    session.press_keys(b"/");
    session.press_keys(b"\x15");
    session.press_keys(query.as_bytes());
    session.press_keys(b"\r");
    session.settle(300);
}

/// Every call a mock recorded, once the records have stopped changing: the
/// call log names a call before its record is complete.
fn recorded_argv(session: &TestSession) -> Vec<Vec<String>> {
    crate::cli_contract::wait_for_recorded_calls(
        &session.sandbox.log_path,
        std::time::Duration::from_secs(2),
    );
    recorded_calls(&session.sandbox.log_path)
        .into_iter()
        .map(|call| call.argv)
        .collect()
}

fn calls_starting_with(session: &TestSession, program: &str, words: &[&str]) -> Vec<Vec<String>> {
    recorded_argv(session)
        .into_iter()
        .filter(|argv| {
            argv.first().map(String::as_str) == Some(program)
                && argv[1..]
                    .iter()
                    .map(String::as_str)
                    .take(words.len())
                    .eq(words.iter().copied())
        })
        .collect()
}

fn calls_containing(session: &TestSession, program: &str, needle: &str) -> Vec<Vec<String>> {
    recorded_argv(session)
        .into_iter()
        .filter(|argv| {
            argv.first().map(String::as_str) == Some(program)
                && argv.iter().any(|word| word.contains(needle))
        })
        .collect()
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| word.to_string()).collect()
}

#[test]
fn gitlab_lists_type_severity_weight_and_epic_in_their_columns() {
    let mut session = gitlab_issues();

    wait_for_row(
        &mut session,
        "Login loop on expired token",
        "#118 o OPEN ! incident S1 Login loop on expired token &12 Auth hardening 5",
    );
    wait_for_row(
        &mut session,
        "Pager noise at night",
        "#126 o OPEN ! incident S? Pager noise at night — —",
    );
    wait_for_row(
        &mut session,
        "Theme loader ignores overrides",
        "#125 o OPEN o issue — Theme loader ignores overrides — —",
    );
    wait_for_row(
        &mut session,
        "Write merge overlay keys doc",
        "#124 o OPEN ^ task — Write merge overlay keys doc &15 Docs 2",
    );
}

#[test]
fn gitlab_search_qualifiers_narrow_the_list_by_type_severity_and_epic() {
    let mut session = gitlab_issues();

    search(&mut session, "type:incident");
    session
        .wait_for_screen_without("Theme loader ignores overrides", 5000)
        .expect("type:incident hides the plain issue");
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("Login loop") && screen.contains("Pager noise"),
        "{screen}"
    );

    search(&mut session, "sev:s1");
    session
        .wait_for_screen_without("Pager noise at night", 5000)
        .expect("sev:s1 leaves the S1 incident");
    assert!(session.emulator.get_text().contains("Login loop"));

    search(&mut session, "epic:docs");
    session
        .wait_for_screen_without("Login loop on expired token", 5000)
        .expect("epic:docs leaves the issue of that epic");
    assert!(
        session
            .emulator
            .get_text()
            .contains("Write merge overlay keys doc")
    );
}

#[test]
fn gitlab_epic_key_groups_the_issues_under_their_epics_and_toggles_back() {
    let mut session = gitlab_issues();

    session.press_keys(b"E");
    let in_tree_order = |screen: &str| {
        let order = [
            "&12 Auth hardening (2)",
            "Login loop",
            "Rate limiter",
            "&15 Docs (1)",
            "Write merge overlay",
            "No epic (2)",
            "Theme loader",
        ];
        let positions: Vec<Option<usize>> =
            order.iter().map(|needle| screen.find(needle)).collect();
        positions.iter().all(Option::is_some) && positions.windows(2).all(|pair| pair[0] < pair[1])
    };
    wait_until(&mut session, "the epic tree in order", in_tree_order);

    session.press_keys(b"E");
    session
        .wait_for_screen_without("No epic (2)", 5000)
        .expect("E again returns to the flat table");
}

#[test]
fn gitlab_group_scope_lists_the_classification_of_each_issue() {
    let mut session = launch(
        false,
        GITLAB_COLUMNS,
        &["-g", "test-group"],
        &[("TEST_GLAB_GROUP_ISSUES", "group_issues_classified.json")],
        "Beta crash",
    );

    wait_for_row(
        &mut session,
        "Alpha crash",
        "#5 o OPEN ! incident S2 Alpha crash &12 Auth hardening 3",
    );
    wait_for_row(
        &mut session,
        "Beta crash",
        "#6 o OPEN o issue — Beta crash — —",
    );
}

#[test]
fn gitlab_edit_menu_sets_type_severity_weight_and_epic() {
    let mut session = gitlab_issues();
    session.press_keys(b"j");

    session.press_keys(b"T");
    session
        .wait_for_screen_contains("Edit Issue #121", 5000)
        .expect("T opens the edit menu");
    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("Select Type", 5000)
        .expect("T lands on the Type row");
    session
        .wait_for_screen_contains("incident", 5000)
        .expect("the selector lists the GitLab types");
    session.press_keys(b"j\r");
    session
        .wait_for_screen_without("Select Type", 5000)
        .expect("Enter picks the type");

    session.press_keys(b"j\r");
    session
        .wait_for_screen_contains("Select Severity", 5000)
        .expect("the Severity row opens its selector");
    session.press_keys(b"kkkk\r");
    session
        .wait_for_screen_without("Select Severity", 5000)
        .expect("Enter picks the severity");

    session.press_keys(b"j\r");
    session
        .wait_for_screen_contains("Edit Weight", 5000)
        .expect("the Weight row asks for a number");
    session.press_keys(b"3\r");
    session
        .wait_for_screen_without("Edit Weight", 5000)
        .expect("Enter keeps the weight");

    session.press_keys(b"j\r");
    session
        .wait_for_screen_contains("&15 Docs", 5000)
        .expect("the Epic selector lists the group's epics");
    session.press_keys(b"j\r");
    session
        .wait_for_screen_without("Select Epic", 5000)
        .expect("Enter picks the epic");

    session.press_keys(b"\x18"); // Ctrl+x
    session
        .wait_for_cli_call("-X PUT", 5000)
        .expect("the edit menu submits the classification");

    assert_eq!(
        calls_containing(&session, "glab", "/epics"),
        [args(&[
            "glab",
            "api",
            "groups/test-owner/epics?state=opened&include_ancestor_groups=true&per_page=100"
        ])]
    );
    assert_eq!(
        calls_starting_with(&session, "glab", &["issue", "update"]),
        [args(&[
            "glab",
            "issue",
            "update",
            "121",
            "-R",
            "test-owner/test-repo",
            "--weight",
            "3"
        ])]
    );
    assert_eq!(
        calls_starting_with(&session, "glab", &["api", "-X", "PUT"]),
        [args(&[
            "glab",
            "api",
            "-X",
            "PUT",
            "--input",
            "-",
            "projects/test-owner%2Ftest-repo/issues/121"
        ])]
    );
    let bodies = session.sandbox.request_bodies();
    let body: serde_json::Value =
        serde_json::from_str(bodies.last().expect("a request body")).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "issue_type": "incident", "severity": "critical", "epic_id": 40 })
    );
}

#[test]
fn gitlab_edit_menu_clears_the_weight() {
    let mut session = gitlab_issues();
    session.press_keys(b"T");
    session
        .wait_for_screen_contains("Edit Issue #118", 5000)
        .expect("T opens the edit menu");

    session.press_keys(b"jj\r");
    session
        .wait_for_screen_contains("Edit Weight", 5000)
        .expect("the Weight row asks for a number");
    session.press_keys(b"\x7f\x7f\r");
    session
        .wait_for_screen_without("Edit Weight", 5000)
        .expect("Enter keeps the emptied weight");
    session.press_keys(b"\x18"); // Ctrl+x
    session
        .wait_for_cli_call("-X PUT", 5000)
        .expect("the edit menu submits the cleared weight");

    assert!(calls_starting_with(&session, "glab", &["issue", "update"]).is_empty());
    let bodies = session.sandbox.request_bodies();
    let body: serde_json::Value =
        serde_json::from_str(bodies.last().expect("a request body")).unwrap();
    assert_eq!(body, serde_json::json!({ "weight": null }));
}

#[test]
fn gitlab_reopening_the_type_row_keeps_the_type_picked_before() {
    let mut session = gitlab_issues();
    session.press_keys(b"j");
    session.press_keys(b"T");
    session
        .wait_for_screen_contains("Edit Issue #121", 5000)
        .expect("T opens the edit menu");
    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("incident", 5000)
        .expect("the selector lists the GitLab types");
    session.press_keys(b"j\r");
    session
        .wait_for_screen_without("Select Type", 5000)
        .expect("Enter picks the type");

    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("test_case", 5000)
        .expect("the reopened selector lists the GitLab types");
    session.press_keys(b"\r");
    session
        .wait_for_screen_without("Select Type", 5000)
        .expect("Enter keeps the highlighted type");

    session.press_keys(b"j\r");
    session
        .wait_for_screen_contains("Select Severity", 5000)
        .expect("the Severity row opens its selector");
    session.press_keys(b"kkkk\r");
    session
        .wait_for_screen_without("Select Severity", 5000)
        .expect("Enter picks the severity");
    session.press_keys(b"\x18"); // Ctrl+x
    session
        .wait_for_cli_call("-X PUT", 5000)
        .expect("the edit menu submits the classification");

    let bodies = session.sandbox.request_bodies();
    let body: serde_json::Value =
        serde_json::from_str(bodies.last().expect("a request body")).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "issue_type": "incident", "severity": "critical" })
    );
}

#[test]
fn gitlab_refuses_a_severity_on_an_issue_that_is_no_incident() {
    let mut session = gitlab_issues();
    session.press_keys(b"j");
    session.press_keys(b"T");
    session
        .wait_for_screen_contains("Edit Issue #121", 5000)
        .expect("T opens the edit menu");

    session.press_keys(b"j\r");
    session
        .wait_for_screen_contains("Select Severity", 5000)
        .expect("the Severity row opens its selector");
    session.press_keys(b"kkkk\r");
    session
        .wait_for_screen_without("Select Severity", 5000)
        .expect("Enter picks the severity");
    session.press_keys(b"\x18");

    session
        .wait_for_screen_contains("GitLab sets a severity on incidents only", 5000)
        .expect("the menu names why it was not submitted");
    assert!(calls_starting_with(&session, "glab", &["issue", "update"]).is_empty());
    assert!(calls_starting_with(&session, "glab", &["api", "-X", "PUT"]).is_empty());
}

#[test]
fn github_lists_issue_type_severity_label_and_parent_in_their_columns() {
    let mut session = github_issues(&[]);

    wait_for_row(
        &mut session,
        "Login loop on expired token",
        "#7 o OPEN ! Incident S1 Login loop on expired token #3 Reliability",
    );
    wait_for_row(
        &mut session,
        "Write merge overlay keys doc",
        "#8 o OPEN ^ Task — Write merge overlay keys doc —",
    );
    wait_for_row(
        &mut session,
        "Chore tracked by label",
        "#10 o OPEN ^ task — Chore tracked by label —",
    );
    wait_for_row(
        &mut session,
        "Theme loader ignores overrides",
        "#9 o OPEN — — Theme loader ignores overrides —",
    );
}

#[test]
fn github_epic_key_groups_the_issues_under_their_parent_issue() {
    let mut session = github_issues(&[]);

    session.press_keys(b"E");

    wait_until(&mut session, "the parent issue tree", |screen| {
        screen.contains("#3 Reliability (1)") && screen.contains("No epic (3)")
    });
}

#[test]
fn github_search_qualifiers_find_the_type_and_severity_of_an_issue() {
    let mut session = github_issues(&[]);

    search(&mut session, "type:task sev:none");
    session
        .wait_for_screen_without("Login loop on expired token", 5000)
        .expect("the incident is not a task");

    let screen = session.emulator.get_text();
    assert!(screen.contains("Write merge overlay keys doc"), "{screen}");
    assert!(screen.contains("Chore tracked by label"), "{screen}");
    assert!(!screen.contains("Theme loader"), "{screen}");
}

#[test]
fn github_edit_menu_sets_type_severity_label_and_parent() {
    let mut session = github_issues(&[]);
    session.press_keys(b"j");

    session.press_keys(b"T");
    session
        .wait_for_screen_contains("Edit Issue #8", 5000)
        .expect("T opens the edit menu");
    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("Feature", 5000)
        .expect("the selector lists the repository's Issue Types");
    session.press_keys(b"j\r");
    session
        .wait_for_screen_without("Select Type", 5000)
        .expect("Enter picks the type");

    session.press_keys(b"j\r");
    session
        .wait_for_screen_contains("Select Severity", 5000)
        .expect("the Severity row opens its selector");
    session.press_keys(b"kkk\r");
    session
        .wait_for_screen_without("Select Severity", 5000)
        .expect("Enter picks the severity");

    session.press_keys(b"j\r");
    session
        .wait_for_screen_contains("Select Epic", 5000)
        .expect("the Epic row opens its selector");
    session
        .wait_for_screen_contains("#7 Login loop", 5000)
        .expect("the selector lists the open issues");
    session.press_keys(b"j\r");
    session
        .wait_for_screen_without("Select Epic", 5000)
        .expect("Enter picks the parent");

    session.press_keys(b"\x18");
    session
        .wait_for_cli_call("gh issue edit", 5000)
        .expect("the edit menu submits");

    assert_eq!(
        calls_containing(&session, "gh", "--search"),
        [args(&[
            "gh",
            "label",
            "list",
            "--json",
            "name",
            "-R",
            "test-owner/test-repo",
            "--search",
            "severity::S2",
            "--limit",
            "100"
        ])]
    );
    assert_eq!(
        calls_starting_with(&session, "gh", &["label", "create"]),
        [args(&[
            "gh",
            "label",
            "create",
            "severity::S2",
            "-R",
            "test-owner/test-repo",
            "--color",
            "ededed",
            "--description",
            "Severity of an incident, S1 being the worst"
        ])]
    );
    assert_eq!(
        calls_starting_with(&session, "gh", &["issue", "edit"]),
        [args(&[
            "gh",
            "issue",
            "edit",
            "8",
            "-R",
            "test-owner/test-repo",
            "--type",
            "Bug",
            "--add-label",
            "severity::S2",
            "--parent",
            "7"
        ])]
    );
}

#[test]
fn github_edit_menu_clears_the_severity_label_and_the_parent() {
    let mut session = github_issues(&[]);
    session.press_keys(b"T");
    session
        .wait_for_screen_contains("Edit Issue #7", 5000)
        .expect("T opens the edit menu");

    session.press_keys(b"j\r");
    session
        .wait_for_screen_contains("Select Severity", 5000)
        .expect("the Severity row opens its selector");
    session.press_keys(b"jjjj\r");
    session
        .wait_for_screen_without("Select Severity", 5000)
        .expect("Enter picks no severity");
    session.press_keys(b"j\r");
    session
        .wait_for_screen_contains("Select Epic", 5000)
        .expect("the Epic row opens its selector");
    session
        .wait_for_screen_contains("#7 Login loop", 5000)
        .expect("the selector lists the open issues");
    session.press_keys(b"k\r");
    session
        .wait_for_screen_without("Select Epic", 5000)
        .expect("k moves from the current parent to no epic");
    session.press_keys(b"\x18");
    session
        .wait_for_cli_call("gh issue edit", 5000)
        .expect("the edit menu submits");

    assert_eq!(
        calls_starting_with(&session, "gh", &["issue", "edit"]),
        [args(&[
            "gh",
            "issue",
            "edit",
            "7",
            "-R",
            "test-owner/test-repo",
            "--remove-label",
            "severity::S1",
            "--remove-parent"
        ])]
    );
    assert!(calls_starting_with(&session, "gh", &["label", "create"]).is_empty());
}

#[test]
fn github_edit_menu_clears_the_issue_type() {
    let mut session = github_issues(&[]);
    session.press_keys(b"j");

    session.press_keys(b"T");
    session
        .wait_for_screen_contains("Edit Issue #8", 5000)
        .expect("T opens the edit menu");
    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("Feature", 5000)
        .expect("the selector lists the repository's Issue Types");
    session.press_keys(b"jjj\r");
    session
        .wait_for_screen_without("Select Type", 5000)
        .expect("Enter picks no type");
    session.press_keys(b"\x18");
    session
        .wait_for_cli_call("gh issue edit", 5000)
        .expect("the edit menu submits");

    assert_eq!(
        calls_starting_with(&session, "gh", &["issue", "edit"]),
        [args(&[
            "gh",
            "issue",
            "edit",
            "8",
            "-R",
            "test-owner/test-repo",
            "--remove-type"
        ])]
    );
}

#[test]
fn github_edit_menu_clearing_a_native_type_takes_off_the_type_label_too() {
    let mut session = github_issues(&[]);
    session.press_keys(b"jjj");

    session.press_keys(b"T");
    session
        .wait_for_screen_contains("Edit Issue #10", 5000)
        .expect("T opens the edit menu");
    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("Feature", 5000)
        .expect("the selector lists the repository's Issue Types");
    // The `task` read from the label is listed above the Issue Types.
    session.press_keys(b"jjjj\r");
    session
        .wait_for_screen_without("Select Type", 5000)
        .expect("Enter picks no type");
    session.press_keys(b"\x18");
    session
        .wait_for_cli_call("gh issue edit", 5000)
        .expect("the edit menu submits");

    assert_eq!(
        calls_starting_with(&session, "gh", &["issue", "edit"]),
        [args(&[
            "gh",
            "issue",
            "edit",
            "10",
            "-R",
            "test-owner/test-repo",
            "--remove-type",
            "--remove-label",
            "type::task"
        ])]
    );
}

#[test]
fn github_repository_without_issue_types_keeps_the_type_in_a_label() {
    let mut session = github_issues(&[("TEST_GH_NO_ISSUE_TYPES", "1")]);
    session.press_keys(b"jj");

    session.press_keys(b"T");
    session
        .wait_for_screen_contains("Edit Issue #9", 5000)
        .expect("T opens the edit menu");
    session.press_keys(b"\r");
    session
        .wait_for_screen_contains("incident", 5000)
        .expect("the selector lists the standard types");
    session.press_keys(b"j\r");
    session
        .wait_for_screen_without("Select Type", 5000)
        .expect("Enter picks the type");
    session.press_keys(b"\x18");
    session
        .wait_for_cli_call("gh issue edit", 5000)
        .expect("the edit menu submits");

    assert_eq!(
        calls_starting_with(&session, "gh", &["label", "create"]),
        [args(&[
            "gh",
            "label",
            "create",
            "type::incident",
            "-R",
            "test-owner/test-repo",
            "--color",
            "ededed",
            "--description",
            "Type of an issue"
        ])]
    );
    assert_eq!(
        calls_starting_with(&session, "gh", &["issue", "edit"]),
        [args(&[
            "gh",
            "issue",
            "edit",
            "9",
            "-R",
            "test-owner/test-repo",
            "--add-label",
            "type::incident"
        ])]
    );
}

#[test]
fn github_org_lists_issue_types_but_has_no_epic_column_or_tree() {
    let mut session = launch(
        true,
        GITHUB_COLUMNS,
        &["-g", "acme"],
        &[],
        "Org issue in project-b",
    );

    wait_for_row(&mut session, "Org issue in project-b", "o Bug");
    let screen = session.emulator.get_text();
    assert!(
        !screen.contains("Epic"),
        "no Epic column in an org: {screen}"
    );

    session.press_keys(b"E");
    session.settle(300);
    assert!(
        !session.emulator.get_text().contains("No epic"),
        "an org has no epic tree"
    );
}
