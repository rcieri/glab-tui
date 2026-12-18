//! End-to-end coverage for the generic list-tab model on the Issues, MRs/PRs,
//! Pipelines, Jobs, Todos, Milestones, Runners, Releases, Branches and
//! Environments tabs: exact rendered cells, search running through the cached
//! view, search reaching the Release Notes column under the label the table
//! shows, the Issues, MRs/PRs, Pipelines and Jobs columns only one host or the
//! group scope has, and the Todos cells that read the host.

use crate::{Sandbox, TestSession};

#[test]
fn runners_tab_renders_typed_columns_and_filters_through_the_view() {
    let config = "active_tab = \"runners\"\n";
    let mut session = TestSession::with_config(false, 24, 100, Some(config));
    session
        .wait_for_screen_contains("Shared Runner 1", 8000)
        .expect("the runners fixture loads");
    let screen = session.emulator.get_text();
    assert!(screen.contains("#9876"), "ID cell missing: {screen}");
    assert!(
        screen.contains("ONLINE"),
        "status cell shows the display text"
    );
    assert!(screen.contains("YES"), "active cell shows the display text");

    session.send_input(b"/");
    session.send_input(b"no such runner");
    session
        .wait_for_screen_without("Shared Runner 1", 5000)
        .expect("search must filter the runners view");

    session.send_input(b"\x15"); // Ctrl+U clears the search bar
    session.send_input(b"\x1b"); // Esc closes it
    session
        .wait_for_screen_contains("Shared Runner 1", 5000)
        .expect("clearing the search lists every runner again");
}

#[test]
fn releases_search_matches_the_release_notes_column() {
    let config = "active_tab = \"releases\"\n[releases]\ncolumns = [\"Tag\", \"Release Notes\"]\n";
    let mut session = TestSession::with_config(false, 24, 100, Some(config));
    session
        .wait_for_screen_contains("v1.1.0", 8000)
        .expect("the releases fixture loads");

    session.send_input(b"/");
    session.send_input(b"pagination");
    session
        .wait_for_screen_without("v1.0.0", 5000)
        .expect("search must match the Release Notes column");
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("v1.1.0") && !screen.contains("v1.0.0"),
        "search must match the Release Notes column: {screen}"
    );
}

#[test]
fn branches_tab_shows_flag_badges_from_typed_columns() {
    let config = "active_tab = \"branches\"\n";
    let mut session = TestSession::with_config(false, 24, 100, Some(config));
    session
        .wait_for_screen_contains("main", 8000)
        .expect("the branches fixture loads");
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("YES"),
        "the default flag shows YES: {screen}"
    );
    session.send_input(b"/");
    session.send_input(b"feature");
    session
        .wait_for_screen_without("main", 5000)
        .expect("search must filter the branches view");
}

/// Every Jobs column enabled, the host-only ones of both hosts included.
const JOBS_WITH_EVERY_COLUMN: &str = "active_tab = \"jobs\"\n[jobs]\ncolumns = \
    [\"ID\", \"Stage\", \"Status\", \"Name\", \"Runner\", \"Needs\"]\n";

fn jobs_session(is_github: bool, envs: &[(&str, &str)]) -> TestSession {
    let sandbox = Sandbox::new(is_github).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(conf_dir.join("config.toml"), JOBS_WITH_EVERY_COLUMN).unwrap();
    TestSession::launch(sandbox, 24, 140, envs)
}

#[test]
fn gitlab_jobs_tab_leaves_out_the_github_only_columns_and_searches_through_the_view() {
    // The mock lists two jobs, rspec and rubocop.
    let mut session = jobs_session(false, &[("TEST_GLAB_FAILED_JOBS", "1")]);
    session
        .wait_for_screen_contains("rubocop", 15000)
        .expect("the jobs fixture loads");
    let screen = session.emulator.get_text();
    assert!(screen.contains("Stage"), "Stage header missing: {screen}");
    assert!(
        !screen.contains("Runner") && !screen.contains("Needs"),
        "GitHub-only columns drawn on GitLab: {screen}"
    );

    session.send_input(b"/");
    session.send_input(b"rubocop");
    session
        .wait_for_screen_without("rspec", 5000)
        .expect("search must filter the jobs view");
}

