//! End-to-end coverage for the Jobs tab's tree: jobs under their stage
//! (GitLab) or with their steps (GitHub), the log tail of the highlighted job
//! beside it, the first failed job highlighted on open, and the pipeline
//! header with what triggered it.
//!
//! `TEST_GLAB_STAGED_JOBS` and `TEST_GH_STEP_JOBS` serve jobs with stages and
//! steps. `TEST_GLAB_TRACE_DIR` and `TEST_GH_TRACE_DIR` serve one log per job,
//! named `<job id>.log`.

use std::time::{Duration, Instant};

use rstest::rstest;

use crate::{Sandbox, TestSession};

const COLUMNS_WITHOUT_STAGE: &str = "[jobs]\ncolumns = [\"ID\", \"Status\", \"Name\"]\n";

/// Writes one log per `(job id, log)` into a directory of the sandbox and
/// returns its path.
fn write_logs(sandbox: &Sandbox, logs: &[(u64, &str)]) -> String {
    let dir = sandbox.temp_dir.path().join("logs");
    std::fs::create_dir_all(&dir).unwrap();
    for (job_id, log) in logs {
        std::fs::write(dir.join(format!("{job_id}.log")), log).unwrap();
    }
    dir.to_str().unwrap().to_string()
}

fn write_config(sandbox: &Sandbox, config: &str) {
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(conf_dir.join("config.toml"), config).unwrap();
}

/// Waits until one line of the screen holds every one of `parts`, and fails
/// with the screen once `timeout_ms` passed without one. The header's
/// pipeline facts and its failed-job count arrive with separate fetches, so
/// neither part alone says the line is complete.
fn wait_for_line_with_all(session: &mut TestSession, parts: &[&str], timeout_ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let screen = session.emulator.get_text();
        if screen
            .lines()
            .any(|line| parts.iter().all(|part| line.contains(part)))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "no line holds all of {parts:?}:\n{screen}"
        );
        session.settle(50);
    }
}

/// GitLab's Jobs tab for the fixture pipeline: stages `prepare` (compile),
/// `verify` (unit failed, lint) and `ship` (prod, manual).
fn gitlab_staged_jobs(extra: &[(&str, &str)]) -> TestSession {
    let sandbox = Sandbox::new(false).unwrap();
    write_config(&sandbox, COLUMNS_WITHOUT_STAGE);
    let logs = write_logs(
        &sandbox,
        &[
            (101, "COMPILE-LOG-LINE\n"),
            (103, "running tests\nUNIT-LOG-LINE\n"),
            (104, "LINT-LOG-LINE\n"),
        ],
    );
    let mut envs = vec![
        ("TEST_GLAB_STAGED_JOBS", "1"),
        ("TEST_GLAB_TRACE_DIR", logs.as_str()),
    ];
    envs.extend_from_slice(extra);
    let mut session = TestSession::launch(sandbox, 40, 160, &envs);
    session
        .wait_for_screen_contains("Issues", 30000)
        .expect("app starts");
    session.send_input(b"ll");
    session
        .wait_for_screen_contains("12345", 15000)
        .expect("the pipeline is listed");
    session.send_input(b"\x1bj"); // Alt+j: the pipeline's own jobs
    session
        .wait_for_screen_contains("compile", 15000)
        .expect("the pipeline's jobs are listed");
    session
}

