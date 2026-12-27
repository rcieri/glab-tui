use crate::{Sandbox, TestSession};
use rstest::rstest;

/// Opens the GitLab Pipelines tab (Issues -> Merge Requests -> Pipelines)
/// and waits for the fixture pipeline.
fn session_on_pipelines(extra: &[(&str, &str)]) -> TestSession {
    let mut session = TestSession::with_envs(false, 40, 200, extra);
    session
        .wait_for_screen_contains("Issues", 5000)
        .expect("app starts");
    session.press_keys(b"ll");
    session
        .wait_for_screen_contains(PIPELINE_ROW, 5000)
        .expect("the pipeline is listed");
    session
}

/// The fixture pipeline's ID cell. The bare id also shows in the Terminal
/// pane's logged API calls.
const PIPELINE_ROW: &str = "#12345";

/// GitLab lists the commit only with each job, so the inspector must take
/// it from the jobs it fetched, next to the failed job and its reason.
#[test]
fn test_pipeline_inspector_shows_the_commit_and_why_jobs_failed() {
    let mut session = session_on_pipelines(&[("TEST_GLAB_FAILED_JOBS", "1")]);

    session.press_keys(b"i");
    session
        .wait_for_screen_contains("script failure", 5000)
        .expect("the failed job's reason is in the inspector");
    let text = session.emulator.get_text();
    assert!(text.contains("Failed Jobs"), "failure summary:\n{text}");
    assert!(text.contains("Bump parser to 2.1"), "commit title:\n{text}");
    assert!(text.contains("Grace Hopper"), "commit author:\n{text}");
}

/// GitLab's pipeline retry endpoint also reruns canceled jobs, so the
/// failed-jobs retry has to rerun each failed job on its own.
#[test]
fn test_retry_failed_on_gitlab_reruns_only_the_failed_jobs() {
    let mut session = session_on_pipelines(&[("TEST_GLAB_FAILED_JOBS", "1")]);

    session.press_keys(b"R");
    session
        .wait_for_cli_call("ci retry 54322", 5000)
        .expect("the failed job is retried");

    let calls = session.get_cli_calls();
    assert!(
        !calls.contains("ci retry 54321"),
        "the passing job is left alone:\n{calls}"
    );
    assert!(
        !calls.contains("/pipelines/12345/retry"),
        "the whole-pipeline retry is not used:\n{calls}"
    );
}

#[test]
fn retry_failed_on_gitlab_keeps_going_past_a_refused_job_and_reports_it() {
    let mut session = session_on_pipelines(&[
        ("TEST_GLAB_FAILED_JOBS", "1"),
        ("TEST_GLAB_FAIL_MATCH", "ci retry 54322"),
    ]);

    session.press_keys(b"R");
    session
        .wait_for_cli_call("ci retry 54323", 5000)
        .expect("the job after the refused one is still retried");
    session
        .wait_for_screen_contains("retried 1 of 2 failed jobs", 5000)
        .expect("the error says how many jobs were retried");
}

/// A retried job leaves the failed-jobs listing and shifts the pages after
/// it, so every page has to be read before the first retry.
#[test]
fn retry_failed_on_gitlab_reads_every_page_of_failed_jobs_before_retrying() {
    let mut session = session_on_pipelines(&[("TEST_GLAB_FAILED_JOBS_PAGES", "1")]);

    session.press_keys(b"R");
    session
        .wait_for_cli_call("ci retry 60001", 5000)
        .expect("the first failed job is retried");

    let calls = session.get_cli_calls();
    let second_page = calls
        .find("scope[]=failed&per_page=100&page=2")
        .unwrap_or_else(|| panic!("the second page is read:\n{calls}"));
    let first_retry = calls.find("ci retry").expect("a job was retried");
    assert!(
        second_page < first_retry,
        "every page is read before the first retry:\n{calls}"
    );
}

#[test]
fn test_retry_failed_on_github_reruns_the_failed_jobs_of_the_run() {
    let mut session = TestSession::new(true, 40, 200);
    session
        .wait_for_screen_contains("Issues", 5000)
        .expect("app starts");
    session.press_keys(b"ll");
    session
        .wait_for_screen_contains(PIPELINE_ROW, 5000)
        .expect("the run is listed");

    session.press_keys(b"R");
    session
        .wait_for_cli_call("run rerun 12345 --failed", 5000)
        .expect("gh reruns only the failed jobs");
}