#[test]
fn github_jobs_tab_leaves_out_the_gitlab_only_stage_column_and_searches_through_the_view() {
    let mut session = jobs_session(true, &[]);
    session
        .wait_for_screen_contains("rspec", 15000)
        .expect("the jobs fixture loads");
    let screen = session.emulator.get_text();
    assert!(screen.contains("Runner"), "Runner header missing: {screen}");
    assert!(
        !screen.contains("Stage"),
        "the GitLab-only Stage column drawn on GitHub: {screen}"
    );

    session.send_input(b"/");
    session.send_input(b"no such job");
    // The job summary under the table still names the job.
    session
        .wait_for_screen_without("#54321", 5000)
        .expect("search must filter the jobs view");
}

fn todos_session(is_github: bool) -> TestSession {
    let sandbox = Sandbox::new(is_github).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(
        conf_dir.join("config.toml"),
        "active_tab = \"todos\"\n[layout]\nnav_visible = false\n",
    )
    .unwrap();
    TestSession::launch(sandbox, 24, 140, &[])
}

#[test]
fn gitlab_todos_tab_marks_merge_requests_with_a_bang_and_searches_through_the_view() {
    // The mock lists issue #8 (Ship worktree eight), issue #7 (Foreign seven)
    // and MR !2 (Review pagination).
    let mut session = todos_session(false);
    session
        .wait_for_screen_contains("Review pagination", 15000)
        .expect("the todos fixture loads");
    let screen = session.emulator.get_text();
    for row in [
        ["NEW", "MR", "!2", "Review pagination"],
        ["NEW", "Issue", "#8", "Ship worktree eight"],
        ["Issue", "#7", "other-group/other-repo", "Foreign seven"],
    ] {
        assert!(
            screen
                .lines()
                .any(|line| row.iter().all(|cell| line.contains(cell))),
            "no row shows {row:?}: {screen}"
        );
    }

    session.send_input(b"/");
    session.send_input(b"pagination");
    session
        .wait_for_screen_without("Ship worktree eight", 5000)
        .expect("search must filter the todos view");
    assert!(session.emulator.get_text().contains("Review pagination"));
}

#[test]
fn github_todos_tab_marks_an_issue_with_a_hash_and_searches_through_the_view() {
    // The mock lists one unread notification for issue #1.
    let mut session = todos_session(true);
    session
        .wait_for_screen_contains("Todo Item 1", 15000)
        .expect("the notifications fixture loads");
    let screen = session.emulator.get_text();
    let row = ["NEW", "Issue", "#1", "test-owner/test-repo", "Todo Item 1"];
    assert!(
        screen
            .lines()
            .any(|line| row.iter().all(|cell| line.contains(cell))),
        "no row shows {row:?}: {screen}"
    );

    session.send_input(b"/");
    session.send_input(b"no such notification");
    session
        .wait_for_screen_without("Todo Item 1", 5000)
        .expect("search must filter the notifications view");
}

/// The Issues columns of both hosts and the group scope, Project first.
const ISSUES_WITH_PROJECT: &str =
    "active_tab = \"issues\"\n[issues]\ncolumns = [\"Project\", \"ID\", \"Title\", \"Due Date\"]\n";

fn issues_session(is_github: bool, args: &[&str]) -> TestSession {
    let sandbox = Sandbox::new(is_github).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(conf_dir.join("config.toml"), ISSUES_WITH_PROJECT).unwrap();
    TestSession::launch_with_args(sandbox, 24, 140, args, &[])
}

#[test]
fn gitlab_issues_tab_shows_the_due_date_column_and_searches_through_the_view() {
    // The mock lists issue #7 (Worktree for seven) and #8 (Worktree for eight).
    let mut session = issues_session(false, &[]);
    session
        .wait_for_screen_contains("Worktree for eight", 15000)
        .expect("the issues fixture loads");
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("Due Date"),
        "Due Date header missing: {screen}"
    );
    assert!(
        !screen.contains("Project"),
        "the group-scope Project column drawn in a repository: {screen}"
    );

    session.send_input(b"/");
    session.send_input(b"eight");
    session
        .wait_for_screen_without("Worktree for seven", 5000)
        .expect("search must filter the issues view");
    assert!(session.emulator.get_text().contains("Worktree for eight"));
}

#[test]
fn github_issues_tab_leaves_out_the_gitlab_only_due_date_column() {
    // The mock lists issue #7 (Bug: Crash on startup).
    let mut session = issues_session(true, &[]);
    session
        .wait_for_screen_contains("Crash on startup", 15000)
        .expect("the issues fixture loads");
    let screen = session.emulator.get_text();
    assert!(screen.contains("#7"), "ID cell missing: {screen}");
    assert!(
        !screen.contains("Due Date"),
        "the GitLab-only Due Date column drawn on GitHub: {screen}"
    );

    session.send_input(b"/");
    session.send_input(b"no such issue");
    session
        .wait_for_screen_without("Crash on startup", 5000)
        .expect("search must filter the issues view");
}