/// The screen's text left of the preview pane, which is the table and what
/// stands left of it.
fn table_text(screen: &str) -> String {
    let preview_column = screen
        .lines()
        .find(|line| line.contains("Preview:"))
        .and_then(|line| line.rfind('┌').map(|byte| line[..byte].chars().count()))
        .expect("the preview pane is open");
    screen
        .lines()
        .map(|line| line.chars().take(preview_column).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The row of the table `needle` is on.
fn line_of(screen: &str, needle: &str) -> usize {
    let table = table_text(screen);
    table
        .lines()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} is not in the table:\n{table}"))
}

fn trace_calls(session: &TestSession) -> Vec<String> {
    session
        .get_cli_calls()
        .lines()
        .filter(|line| line.contains("/trace"))
        .map(str::to_string)
        .collect()
}

#[test]
fn gitlab_jobs_are_listed_under_their_stage_in_pipeline_order() {
    let mut session = gitlab_staged_jobs(&[]);
    session
        .wait_for_screen_contains("ship", 5000)
        .expect("every stage is drawn");

    let screen = session.emulator.get_text();
    let order = [
        "prepare", "compile", "verify", "unit", "lint", "ship", "prod",
    ]
    .map(|needle| line_of(&screen, needle));
    assert!(
        order.is_sorted(),
        "stages above their jobs, in order: {order:?}\n{screen}"
    );
}

#[test]
fn gitlab_opens_on_the_first_failed_job_and_shows_its_log_tail() {
    let mut session = gitlab_staged_jobs(&[]);

    for drawn in ["UNIT-LOG-LINE", "Job #103", "unit log", "2 lines"] {
        session
            .wait_for_screen_contains(drawn, 15000)
            .unwrap_or_else(|error| panic!("{drawn:?} is drawn: {error}"));
    }

    let screen = session.emulator.get_text();
    assert!(
        screen.contains("Job #103"),
        "the failed job is highlighted:\n{screen}"
    );
    assert!(
        screen.contains("unit log"),
        "the tail names its job:\n{screen}"
    );
    assert!(
        screen.contains("2 lines"),
        "the tail counts the log:\n{screen}"
    );
    assert!(!screen.contains("COMPILE-LOG-LINE"), "{screen}");
    assert_eq!(
        trace_calls(&session),
        ["glab api /projects/test-owner%2Ftest-repo/jobs/103/trace"],
        "only the highlighted job's log is read"
    );
}

#[test]
fn moving_the_cursor_loads_the_highlighted_jobs_log_tail() {
    let mut session = gitlab_staged_jobs(&[]);
    session
        .wait_for_screen_contains("UNIT-LOG-LINE", 15000)
        .expect("the first failed job's tail is shown");

    session.send_input(b"j");
    session
        .wait_for_screen_contains("LINT-LOG-LINE", 15000)
        .expect("the next job's tail replaces it");
    session
        .wait_for_screen_contains("Job #104", 15000)
        .expect("the next job is highlighted");
    session
        .wait_for_screen_without("UNIT-LOG-LINE", 15000)
        .expect("the previous tail is gone");
    let screen = session.emulator.get_text();
    assert!(!screen.contains("UNIT-LOG-LINE"), "{screen}");
    assert!(screen.contains("Job #104"), "{screen}");

    // The manual job has no log to read.
    session.send_input(b"j");
    session
        .wait_for_screen_contains("Job #105", 15000)
        .expect("the manual job is highlighted");
    session.settle(1500);
    let calls = trace_calls(&session);
    assert_eq!(
        calls,
        [
            "glab api /projects/test-owner%2Ftest-repo/jobs/103/trace",
            "glab api /projects/test-owner%2Ftest-repo/jobs/104/trace",
        ],
        "{calls:?}"
    );
}

#[test]
fn scrolling_past_jobs_reads_only_the_log_the_cursor_stops_on() {
    let mut session = gitlab_staged_jobs(&[]);
    session
        .wait_for_screen_contains("UNIT-LOG-LINE", 15000)
        .expect("the first failed job's tail is shown");

    session.send_input(b"jjk");
    session
        .wait_for_screen_contains("LINT-LOG-LINE", 15000)
        .expect("the tail of the job the cursor stopped on");

    let calls = trace_calls(&session);
    assert_eq!(
        calls,
        [
            "glab api /projects/test-owner%2Ftest-repo/jobs/103/trace",
            "glab api /projects/test-owner%2Ftest-repo/jobs/104/trace",
        ],
        "the manual job passed on the way has no log, so {calls:?}"
    );
}

#[test]
fn a_stage_folds_into_its_first_job_and_unfolds_again() {
    let mut session = gitlab_staged_jobs(&[]);
    session
        .wait_for_screen_contains("UNIT-LOG-LINE", 15000)
        .expect("the first failed job is highlighted");

    session.send_input(b"z");
    session
        .wait_for_screen_without("lint", 5000)
        .expect("the folded stage hides its other jobs");
    session
        .wait_for_screen_contains("2 jobs", 5000)
        .expect("the folded stage counts them");
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("2 jobs"),
        "the folded stage counts them:\n{screen}"
    );
    assert!(
        screen.contains("compile") && screen.contains("prod"),
        "{screen}"
    );

    session.send_input(b"z");
    session
        .wait_for_screen_contains("lint", 5000)
        .expect("unfolding lists them again");
}

#[test]
fn every_stage_folds_and_unfolds_at_once() {
    let mut session = gitlab_staged_jobs(&[]);
    session
        .wait_for_screen_contains("UNIT-LOG-LINE", 15000)
        .expect("the first failed job is highlighted");

    session.send_input(b"Z");
    session
        .wait_for_screen_without("compile", 5000)
        .expect("every stage is folded into one row");
    for gone in ["lint", "prod"] {
        session
            .wait_for_screen_without(gone, 5000)
            .unwrap_or_else(|error| panic!("{gone:?} is folded away: {error}"));
    }
    let folded = session.emulator.get_text();
    assert!(
        !folded.contains("lint") && !folded.contains("prod"),
        "{folded}"
    );

    session.send_input(b"Z");
    session
        .wait_for_screen_contains("compile", 5000)
        .expect("every stage is unfolded again");
}

