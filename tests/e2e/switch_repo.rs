//! The repository switcher (`global.switch_repo`, `Ctrl+s`).

use crate::{Sandbox, TestSession};
use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

/// A repository listed in `recent_repos.json` can be picked with `Ctrl+s`,
/// and the next issue fetch asks for that repository's project.
#[test]
fn switch_repo_fetches_the_issues_of_the_picked_repository() {
    let sandbox = Sandbox::new(false).unwrap();
    let other_repo = sandbox.temp_dir.path().join("other-repo");
    fs::create_dir_all(&other_repo).unwrap();
    for args in [
        &["init"][..],
        &[
            "remote",
            "add",
            "origin",
            "git@gitlab.com:other-owner/other-repo.git",
        ][..],
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(&other_repo)
            .output()
            .unwrap()
            .status;
        assert!(status.success(), "git {args:?} failed in {other_repo:?}");
    }
    let cache_dir = sandbox.home_dir.join(".cache").join("glab-tui");
    fs::create_dir_all(&cache_dir).unwrap();
    let recent = serde_json::json!([other_repo.canonicalize().unwrap()]);
    fs::write(cache_dir.join("recent_repos.json"), recent.to_string()).unwrap();

    let mut session = TestSession::launch(sandbox, 24, 120, &[]);
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app starts");
    session
        .wait_for_cli_call("issue list", 15000)
        .expect("the start repository's issues are fetched");

    session.send_input(b"\x13");
    session
        .wait_for_screen_contains("Switch Repository", 5000)
        .expect("Ctrl+s opens the switcher");
    // The switcher preselects the start repository: `Space` toggles the
    // filtered match, `Enter` switches to it.
    session.press_keys(b"/other-repo\r \r");

    let deadline = Instant::now() + Duration::from_secs(15);
    while !session
        .get_cli_calls()
        .lines()
        .any(|call| call.contains("issue list") && call.contains("-R other-owner/other-repo"))
    {
        assert!(
            Instant::now() < deadline,
            "no issue fetch for the picked repository:\n{}\n{}",
            session.get_cli_calls(),
            session.emulator.get_text()
        );
        session.settle(50);
    }
}