#[test]
fn group_scope_issues_tab_shows_each_issues_project() {
    // The mock lists issue #5 in test-group/alpha and in test-group/beta.
    let mut session = issues_session(false, &["-g", "test-group"]);
    session
        .wait_for_screen_contains("Beta crash", 15000)
        .expect("the group issues fixture loads");
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("Project"),
        "Project header missing: {screen}"
    );
    // The Project column is too narrow for the whole path at this width.
    for project in ["test-group/alp", "test-group/bet"] {
        assert!(screen.contains(project), "{project} cell missing: {screen}");
    }

    // Only the Project cell holds the path, so this finds the row through it.
    session.send_input(b"/");
    session.send_input(b"test-group/alpha");
    session
        .wait_for_screen_without("Beta crash", 5000)
        .expect("search must filter the group issues view");
    assert!(
        session.emulator.get_text().contains("Alpha crash"),
        "search by project must keep the alpha issue"
    );
}

/// The MRs/PRs columns of both hosts and both scopes, Project first.
const MRS_WITH_PROJECT: &str = "active_tab = \"mrs\"\n[mrs]\ncolumns = [\"Project\", \"ID\", \"Title\", \"Pipeline\", \"Stack\"]\n";

fn mrs_session(is_github: bool, args: &[&str]) -> TestSession {
    let sandbox = Sandbox::new(is_github).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(conf_dir.join("config.toml"), MRS_WITH_PROJECT).unwrap();
    TestSession::launch_with_args(sandbox, 24, 140, args, &[])
}

#[test]
fn gitlab_mrs_tab_shows_the_pipeline_column_and_searches_through_the_view() {
    // The mock lists MR !2 (Feature: Add pagination support).
    let mut session = mrs_session(false, &[]);
    session
        .wait_for_screen_contains("Add pagination support", 15000)
        .expect("the MRs fixture loads");
    let screen = session.emulator.get_text();
    assert!(screen.contains("!2"), "ID cell missing: {screen}");
    assert!(
        screen.contains("Pipeline"),
        "Pipeline header missing: {screen}"
    );
    for absent in ["Project", "Stack"] {
        assert!(
            !screen.contains(absent),
            "the {absent} column drawn in a GitLab repository: {screen}"
        );
    }

    session.send_input(b"/");
    session.send_input(b"no such merge request");
    session
        .wait_for_screen_without("Add pagination support", 5000)
        .expect("search must filter the MRs view");
}

#[test]
fn github_prs_tab_names_the_pipeline_column_action_and_shows_the_stack_column() {
    // The mock lists PRs #11 (Stack top), #10, #12 (Lone change) and #1.
    let mut session = mrs_session(true, &[]);
    session
        .wait_for_screen_contains("Lone change", 15000)
        .expect("the PRs fixture loads");
    let screen = session.emulator.get_text();
    assert!(screen.contains("!12"), "ID cell missing: {screen}");
    for header in ["Action", "Stack"] {
        assert!(screen.contains(header), "{header} header missing: {screen}");
    }
    assert!(
        !screen.contains("Project"),
        "the group-scope Project column drawn in a repository: {screen}"
    );

    session.send_input(b"/");
    session.send_input(b"lone");
    session
        .wait_for_screen_without("Stack top", 5000)
        .expect("search must filter the PRs view");
    assert!(session.emulator.get_text().contains("Lone change"));
}

#[test]
fn group_scope_mrs_tab_shows_each_mrs_project() {
    // The mock lists MR !5 in test-group/alpha and in test-group/beta.
    let mut session = mrs_session(false, &["-g", "test-group"]);
    session
        .wait_for_screen_contains("Beta feature", 15000)
        .expect("the group MRs fixture loads");
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("Project"),
        "Project header missing: {screen}"
    );
    // The Project column is too narrow for the whole path at this width.
    for project in ["test-group/alp", "test-group/bet"] {
        assert!(screen.contains(project), "{project} cell missing: {screen}");
    }

    // Only the Project cell holds the path, so this finds the row through it.
    session.send_input(b"/");
    session.send_input(b"test-group/alpha");
    session
        .wait_for_screen_without("Beta feature", 5000)
        .expect("search must filter the group MRs view");
    assert!(
        session.emulator.get_text().contains("Alpha feature"),
        "search by project must keep the alpha MR"
    );
}