#[test]
fn the_header_names_the_pipeline_its_trigger_and_how_many_jobs_failed() {
    let mut session = gitlab_staged_jobs(&[("TEST_GLAB_MR_PIPELINE", "1")]);

    wait_for_line_with_all(
        &mut session,
        &[
            "#12345",
            "failed",
            "a1b2c3d",
            "merge request !7",
            "1 of 4 failed",
        ],
        15000,
    );
}

/// Opened straight on the Jobs tab, there is no Pipelines listing to take the
/// actor and duration from.
#[rstest]
#[case::gitlab(false, "#99999", "2m 5s")]
#[case::github(true, "#12345", "2m 0s")]
fn the_header_names_the_branch_pipelines_actor_and_duration_without_a_listing(
    #[case] is_github: bool,
    #[case] pipeline: &str,
    #[case] duration: &str,
) {
    let sandbox = Sandbox::new(is_github).unwrap();
    write_config(&sandbox, "active_tab = \"jobs\"\n");
    let mut session = TestSession::launch(sandbox, 40, 160, &[]);

    wait_for_line_with_all(&mut session, &[pipeline, "@grace", duration], 30000);
}

#[test]
fn retry_pipeline_key_reruns_the_whole_pipeline_from_the_jobs_tab() {
    let mut session = gitlab_staged_jobs(&[]);

    session.send_input(b"R");

    session
        .wait_for_cli_call("/pipelines/12345/retry", 15000)
        .expect("the pipeline is retried");
}

/// GitHub's Jobs tab for the fixture run: `lint` (listed first) passed and
/// `build` failed.
fn github_jobs_with_steps() -> TestSession {
    let sandbox = Sandbox::new(true).unwrap();
    write_config(&sandbox, "active_tab = \"jobs\"\n");
    let logs = write_logs(
        &sandbox,
        &[
            (201, "LINT-LOG-LINE\n"),
            (202, "compiling\nBUILD-LOG-LINE\n"),
        ],
    );
    let envs = [
        ("TEST_GH_STEP_JOBS", "1"),
        ("TEST_GH_TRACE_DIR", logs.as_str()),
    ];
    TestSession::launch(sandbox, 40, 160, &envs)
}

#[test]
fn github_opens_on_the_first_failed_job_with_its_steps_and_log_tail() {
    let mut session = github_jobs_with_steps();

    session
        .wait_for_screen_contains("BUILD-LOG-LINE", 30000)
        .expect("the failed job's log tail is shown");
    for drawn in ["Job #202", "Post cleanup", "lint"] {
        session
            .wait_for_screen_contains(drawn, 15000)
            .unwrap_or_else(|error| panic!("{drawn:?} is drawn: {error}"));
    }

    let screen = session.emulator.get_text();
    assert!(
        screen.contains("Job #202"),
        "the failed job is highlighted:\n{screen}"
    );
    let order = [
        "lint",
        "build",
        "Set up job",
        "Compile sources",
        "Post cleanup",
    ]
    .map(|needle| line_of(&screen, needle));
    assert!(
        order.is_sorted(),
        "steps under their job: {order:?}\n{screen}"
    );
    assert!(
        !screen.contains("Checkout code"),
        "only the highlighted job lists its steps:\n{screen}"
    );
}

#[test]
fn github_moving_the_cursor_swaps_the_steps_and_the_log_tail() {
    let mut session = github_jobs_with_steps();
    session
        .wait_for_screen_contains("BUILD-LOG-LINE", 30000)
        .expect("the failed job's log tail is shown");

    session.send_input(b"k");

    session
        .wait_for_screen_contains("LINT-LOG-LINE", 15000)
        .expect("the passing job's log tail is shown");
    for drawn in ["Checkout code", "Run linter"] {
        session
            .wait_for_screen_contains(drawn, 15000)
            .unwrap_or_else(|error| panic!("{drawn:?} is drawn: {error}"));
    }
    for gone in ["Compile sources", "BUILD-LOG-LINE"] {
        session
            .wait_for_screen_without(gone, 15000)
            .unwrap_or_else(|error| panic!("{gone:?} is gone: {error}"));
    }
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("Checkout code") && screen.contains("Run linter"),
        "{screen}"
    );
    assert!(
        !screen.contains("Compile sources") && !screen.contains("BUILD-LOG-LINE"),
        "{screen}"
    );
}

#[test]
fn github_header_names_the_run_its_event_and_how_many_jobs_failed() {
    let mut session = github_jobs_with_steps();

    wait_for_line_with_all(
        &mut session,
        &["#12345", "main", "a1b2c3d", "push", "1 of 2 failed"],
        30000,
    );
}
