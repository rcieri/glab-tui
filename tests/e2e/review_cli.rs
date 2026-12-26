//! End-to-end coverage for the non-interactive `glab-tui review` subcommand.
//!
//! Both mocks serve `mr_diff.txt` as the diff. `glab` serves `mr_notes.json`
//! as the MR notes and `mr_view.json` (which carries the diff refs) as the MR;
//! `gh` serves `gh_pr_comments.json`, `gh_review_threads.json` and
//! `gh_pr_conversation.json` (conversation comments and reviews). The mocks
//! record each request body piped to `glab api`/`gh api` with its call.

use crate::{Sandbox, find_glab_tui_binary};
use serde_json::Value;
use std::io::Write;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn run_review(sandbox: &Sandbox, args: &[&str], stdin: &str, extra: &[(&str, &str)]) -> Output {
    let mut child = Command::new(find_glab_tui_binary())
        .arg("review")
        .args(args)
        .current_dir(&sandbox.repo_dir)
        .env_remove("GLAB_TUI_CONFIG")
        .envs(sandbox.envs())
        .envs(extra.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("glab-tui should start");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn stdout_json(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "review should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("stdout should be JSON")
}

fn cli_calls(sandbox: &Sandbox) -> Vec<String> {
    std::fs::read_to_string(&sandbox.log_path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn request_bodies(sandbox: &Sandbox) -> Vec<Value> {
    sandbox
        .request_bodies()
        .iter()
        .map(|body| serde_json::from_str(body).expect("request body should be JSON"))
        .collect()
}

fn thread<'a>(threads: &'a Value, id: &str) -> &'a Value {
    threads
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap_or_else(|| panic!("thread {id} missing from {threads:#}"))
}

fn assert_failed_quietly(output: &Output, stderr_hint: &str) {
    assert!(!output.status.success(), "review should fail");
    assert!(
        output.stdout.is_empty(),
        "nothing may reach stdout on failure"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(stderr_hint),
        "stderr should mention '{stderr_hint}': {stderr}"
    );
}

const TWO_COMMENTS: &str = r#"[
  {"file": "src/lib.rs", "line": 3, "body": "Name this after the page fetch."},
  {"file": "src/lib.rs", "line": 2, "side": "old", "body": "Was old_fetch still needed?"}
]"#;

#[test]
fn test_review_threads_on_gitlab_groups_and_classifies_notes() {
    let sandbox = Sandbox::new(false).unwrap();
    let threads = stdout_json(&run_review(&sandbox, &["threads", "2"], "", &[]));

    assert_eq!(
        threads.as_array().map(Vec::len),
        Some(3),
        "system notes are dropped"
    );

    let anchored = thread(&threads, "disc-anchored");
    assert_eq!(anchored["classification"], "in-diff");
    assert_eq!(anchored["anchor"]["file"], "src/lib.rs");
    assert_eq!(anchored["anchor"]["line"], 3);
    assert_eq!(anchored["anchor"]["side"], "new");
    assert_eq!(anchored["resolved"], false);
    assert_eq!(anchored["notes"].as_array().map(Vec::len), Some(2));
    assert_eq!(anchored["notes"][1]["author"], "test-user");

    let general = thread(&threads, "disc-general");
    assert_eq!(general["classification"], "general");
    assert!(general["anchor"].is_null());
    assert!(
        general.get("review_state").is_none(),
        "GitLab notes carry no review state"
    );

    assert_eq!(
        thread(&threads, "disc-outdated")["classification"],
        "outdated"
    );
}

#[test]
fn test_review_threads_on_github_reads_side_and_resolution() {
    let sandbox = Sandbox::new(true).unwrap();
    let threads = stdout_json(&run_review(&sandbox, &["threads", "2"], "", &[]));

    assert_eq!(
        threads.as_array().map(Vec::len),
        Some(8),
        "replies join their thread; a review without a body is not listed"
    );

    let anchored = thread(&threads, "201");
    assert_eq!(anchored["classification"], "in-diff");
    assert_eq!(anchored["notes"].as_array().map(Vec::len), Some(2));
    assert_eq!(anchored["resolvable"], true);
    assert_eq!(anchored["resolved"], false);
    assert!(
        anchored.get("review_state").is_none(),
        "inline threads carry no review state"
    );

    let removed_line = thread(&threads, "203");
    assert_eq!(removed_line["classification"], "in-diff");
    assert_eq!(removed_line["anchor"]["side"], "old");
    assert_eq!(removed_line["anchor"]["line"], 2);
    assert_eq!(removed_line["resolved"], true);

    assert_eq!(thread(&threads, "204")["classification"], "outdated");
}

#[test]
fn test_review_threads_on_github_lists_conversation_comments_and_review_summaries() {
    let sandbox = Sandbox::new(true).unwrap();
    let threads = stdout_json(&run_review(&sandbox, &["threads", "2"], "", &[]));

    assert_eq!(
        *thread(&threads, "IC_conversation_first"),
        serde_json::json!({
            "id": "IC_conversation_first",
            "classification": "general",
            "anchor": null,
            "resolvable": false,
            "resolved": false,
            "notes": [{
                "id": 901,
                "author": "reviewer-user",
                "body": "Could you add a changelog entry?",
                "created_at": "2026-07-06T08:00:00Z"
            }]
        })
    );
    assert_eq!(
        *thread(&threads, "PRR_changes_requested"),
        serde_json::json!({
            "id": "PRR_changes_requested",
            "classification": "general",
            "anchor": null,
            "resolvable": false,
            "resolved": false,
            "review_state": "CHANGES_REQUESTED",
            "notes": [{
                "id": null,
                "author": "reviewer-user",
                "body": "Please split the fetch helper before merging.",
                "created_at": "2026-07-06T09:05:00Z"
            }]
        })
    );
    let ids: Vec<&str> = threads
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "IC_conversation_first",
            "201",
            "PRR_changes_requested",
            "203",
            "204",
            "101",
            "205",
            "IC_conversation_reply",
        ],
        "threads are ordered by creation time; the bare approval is left out"
    );
    assert!(
        cli_calls(&sandbox)
            .contains(&"gh pr view 2 -R test-owner/test-repo --json comments,reviews".to_string()),
        "the conversation is read with the native `gh pr view`"
    );
}

