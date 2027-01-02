//! End-to-end coverage for the Snippets tab (Gists on GitHub): the two-line
//! list, the preview of the highlighted snippet's first file, paging through
//! its files, the edit round trip through `$EDITOR`, the project source
//! (GitLab), visibility, deletion and the calls creating a snippet makes.
//!
//! The mock `glab` serves `tests/fixtures/snippets.json` for the user's
//! snippets (`$2231` has two files, `merge_args.rs` and `test.rs`) and
//! `tests/fixtures/project_snippets.json` for the repository's, and reads a
//! file's text from `tests/fixtures/snippet_files/`. The mock `gh` serves
//! `tests/fixtures/gh_gists.json` for `GET /gists` (gist `1f8a2b3` has the
//! same two files) and `tests/fixtures/gh_gist_<id>.json`, which holds the
//! same texts, for `GET /gists/{gist_id}`.
//!
//! The clipboard is the one thing the mocks cannot stand in for: `n` reads it
//! through `arboard`. The tests hide the display from the app, so reading it
//! fails, and the create calls themselves are checked against the pinned API
//! descriptions without the app. The path from a clipboard text to the title
//! prompt and the create task is covered by unit tests. On macOS `arboard`
//! reads the system pasteboard whatever the display variables say, so the
//! tests of an unreadable clipboard only run on the other Unix systems.

use crate::TestSession;

const ASCII_ICONS: &str = "icons = \"ascii\"\n";
const FIRST_FILE_TEXT: &str = "fn merge_args(o: &Opts) -> Args {";
const SECOND_FILE_TEXT: &str = "fn squash_adds_the_squash_flag() {";
const GITHUB_FIRST_GIST: &str = "1f8a2b3c4d5e6f708192a3b4c5d6e7f8";
const GITHUB_GIST_LISTING: &str = "api /gists?per_page=100&page=1";
const EDITED_TEXT: &str = "fn changed() {}\n";
/// Replaces the file the editor is opened on with `EDITED_TEXT`.
const REWRITING_EDITOR: (&str, &str) = ("EDITOR", "printf 'fn changed() {}\\n' >");
/// Adds `APPENDED_LINE` to the file the editor is opened on.
const APPENDING_EDITOR: (&str, &str) = ("EDITOR", "echo '// appended' >>");
const APPENDED_LINE: &str = "// appended\n";
/// Leaves only a newline in the file the editor is opened on.
const BLANKING_EDITOR: (&str, &str) = ("EDITOR", "printf '\\n' >");
/// Hides the display server, so the clipboard cannot be reached.
#[cfg(not(target_os = "macos"))]
const NO_DISPLAY: [(&str, &str); 3] = [
    ("DISPLAY", ""),
    ("WAYLAND_DISPLAY", ""),
    ("XDG_RUNTIME_DIR", "/nonexistent"),
];
/// The terminal handoff probes keyboard-enhancement support on the way out
/// and back, and the test emulator never answers: each probe waits out
/// crossterm's 2 s timeout.
const EDITOR_HANDOFF_MS: u64 = 15_000;

fn session(is_github: bool) -> TestSession {
    TestSession::with_config_and_args(
        is_github,
        40,
        160,
        Some(ASCII_ICONS),
        &["--tab", "snippets"],
    )
}

fn session_with_envs(is_github: bool, extra: &[(&str, &str)]) -> TestSession {
    let sandbox = crate::Sandbox::new(is_github).unwrap();
    let config_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("config.toml"), ASCII_ICONS).unwrap();
    TestSession::launch_with_args(sandbox, 40, 160, &["--tab", "snippets"], extra)
}

/// The request bodies once `count` of them are recorded: a mock logs its
/// call before it reads and records the body, so a call `wait_for_cli_call`
/// saw can still be missing here for a moment.
fn request_bodies(session: &mut TestSession, count: usize) -> Vec<String> {
    const TIMEOUT_MS: u64 = 5_000;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(TIMEOUT_MS);
    loop {
        let bodies = session.sandbox.request_bodies();
        if bodies.len() >= count || std::time::Instant::now() >= deadline {
            return bodies;
        }
        session.settle(10);
    }
}