/// The fixture pipeline succeeded, so stepping through Running and Failed
/// hides it, Success shows it again and the next step clears the filter.
#[test]
fn test_status_filter_key_steps_through_running_failed_success_and_all() {
    let mut session = session_on_pipelines(&[]);

    step_status_filter(&mut session, "RUNNING");
    session
        .wait_for_screen_without(PIPELINE_ROW, 5000)
        .expect("Running hides the succeeded pipeline");

    step_status_filter(&mut session, "FAILED");
    session.settle(300);
    assert!(
        !session.emulator.get_text().contains(PIPELINE_ROW),
        "Failed keeps the succeeded pipeline hidden"
    );

    step_status_filter(&mut session, "SUCCESS");
    session
        .wait_for_screen_contains(PIPELINE_ROW, 5000)
        .expect("Success shows the succeeded pipeline again");

    step_status_filter(&mut session, "ALL");
    session.settle(300);
    assert!(
        session.emulator.get_text().contains(PIPELINE_ROW),
        "clearing the filter keeps the pipeline listed"
    );
}

/// Presses the status filter key and waits for the step it announces. The
/// filter is applied in the same update as the notice.
fn step_status_filter(session: &mut TestSession, notice: &str) {
    session.press_keys(b"s");
    session
        .wait_for_screen_contains(&format!("Status filter: {notice}"), 5000)
        .expect("the filter step is announced");
}

/// A refresh of the Jobs tab fetches the pipeline opened from the Pipelines
/// tab again, not the checked-out branch's pipeline.
#[test]
fn a_jobs_tab_refresh_fetches_the_opened_pipeline_again() {
    const JOBS_CALL: &str = "/pipelines/12345/jobs";
    let mut session = session_on_pipelines(&[]);
    // `enter_jobs` (Alt+j) opens the pipeline's own jobs without descending.
    session.send_input(b"\x1bj");
    session
        .wait_for_screen_contains("rspec", 5000)
        .expect("the Jobs tab shows the opened pipeline's job");
    let before = session.get_cli_calls().matches(JOBS_CALL).count();

    session.press_keys(b"\x12");

    session
        .wait_for_cli_call_count(JOBS_CALL, before + 1, 5000)
        .expect("the refresh fetches the opened pipeline's jobs");
}

/// Whether a line of the screen holds both the opened pipeline's id and the
/// header's word for `status`.
fn header_shows(session: &TestSession, status: &str) -> bool {
    session
        .emulator
        .get_text()
        .lines()
        .any(|line| line.contains(PIPELINE_ROW) && line.contains(status))
}

/// A refresh of the Jobs tab reads the opened pipeline again, so its header
/// follows the pipeline past the state the Pipelines tab listed.
#[test]
fn a_jobs_tab_refresh_reads_the_opened_pipelines_state_again() {
    let mut session = session_on_pipelines(&[("TEST_GLAB_PIPELINE_STATUS", "failed")]);
    session.send_input(b"\x1bj");
    session
        .wait_for_screen_contains("rspec", 5000)
        .expect("the Jobs tab shows the opened pipeline's job");
    assert!(
        !header_shows(&session, "failed"),
        "the header starts from the listed state:\n{}",
        session.emulator.get_text()
    );

    session.press_keys(b"\x12");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !header_shows(&session, "failed") {
        assert!(
            std::time::Instant::now() < deadline,
            "the header never showed the state the refresh read:\n{}",
            session.emulator.get_text()
        );
        session.settle(50);
    }
}