#[test]
fn test_review_reply_on_github_refuses_a_conversation_comment() {
    let sandbox = Sandbox::new(true).unwrap();
    let output = run_review(
        &sandbox,
        &["reply", "2", "--thread", "IC_conversation_first", "Done."],
        "",
        &[],
    );

    assert_failed_quietly(
        &output,
        "cannot reply to thread 'IC_conversation_first': GitHub takes replies only in review comment threads, not to a conversation comment or a review summary",
    );
    assert!(
        !cli_calls(&sandbox).iter().any(|call| call.contains("POST")),
        "nothing is posted"
    );
}

#[test]
fn test_review_resolve_on_github_refuses_a_review_summary() {
    let sandbox = Sandbox::new(true).unwrap();
    let output = run_review(
        &sandbox,
        &["resolve", "2", "--thread", "PRR_changes_requested"],
        "",
        &[],
    );

    assert_failed_quietly(
        &output,
        "cannot resolve thread 'PRR_changes_requested': a general comment or review summary has no resolved state",
    );
    assert!(
        !cli_calls(&sandbox)
            .iter()
            .any(|call| call.contains("resolveReviewThread")),
        "no mutation is sent"
    );
}

#[test]
fn test_review_threads_on_github_reads_every_page_of_comments_and_threads() {
    let sandbox = Sandbox::new(true).unwrap();
    let threads = stdout_json(&run_review(&sandbox, &["threads", "2"], "", &[]));

    let second_page = thread(&threads, "205");
    assert_eq!(second_page["classification"], "in-diff");
    assert_eq!(second_page["resolvable"], true);
    assert_eq!(second_page["resolved"], false);
    assert_eq!(
        second_page["notes"][0]["body"],
        "Open thread on the second page."
    );

    let resolved = thread(&threads, "203");
    assert_eq!(resolved["notes"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        resolved["notes"][1]["body"],
        "Late reply to the resolved thread."
    );
}

#[test]
fn test_review_submit_on_gitlab_publishes_every_comment_as_one_review() {
    let sandbox = Sandbox::new(false).unwrap();
    let input = sandbox.temp_dir.path().join("comments.json");
    std::fs::write(&input, TWO_COMMENTS).unwrap();

    let output = run_review(
        &sandbox,
        &[
            "submit",
            "2",
            "--event",
            "approve",
            "--input",
            input.to_str().unwrap(),
        ],
        "",
        &[],
    );
    let result = stdout_json(&output);
    assert_eq!(result["comments"], 2);

    let calls = cli_calls(&sandbox);
    let position = |needle: &str| calls.iter().position(|c| c.contains(needle));
    let drafts: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, c)| c.ends_with("/merge_requests/2/draft_notes"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(drafts.len(), 2, "one draft note per comment: {calls:#?}");
    assert_eq!(
        calls.iter().filter(|c| c.contains("bulk_publish")).count(),
        1,
        "drafts are published once: {calls:#?}"
    );
    let publish = position("bulk_publish").unwrap();
    assert!(
        drafts.iter().all(|&d| d < publish),
        "publish follows the drafts"
    );
    assert!(
        position("mr approve 2").unwrap() > publish,
        "approve follows publishing"
    );

    let bodies = request_bodies(&sandbox);
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0]["position"]["new_line"], 3);
    assert_eq!(bodies[0]["position"]["head_sha"], "head0000");
    assert_eq!(bodies[1]["position"]["old_line"], 2);
    assert!(bodies[1]["position"]["new_line"].is_null());
}