/// Waits for `text` and then for the frame holding it to be complete: on
/// macOS a frame reaches the PTY in several small reads, so another cell of
/// the same screen may not be drawn yet when `text` shows. `wait_for_screen_without`
/// returns once a string that is never drawn is absent and the output has
/// been quiet.
fn wait_for_preview(session: &mut TestSession, text: &str) {
    const NEVER_DRAWN: &str = "\u{1}";
    session
        .wait_for_screen_contains(text, 15_000)
        .unwrap_or_else(|error| panic!("the preview shows {text:?}: {error}"));
    session
        .wait_for_screen_without(NEVER_DRAWN, 15_000)
        .unwrap_or_else(|error| panic!("the frame with {text:?} settles: {error}"));
}

fn row_containing(session: &TestSession, text: &str) -> String {
    session
        .emulator
        .get_text()
        .lines()
        .find(|line| line.contains(text))
        .unwrap_or_default()
        .to_string()
}

fn the_row_below(session: &TestSession, text: &str) -> String {
    let screen = session.emulator.get_text();
    let mut lines = screen.lines();
    lines.find(|line| line.contains(text));
    lines.next().unwrap_or_default().to_string()
}

#[test]
fn gitlab_snippets_list_in_two_line_rows_and_preview_the_first_file() {
    let mut session = session(false);

    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    let screen = session.emulator.get_text();
    assert!(screen.contains("Snippets"), "{screen}");
    assert!(screen.contains("3 · mine · P project snippets"), "{screen}");
    assert!(screen.contains("merge_args.rs 1 of 2 files"), "{screen}");
    assert!(
        row_containing(&session, "$2231").contains("glab merge args scratch"),
        "{screen}"
    );
    let detail = the_row_below(&session, "glab merge args scratch");
    assert!(detail.contains("2 files · rs"), "{screen}");
    let detail = the_row_below(&session, "ratatui overlay sizing notes");
    assert!(detail.contains("1 file · md"), "{screen}");
    let calls = session.get_cli_calls();
    assert!(
        calls.contains("api /snippets?per_page=100&page=1"),
        "{calls}"
    );
    assert!(
        calls.contains("api /snippets/2231/files/HEAD/merge_args.rs/raw"),
        "{calls}"
    );
}

#[test]
fn gitlab_pages_through_the_files_of_a_snippet_with_brackets() {
    let mut session = session(false);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);
    assert!(
        session.emulator.get_text().contains("] next file: test.rs"),
        "the first file points at the next one"
    );

    session.press_keys(b"]");
    wait_for_preview(&mut session, SECOND_FILE_TEXT);
    let screen = session.emulator.get_text();
    assert!(screen.contains("test.rs 2 of 2 files"), "{screen}");
    assert!(
        session
            .get_cli_calls()
            .contains("api /snippets/2231/files/HEAD/test.rs/raw"),
        "{}",
        session.get_cli_calls()
    );

    session.press_keys(b"]");
    session.settle(500);
    assert!(
        session.emulator.get_text().contains("test.rs 2 of 2 files"),
        "paging stops at the last file"
    );

    session.press_keys(b"[");
    wait_for_preview(&mut session, "merge_args.rs 1 of 2 files");
}

#[test]
fn gitlab_moving_the_cursor_previews_the_first_file_of_the_other_snippet() {
    let mut session = session(false);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.press_keys(b"j");

    wait_for_preview(&mut session, "# Overlay sizing");
    let screen = session.emulator.get_text();
    assert!(screen.contains("notes.md 1 of 1 file"), "{screen}");
    assert!(
        session
            .get_cli_calls()
            .contains("api /snippets/2198/files/HEAD/notes.md/raw"),
        "{}",
        session.get_cli_calls()
    );
}

