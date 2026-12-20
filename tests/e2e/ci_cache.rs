//! End-to-end coverage for the Cache tab.
//!
//! On GitHub the mock `gh` serves `tests/fixtures/gh_caches.json` through
//! `gh cache list` (minus the ids a `gh cache delete` removed) and the cache
//! usage API (38 caches, 8.4 GB of the 10 GB limit, 84%). By size the fixture
//! reads 101 `cargo-linux-x86_64-7f3a9c0d1e2f` (1.9 GB, main, used 2h ago),
//! 102 `cargo-linux-x86_64-2b1e8d4c5a6b` (1.8 GB, `refs/pull/42/merge`, 6d),
//! 103 `cargo-darwin-aarch64-7f3a9c0d1e2f` (1.7 GB), 104 `node-modules-...`
//! (612 MB), 105 `pip-old` (100 MB, 10d) and 106 `gradle-old` (50 MB, 8d), the
//! last two on `refs/heads/old-branch`: the only caches unused for over a week.
//!
//! GitLab lists no caches. Its tab offers the one clear action, which the mock
//! `glab` serves as the project id lookup and the `runnerCacheClear` mutation.

use crate::{Sandbox, TestSession};

const CACHE_TAB: &str = "active_tab = \"cache\"\n";
const FIRST_KEY: &str = "cargo-linux-x86_64-7f3a9c0d1e2f";
const SECOND_KEY: &str = "cargo-linux-x86_64-2b1e8d4c5a6b";
const LISTED_KEYS: [&str; 4] = [
    FIRST_KEY,
    SECOND_KEY,
    "cargo-darwin-aarch64-7f3a9c0d1e2f",
    "node-modules-9e8d7c6b5a4f",
];

fn github_cache_session() -> TestSession {
    let mut session = TestSession::with_config(true, 40, 160, Some(CACHE_TAB));
    session
        .wait_for_screen_contains("node-modules-9e8d7c6b5a4f", 30_000)
        .expect("the Cache tab lists the fixture caches");
    session
}

fn row_with<'a>(screen: &'a str, text: &str) -> &'a str {
    screen
        .lines()
        .find(|line| line.contains(text))
        .unwrap_or_else(|| panic!("no row contains {text:?}:\n{screen}"))
}

/// The cells of `key`'s row, from its key to the table border.
fn cells<'a>(screen: &'a str, key: &str) -> Vec<&'a str> {
    let row = row_with(screen, key);
    row[row.find(key).expect("the row holds its key")..]
        .split_whitespace()
        .filter(|cell| *cell != "│")
        .collect()
}

fn deleted_ids(calls: &str) -> Vec<&str> {
    calls
        .lines()
        .filter_map(|call| call.strip_prefix("gh cache delete "))
        .filter_map(|call| call.split_whitespace().next())
        .collect()
}

#[test]
fn github_lists_caches_largest_first_under_a_usage_header() {
    let mut session = github_cache_session();
    session.settle(300);
    let screen = session.emulator.get_text();

    let header = row_with(&screen, "Actions caches");
    assert!(
        header.contains("Actions caches 38 · 8.4 GB of 10 GB ")
            && header.contains(" 84%")
            && header.trim_end().ends_with("s sort: size"),
        "{header:?}"
    );
    let order: Vec<usize> = LISTED_KEYS
        .iter()
        .map(|key| screen.find(key).expect("a listed cache is drawn"))
        .collect();
    assert!(
        order.is_sorted(),
        "caches are not listed by size:\n{screen}"
    );

    assert_eq!(
        cells(&screen, FIRST_KEY),
        [FIRST_KEY, "refs/heads/main", "1.9", "GB", "2h"]
    );
    assert_eq!(
        cells(&screen, SECOND_KEY),
        [SECOND_KEY, "refs/pull/42/merge", "1.8", "GB", "6d"]
    );

    let calls = session.get_cli_calls();
    assert!(
        calls.lines().any(|call| call
            == "gh cache list -R test-owner/test-repo --json id,key,ref,sizeInBytes,createdAt,lastAccessedAt -L 100 --sort size_in_bytes"),
        "the caches come from gh cache list, largest first:\n{calls}"
    );
    assert!(
        calls.contains("gh api /repos/test-owner/test-repo/actions/cache/usage")
            && calls.contains("gh api /repos/test-owner/test-repo/actions/cache/storage-limit"),
        "the usage and its limit come from the cache API:\n{calls}"
    );
}