fn submit_two_comments_on_gitlab(extra: &[(&str, &str)]) -> (Output, Vec<String>) {
    let sandbox = Sandbox::new(false).unwrap();
    let input = sandbox.temp_dir.path().join("comments.json");
    std::fs::write(&input, TWO_COMMENTS).unwrap();
    let output = run_review(
        &sandbox,
        &[
            "submit",
            "2",
            "--event",
            "comment",
            "--input",
            input.to_str().unwrap(),
        ],
        "",
        extra,
    );
    (output, cli_calls(&sandbox))
}

fn is_draft_note_delete(call: &str) -> bool {
    call.contains("-X DELETE") && call.ends_with("/merge_requests/2/draft_notes/1")
}

#[test]
fn test_review_submit_on_gitlab_deletes_the_draft_note_a_failed_second_post_left_behind() {
    let (output, calls) = submit_two_comments_on_gitlab(&[
        ("TEST_GLAB_FAIL_MATCH", "--input -"),
        ("TEST_GLAB_FAIL_NTH", "2"),
    ]);

    assert_failed_quietly(&output, "draft note on src/lib.rs failed");
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.ends_with("/merge_requests/2/draft_notes"))
            .count(),
        2,
        "the first note is posted and the second fails: {calls:#?}"
    );
    assert_eq!(
        calls.iter().filter(|c| is_draft_note_delete(c)).count(),
        1,
        "the note the first POST created is deleted once: {calls:#?}"
    );
    assert!(
        !calls.iter().any(|c| c.contains("bulk_publish")),
        "nothing is published after a failed draft note: {calls:#?}"
    );
}

#[test]
fn test_review_submit_on_gitlab_says_how_many_draft_notes_could_not_be_deleted() {
    let (output, calls) = submit_two_comments_on_gitlab(&[
        ("TEST_GLAB_FAIL_MATCH", "bulk_publish"),
        ("TEST_GLAB_FAIL_MATCH_2", "-X DELETE"),
    ]);

    assert_failed_quietly(
        &output,
        "error: 2 draft note(s) of this review could not be deleted from !2: ",
    );
    assert_eq!(
        calls.iter().filter(|c| is_draft_note_delete(c)).count(),
        2,
        "every note the attempt created is deleted: {calls:#?}"
    );
}