#[test]
fn gitlab_edit_pushes_the_saved_file_back_as_an_update_and_lists_again() {
    let mut session = session_with_envs(false, &[REWRITING_EDITOR]);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.send_input(b"e");
    session
        .wait_for_cli_call("-X PUT --input - /snippets/2231", EDITOR_HANDOFF_MS)
        .expect("the saved file is pushed");

    let bodies = request_bodies(&mut session, 1);
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    let body: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "files": [{
                "action": "update",
                "file_path": "merge_args.rs",
                "content": EDITED_TEXT,
            }]
        })
    );
    session
        .wait_for_cli_call_count("api /snippets?per_page=100&page=1", 2, 15_000)
        .expect("the list is read again after the push");
}

#[test]
fn gitlab_edit_whose_push_failed_opens_again_with_the_saved_text() {
    let mut session = session_with_envs(
        false,
        &[
            APPENDING_EDITOR,
            ("TEST_GLAB_FAIL_MATCH", "-X PUT"),
            ("TEST_GLAB_FAIL_NTH", "1"),
        ],
    );
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.send_input(b"e");
    session
        .wait_for_screen_contains("e reopens your edit", EDITOR_HANDOFF_MS)
        .expect("the failed push names the key that reopens the edit");
    session.send_input(b"e");
    session
        .wait_for_cli_call_count("-X PUT --input - /snippets/2231", 2, EDITOR_HANDOFF_MS)
        .expect("the reopened edit is pushed");

    let contents: Vec<String> = request_bodies(&mut session, 2)
        .iter()
        .map(|body| {
            let body: serde_json::Value = serde_json::from_str(body).unwrap();
            body["files"][0]["content"].as_str().unwrap().to_string()
        })
        .collect();
    assert_eq!(contents.len(), 2, "{contents:?}");
    assert!(contents[0].ends_with(APPENDED_LINE), "{contents:?}");
    assert_eq!(contents[1], format!("{}{APPENDED_LINE}", contents[0]));
}

#[test]
fn gitlab_editor_that_saves_nothing_changes_nothing() {
    let mut session = session_with_envs(false, &[("EDITOR", "true")]);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.send_input(b"e");
    session.settle(EDITOR_HANDOFF_MS / 2);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    let calls = session.get_cli_calls();
    assert!(!calls.contains("-X PUT"), "{calls}");
    assert!(session.sandbox.request_bodies().is_empty());
}

#[test]
fn gitlab_blank_save_reports_an_error_and_pushes_nothing() {
    let mut session = session_with_envs(false, &[BLANKING_EDITOR]);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.send_input(b"e");
    session
        .wait_for_screen_contains("merge_args.rs was not updated", EDITOR_HANDOFF_MS)
        .expect("the refused save is reported");

    let calls = session.get_cli_calls();
    assert!(!calls.contains("-X PUT"), "{calls}");
    assert!(session.sandbox.request_bodies().is_empty());
}

#[test]
fn gitlab_p_switches_to_the_repository_snippets_and_back() {
    let mut session = session(false);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.press_keys(b"P");

    wait_for_preview(&mut session, "release checklist");
    wait_for_preview(&mut session, "- [ ] bump the version");
    let screen = session.emulator.get_text();
    assert!(screen.contains("1 · project · P my snippets"), "{screen}");
    assert!(!screen.contains("glab merge args scratch"), "{screen}");
    let calls = session.get_cli_calls();
    assert!(
        calls.contains("api /projects/test-owner%2Ftest-repo/snippets?per_page=100&page=1"),
        "{calls}"
    );
    assert!(
        calls.contains(
            "api /projects/test-owner%2Ftest-repo/snippets/7001/files/HEAD/checklist.md/raw"
        ),
        "{calls}"
    );

    session.press_keys(b"P");
    wait_for_preview(&mut session, "glab merge args scratch");
    assert!(
        session
            .emulator
            .get_text()
            .contains("3 · mine · P project snippets")
    );
}

#[test]
fn gitlab_project_snippets_are_not_offered_in_group_scope() {
    let mut session = TestSession::with_config_and_args(
        false,
        40,
        160,
        Some(ASCII_ICONS),
        &["--group", "test-owner", "--tab", "snippets"],
    );
    wait_for_preview(&mut session, "glab merge args scratch");

    session.press_keys(b"P");
    session.settle(500);

    let screen = session.emulator.get_text();
    assert!(screen.contains("3 · mine"), "{screen}");
    assert!(!screen.contains("project"), "{screen}");
    assert!(!session.get_cli_calls().contains("/projects/"));
}

