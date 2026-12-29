//! End-to-end coverage for the Variables tab on both hosts: the list, the
//! create and update overlay, deleting, and that no value ever reaches a
//! command line, the Terminal tab, the cache or the screen unprompted.
//!
//! The mock `glab` serves `tests/fixtures/variables.json` (project) and
//! `group_variables.json` (`--group`), shaped as `glab variable list` prints
//! them with `--jq 'map(del(.value))'`: no values. Reading one variable
//! through `glab api` answers `value-of-<key>`. The mock `gh` serves one
//! fixture per kind and place, `gh_{variables,secrets}_{repo,production,org}.json`,
//! shaped as `gh api --jq` prints the rows, and answers a variable read with
//! `value-of-<name>` too. Both record what `variable set`, `variable update`
//! and `secret set` read on stdin, which is where a value has to arrive.

use std::path::Path;
use std::time::{Duration, Instant};

use glab_tui_crate::domain::variables::VariableKind;
use rstest::rstest;

use crate::cli_contract::{RecordedCall, recorded_calls};
use crate::{Sandbox, TestSession};

const CONFIG: &str = "active_tab = \"variables\"\nicons = \"ascii\"\n[layout]\npreview = \"off\"\n";
const PROJECT: &str = "test-owner/test-repo";
const REDRAW_WINDOW_MS: u64 = 500;
const TAB: &[u8] = b"\t";
const ENTER: &[u8] = b"\r";
const CLEAR_SEARCH: &[u8] = b"\x15";
/// The API path of the project's `DEPLOY_TOKEN` scoped to production.
const DEPLOY_TOKEN_IN_PRODUCTION: &str =
    "projects/test-owner%2Ftest-repo/variables/DEPLOY_TOKEN?filter[environment_scope]=production";

fn session(is_github: bool) -> TestSession {
    session_with_env(is_github, &[])
}

fn session_with_env(is_github: bool, env: &[(&str, &str)]) -> TestSession {
    let sandbox = Sandbox::new(is_github).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(conf_dir.join("config.toml"), CONFIG).unwrap();
    let mut session = TestSession::launch(sandbox, 40, 160, env);
    session
        .wait_for_screen_contains("Variables", 30000)
        .expect("the Variables tab opens");
    session
}

fn session_in_group(is_github: bool, group: &str) -> TestSession {
    session_in_group_with_env(is_github, group, &[])
}

fn session_in_group_with_env(is_github: bool, group: &str, env: &[(&str, &str)]) -> TestSession {
    let mut session = TestSession::launch_with_args(
        Sandbox::new(is_github).unwrap(),
        40,
        160,
        &["-g", group, "--tab", "variables"],
        env,
    );
    session
        .wait_for_screen_contains("Variables", 30000)
        .expect("the Variables tab opens");
    session
}

fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

fn recorded(session: &TestSession) -> Vec<RecordedCall> {
    recorded_calls(&session.sandbox.log_path)
}

/// Waits for the first recorded call with exactly these arguments, and for
/// the stdin record too when the call reads one.
fn wait_for_call(session: &mut TestSession, argv: &[&str], reads_stdin: bool) -> RecordedCall {
    let wanted = args(argv);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let found = recorded(session)
            .into_iter()
            .find(|call| call.argv == wanted && (!reads_stdin || call.stdin.is_some()));
        if let Some(call) = found {
            return call;
        }
        assert!(
            Instant::now() < deadline,
            "no call {wanted:?}; calls:\n{}",
            session.get_cli_calls()
        );
        session.settle(50);
    }
}

fn has_call(session: &TestSession, argv: &[&str]) -> bool {
    let wanted = args(argv);
    recorded(session).iter().any(|call| call.argv == wanted)
}

fn assert_no_call_mentions(session: &TestSession, text: &str) {
    let leaked: Vec<Vec<String>> = recorded(session)
        .into_iter()
        .map(|call| call.argv)
        .filter(|argv| argv.iter().any(|arg| arg.contains(text)))
        .collect();
    assert!(
        leaked.is_empty(),
        "{text} reached a command line: {leaked:?}"
    );
    assert!(
        !session.get_cli_calls().contains(text),
        "{text} reached the call log:\n{}",
        session.get_cli_calls()
    );
}

fn type_text(session: &mut TestSession, text: &str) {
    session.press_keys(text.as_bytes());
}

fn press(session: &mut TestSession, key: &[u8]) {
    session.press_keys(key);
}

