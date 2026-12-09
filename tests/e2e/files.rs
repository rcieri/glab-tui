//! End-to-end coverage for the Files tab: the secure files and the artifacts
//! of the checked-out branch's pipeline are listed, downloads queue up and
//! land in the directory glab-tui runs in, `K` keeps a GitLab artifact, and
//! GitHub shows the artifacts of the run alone.
//!
//! The mock `glab` serves two secure files (`ios-distribution.p12`, long
//! expired, then `gcp-sa.json`, which never expires) for
//! `GET /projects/:id/secure_files`,
//! and the job `rspec` with its 4.1 MB `artifacts.zip` for the pipeline jobs,
//! in pipeline 99999: the open merge request's pipeline is newer than the
//! branch's own. Its downloads write `<file name>` for a secure file, and
//! glab-tui saves an artifact's archive as `<job id>-<job>.zip`, both into
//! the working directory, the sandbox's repository.
//!
//! The mock `gh` serves two artifacts for run 12345 (`dist`, and
//! `coverage-report`, which expired), and `run download` writes a directory
//! named after the artifact.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::{Sandbox, TestSession};

const ROWS: u16 = 40;
const COLUMNS: u16 = 160;
const WAIT_MS: u64 = 15_000;

fn files_session(is_github: bool, envs: &[(&str, &str)]) -> TestSession {
    let sandbox = Sandbox::new(is_github).expect("a sandbox");
    TestSession::launch_with_args(sandbox, ROWS, COLUMNS, &["--tab", "files"], envs)
}

fn wait_for_file(session: &mut TestSession, name: &str) {
    let path = session.sandbox.repo_dir.join(name);
    wait_until_exists(session, &path);
}

fn wait_until_exists(session: &mut TestSession, path: &Path) {
    let deadline = Instant::now() + Duration::from_millis(WAIT_MS);
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        session.settle(20);
    }
    panic!(
        "{} was not downloaded. Calls:\n{}\nScreen:\n{}",
        path.display(),
        session.get_cli_calls(),
        session.emulator.get_text()
    );
}

/// Waits until the row holding `key` satisfies `is_ready`. A frame reaches the
/// PTY in several reads, a row's last cells after its first ones, so a row
/// that has just appeared may not show its Expires cell yet.
fn wait_for_row(session: &mut TestSession, key: &str, is_ready: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_millis(WAIT_MS);
    loop {
        let row = session
            .emulator
            .get_text()
            .lines()
            .find(|line| line.contains(key))
            .map(str::to_string);
        if let Some(row) = row.filter(|row| is_ready(row)) {
            return row;
        }
        assert!(
            Instant::now() < deadline,
            "the row holding {key:?} never became ready:\n{}",
            session.emulator.get_text()
        );
        session.settle(20);
    }
}

fn row_containing(session: &TestSession, text: &str) -> String {
    let screen = session.emulator.get_text();
    screen
        .lines()
        .find(|line| line.contains(text))
        .unwrap_or_else(|| panic!("no row contains {text:?}:\n{screen}"))
        .to_string()
}

#[test]
fn gitlab_lists_secure_files_and_the_artifacts_of_the_branch_pipeline() {
    let mut session = files_session(false, &[]);

    session
        .wait_for_screen_contains("artifacts.zip", WAIT_MS)
        .expect("the artifacts of the branch pipeline are listed");

    let screen = session.emulator.get_text();
    assert!(screen.contains("Secure files"), "{screen}");
    assert!(screen.contains("ios-distribution.p12"), "{screen}");
    assert!(screen.contains("gcp-sa.json"), "{screen}");
    assert!(screen.contains("2020-11-02"), "{screen}");
    assert!(screen.contains("3f9a\u{2026}c21e"), "{screen}");
    assert!(screen.contains("pipeline #99999"), "{screen}");
    wait_for_row(&mut session, "rspec", |row| row.contains("4.1 MB"));
    let calls = session.get_cli_calls();
    assert!(
        calls.contains("test-owner%2Ftest-repo/secure_files?per_page="),
        "{calls}"
    );
    assert!(calls.contains("/pipelines/99999/jobs?per_page="), "{calls}");
}

#[test]
fn the_smallest_terminal_shows_both_tables_without_the_footer() {
    let sandbox = Sandbox::new(false).expect("a sandbox");
    let mut session = TestSession::launch_with_args(sandbox, 10, 54, &["--tab", "files"], &[]);

    session
        .wait_for_screen_contains("artifacts.zip", WAIT_MS)
        .expect("the focused artifacts table keeps a row at 54x10");
    let screen = session.emulator.get_text();
    assert!(screen.contains("Secure files"), "{screen}");
    assert!(screen.contains("3f9a\u{2026}c21e"), "{screen}");
}