#[test]
fn gitlab_visibility_is_picked_in_a_selector_and_sent_as_an_update() {
    let mut session = session(false);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.press_keys(b"v");
    session
        .wait_for_screen_contains("Snippet Visibility", 5_000)
        .expect("v opens the visibility picker");
    session.press_keys(b"jj\r");

    session
        .wait_for_cli_call("-X PUT --input - /snippets/2231", 5_000)
        .expect("the new visibility is sent");
    let body: serde_json::Value =
        serde_json::from_str(&request_bodies(&mut session, 1)[0]).unwrap();
    assert_eq!(body, serde_json::json!({ "visibility": "public" }));
}

#[test]
fn gitlab_delete_asks_first_and_sends_the_delete_once_confirmed() {
    let mut session = session(false);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.press_keys(b"d");
    session
        .wait_for_screen_contains("Delete Snippet", 5_000)
        .expect("d asks for confirmation");
    session.press_keys(b"\x1b");
    session.settle(500);
    assert!(!session.get_cli_calls().contains("-X DELETE"));

    session.press_keys(b"d");
    session
        .wait_for_screen_contains("Delete Snippet", 5_000)
        .expect("d asks again");
    session.press_keys(b"h\r");
    session
        .wait_for_cli_call("api -X DELETE /snippets/2231", 5_000)
        .expect("the confirmed delete is sent");
}

#[test]
fn gitlab_o_opens_the_snippet_page() {
    let mut session = session(false);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.press_keys(b"o");

    session
        .wait_for_cli_call("browser https://gitlab.com/-/snippets/2231", 5_000)
        .expect("the snippet's page is opened");
}

#[test]
#[cfg(not(target_os = "macos"))]
fn gitlab_n_without_a_readable_clipboard_creates_nothing() {
    let mut session = session_with_envs(false, &NO_DISPLAY);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.press_keys(b"n");

    session
        .wait_for_screen_contains("Failed to read the clipboard", 5_000)
        .expect("a clipboard that cannot be read is reported");
    assert!(!session.get_cli_calls().contains("-X POST"));
}

/// The bodies `GlabBackend::create_snippet` and `GhBackend::create_snippet`
/// send for a file `snippet.txt` titled `Notes`.
const GITLAB_CREATE_BODY: &str = r#"{"files":[{"content":"line\n","file_path":"snippet.txt"}],"title":"Notes","visibility":"private"}"#;
const GITHUB_CREATE_BODY: &str =
    r#"{"description":"Notes","files":{"snippet.txt":{"content":"line\n"}},"public":false}"#;

#[test]
fn creating_a_snippet_sends_only_what_the_pinned_api_descriptions_accept() {
    let ledger = crate::api_lists::Ledger::shipped();
    for (argv, body) in [
        (
            ["glab", "api", "-X", "POST", "--input", "-", "/snippets"],
            GITLAB_CREATE_BODY,
        ),
        (
            [
                "glab",
                "api",
                "-X",
                "POST",
                "--input",
                "-",
                "/projects/test-owner%2Ftest-repo/snippets",
            ],
            GITLAB_CREATE_BODY,
        ),
        (
            ["gh", "api", "-X", "POST", "--input", "-", "/gists"],
            GITHUB_CREATE_BODY,
        ),
    ] {
        assert_eq!(
            crate::api_requests::check(&argv, Some(body), None, &ledger),
            Vec::<String>::new(),
            "{argv:?}"
        );
    }
}