fn open_new_overlay(session: &mut TestSession) {
    press(session, b"n");
    session
        .wait_for_screen_contains("New variable", 5000)
        .expect("n opens the create overlay");
}

fn open_edit_overlay(session: &mut TestSession, rows_down: usize, key: &str) {
    press(session, &b"j".repeat(rows_down));
    press(session, ENTER);
    session
        .wait_for_screen_contains(&format!("Edit {key}"), 15000)
        .expect("Enter opens the edit overlay");
}

/// Accepts the dialog titled `title` and checks that `delete` ran because of
/// it, not before.
fn confirm_delete(session: &mut TestSession, title: &str, delete: &[&str]) {
    session
        .wait_for_screen_contains(title, 5000)
        .expect("d asks for confirmation");
    session.settle(REDRAW_WINDOW_MS);
    assert!(
        !has_call(session, delete),
        "the call ran before the confirmation"
    );

    press(session, b"h\r");

    wait_for_call(session, delete, false);
}

/// Opens the Terminal tab, which sits right after Variables, and waits until
/// its log shows `command`.
fn open_terminal_showing(session: &mut TestSession, command: &str) {
    press(session, b"l");
    session
        .wait_for_screen_contains(command, 5000)
        .expect("the Terminal tab logs the call");
}

/// Checks on the open Terminal tab that neither the log nor the Command
/// Details of the entry labelled `label` show `value`, and that the entry
/// cannot be run again.
fn assert_entry_withholds(session: &mut TestSession, label: &str, value: &str) {
    session.settle(REDRAW_WINDOW_MS);
    let log = session.emulator.get_text();
    assert!(
        !log.contains(value),
        "the Terminal tab shows the value:\n{log}"
    );

    press(session, b"/");
    type_text(session, label);
    press(session, ENTER);
    press(session, ENTER);
    session
        .wait_for_screen_contains("Command Details", 5000)
        .expect("Enter opens the entry's Command Details");
    session.settle(REDRAW_WINDOW_MS);
    let details = session.emulator.get_text();
    assert!(details.contains(label), "not the {label} entry:\n{details}");
    assert!(
        !details.contains(value) && details.contains("not captured for this entry"),
        "Command Details shows what the call printed:\n{details}"
    );
    assert!(
        details.contains("Re-run     not available"),
        "Command Details offers a re-run:\n{details}"
    );
    press(session, b"r");
    session.settle(REDRAW_WINDOW_MS);
    assert!(
        !session.emulator.get_text().contains("Re-run Command"),
        "r offers to run the call again:\n{}",
        session.emulator.get_text()
    );

    press(session, b"\x1b");
    session
        .wait_for_screen_without("Command Details", 5000)
        .expect("Esc closes the Command Details");
    press(session, b"/");
    press(session, CLEAR_SEARCH);
    press(session, ENTER);
}

/// Every cache file under the sandbox's home that names `key`.
fn cache_files_naming(home: &Path, key: &str) -> Vec<String> {
    fn walk(dir: &Path, key: &str, found: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, key, found);
            } else if let Ok(text) = std::fs::read_to_string(&path)
                && text.contains(key)
            {
                found.push(text);
            }
        }
    }
    let mut found = Vec::new();
    walk(&home.join(".cache"), key, &mut found);
    found
}

#[test]
fn gitlab_lists_every_variable_with_its_scope_and_flags_and_never_a_value() {
    let mut session = session(false);
    session
        .wait_for_screen_contains("SENTRY_DSN", 15000)
        .expect("the tab lists the fixture variables");
    session.settle(REDRAW_WINDOW_MS);

    let screen = session.emulator.get_text();
    for key in [
        "CARGO_TERM_COLOR",
        "DEPLOY_REGION",
        "DEPLOY_TOKEN",
        "SENTRY_DSN",
    ] {
        assert!(screen.contains(key), "{key} is not listed:\n{screen}");
    }
    let token_row = screen
        .lines()
        .find(|row| row.contains("DEPLOY_TOKEN") && row.contains("production"))
        .expect("DEPLOY_TOKEN is listed with its environment scope");
    assert!(
        token_row.contains("secret") && token_row.contains("masked protected"),
        "the row names the kind and the flags: {token_row}"
    );
    let color_row = screen
        .lines()
        .find(|row| row.contains("CARGO_TERM_COLOR"))
        .expect("CARGO_TERM_COLOR is listed");
    assert!(
        color_row.contains("variable") && color_row.contains('*') && color_row.contains('-'),
        "an unflagged variable in every environment: {color_row}"
    );
    assert!(
        recorded(&session).iter().any(|call| call.argv
            == args(&[
                "glab",
                "variable",
                "list",
                "--output",
                "json",
                "--jq",
                "map(del(.value))",
                "-R",
                PROJECT,
                "--per-page",
                "100",
                "--page",
                "1",
            ])),
        "the list asks for no values:\n{}",
        session.get_cli_calls()
    );
}