#[test]
fn downloads_run_one_after_another_into_the_current_directory() {
    let mut session = files_session(false, &[]);
    session
        .wait_for_screen_contains("artifacts.zip", WAIT_MS)
        .expect("the tab lists the rows");

    session.press_keys(b"d");
    wait_for_file(&mut session, "54321-rspec.zip");
    session.press_keys(b"J");
    session.press_keys(b"d");
    wait_for_file(&mut session, "ios-distribution.p12");
    session.press_keys(b"j");
    session.press_keys(b"d");
    wait_for_file(&mut session, "gcp-sa.json");

    session
        .wait_for_screen_contains("saved", WAIT_MS)
        .expect("a finished download shows on its row");
    let calls = session.get_cli_calls();
    let position = |needle: &str| {
        calls
            .find(needle)
            .unwrap_or_else(|| panic!("no call {needle:?}:\n{calls}"))
    };
    let repo = session
        .sandbox
        .repo_dir
        .canonicalize()
        .expect("the sandbox repository");
    let secure_file_download = |id: u64, name: &str| {
        format!(
            "securefile download --id {id} --path {}",
            repo.join(name).display()
        )
    };
    assert!(
        position("api /projects/test-owner%2Ftest-repo/jobs/54321/artifacts")
            < position(&secure_file_download(1, "ios-distribution.p12")),
        "{calls}"
    );
    assert!(
        position("securefile download --id 1") < position(&secure_file_download(2, "gcp-sa.json")),
        "{calls}"
    );
}

#[test]
fn a_second_download_stays_queued_while_the_first_one_runs() {
    let mut session = files_session(false, &[("TEST_GLAB_HANG_MATCH", "securefile download")]);
    session
        .wait_for_screen_contains("artifacts.zip", WAIT_MS)
        .expect("the tab lists the rows");

    session.press_keys(b"J");
    session.press_keys(b"d");
    session
        .wait_for_cli_call("securefile download --id 1", WAIT_MS)
        .expect("the first download starts");
    session.press_keys(b"J");
    session.press_keys(b"d");

    wait_for_row(&mut session, "rspec", |row| row.contains("queued"));
    session.settle(500);
    let calls = session.get_cli_calls();
    assert!(!calls.contains("/jobs/54321/artifacts"), "{calls}");
    let running_row = row_containing(&session, "ios-distribution.p12");
    assert!(
        !running_row.contains("saved") && !running_row.contains("queued"),
        "the running row shows its progress bar, not a result: {running_row}"
    );
}

#[test]
fn a_failed_download_marks_its_row_failed() {
    let mut session = files_session(false, &[("TEST_GLAB_FAIL_MATCH", "securefile download")]);
    session
        .wait_for_screen_contains("artifacts.zip", WAIT_MS)
        .expect("the tab lists the rows");

    session.press_keys(b"J");
    session.press_keys(b"d");

    wait_for_row(&mut session, "3f9a", |row| row.contains("failed"));
}

#[test]
fn keeping_an_artifact_posts_to_the_keep_endpoint_and_clears_its_expiry() {
    let mut session = files_session(false, &[]);
    session
        .wait_for_screen_contains("artifacts.zip", WAIT_MS)
        .expect("the tab lists the rows");
    wait_for_row(&mut session, "rspec", |row| row.contains("in "));

    session.press_keys(b"K");

    session
        .wait_for_cli_call(
            "-X POST /projects/test-owner%2Ftest-repo/jobs/54321/artifacts/keep",
            WAIT_MS,
        )
        .expect("the keep request is sent");
    session
        .wait_for_screen_contains("Keeping artifacts.zip past its expiry", WAIT_MS)
        .expect("the keep is confirmed");
    wait_for_row(&mut session, "rspec", |row| {
        row.contains("--") && !row.contains("in ")
    });
}

#[test]
fn picking_a_pipeline_lists_its_artifacts() {
    let mut session = files_session(false, &[]);
    session
        .wait_for_screen_contains("pipeline #99999", WAIT_MS)
        .expect("the branch pipeline is shown first");

    session.press_keys(b"p");
    session
        .wait_for_screen_contains("#12345", WAIT_MS)
        .expect("the selector lists the project's pipelines");
    session.send_input(b"\r");

    session
        .wait_for_screen_contains("pipeline #12345", WAIT_MS)
        .expect("the picked pipeline's artifacts are shown");
    let calls = session.get_cli_calls();
    assert!(calls.contains("/pipelines/12345/jobs?per_page="), "{calls}");
}