#[test]
fn test_review_submit_on_github_posts_one_review_from_stdin() {
    let sandbox = Sandbox::new(true).unwrap();
    let output = run_review(
        &sandbox,
        &[
            "submit", "2", "--event", "approve", "--body", "LGTM", "--input", "-",
        ],
        TWO_COMMENTS,
        &[],
    );
    stdout_json(&output);

    let reviews = cli_calls(&sandbox)
        .into_iter()
        .filter(|c| c.contains("/pulls/2/reviews"))
        .count();
    assert_eq!(reviews, 1, "a review is a single API call");

    let bodies = request_bodies(&sandbox);
    assert_eq!(bodies.len(), 1);
    let review = &bodies[0];
    assert_eq!(review["event"], "APPROVE");
    assert_eq!(review["body"], "LGTM");
    let comments = review["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 2);
    assert_eq!(
        (&comments[0]["side"], &comments[0]["line"]),
        (&Value::from("RIGHT"), &Value::from(3))
    );
    assert_eq!(
        (&comments[1]["side"], &comments[1]["line"]),
        (&Value::from("LEFT"), &Value::from(2))
    );
}

#[test]
fn test_review_submit_rejects_an_anchor_outside_the_diff_before_posting() {
    let sandbox = Sandbox::new(false).unwrap();
    let output = run_review(
        &sandbox,
        &["submit", "2", "--event", "comment", "--input", "-"],
        r#"[{"file": "src/lib.rs", "line": 99, "body": "Not in this diff."}]"#,
        &[],
    );

    assert_failed_quietly(&output, "src/lib.rs:99 (new side) is not part of the diff");
    assert!(
        !cli_calls(&sandbox)
            .iter()
            .any(|c| c.contains("draft_notes")),
        "nothing is posted when an anchor is invalid"
    );
}

#[test]
fn test_review_threads_reports_a_missing_mr_on_stderr() {
    let sandbox = Sandbox::new(false).unwrap();
    let output = run_review(
        &sandbox,
        &["threads", "404"],
        "",
        &[("TEST_GLAB_FAIL_MATCH", "mr diff")],
    );

    assert_failed_quietly(&output, "404 Not Found");
}

#[test]
fn test_review_resolve_on_gitlab_resolves_the_discussion_and_unresolve_reopens_it() {
    let sandbox = Sandbox::new(false).unwrap();

    let resolved = stdout_json(&run_review(
        &sandbox,
        &["resolve", "2", "--thread", "disc-anchored"],
        "",
        &[],
    ));
    let reopened = stdout_json(&run_review(
        &sandbox,
        &["resolve", "2", "--thread", "disc-anchored", "--unresolve"],
        "",
        &[],
    ));

    assert_eq!(
        resolved,
        serde_json::json!({"iid": 2, "thread": "disc-anchored", "resolved": true})
    );
    assert_eq!(
        reopened,
        serde_json::json!({"iid": 2, "thread": "disc-anchored", "resolved": false})
    );
    let calls = cli_calls(&sandbox);
    for expected in [
        "glab mr note resolve 2 disc-anchored -R test-owner/test-repo",
        "glab mr note reopen 2 disc-anchored -R test-owner/test-repo",
    ] {
        assert!(
            calls.contains(&expected.to_string()),
            "{expected}: {calls:#?}"
        );
    }
}

#[test]
fn test_review_resolve_on_github_resolves_the_review_thread_by_its_node_id() {
    let sandbox = Sandbox::new(true).unwrap();

    let resolved = stdout_json(&run_review(
        &sandbox,
        &["resolve", "2", "--thread", "201"],
        "",
        &[],
    ));
    let reopened = stdout_json(&run_review(
        &sandbox,
        &["resolve", "2", "--thread", "203", "--unresolve"],
        "",
        &[],
    ));

    assert_eq!(
        resolved,
        serde_json::json!({"iid": 2, "thread": "201", "resolved": true})
    );
    assert_eq!(
        reopened,
        serde_json::json!({"iid": 2, "thread": "203", "resolved": false})
    );
    let calls = cli_calls(&sandbox);
    for expected in [
        "gh api graphql -f query=mutation($thread:ID!){resolveReviewThread(input:{threadId:$thread}){thread{id isResolved}}} -f thread=PRRT_thread_201",
        "gh api graphql -f query=mutation($thread:ID!){unresolveReviewThread(input:{threadId:$thread}){thread{id isResolved}}} -f thread=PRRT_thread_203",
    ] {
        assert!(
            calls.contains(&expected.to_string()),
            "{expected}: {calls:#?}"
        );
    }
}

#[test]
fn test_review_resolve_on_github_takes_a_legacy_thread_node_id() {
    let sandbox = Sandbox::new(true).unwrap();

    let resolved = stdout_json(&run_review(
        &sandbox,
        &["resolve", "2", "--thread", "204"],
        "",
        &[],
    ));

    assert_eq!(
        resolved,
        serde_json::json!({"iid": 2, "thread": "204", "resolved": true})
    );
    let expected = "gh api graphql -f query=mutation($thread:ID!){resolveReviewThread(input:{threadId:$thread}){thread{id isResolved}}} -f thread=MDIzOlB1bGxSZXF1ZXN0UmV2aWV3VGhyZWFkMjA0OnYy";
    let calls = cli_calls(&sandbox);
    assert!(
        calls.contains(&expected.to_string()),
        "{expected}: {calls:#?}"
    );
}

#[test]
fn test_review_resolve_names_a_thread_the_mr_does_not_have() {
    for is_github in [false, true] {
        let sandbox = Sandbox::new(is_github).unwrap();
        let output = run_review(&sandbox, &["resolve", "2", "--thread", "no-such"], "", &[]);

        assert_failed_quietly(
            &output,
            "thread no-such not found among the discussions of 2",
        );
        assert!(
            !cli_calls(&sandbox)
                .iter()
                .any(|call| call.contains("note resolve") || call.contains("resolveReviewThread")),
            "nothing is resolved"
        );
    }
}

#[test]
fn test_review_resolve_on_github_surfaces_a_refused_mutation() {
    let sandbox = Sandbox::new(true).unwrap();
    let output = run_review(
        &sandbox,
        &["resolve", "2", "--thread", "201"],
        "",
        &[("TEST_GH_FAIL_MATCH", "resolveReviewThread")],
    );

    assert_failed_quietly(&output, "404: Not Found");
}

fn run_review_with_hung_cli(is_github: bool, hang_env: &str, hang_match: &str) -> Output {
    let sandbox = Sandbox::new(is_github).unwrap();
    let config_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "command_timeout_seconds = 1\n",
    )
    .unwrap();
    let started = Instant::now();

    let output = run_review(&sandbox, &["threads", "2"], "", &[(hang_env, hang_match)]);

    assert!(
        started.elapsed() < Duration::from_secs(20),
        "a hung CLI must not outlive command_timeout_seconds, took {:?}",
        started.elapsed()
    );
    output
}