#[test]
fn space_selects_caches_and_the_status_row_totals_them() {
    let mut session = github_cache_session();

    session.press_keys(b" ");
    session.press_keys(b"j");
    session.press_keys(b" ");

    session
        .wait_for_screen_contains("2 · 3.7 GB", 5_000)
        .expect("the status row totals the two selected caches");
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("Space select") && screen.contains("unused > 7d"),
        "{screen}"
    );

    session.press_keys(b" ");
    session
        .wait_for_screen_contains("1 · 1.9 GB", 5_000)
        .expect("Space on a selected cache unselects it");
}

#[test]
fn deleting_the_selection_asks_first_and_then_deletes_each_cache() {
    let mut session = github_cache_session();
    session.press_keys(b" ");
    session.press_keys(b"j");
    session.press_keys(b" ");

    session.press_keys(b"d");
    session
        .wait_for_screen_contains("Frees 3.7 GB.", 5_000)
        .expect("d asks before deleting the selection");
    // A frame reaches the PTY in several reads: let the rest of it land.
    session.settle(300);
    let screen = session.emulator.get_text();
    assert!(screen.contains("Delete 2 caches"), "{screen}");
    assert!(
        screen.contains("Frees 3.7 GB."),
        "the dialog says what it frees:\n{screen}"
    );
    let dialog_rows: Vec<&str> = screen.lines().filter(|l| l.contains("1.9 GB")).collect();
    assert!(
        dialog_rows.iter().any(|row| row.contains(FIRST_KEY)),
        "the dialog lists the caches with their sizes:\n{screen}"
    );

    // Focus starts on Cancel, so Enter backs out.
    session.press_keys(b"\r");
    session
        .wait_for_screen_without("Delete 2 caches", 5_000)
        .expect("Enter on Cancel closes the dialog");
    assert!(deleted_ids(&session.get_cli_calls()).is_empty());

    session.press_keys(b"d");
    session
        .wait_for_screen_contains("Delete 2 caches", 5_000)
        .expect("d asks again");
    session.press_keys(b"h\r");

    session
        .wait_for_cli_call("gh cache delete 102 -R test-owner/test-repo", 15_000)
        .expect("each selected cache is deleted by its id");
    session
        .wait_for_cli_call_count("gh cache list", 2, 15_000)
        .expect("the list is fetched again after the deletes");
    session
        .wait_for_screen_contains("Deleted 2 caches, freed 3.7 GB", 15_000)
        .expect("the deletion is announced");
    assert_eq!(deleted_ids(&session.get_cli_calls()), ["101", "102"]);

    let screen = session.emulator.get_text();
    assert!(
        !screen.contains(FIRST_KEY) && !screen.contains(SECOND_KEY),
        "deleted caches are still listed:\n{screen}"
    );
    assert!(
        screen.contains("cargo-darwin-aarch64-7f3a9c0d1e2f"),
        "the other caches stay:\n{screen}"
    );
}

#[test]
fn deleting_keeps_going_past_a_refused_cache_and_names_it() {
    let sandbox = Sandbox::new(true).unwrap();
    let conf_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::write(conf_dir.join("config.toml"), CACHE_TAB).unwrap();
    let mut session = TestSession::launch(
        sandbox,
        40,
        160,
        &[("TEST_GH_FAIL_MATCH", "cache delete 101")],
    );
    session
        .wait_for_screen_contains("node-modules-9e8d7c6b5a4f", 30_000)
        .expect("the Cache tab lists the fixture caches");
    session.press_keys(b" ");
    session.press_keys(b"j");
    session.press_keys(b" ");
    session.press_keys(b"d");
    session
        .wait_for_screen_contains("Delete 2 caches", 5_000)
        .expect("d asks before deleting the selection");
    session.press_keys(b"h\r");

    session
        .wait_for_cli_call("gh cache delete 102 -R test-owner/test-repo", 15_000)
        .expect("the cache after the refused one is still deleted");
    session
        .wait_for_screen_contains(&format!("Failed to delete caches: {FIRST_KEY}"), 15_000)
        .expect("the error names the cache that was not deleted");
    session
        .wait_for_cli_call_count("gh cache list", 2, 15_000)
        .expect("the list is fetched again after the deletes");
    session
        .wait_for_screen_contains("1.9 GB", 15_000)
        .expect("the refused cache is listed again after the refetch");
    let screen = session.emulator.get_text();
    assert!(
        !screen.contains(SECOND_KEY),
        "the deleted cache is still listed:\n{screen}"
    );
}