#[test]
fn github_gists_list_and_preview_the_first_file() {
    let mut session = session(true);

    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    let screen = session.emulator.get_text();
    assert!(screen.contains("Gists"), "{screen}");
    assert!(screen.contains("3 · mine"), "{screen}");
    assert!(!screen.contains("project snippets"), "{screen}");
    assert!(screen.contains("merge_args.rs 1 of 2 files"), "{screen}");
    assert!(
        row_containing(&session, "1f8a2b3").contains("glab merge args scratch"),
        "{screen}"
    );
    let detail = the_row_below(&session, "glab merge args scratch");
    assert!(detail.contains("2 files"), "{screen}");
    let calls = session.get_cli_calls();
    assert!(calls.contains(GITHUB_GIST_LISTING), "{calls}");
    assert_eq!(
        calls
            .matches(&format!("api /gists/{GITHUB_FIRST_GIST}"))
            .count(),
        1,
        "{calls}"
    );
}

#[test]
fn github_pages_through_the_files_of_a_gist_with_brackets() {
    let mut session = session(true);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.press_keys(b"]");

    wait_for_preview(&mut session, SECOND_FILE_TEXT);
    let screen = session.emulator.get_text();
    assert!(screen.contains("test.rs 2 of 2 files"), "{screen}");
    session
        .wait_for_cli_call_count(&format!("api /gists/{GITHUB_FIRST_GIST}"), 2, 5_000)
        .expect("the second file is read from the gist");
    session.press_keys(b"[");
    wait_for_preview(&mut session, "merge_args.rs 1 of 2 files");
}

#[test]
fn github_edit_pushes_the_saved_file_as_a_gist_update_and_lists_again() {
    let mut session = session_with_envs(true, &[REWRITING_EDITOR]);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.send_input(b"e");
    session
        .wait_for_cli_call(
            &format!("api -X PATCH --input - /gists/{GITHUB_FIRST_GIST}"),
            EDITOR_HANDOFF_MS,
        )
        .expect("the saved file is pushed");

    let bodies = request_bodies(&mut session, 1);
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    let body: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "files": { "merge_args.rs": { "content": EDITED_TEXT } } })
    );
    session
        .wait_for_cli_call_count(GITHUB_GIST_LISTING, 2, 15_000)
        .expect("the list is read again after the push");
}

#[test]
fn github_gists_have_neither_a_project_source_nor_a_visibility_to_change() {
    let mut session = session(true);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.press_keys(b"P");
    session.press_keys(b"v");
    session.settle(500);

    let screen = session.emulator.get_text();
    assert!(!screen.contains("Snippet Visibility"), "{screen}");
    assert!(!screen.contains("project"), "{screen}");
    assert_eq!(
        session.get_cli_calls().matches(GITHUB_GIST_LISTING).count(),
        1,
        "{}",
        session.get_cli_calls()
    );
    session.send_input(b"?");
    session
        .wait_for_screen_contains("Open the gist in browser", 5_000)
        .expect("the help lists the gist keys");
    session
        .wait_for_screen_without("\u{1}", 5_000)
        .expect("the help frame settles");
    let help = session.emulator.get_text();
    assert!(!help.contains("repository's snippets"), "{help}");
    assert!(!help.contains("visibility"), "{help}");
}

#[test]
fn github_delete_asks_first_and_deletes_the_gist_once_confirmed() {
    let mut session = session(true);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.press_keys(b"d");
    session
        .wait_for_screen_contains("Delete Gist", 5_000)
        .expect("d asks for confirmation");
    session.press_keys(b"\x1b");
    session.settle(500);
    assert!(!session.get_cli_calls().contains("-X DELETE"));

    session.press_keys(b"d");
    session
        .wait_for_screen_contains("Delete Gist", 5_000)
        .expect("d asks again");
    session.press_keys(b"h\r");
    session
        .wait_for_cli_call(&format!("api -X DELETE /gists/{GITHUB_FIRST_GIST}"), 5_000)
        .expect("the confirmed delete is sent");
}

#[test]
#[cfg(not(target_os = "macos"))]
fn github_n_without_a_readable_clipboard_creates_nothing() {
    let mut session = session_with_envs(true, &NO_DISPLAY);
    wait_for_preview(&mut session, FIRST_FILE_TEXT);

    session.press_keys(b"n");

    session
        .wait_for_screen_contains("Failed to read the clipboard", 5_000)
        .expect("a clipboard that cannot be read is reported");
    assert!(!session.get_cli_calls().contains("-X POST"));
}