#[test]
fn hung_glab_call_fails_the_review_after_the_command_timeout() {
    let output = run_review_with_hung_cli(false, "TEST_GLAB_HANG_MATCH", "mr diff");

    assert_failed_quietly(&output, "timed out after 1s and was killed");
}

#[test]
fn hung_gh_call_fails_the_review_after_the_command_timeout() {
    let output = run_review_with_hung_cli(true, "TEST_GH_HANG_MATCH", "pr diff");

    assert_failed_quietly(&output, "timed out after 1s and was killed");
}

fn seed_drafts(sandbox: &Sandbox, project: &str, drafts: &Value) {
    let cache_dir = sandbox.home_dir.join(".cache").join("glab-tui");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let cache = serde_json::json!({
        "schema_version": 1,
        "prefs": { "draft_comments": { project: { "2": drafts } } },
        "data": {},
    });
    std::fs::write(
        cache_dir.join(format!("{}.json", project.replace('/', "_"))),
        cache.to_string(),
    )
    .unwrap();
}

fn stdout_text(output: &Output) -> String {
    assert!(
        output.status.success(),
        "review should succeed, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("stdout should be UTF-8")
}

fn two_drafts() -> Value {
    serde_json::json!([
        { "file_path": "src/lib.rs", "line_num": 3, "old_line_num": null,
          "end_line_num": 4, "end_old_line_num": null, "body": "Name this after the page fetch." },
        { "file_path": "src/lib.rs", "line_num": null, "old_line_num": 2,
          "end_line_num": null, "end_old_line_num": null, "body": "Was old_fetch still needed?" }
    ])
}

/// `review export 2` on GitLab with `two_drafts` saved.
const GITLAB_EXPORT: &str = "\
# Review of !2

## Draft comments (2)

### `src/lib.rs:3-4`

Name this after the page fetch.

### `src/lib.rs:2` (old)

Was old_fetch still needed?

## Open threads (2)

### `src/lib.rs:3`

> **@reviewer-user**:
>
> Anchored question on this call.

> **@test-user**:
>
> Answered in the next push.

### `src/lib.rs:90` (outdated)

> **@reviewer-user**:
>
> Outdated remark on a rebased line.
";

/// `review export 2` on GitLab with no drafts saved.
const GITLAB_EXPORT_WITHOUT_DRAFTS: &str = "\
# Review of !2

## Open threads (2)

### `src/lib.rs:3`

> **@reviewer-user**:
>
> Anchored question on this call.

> **@test-user**:
>
> Answered in the next push.

### `src/lib.rs:90` (outdated)

> **@reviewer-user**:
>
> Outdated remark on a rebased line.
";

#[test]
fn test_review_export_on_gitlab_prints_cached_drafts_and_open_threads_as_markdown() {
    let sandbox = Sandbox::new(false).unwrap();
    seed_drafts(&sandbox, "test-owner/test-repo", &two_drafts());

    let output = run_review(&sandbox, &["export", "2"], "", &[]);

    assert_eq!(stdout_text(&output), GITLAB_EXPORT);
}

/// Saves `drafts` for `test-owner/test-repo` !2 in the cache of the group
/// `test-owner`, as the TUI does when opened on the group.
fn seed_group_drafts(sandbox: &Sandbox, drafts: &Value) {
    seed_drafts(sandbox, "test-owner", drafts);
    let cache_path = sandbox
        .home_dir
        .join(".cache")
        .join("glab-tui")
        .join("test-owner.json");
    let cache = std::fs::read_to_string(&cache_path)
        .unwrap()
        .replace("\"test-owner\":{\"2\"", "\"test-owner/test-repo\":{\"2\"");
    std::fs::write(&cache_path, cache).unwrap();
}

#[test]
fn test_review_export_on_gitlab_reads_drafts_from_the_cache_of_a_group_above_the_project() {
    let sandbox = Sandbox::new(false).unwrap();
    seed_group_drafts(&sandbox, &two_drafts());

    let markdown = stdout_text(&run_review(&sandbox, &["export", "2"], "", &[]));

    assert_eq!(markdown, GITLAB_EXPORT);
}

#[test]
fn test_review_export_skips_a_project_cache_whose_drafts_all_left_the_diff() {
    let sandbox = Sandbox::new(false).unwrap();
    seed_drafts(
        &sandbox,
        "test-owner/test-repo",
        &serde_json::json!([
            { "file_path": "src/lib.rs", "line_num": 90, "old_line_num": null,
              "end_line_num": null, "end_old_line_num": null, "body": "On a line rebased away." }
        ]),
    );
    seed_group_drafts(&sandbox, &two_drafts());

    let markdown = stdout_text(&run_review(&sandbox, &["export", "2"], "", &[]));

    assert_eq!(markdown, GITLAB_EXPORT);
}

#[test]
fn test_review_export_leaves_out_drafts_whose_lines_left_the_diff() {
    let sandbox = Sandbox::new(false).unwrap();
    let mut drafts = two_drafts();
    drafts.as_array_mut().unwrap().push(serde_json::json!(
        { "file_path": "src/lib.rs", "line_num": 90, "old_line_num": null,
          "end_line_num": null, "end_old_line_num": null, "body": "On a line rebased away." }
    ));
    seed_drafts(&sandbox, "test-owner/test-repo", &drafts);

    let markdown = stdout_text(&run_review(&sandbox, &["export", "2"], "", &[]));

    assert_eq!(markdown, GITLAB_EXPORT);
}

#[test]
fn test_review_export_without_drafts_lists_only_the_open_threads_and_writes_no_cache() {
    let sandbox = Sandbox::new(false).unwrap();

    let markdown = stdout_text(&run_review(&sandbox, &["export", "2"], "", &[]));

    assert_eq!(markdown, GITLAB_EXPORT_WITHOUT_DRAFTS);
    assert!(
        !sandbox
            .home_dir
            .join(".cache")
            .join("glab-tui")
            .join("test-owner_test-repo.json")
            .exists(),
        "export only reads the cache"
    );
}

#[test]
fn test_review_export_on_github_names_the_pull_request_with_a_hash_and_skips_resolved_threads() {
    let sandbox = Sandbox::new(true).unwrap();
    seed_drafts(&sandbox, "test-owner/test-repo", &two_drafts());

    let markdown = stdout_text(&run_review(&sandbox, &["export", "2"], "", &[]));

    assert_eq!(
        markdown,
        "\
# Review of #2

## Draft comments (2)

### `src/lib.rs:3-4`

Name this after the page fetch.

### `src/lib.rs:2` (old)

Was old_fetch still needed?

## Open threads (3)

### `src/lib.rs:3`

> **@reviewer-user**:
>
> Anchored question on this call.

> **@test-user**:
>
> Answered in the next push.

### `src/lib.rs:90` (outdated)

> **@reviewer-user**:
>
> Outdated remark on a rebased line.

### `src/lib.rs:3`

> **@reviewer-user**:
>
> Open thread on the second page.
"
    );
}
