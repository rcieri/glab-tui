use crate::pagination::{assert_all_use_per_page, pages_requested, wait_for_issue_list_calls};
use crate::{Sandbox, TestSession};
use std::fs;

/// Launches glab-tui with `global` as the global config and `repo_local` as
/// the repository's `.glab-tui/config.toml`, each written only when given.
fn session_with_configs(global: Option<&str>, repo_local: Option<&str>) -> TestSession {
    let sandbox = Sandbox::new(false).unwrap();
    if let Some(toml) = global {
        let dir = sandbox.config_dir.join("glab-tui");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), toml).unwrap();
    }
    if let Some(toml) = repo_local {
        let dir = sandbox.repo_dir.join(".glab-tui");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), toml).unwrap();
    }
    TestSession::launch(sandbox, 24, 80, &[])
}

/// A global config alone sets the page size of the issue fetch.
#[test]
fn test_load_only_global_config() {
    let mut session = session_with_configs(Some("api_per_page = 50\n"), None);
    let calls = wait_for_issue_list_calls(&mut session, 2);
    assert_all_use_per_page(&calls, 50);
}

/// A repo-local value replaces the global one.
#[test]
fn test_cascading_repo_override() {
    let mut session =
        session_with_configs(Some("api_per_page = 50\n"), Some("api_per_page = 25\n"));
    let calls = wait_for_issue_list_calls(&mut session, 4);
    assert_all_use_per_page(&calls, 25);
}

#[test]
fn test_missing_config_presets() {
    let mut session = TestSession::new(false, 24, 80);
    // When no configuration exists, the app should start with defaults and
    // NOT auto-create a config.toml (only explicit save writes the file).
    session.wait_for_screen_contains("Issues", 30000).unwrap();
    let default_config_path = session
        .sandbox
        .config_dir
        .join("glab-tui")
        .join("config.toml");
    assert!(
        !default_config_path.exists(),
        "config.toml should NOT be auto-generated on load; only on explicit save"
    );
}

fn is_private_use(c: char) -> bool {
    matches!(c as u32, 0xE000..=0xF8FF | 0xF0000..=0x10FFFD)
}

#[test]
fn ascii_icons_render_without_private_use_glyphs() {
    let mut session = TestSession::with_config(false, 30, 120, Some("icons = \"ascii\"\n"));
    session.wait_for_screen_contains("# Issues", 30000).unwrap();
    session.wait_for_screen_contains("OPEN", 30000).unwrap();
    session.settle(500);

    let screen = session.emulator.get_text();
    let glyphs: Vec<char> = screen.chars().filter(|&c| is_private_use(c)).collect();
    assert_eq!(glyphs, Vec::<char>::new(), "screen:\n{screen}");
}

/// A repo-local file that is not valid TOML is skipped, so the global value
/// applies.
#[test]
fn test_invalid_toml_repo_config() {
    let mut session =
        session_with_configs(Some("api_per_page = 50\n"), Some("api_per_page = [25\n"));
    let calls = wait_for_issue_list_calls(&mut session, 2);
    assert_all_use_per_page(&calls, 50);
}

/// Keys the repo-local file leaves out keep their global value.
#[test]
fn test_cascading_partial_override() {
    let mut session = session_with_configs(Some("page_size = 40\n"), Some("api_per_page = 20\n"));
    let calls = wait_for_issue_list_calls(&mut session, 2);
    assert_eq!(pages_requested(&calls), vec![1, 2]);
    assert_all_use_per_page(&calls, 20);
}

/// A global file that is not valid TOML is skipped, so the repo-local value
/// applies.
#[test]
fn test_cascading_corrupt_global_valid_local() {
    let mut session =
        session_with_configs(Some("api_per_page = [50\n"), Some("api_per_page = 25\n"));
    let calls = wait_for_issue_list_calls(&mut session, 4);
    assert_all_use_per_page(&calls, 25);
}