#[test]
fn gitlab_creates_a_masked_variable_passing_the_value_on_stdin_only() {
    let mut session = session(false);
    session
        .wait_for_screen_contains("SENTRY_DSN", 15000)
        .expect("the tab lists the fixture variables");
    open_new_overlay(&mut session);

    type_text(&mut session, "NEW_KEY");
    press(&mut session, TAB);
    type_text(&mut session, "v4lue-12345");
    press(&mut session, TAB);
    press(&mut session, TAB);
    press(&mut session, b" ");
    press(&mut session, TAB);
    press(&mut session, b"h");
    press(&mut session, ENTER);

    let call = wait_for_call(
        &mut session,
        &[
            "glab", "variable", "set", "NEW_KEY", "-R", PROJECT, "--masked", "--raw",
        ],
        true,
    );
    assert_eq!(call.stdin.as_deref(), Some("v4lue-12345"));
    assert_no_call_mentions(&session, "v4lue-12345");

    open_terminal_showing(&mut session, "glab variable set NEW_KEY");
    assert_entry_withholds(&mut session, "SAVING VARIABLE NEW_KEY", "v4lue-12345");
}

#[test]
fn gitlab_warns_when_a_masked_value_breaks_the_masking_rules_and_only_then() {
    let mut session = session(false);
    session
        .wait_for_screen_contains("SENTRY_DSN", 15000)
        .expect("the tab lists the fixture variables");
    open_new_overlay(&mut session);
    type_text(&mut session, "NEW_KEY");
    press(&mut session, TAB);
    type_text(&mut session, "short");
    session.settle(REDRAW_WINDOW_MS);
    assert!(
        !session.emulator.get_text().contains("Masked needs"),
        "the warning shows before Masked is ticked:\n{}",
        session.emulator.get_text()
    );

    press(&mut session, TAB);
    press(&mut session, TAB);
    press(&mut session, b" ");
    session
        .wait_for_screen_contains("Masked needs: at least 8 chars", 5000)
        .expect("ticking Masked on a short value shows the warning");

    press(&mut session, b" ");
    session
        .wait_for_screen_without("Masked needs", 5000)
        .expect("unticking Masked takes the warning away");
}