/// Retrying, starting or cancelling a job ends in a refresh of the Jobs tab,
/// so a refresh that fails is reported like any other.
#[rstest]
#[case::retry(b"r", b"", "ci retry 54321")]
#[case::start(b"S", b"", "/jobs/54321/play")]
#[case::cancel(b"c", b"\x1b[D\r", "ci cancel job 54321")]
fn a_job_action_refetches_the_jobs_tab_and_reports_a_failed_refetch(
    #[case] key: &[u8],
    #[case] confirm: &[u8],
    #[case] action_call: &str,
) {
    const JOBS_CALL: &str = "/pipelines/12345/jobs";
    // The highlighted pipeline's preview and the opened Jobs tab list the
    // jobs first.
    let mut session = session_on_pipelines(&[
        ("TEST_GLAB_FAIL_MATCH", JOBS_CALL),
        ("TEST_GLAB_FAIL_NTH", "3"),
    ]);
    session
        .wait_for_cli_call_count(JOBS_CALL, 1, 5000)
        .expect("the highlighted pipeline's jobs are fetched");
    session.send_input(b"\x1bj");
    session
        .wait_for_screen_contains("rspec", 5000)
        .expect("the Jobs tab shows the pipeline's job");

    session.send_input(key);
    if !confirm.is_empty() {
        session.settle(300);
        session.send_input(confirm);
    }

    session
        .wait_for_cli_call(action_call, 5000)
        .expect("the action reaches GitLab");
    session
        .wait_for_screen_contains("Failed to fetch jobs for pipeline 12345", 8000)
        .expect("the failed refresh is reported");
}

/// A job action changes the status of its pipeline, so the list `Esc` leads
/// back to is fetched again once the action has landed.
#[test]
fn a_job_action_refetches_the_pipelines() {
    const LIST_CALL: &str = "/pipelines?per_page";
    let mut session = session_on_pipelines(&[]);
    session.send_input(b"\x1bj");
    session
        .wait_for_screen_contains("rspec", 5000)
        .expect("the Jobs tab shows the pipeline's job");
    let before = session.get_cli_calls().matches(LIST_CALL).count();

    session.send_input(b"r");

    session
        .wait_for_cli_call_count(LIST_CALL, before + 1, 5000)
        .expect("the pipelines are fetched again");
}

/// `Esc` back to the Pipelines tab closes the opened pipeline: the next visit
/// to the Jobs tab fetches the checked-out branch's pipeline instead of
/// showing the jobs that were open. The title names the opened pipeline
/// until then.
#[test]
fn esc_back_to_the_pipelines_tab_returns_the_jobs_tab_to_the_branch_pipeline() {
    // The mock's merge request pipeline, the newest for the branch.
    const BRANCH_JOBS_CALL: &str = "/pipelines/99999/jobs";
    const OPENED_JOBS_CALL: &str = "/pipelines/12345/jobs";
    let mut session = session_on_pipelines(&[]);
    session.send_input(b"\x1bj");
    session
        .wait_for_screen_contains("› #12345", 5000)
        .expect("the Jobs tab title names the opened pipeline");
    session
        .wait_for_screen_contains("rspec", 5000)
        .expect("the Jobs tab shows the opened pipeline's job");
    // After a refresh the tab counts as loaded, so only `Esc` makes the
    // next visit fetch.
    let before = session.get_cli_calls().matches(OPENED_JOBS_CALL).count();
    session.press_keys(b"\x12");
    session
        .wait_for_cli_call_count(OPENED_JOBS_CALL, before + 1, 5000)
        .expect("the refresh fetches the opened pipeline");
    session.settle(300);

    session.press_keys(b"\x1b");
    session.press_keys(b"l");

    session
        .wait_for_cli_call(BRANCH_JOBS_CALL, 5000)
        .expect("the Jobs tab fetches the branch pipeline's jobs");
    session
        .wait_for_screen_without("› #12345", 5000)
        .expect("the Jobs tab title no longer names the opened pipeline");
}

/// GitLab's pipeline list carries no duration and no user, so both come
/// from one GraphQL query over the listed pipelines.
#[test]
fn gitlab_pipelines_show_the_duration_and_user_from_graphql() {
    let mut session = session_on_pipelines(&[]);

    session
        .wait_for_screen_contains("2m 5s", 5000)
        .expect("the Duration column shows the pipeline's duration");

    session.press_keys(b"i");
    session
        .wait_for_screen_contains("@grace", 5000)
        .expect("the inspector names the user who ran the pipeline");
}