/// Every Pipelines column of both hosts and both scopes.
const PIPELINES_WITH_EVERY_COLUMN: &str = "active_tab = \"pipelines\"\n[pipelines]\ncolumns = \
    [\"Project\", \"ID\", \"Status\", \"Stages\", \"Source\", \"Name\", \"Event\", \"SHA\", \
    \"Actor\", \"Created\", \"Duration\", \"Ref\"]\n";

fn pipelines_session(is_github: bool, args: &[&str]) -> TestSession {
    let sandbox = Sandbox::new(is_github).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(conf_dir.join("config.toml"), PIPELINES_WITH_EVERY_COLUMN).unwrap();
    TestSession::launch_with_args(sandbox, 24, 160, args, &[])
}

#[test]
fn gitlab_pipelines_tab_leaves_out_the_github_only_columns_and_searches_through_the_view() {
    // The mock lists pipeline #12345 on main.
    let mut session = pipelines_session(false, &[]);
    session
        .wait_for_screen_contains("#12345", 15000)
        .expect("the pipelines fixture loads");
    let screen = session.emulator.get_text();
    for header in ["Stages", "Source"] {
        assert!(screen.contains(header), "{header} header missing: {screen}");
    }
    for absent in ["Project", "Event", "SHA"] {
        assert!(
            !screen.contains(absent),
            "the {absent} column drawn in a GitLab repository: {screen}"
        );
    }

    session.send_input(b"/");
    session.send_input(b"no such pipeline");
    session
        .wait_for_screen_without("#12345", 5000)
        .expect("search must filter the pipelines view");
}

#[test]
fn github_actions_tab_leaves_out_the_gitlab_only_columns_and_searches_through_the_view() {
    // The mock lists run #12345 (Bump parser), pushed to main.
    let mut session = pipelines_session(true, &[]);
    session
        .wait_for_screen_contains("#12345", 15000)
        .expect("the workflow runs fixture loads");
    let screen = session.emulator.get_text();
    for cell in ["Event", "SHA", "push", "a1b2c3d4"] {
        assert!(screen.contains(cell), "{cell} missing: {screen}");
    }
    for absent in ["Project", "Stages", "Source"] {
        assert!(
            !screen.contains(absent),
            "the {absent} column drawn in a GitHub repository: {screen}"
        );
    }

    session.send_input(b"/");
    session.send_input(b"no such run");
    session
        .wait_for_screen_without("#12345", 5000)
        .expect("search must filter the runs view");
}

#[test]
fn github_org_actions_tab_shows_each_runs_repository() {
    // The org mock lists one repository, acme/project-b, with run #12345.
    let mut session = pipelines_session(true, &["-g", "acme"]);
    session
        .wait_for_screen_contains("#12345", 15000)
        .expect("the org's run is listed");
    let screen = session.emulator.get_text();
    for cell in ["Project", "acme/project-b"] {
        assert!(screen.contains(cell), "{cell} missing: {screen}");
    }

    session.send_input(b"/");
    session.send_input(b"no such run");
    session
        .wait_for_screen_without("#12345", 5000)
        .expect("search must filter the org's runs view");
}

fn milestones_session(is_github: bool) -> TestSession {
    let config = "active_tab = \"milestones\"\n";
    TestSession::with_config(is_github, 24, 140, Some(config))
}

/// The fixture of both hosts lists two active milestones, `v1.0 Milestone`
/// (%1, due 2026-07-31) and `v2.0 Roadmap` (%2, due 2026-08-31). The search
/// is checked by the due date, since the Terminal pane logs the titles.
fn assert_milestones_cells_and_search(mut session: TestSession) {
    session
        .wait_for_screen_contains("v2.0 Roadmap", 15000)
        .expect("the milestones fixture loads");
    let screen = session.emulator.get_text();
    for cell in ["%1", "%2", "ACTIVE", "2026-07-31", "2026-08-31", "Progress"] {
        assert!(screen.contains(cell), "{cell} missing: {screen}");
    }

    session.send_input(b"/");
    session.send_input(b"Roadmap");
    session
        .wait_for_screen_without("2026-07-31", 5000)
        .expect("search must filter the milestones view");
}

#[test]
fn gitlab_milestones_tab_renders_its_cells_and_searches_through_the_view() {
    assert_milestones_cells_and_search(milestones_session(false));
}

#[test]
fn github_milestones_tab_renders_its_cells_and_searches_through_the_view() {
    assert_milestones_cells_and_search(milestones_session(true));
}