#[test]
fn gitlab_edits_a_variable_reading_its_value_masked_until_v_reveals_it() {
    let mut session = session(false);
    session
        .wait_for_screen_contains("SENTRY_DSN", 15000)
        .expect("the tab lists the fixture variables");
    open_edit_overlay(&mut session, 2, "DEPLOY_TOKEN");

    wait_for_call(
        &mut session,
        &["glab", "api", DEPLOY_TOKEN_IN_PRODUCTION],
        false,
    );
    session.settle(REDRAW_WINDOW_MS);
    assert!(
        !session
            .emulator
            .get_text()
            .contains("value-of-DEPLOY_TOKEN"),
        "the value is on screen before it was revealed:\n{}",
        session.emulator.get_text()
    );

    press(&mut session, b"v");
    session
        .wait_for_screen_contains("value-of-DEPLOY_TOKEN", 5000)
        .expect("v reveals the value");
    press(&mut session, b"i");
    press(&mut session, b"X");
    press(&mut session, ENTER);

    let call = wait_for_call(
        &mut session,
        &[
            "glab",
            "variable",
            "update",
            "DEPLOY_TOKEN",
            "-R",
            PROJECT,
            "--scope",
            "production",
            "--masked",
            "--protected",
            "--raw",
        ],
        true,
    );
    assert_eq!(call.stdin.as_deref(), Some("value-of-DEPLOY_TOKENX"));
    assert_no_call_mentions(&session, "value-of-DEPLOY_TOKEN");

    open_terminal_showing(&mut session, "glab variable update DEPLOY_TOKEN");
    for label in [
        "READING VARIABLE DEPLOY_TOKEN",
        "SAVING VARIABLE DEPLOY_TOKEN",
    ] {
        assert_entry_withholds(&mut session, label, "value-of-DEPLOY_TOKEN");
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut caches = cache_files_naming(&session.sandbox.home_dir, "DEPLOY_TOKEN");
    while caches.is_empty() && Instant::now() < deadline {
        session.settle(100);
        caches = cache_files_naming(&session.sandbox.home_dir, "DEPLOY_TOKEN");
    }
    assert!(!caches.is_empty(), "the list is cached");
    assert!(
        caches.iter().all(|cache| !cache.contains("value-of-")),
        "the cache holds a value"
    );
}

#[test]
fn gitlab_update_keeps_the_description_the_list_carried() {
    let mut session = session(false);
    session
        .wait_for_screen_contains("SENTRY_DSN", 15000)
        .expect("the tab lists the fixture variables");
    open_edit_overlay(&mut session, 1, "DEPLOY_REGION");
    press(&mut session, b"i");
    press(&mut session, b"2");
    press(&mut session, ENTER);

    let call = wait_for_call(
        &mut session,
        &[
            "glab",
            "variable",
            "update",
            "DEPLOY_REGION",
            "-R",
            PROJECT,
            "--scope",
            "production",
            "--protected",
            "--raw",
            "--description",
            "Region the app deploys to",
        ],
        true,
    );
    assert_eq!(call.stdin.as_deref(), Some("value-of-DEPLOY_REGION2"));
}

#[test]
fn gitlab_deletes_a_variable_only_after_the_confirmation() {
    let mut session = session(false);
    session
        .wait_for_screen_contains("SENTRY_DSN", 15000)
        .expect("the tab lists the fixture variables");
    press(&mut session, b"jj");
    press(&mut session, b"d");
    confirm_delete(
        &mut session,
        "Delete secret 'DEPLOY_TOKEN'",
        &["glab", "api", "-X", "DELETE", DEPLOY_TOKEN_IN_PRODUCTION],
    );
}

#[test]
fn gitlab_group_lists_group_variables_and_refuses_to_pick_between_scopes() {
    let mut session = session_in_group(false, "test-group");
    session
        .wait_for_screen_contains("GROUP_SIGNING_KEY", 15000)
        .expect("the tab lists the group's variables");
    wait_for_call(
        &mut session,
        &[
            "glab",
            "variable",
            "list",
            "--output",
            "json",
            "--jq",
            "map(del(.value))",
            "--group",
            "test-group",
            "--per-page",
            "100",
            "--page",
            "1",
        ],
        false,
    );

    press(&mut session, b"j");
    press(&mut session, ENTER);
    session
        .wait_for_screen_contains("takes no --scope for a group variable", 5000)
        .expect("a group variable limited to an environment cannot be edited");
    press(&mut session, b"d");
    session.settle(REDRAW_WINDOW_MS);
    assert!(
        !session.emulator.get_text().contains("Delete secret"),
        "a delete was offered for a variable glab cannot pick:\n{}",
        session.emulator.get_text()
    );
    let read = [
        "glab",
        "api",
        "groups/test-group/variables/GROUP_SIGNING_KEY",
    ];
    assert!(
        !has_call(&session, &read),
        "the value of a refused variable was read:\n{}",
        session.get_cli_calls()
    );
}

/// GitLab returns at most 100 variables per page, so the second scope of a
/// key can be on a later page than the first.
#[test]
fn gitlab_group_refuses_to_delete_a_key_whose_other_scope_is_on_the_second_page() {
    let mut session = session_in_group_with_env(
        false,
        "test-group",
        &[("TEST_GLAB_GROUP_VARIABLES_PAGES", "1")],
    );
    session
        .wait_for_screen_contains("GROUP_KEY_001", 15000)
        .expect("the tab lists the group's variables");

    press(&mut session, b"d");
    session
        .wait_for_screen_contains("takes no --scope for a group variable", 5000)
        .expect("a key held by two scopes cannot be deleted");
    assert!(
        !session.emulator.get_text().contains("Delete variable"),
        "a delete was offered for a variable glab cannot pick:\n{}",
        session.emulator.get_text()
    );
}

#[test]
fn gitlab_group_edits_a_variable_in_every_environment_without_a_scope() {
    let mut session = session_in_group(false, "test-group");
    session
        .wait_for_screen_contains("GROUP_SIGNING_KEY", 15000)
        .expect("the tab lists the group's variables");
    open_edit_overlay(&mut session, 0, "GROUP_REGISTRY");
    press(&mut session, b"i");
    press(&mut session, b"2");
    press(&mut session, ENTER);

    let call = wait_for_call(
        &mut session,
        &[
            "glab",
            "variable",
            "update",
            "GROUP_REGISTRY",
            "--group",
            "test-group",
            "--raw",
        ],
        true,
    );
    assert_eq!(call.stdin.as_deref(), Some("value-of-GROUP_REGISTRY2"));
}

#[test]
fn github_lists_variables_and_secrets_of_the_repository_and_each_environment() {
    let mut session = session(true);
    session
        .wait_for_screen_contains("DEPLOY_KEY", 15000)
        .expect("the tab lists the fixture rows");
    session.settle(REDRAW_WINDOW_MS);

    let screen = session.emulator.get_text();
    let row = |key: &str| {
        screen
            .lines()
            .find(|row| row.contains(key))
            .unwrap_or_else(|| panic!("{key} is not listed:\n{screen}"))
            .to_string()
    };
    assert!(row("DEPLOY_REGION").contains("variable") && row("DEPLOY_REGION").contains('*'));
    assert!(row("NPM_TOKEN").contains("secret"));
    assert!(row("DEPLOY_URL").contains("production") && row("DEPLOY_URL").contains("variable"));
    assert!(row("DEPLOY_KEY").contains("production") && row("DEPLOY_KEY").contains("secret"));
    assert!(
        screen.contains("Updated"),
        "GitHub rows carry their update time"
    );

    for list in [
        &[
            "gh",
            "api",
            "--paginate",
            "--jq",
            ".environments[].name",
            "repos/test-owner/test-repo/environments?per_page=100",
        ][..],
        &[
            "gh",
            "api",
            "--paginate",
            "--jq",
            ".variables[] | {name, updated_at}",
            "repos/test-owner/test-repo/actions/variables?per_page=100",
        ],
        &[
            "gh",
            "api",
            "--paginate",
            "--jq",
            ".secrets[] | {name, updated_at}",
            "repos/test-owner/test-repo/actions/secrets?per_page=100",
        ],
        &[
            "gh",
            "api",
            "--paginate",
            "--jq",
            ".variables[] | {name, updated_at}",
            "repos/test-owner/test-repo/environments/production/variables?per_page=100",
        ],
        &[
            "gh",
            "api",
            "--paginate",
            "--jq",
            ".secrets[] | {name, updated_at}",
            "repos/test-owner/test-repo/environments/staging/secrets?per_page=100",
        ],
    ] {
        assert!(
            has_call(&session, list),
            "missing {list:?}:\n{}",
            session.get_cli_calls()
        );
    }
}

#[test]
fn github_lists_the_variables_it_can_read_when_secrets_cannot_be_listed() {
    let mut session = session_with_env(true, &[("TEST_GH_FAIL_MATCH", "secret")]);

    session
        .wait_for_screen_contains("Failed to list repository secrets", 15000)
        .expect("the error names the places that could not be listed");
    session
        .wait_for_screen_contains("DEPLOY_URL", 15000)
        .expect("the environment variables are listed");
    session.settle(REDRAW_WINDOW_MS);

    let screen = session.emulator.get_text();
    assert!(screen.contains("DEPLOY_REGION"), "{screen}");
    assert!(!screen.contains("NPM_TOKEN"), "{screen}");
    assert!(!screen.contains("DEPLOY_KEY"), "{screen}");
}

#[test]
fn github_creates_a_secret_passing_the_value_on_stdin_only() {
    let mut session = session(true);
    session
        .wait_for_screen_contains("DEPLOY_KEY", 15000)
        .expect("the tab lists the fixture rows");
    open_new_overlay(&mut session);

    type_text(&mut session, "NEW_SECRET");
    press(&mut session, TAB);
    press(&mut session, b"l");
    press(&mut session, b" ");
    press(&mut session, TAB);
    type_text(&mut session, "sh-12345");
    press(&mut session, ENTER);

    let call = wait_for_call(
        &mut session,
        &["gh", "secret", "set", "NEW_SECRET", "-R", PROJECT],
        true,
    );
    assert_eq!(call.stdin.as_deref(), Some("sh-12345"));
    assert_no_call_mentions(&session, "sh-12345");

    open_terminal_showing(&mut session, "gh secret set NEW_SECRET");
    assert_entry_withholds(&mut session, "SAVING SECRET NEW_SECRET", "sh-12345");
}

/// `gh variable set` and `gh secret set` replace the value of a name that is
/// taken, and GitHub stores names in uppercase however they are typed.
#[rstest]
#[case::secret_typed_in_lowercase("npm_token", VariableKind::Secret, None, "NPM_TOKEN")]
#[case::variable("LOG_LEVEL", VariableKind::Variable, None, "LOG_LEVEL")]
#[case::environment_variable(
    "DEPLOY_URL",
    VariableKind::Variable,
    Some("production"),
    "DEPLOY_URL"
)]
fn github_refuses_to_create_a_name_its_place_already_holds(
    #[case] typed: &str,
    #[case] kind: VariableKind,
    #[case] environment: Option<&str>,
    #[case] taken: &str,
) {
    let mut session = session(true);
    session
        .wait_for_screen_contains("DEPLOY_KEY", 15000)
        .expect("the tab lists the fixture rows");
    open_new_overlay(&mut session);

    type_text(&mut session, typed);
    press(&mut session, TAB);
    if kind == VariableKind::Secret {
        press(&mut session, b"l");
        press(&mut session, b" ");
    }
    press(&mut session, TAB);
    type_text(&mut session, "replacement");
    if let Some(environment) = environment {
        press(&mut session, TAB);
        type_text(&mut session, environment);
    }
    press(&mut session, ENTER);

    session
        .wait_for_screen_contains(&format!("{taken} already exists in"), 5000)
        .expect("the refusal names the taken name");
    session.settle(REDRAW_WINDOW_MS);
    assert!(
        !recorded(&session)
            .iter()
            .any(|call| call.argv.get(2).is_some_and(|arg| arg == "set")),
        "the existing value was replaced:\n{}",
        session.get_cli_calls()
    );
}