#[test]
fn shift_d_preselects_the_caches_unused_for_a_week_and_d_deletes_only_those() {
    let mut session = github_cache_session();
    session.press_keys(b"D");

    session
        .wait_for_screen_contains("2 · 150 MB", 5_000)
        .expect("D selects the two caches idle for over seven days");
    let screen = session.emulator.get_text();
    for stale in ["pip-old", "gradle-old"] {
        assert!(screen.contains(stale), "{stale} missing:\n{screen}");
    }

    session.press_keys(b"d");
    session
        .wait_for_screen_contains("Frees 150 MB.", 5_000)
        .expect("d asks before deleting the preselection");
    session.settle(300);
    let screen = session.emulator.get_text();
    assert!(screen.contains("Delete 2 caches"), "{screen}");
    assert!(
        screen.contains("Frees 150 MB.") && screen.contains("old-branch"),
        "the dialog names what is freed and who rebuilds:\n{screen}"
    );
    session.press_keys(b"h\r");

    session
        .wait_for_cli_call("gh cache delete 106 -R test-owner/test-repo", 15_000)
        .expect("the stale caches are deleted");
    assert_eq!(deleted_ids(&session.get_cli_calls()), ["105", "106"]);
}

#[test]
fn deleting_without_a_selection_deletes_the_highlighted_cache() {
    let mut session = github_cache_session();
    session.press_keys(b"j");

    session.press_keys(b"d");
    session
        .wait_for_screen_contains("Delete 1 cache", 5_000)
        .expect("d asks about the highlighted cache");
    session.press_keys(b"h\r");

    session
        .wait_for_cli_call("gh cache delete 102 -R test-owner/test-repo", 15_000)
        .expect("the highlighted cache is deleted");
    assert_eq!(deleted_ids(&session.get_cli_calls()), ["102"]);
}

#[test]
fn gitlab_offers_one_clear_action_and_no_per_cache_keys() {
    let mut session = TestSession::with_config(false, 40, 160, Some(CACHE_TAB));
    session
        .wait_for_screen_contains("C Clear runner caches", 30_000)
        .expect("the Cache tab describes its one action");

    session.press_keys(b" ");
    session.press_keys(b"d");
    session.press_keys(b"D");
    session.settle(300);
    let screen = session.emulator.get_text();
    assert!(
        !screen.contains("Delete") && !screen.contains("Clear Runner Caches"),
        "GitLab opened a per-cache action:\n{screen}"
    );

    session.press_keys(b"C");
    session
        .wait_for_screen_contains("Clear Runner Caches", 5_000)
        .expect("C asks before clearing");
    session.press_keys(b"\r");
    session
        .wait_for_screen_without("Clear Runner Caches", 5_000)
        .expect("Enter on Cancel closes the dialog");
    assert!(!session.get_cli_calls().contains("runnerCacheClear"));

    session.press_keys(b"C");
    session
        .wait_for_screen_contains("Clear Runner Caches", 5_000)
        .expect("C asks again");
    session.press_keys(b"h\r");

    session
        .wait_for_cli_call("runnerCacheClear(", 15_000)
        .expect("the runner caches are cleared through GraphQL");
    session
        .wait_for_screen_contains("Cleared the runner caches", 15_000)
        .expect("the clear is announced");
    let calls = session.get_cli_calls();
    assert!(
        calls.contains(
            "glab api graphql -f query=query { project(fullPath: \"test-owner/test-repo\") { id } }"
        ) && calls.contains(
            "glab api graphql -f query=mutation { runnerCacheClear(input: { projectId: \"gid://gitlab/Project/42\" }) { errors } }"
        ),
        "the mutation names the project the lookup returned:\n{calls}"
    );
    assert!(
        !calls.contains("cache list"),
        "GitLab has no caches to list:\n{calls}"
    );
}

#[test]
fn group_scope_has_no_cache_tab_on_either_host() {
    for is_github in [false, true] {
        let mut session = TestSession::with_config_and_args(
            is_github,
            30,
            160,
            None,
            &["--group", "test-owner", "--tab", "cache"],
        );

        session
            .wait_for_screen_contains("Cache tab is not available in group scope", 10_000)
            .expect("the Cache tab says it is repository only");
        session.settle(1_000);
        let screen = session.emulator.get_text();
        assert!(!screen.contains("Failed to fetch"), "{screen}");
        let calls = session.get_cli_calls();
        assert!(
            !calls.contains("cache list") && !calls.contains("/actions/cache/"),
            "a group scope fetched caches:\n{calls}"
        );
    }
}
