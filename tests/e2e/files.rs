//! End-to-end coverage for the Files tab: the secure files and the artifacts
//! of the checked-out branch's pipeline are listed, downloads queue up and
//! land in the directory glab-tui runs in, `K` keeps a GitLab artifact, and
//! GitHub shows the artifacts of the run alone.
//!
//! The mock `glab` serves two secure files (`ios-distribution.p12`, long
//! expired, then `gcp-sa.json`, which never expires) for `securefile list`,
//! and the job `rspec` with its 4.1 MB `artifacts.zip` for the pipeline jobs,
//! in pipeline 99999: the open merge request's pipeline is newer than the
//! branch's own. Its downloads write `<file name>` for a secure file and
//! `artifact-of-<job>.txt` for an artifact into the working directory, the
//! sandbox's repository.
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
    let artifact = row_containing(&session, "rspec");
    assert!(
        artifact.contains("rspec") && artifact.contains("4.1 MB"),
        "{artifact}"
    );
    let calls = session.get_cli_calls();
    assert!(
        calls.contains("securefile list -R test-owner/test-repo --per-page"),
        "{calls}"
    );
    assert!(calls.contains("/pipelines/99999/jobs?per_page="), "{calls}");
}

#[test]
fn downloads_run_one_after_another_into_the_current_directory() {
    let mut session = files_session(false, &[]);
    session
        .wait_for_screen_contains("artifacts.zip", WAIT_MS)
        .expect("the tab lists the rows");

    session.press_keys(b"d");
    wait_for_file(&mut session, "artifact-of-rspec.txt");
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
    assert!(
        position("job artifact -R test-owner/test-repo -- main rspec")
            < position("securefile download --id 1 --path ./ios-distribution.p12"),
        "{calls}"
    );
    assert!(
        position("securefile download --id 1")
            < position("securefile download --id 2 --path ./gcp-sa.json"),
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

    session
        .wait_for_screen_contains("queued", WAIT_MS)
        .expect("the second row waits");
    session.settle(500);
    let calls = session.get_cli_calls();
    assert!(!calls.contains("job artifact"), "{calls}");
    assert!(
        row_containing(&session, "rspec").contains("queued"),
        "{}",
        session.emulator.get_text()
    );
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

    session
        .wait_for_screen_contains("failed", WAIT_MS)
        .expect("the row shows the failure");
    assert!(
        row_containing(&session, "ios-distribution.p12").contains("failed"),
        "{}",
        session.emulator.get_text()
    );
}

#[test]
fn keeping_an_artifact_posts_to_the_keep_endpoint_and_clears_its_expiry() {
    let mut session = files_session(false, &[]);
    session
        .wait_for_screen_contains("artifacts.zip", WAIT_MS)
        .expect("the tab lists the rows");
    assert!(
        row_containing(&session, "rspec").contains("in "),
        "the artifact expires: {}",
        session.emulator.get_text()
    );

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
    let row = row_containing(&session, "rspec");
    assert!(row.contains("--") && !row.contains("in "), "{row}");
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
fn github_lists_the_artifacts_of_the_run_without_secure_files() {
    let mut session = files_session(true, &[]);

    session
        .wait_for_screen_contains("coverage-report", WAIT_MS)
        .expect("the artifacts of the branch run are listed");

    let screen = session.emulator.get_text();
    assert!(!screen.contains("Secure files"), "{screen}");
    assert!(screen.contains("pipeline #12345"), "{screen}");
    assert!(
        row_containing(&session, "dist").contains("4.1 MB"),
        "{screen}"
    );
    assert!(
        row_containing(&session, "coverage-report").contains("expired"),
        "{screen}"
    );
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
    assert!(
        calls.contains("run download 12345 -R test-owner/test-repo -n dist"),
        "{calls}"
    );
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