#[test]
fn github_creates_a_secret_whose_name_only_an_environment_holds() {
    let mut session = session(true);
    session
        .wait_for_screen_contains("DEPLOY_KEY", 15000)
        .expect("the tab lists the fixture rows");
    open_new_overlay(&mut session);

    type_text(&mut session, "DEPLOY_KEY");
    press(&mut session, TAB);
    press(&mut session, b"l");
    press(&mut session, b" ");
    press(&mut session, TAB);
    type_text(&mut session, "sh-12345");
    press(&mut session, ENTER);

    let call = wait_for_call(
        &mut session,
        &["gh", "secret", "set", "DEPLOY_KEY", "-R", PROJECT],
        true,
    );
    assert_eq!(call.stdin.as_deref(), Some("sh-12345"));
}

#[test]
fn github_edits_a_variable_after_reading_its_current_value() {
    let mut session = session(true);
    session
        .wait_for_screen_contains("DEPLOY_KEY", 15000)
        .expect("the tab lists the fixture rows");
    open_edit_overlay(&mut session, 0, "DEPLOY_REGION");

    wait_for_call(
        &mut session,
        &[
            "gh",
            "api",
            "repos/test-owner/test-repo/actions/variables/DEPLOY_REGION",
        ],
        false,
    );
    session.settle(REDRAW_WINDOW_MS);
    assert!(
        session.emulator.get_text().contains("repository variable"),
        "the row that stands in for GitLab's flags names the scope:\n{}",
        session.emulator.get_text()
    );
    press(&mut session, b"i");
    press(&mut session, b"2");
    press(&mut session, ENTER);

    let call = wait_for_call(
        &mut session,
        &["gh", "variable", "set", "DEPLOY_REGION", "-R", PROJECT],
        true,
    );
    assert_eq!(call.stdin.as_deref(), Some("value-of-DEPLOY_REGION2"));
    assert_no_call_mentions(&session, "value-of-DEPLOY_REGION");

    open_terminal_showing(&mut session, "gh variable set DEPLOY_REGION");
    for label in [
        "READING VARIABLE DEPLOY_REGION",
        "SAVING VARIABLE DEPLOY_REGION",
    ] {
        assert_entry_withholds(&mut session, label, "value-of-DEPLOY_REGION");
    }
}

