//! End-to-end coverage for `glab-tui open <entity> <id>` on GitLab, whose
//! pipeline, job and milestone pages are opened by URL through `git web--browse`
//! (the mock browser logs `browser <url>`).

use crate::{Sandbox, find_glab_tui_binary};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn set_origin(sandbox: &Sandbox, remote: &str) {
    let status = Command::new("git")
        .args(["remote", "set-url", "origin", remote])
        .current_dir(&sandbox.repo_dir)
        .envs(sandbox.envs())
        .status()
        .expect("git should start");
    assert!(status.success(), "should set the test repository's origin");
}

fn run_open(sandbox: &Sandbox, entity: &str, id: &str) {
    let status = Command::new(find_glab_tui_binary())
        .args(["open", entity, id])
        .current_dir(&sandbox.repo_dir)
        .env_remove("GLAB_TUI_CONFIG")
        .envs(sandbox.envs())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("glab-tui should start");
    assert!(
        status.success(),
        "glab-tui open {entity} {id} should succeed"
    );
}

/// Waits for the browser line: `open` does not wait for the browser to start.
fn wait_for_browser(sandbox: &Sandbox, url: &str) {
    let expected = format!("browser {url}\n");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let calls = std::fs::read_to_string(&sandbox.log_path).unwrap_or_default();
        if calls.contains(&expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected {expected:?}, got:\n{calls}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn open_pipeline_opens_the_pipeline_id_of_the_origin_project() {
    let sandbox = Sandbox::new(false).unwrap();
    run_open(&sandbox, "pipeline", "4242");
    wait_for_browser(
        &sandbox,
        "https://gitlab.com/test-owner/test-repo/-/pipelines/4242",
    );
}

#[test]
fn open_pipeline_preserves_the_web_scheme_and_port() {
    for scheme in ["http", "https"] {
        let sandbox = Sandbox::new(false).unwrap();
        set_origin(
            &sandbox,
            &format!("{scheme}://git@GitLab.Example.Test:8443/team/subgroup/Project.git"),
        );
        run_open(&sandbox, "pipeline", "4242");
        wait_for_browser(
            &sandbox,
            &format!("{scheme}://gitlab.example.test:8443/team/subgroup/Project/-/pipelines/4242"),
        );
    }
}

#[test]
fn open_pipeline_does_not_use_the_ssh_port() {
    let sandbox = Sandbox::new(false).unwrap();
    set_origin(
        &sandbox,
        "ssh://git@gitlab.example.test:2222/team/subgroup/project.git",
    );
    run_open(&sandbox, "pipeline", "4242");
    wait_for_browser(
        &sandbox,
        "https://gitlab.example.test/team/subgroup/project/-/pipelines/4242",
    );
}

#[test]
fn open_preserves_bracketed_ipv6_ssh_host_without_the_ssh_port() {
    for port in ["", ":2222"] {
        let sandbox = Sandbox::new(false).unwrap();
        set_origin(
            &sandbox,
            &format!("ssh://git@[2001:DB8::1]{port}/team/subgroup/project.git"),
        );
        for (entity, page, id) in [
            ("pipeline", "pipelines", "4242"),
            ("job", "jobs", "4242"),
            ("milestone", "milestones", "2"),
        ] {
            run_open(&sandbox, entity, id);
            wait_for_browser(
                &sandbox,
                &format!("https://[2001:db8::1]/team/subgroup/project/-/{page}/{id}"),
            );
        }
    }
}

#[test]
fn open_pipeline_preserves_bracketed_ipv6_scp_origins() {
    for user in ["git@", ""] {
        let sandbox = Sandbox::new(false).unwrap();
        set_origin(
            &sandbox,
            &format!("{user}[2001:db8::1]:team/subgroup/project.git"),
        );
        run_open(&sandbox, "pipeline", "4242");
        wait_for_browser(
            &sandbox,
            "https://[2001:db8::1]/team/subgroup/project/-/pipelines/4242",
        );
    }
}

#[test]
fn open_job_opens_the_job_page_of_the_origin_project() {
    let sandbox = Sandbox::new(false).unwrap();
    run_open(&sandbox, "job", "4242");
    wait_for_browser(
        &sandbox,
        "https://gitlab.com/test-owner/test-repo/-/jobs/4242",
    );
}

#[test]
fn open_milestone_opens_the_milestone_page_of_the_origin_project() {
    let sandbox = Sandbox::new(false).unwrap();
    run_open(&sandbox, "milestone", "2");
    wait_for_browser(
        &sandbox,
        "https://gitlab.com/test-owner/test-repo/-/milestones/2",
    );
}

#[test]
fn jobs_and_milestones_keep_the_default_gitlab_web_endpoint() {
    let sandbox = Sandbox::new(false).unwrap();
    set_origin(
        &sandbox,
        "https://gitlab.example.test:8443/team/subgroup/project.git",
    );
    for (entity, page, id) in [("job", "jobs", "4242"), ("milestone", "milestones", "2")] {
        run_open(&sandbox, entity, id);
        wait_for_browser(
            &sandbox,
            &format!("https://gitlab.example.test/team/subgroup/project/-/{page}/{id}"),
        );
    }
}