/// `glab ci view` refuses to run without a terminal, even with `-w`, so the
/// pipeline page is opened by URL.
#[test]
fn gitlab_pipelines_tab_opens_the_pipeline_page() {
    let mut session = session_on_pipelines(&[]);

    session.press_keys(b"o");
    session
        .wait_for_cli_call(
            "browser https://gitlab.com/test-owner/test-repo/-/pipelines/12345",
            5000,
        )
        .expect("o opens the pipeline's page through the browser mock");
}

/// A watched pipeline is polled on its own, from the pipeline API, and once it
/// stopped running its row, the header and the desktop notifier say how.
#[test]
fn a_watched_gitlab_pipeline_is_announced_once_it_stops_running() {
    let mut session = session_on_pipelines(&[("TEST_GLAB_PIPELINE_RUNNING", "1")]);
    session
        .wait_for_screen_contains("RUNNING", 5000)
        .expect("the pipeline is listed as running");

    session.press_keys(b"w");
    session
        .wait_for_cli_call("api /projects/test-owner%2Ftest-repo/pipelines/12345", 5000)
        .expect("the watched pipeline is polled");
    session
        .wait_for_cli_call(
            "Pipeline #12345 on main succeeded test-owner/test-repo",
            5000,
        )
        .expect("the desktop notifier announces the outcome");
    session
        .wait_for_screen_contains("Pipeline #12345 on main succeeded", 5000)
        .expect("the header announces the outcome");
    session
        .wait_for_screen_contains("SUCCESS", 5000)
        .expect("the row shows the status the poll read");
}

#[test]
fn a_watched_github_run_is_announced_once_it_stops_running() {
    let mut session = TestSession::with_envs(true, 40, 200, &[("TEST_GH_RUN_IN_PROGRESS", "1")]);
    session
        .wait_for_screen_contains("Issues", 5000)
        .expect("app starts");
    session.press_keys(b"ll");
    session
        .wait_for_screen_contains("RUNNING", 5000)
        .expect("the run is listed as in progress");

    session.press_keys(b"w");
    session
        .wait_for_cli_call("api repos/test-owner/test-repo/actions/runs/12345", 5000)
        .expect("the watched run is polled");
    session
        .wait_for_cli_call("Action #12345 on main failed test-owner/test-repo", 5000)
        .expect("the desktop notifier announces the outcome");
}

/// The first bridges call lists the children on `Enter`, the second is the
/// refresh.
#[test]
fn a_failed_refresh_of_a_child_list_is_marked_and_logged() {
    let mut session = session_on_pipelines(&[
        ("TEST_GLAB_FAIL_MATCH", "/bridges"),
        ("TEST_GLAB_FAIL_NTH", "2"),
    ]);
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("#2001", 5000)
        .expect("the child pipeline is listed");

    session.send_input(b"\x12"); // Ctrl+r

    session
        .wait_for_screen_contains("Offline: refresh failed", 5000)
        .expect("the header marks the child list");
    session
        .wait_for_screen_contains("mock: 404 Not Found", 5000)
        .expect("the failure is logged in the Terminal tab");
    let text = session.emulator.get_text();
    assert!(text.contains("#2001"), "the rows stay:\n{text}");
}

/// `Enter` logs the one bridges call the Terminal pane shows. A periodic
/// refresh starts only once the one before it was answered, so at the third
/// call the first refresh is done.
#[test]
fn a_periodic_refresh_of_a_child_list_logs_nothing() {
    let sandbox = Sandbox::new(false).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(
        conf_dir.join("config.toml"),
        "refresh_interval_seconds = 1\n",
    )
    .unwrap();
    let mut session = TestSession::launch(sandbox, 40, 200, &[]);
    session
        .wait_for_screen_contains("Issues", 5000)
        .expect("app starts");
    session.press_keys(b"ll");
    session
        .wait_for_screen_contains(PIPELINE_ROW, 5000)
        .expect("the pipeline is listed");
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("#2001", 5000)
        .expect("the child pipeline is listed");

    session
        .wait_for_cli_call_count("/bridges", 3, 10000)
        .expect("the child list refreshes periodically");
    session.settle(500);

    let text = session.emulator.get_text();
    assert_eq!(text.matches("FETCHING BRIDGES").count(), 1, "{text}");
}