#[test]
fn picking_a_pipeline_before_the_initial_fetch_lands_still_lists_secure_files() {
    let mut session = files_session(false, &[("TEST_GLAB_HANG_MATCH", "ci list --output json")]);

    session.press_keys(b"p");
    session
        .wait_for_screen_contains("#12345", WAIT_MS)
        .expect("the selector lists the project's pipelines");
    session.send_input(b"\r");

    session
        .wait_for_screen_contains("pipeline #12345", WAIT_MS)
        .expect("the picked pipeline's artifacts are shown");
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("ios-distribution.p12") && screen.contains("gcp-sa.json"),
        "the still-outstanding initial fetch's secure files must not be lost: {screen}"
    );
}

#[test]
fn picking_a_pipeline_after_the_secure_files_failed_lists_them_again() {
    let mut session = files_session(
        false,
        &[
            ("TEST_GLAB_FAIL_MATCH", "/secure_files"),
            ("TEST_GLAB_FAIL_NTH", "1"),
        ],
    );
    session
        .wait_for_screen_contains("mock: 404 Not Found", WAIT_MS)
        .expect("the failed secure-files fetch is shown in its section");
    session
        .wait_for_screen_contains("artifacts.zip", WAIT_MS)
        .expect("the artifacts still load");

    session.press_keys(b"p");
    session
        .wait_for_screen_contains("#12345", WAIT_MS)
        .expect("the selector lists the project's pipelines");
    session.send_input(b"\r");

    session
        .wait_for_screen_contains("gcp-sa.json", WAIT_MS)
        .expect("the pick refetches the secure files whose fetch failed");
    let calls = session.get_cli_calls();
    assert_eq!(
        calls.matches("/secure_files?per_page=").count(),
        2,
        "{calls}"
    );
}

#[test]
fn github_lists_the_artifacts_of_the_run_without_secure_files() {
    let mut session = files_session(true, &[]);

    session
        .wait_for_screen_contains("coverage-report", WAIT_MS)
        .expect("the artifacts of the branch run are listed");

    wait_for_row(&mut session, "dist", |row| row.contains("4.1 MB"));
    wait_for_row(&mut session, "coverage-report", |row| {
        row.contains("expired")
    });
    let screen = session.emulator.get_text();
    assert!(!screen.contains("Secure files"), "{screen}");
    assert!(screen.contains("pipeline #12345"), "{screen}");
    let calls = session.get_cli_calls();
    assert!(
        calls.contains("/repos/test-owner/test-repo/actions/runs/12345/artifacts?per_page="),
        "{calls}"
    );
    assert!(!calls.contains("securefile"), "{calls}");
}

#[test]
fn github_downloads_an_artifact_by_run_and_name_and_leaves_gitlab_only_keys_alone() {
    let mut session = files_session(true, &[]);
    session
        .wait_for_screen_contains("coverage-report", WAIT_MS)
        .expect("the artifacts are listed");

    session.press_keys(b"K");
    session.press_keys(b"J");
    session.press_keys(b"d");

    let downloaded = session.sandbox.repo_dir.join("dist").join("content.txt");
    wait_until_exists(&mut session, &downloaded);
    let calls = session.get_cli_calls();
    let repo = session
        .sandbox
        .repo_dir
        .canonicalize()
        .expect("the sandbox repository");
    let download = format!(
        "run download 12345 -R test-owner/test-repo -n dist --dir {}",
        repo.join("dist").display()
    );
    assert!(calls.contains(&download), "{calls}");
    assert!(!calls.contains("keep"), "{calls}");
}

#[test]
fn an_expired_github_artifact_is_not_downloaded() {
    let mut session = files_session(true, &[]);
    session
        .wait_for_screen_contains("coverage-report", WAIT_MS)
        .expect("the artifacts are listed");

    session.press_keys(b"j");
    session.press_keys(b"d");

    session
        .wait_for_screen_contains("has expired and can no longer be downloaded", WAIT_MS)
        .expect("the refusal is shown");
    assert!(
        !session.get_cli_calls().contains("run download"),
        "{}",
        session.get_cli_calls()
    );
}