#[test]
fn github_keeps_the_spaces_around_a_value_edited_in_the_editor() {
    let mut session = session_with_env(true, &[("EDITOR", "printf ' token \\n' >")]);
    session
        .wait_for_screen_contains("DEPLOY_KEY", 15000)
        .expect("the tab lists the fixture rows");
    open_edit_overlay(&mut session, 0, "DEPLOY_REGION");
    wait_for_call(
        &mut session,
        &[
            "gh",
            "api",
            "repos/test-owner/test-repo/actions/variables/DEPLOY_REGION",
        ],
        false,
    );
    session.settle(REDRAW_WINDOW_MS);

    press(&mut session, b"v");
    session
        .wait_for_screen_contains("value-of-DEPLOY_REGION", 5000)
        .expect("v reveals the value");
    press(&mut session, b"\x05");
    // The terminal handoff waits out crossterm's keyboard-enhancement probe
    // twice, which this emulator never answers.
    session
        .wait_for_screen_contains("token", 15_000)
        .expect("the editor's text becomes the value");
    press(&mut session, ENTER);

    let call = wait_for_call(
        &mut session,
        &["gh", "variable", "set", "DEPLOY_REGION", "-R", PROJECT],
        true,
    );
    assert_eq!(call.stdin.as_deref(), Some(" token "));
}

#[test]
fn github_never_reads_a_secret_and_an_edit_has_to_replace_its_value() {
    let mut session = session(true);
    session
        .wait_for_screen_contains("DEPLOY_KEY", 15000)
        .expect("the tab lists the fixture rows");
    open_edit_overlay(&mut session, 2, "NPM_TOKEN");
    session
        .wait_for_screen_contains("replaces current value", 5000)
        .expect("a write-only value says so");

    press(&mut session, ENTER);
    session
        .wait_for_screen_contains("Enter the new value", 5000)
        .expect("saving without a new value is refused");
    assert!(
        !has_call(
            &session,
            &["gh", "secret", "set", "NPM_TOKEN", "-R", PROJECT]
        ),
        "an empty value was sent"
    );

    press(&mut session, b"i");
    type_text(&mut session, "npm_rotated");
    press(&mut session, ENTER);

    let call = wait_for_call(
        &mut session,
        &["gh", "secret", "set", "NPM_TOKEN", "-R", PROJECT],
        true,
    );
    assert_eq!(call.stdin.as_deref(), Some("npm_rotated"));
    assert!(
        !session.get_cli_calls().contains("secret get"),
        "a secret was read:\n{}",
        session.get_cli_calls()
    );
}

#[test]
fn github_deletes_an_environment_secret_after_the_confirmation() {
    let mut session = session(true);
    session
        .wait_for_screen_contains("DEPLOY_KEY", 15000)
        .expect("the tab lists the fixture rows");
    press(&mut session, b"jjjj");
    press(&mut session, b"d");
    confirm_delete(
        &mut session,
        "Delete secret 'DEPLOY_KEY'",
        &[
            "gh",
            "api",
            "-X",
            "DELETE",
            "repos/test-owner/test-repo/environments/production/secrets/DEPLOY_KEY",
        ],
    );
}

#[test]
fn github_organization_lists_variables_and_secrets_and_keeps_a_variables_visibility() {
    let mut session = session_in_group(true, "test-org");
    session
        .wait_for_screen_contains("ORG_NPM", 15000)
        .expect("the tab lists the organization's rows");
    wait_for_call(
        &mut session,
        &[
            "gh",
            "api",
            "--paginate",
            "--jq",
            ".variables[] | {name, updated_at, visibility}",
            "orgs/test-org/actions/variables?per_page=100",
        ],
        false,
    );
    session.settle(REDRAW_WINDOW_MS);
    assert!(
        session.emulator.get_text().contains("selected repos"),
        "the visibility of an organization secret is listed:\n{}",
        session.emulator.get_text()
    );

    press(&mut session, b"j");
    press(&mut session, ENTER);
    session
        .wait_for_screen_contains("shared with selected repositories", 5000)
        .expect("a secret shared with selected repositories cannot be edited");

    press(&mut session, b"j");
    press(&mut session, ENTER);
    session
        .wait_for_screen_contains("Edit ORG_NPM", 5000)
        .expect("a secret visible to private repositories can");
    press(&mut session, b"i");
    type_text(&mut session, "org-secret");
    press(&mut session, ENTER);

    let call = wait_for_call(
        &mut session,
        &[
            "gh",
            "secret",
            "set",
            "ORG_NPM",
            "--org",
            "test-org",
            "--visibility",
            "private",
        ],
        true,
    );
    assert_eq!(call.stdin.as_deref(), Some("org-secret"));
}
