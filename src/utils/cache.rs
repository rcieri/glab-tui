mod schema;
mod writer;

pub use schema::ProjectCache;
pub use writer::flush as flush_cache_writes;

use super::private_fs;
use std::fs;
use std::path::PathBuf;

fn prepare_cache_dir() -> PathBuf {
    let dir = get_cache_dir();
    let _ = private_fs::create_owned_dir(&dir);
    dir
}

fn get_cache_file_path(project_context: &str) -> PathBuf {
    let mut path = prepare_cache_dir();
    path.push(cache_file_name(project_context));
    path
}

/// The cache last saved for `project_context`, whether or not it is on disk
/// yet.
pub fn load_cache(project_context: &str) -> ProjectCache {
    let path = get_cache_file_path(project_context);
    if let Some(pending) = writer::pending(&path) {
        return ProjectCache::clone(&pending);
    }
    fs::read_to_string(path)
        .map(|content| ProjectCache::from_json(&content))
        .unwrap_or_default()
}

/// Queues `cache` to be written off the calling thread. `load_cache` returns
/// it at once, and `flush_cache_writes` waits until it is on disk.
pub fn save_cache(project_context: &str, cache: &ProjectCache) {
    writer::enqueue(get_cache_file_path(project_context), cache.clone());
}

fn get_recent_repos_file_path() -> PathBuf {
    let mut path = prepare_cache_dir();
    path.push("recent_repos.json");
    path
}

pub fn get_recent_repos() -> Vec<String> {
    let path = get_recent_repos_file_path();
    if let Ok(content) = fs::read_to_string(&path)
        && let Ok(repos) = serde_json::from_str::<Vec<String>>(&content)
    {
        return repos
            .into_iter()
            .filter(|r| std::path::Path::new(r).is_absolute())
            .collect();
    }
    Vec::new()
}

pub fn add_recent_repo(repo_path: &str) {
    // Only cache directories that are git repos
    if !is_git_repo(repo_path) {
        return;
    }
    let mut repos = get_recent_repos();
    // Store only absolute paths
    let abs_path = std::path::PathBuf::from(repo_path)
        .canonicalize()
        .unwrap_or_else(|_| std::path::PathBuf::from(repo_path));
    let repo_path = abs_path.to_string_lossy().into_owned();
    if let Some(pos) = repos.iter().position(|r| r == &repo_path) {
        repos.remove(pos);
    }
    repos.insert(0, repo_path);
    repos.truncate(20);

    let path = get_recent_repos_file_path();
    if let Ok(content) = serde_json::to_string(&repos) {
        let _ = private_fs::write(&path, content);
    }
}

fn get_recent_groups_file_path() -> PathBuf {
    let mut path = prepare_cache_dir();
    path.push("recent_groups.json");
    path
}

pub fn get_recent_groups() -> Vec<String> {
    let path = get_recent_groups_file_path();
    if let Ok(content) = fs::read_to_string(&path)
        && let Ok(groups) = serde_json::from_str::<Vec<String>>(&content)
    {
        return groups;
    }
    Vec::new()
}

/// Every group the Switch view can offer: groups that were explicitly
/// switched to (most recent first) plus the group implied by each cached
/// repo's remote. Deriving from the cached repos is what surfaces groups
/// whose repos are in `recent_repos.json` even when the user never switched
/// to the group explicitly. GitLab groups and GitHub orgs both qualify;
/// note that on GitHub only Issues/MRs/Pipelines/Members are populated for
/// an org scope — other tabs return `Err` (see AGENTS.md §1).
pub fn get_available_groups() -> Vec<String> {
    let mut groups: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    for g in get_recent_groups() {
        if !g.trim().is_empty() && seen.insert(g.clone()) {
            groups.push(g);
        }
    }

    for repo in get_recent_repos() {
        let Some(url) = get_remote_url(&repo) else {
            continue;
        };
        let Some(context) = crate::git_helpers::parse_project_path(&url) else {
            continue;
        };
        let Some((group, _)) = context.rsplit_once('/') else {
            continue;
        };
        if seen.insert(group.to_string()) {
            groups.push(group.to_string());
        }
    }

    groups
}

pub fn add_recent_group(group: &str) {
    if group.trim().is_empty() {
        return;
    }
    let mut groups = get_recent_groups();
    let g = group.trim().to_string();
    if let Some(pos) = groups.iter().position(|r| r == &g) {
        groups.remove(pos);
    }
    groups.insert(0, g);
    groups.truncate(20);

    let path = get_recent_groups_file_path();
    if let Ok(content) = serde_json::to_string(&groups) {
        let _ = private_fs::write(&path, content);
    }
}

/// Batched counterpart of `add_recent_group`. Mirrors its semantics:
/// groups are processed in slice order, each moves to position 0, the
/// list is truncated to 20 entries, and a single write happens
/// at the end (or none at all when the slice is empty/whitespace).
/// Callers building a "new groups to persist" list inside a loop should
/// prefer this over N individual `add_recent_group` calls — the per-call
/// variant does a full read-modify-write of `recent_groups.json`.
pub fn add_recent_groups(groups: &[String]) {
    if groups.is_empty() {
        return;
    }
    let mut existing = get_recent_groups();
    let mut inserted_any = false;
    for g in groups {
        if g.trim().is_empty() {
            continue;
        }
        let g = g.trim().to_string();
        if let Some(pos) = existing.iter().position(|r| r == &g) {
            existing.remove(pos);
        }
        existing.insert(0, g);
        inserted_any = true;
    }
    if !inserted_any {
        return;
    }
    existing.truncate(20);

    let path = get_recent_groups_file_path();
    if let Ok(content) = serde_json::to_string(&existing) {
        let _ = private_fs::write(&path, content);
    }
}

pub fn get_cache_dir() -> PathBuf {
    let home = crate::config::home_dir();
    home.join(".cache").join("glab-tui")
}

pub fn cache_file_name(project_context: &str) -> String {
    let safe_name = project_context.replace(['/', '\\', ':', '<', '>', '"', '|', '?', '*'], "_");
    format!("{safe_name}.json")
}

pub fn get_cache_dir_size() -> u64 {
    let dir = get_cache_dir();
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            total += entry.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    total
}

#[derive(Debug)]
pub struct CleanCacheResult {
    pub kept_repos: Vec<String>,
    pub removed_repos: Vec<String>,
    pub kept_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub total_removed_size: u64,
}

/// How old a temporary file must be before `clean_cache` takes it for one an
/// interrupted write left behind, not one a running glab-tui is about to
/// rename over its cache file.
const LEFTOVER_TEMP_FILE_AGE: std::time::Duration = std::time::Duration::from_secs(60);

pub fn clean_cache(dry_run: bool) -> CleanCacheResult {
    let mut result = CleanCacheResult {
        kept_repos: Vec::new(),
        removed_repos: Vec::new(),
        kept_files: Vec::new(),
        removed_files: Vec::new(),
        total_removed_size: 0,
    };

    // ── Prune recent_repos.json dead entries ──
    let recent_path = get_recent_repos_file_path();
    let recent_repos = get_recent_repos();
    let mut live_repos: Vec<String> = Vec::new();
    let mut dead_repos: Vec<String> = Vec::new();

    for r in &recent_repos {
        if is_git_repo(r) {
            live_repos.push(r.clone());
        } else {
            dead_repos.push(r.clone());
        }
    }

    result.kept_repos = live_repos.clone();
    result.removed_repos = dead_repos.clone();

    if !dry_run
        && !dead_repos.is_empty()
        && let Ok(content) = serde_json::to_string(&live_repos)
    {
        let _ = private_fs::write(&recent_path, content);
    }

    // ── Prune orphaned cache files ──
    // Collect valid cache file names from live repos' project contexts
    let mut valid_cache_files: std::collections::HashSet<String> = std::collections::HashSet::new();
    for repo_path in &live_repos {
        if let Some(context) = get_project_context_for_path(repo_path) {
            valid_cache_files.insert(cache_file_name(&context));
        }
    }
    let config = crate::config::Config::load();
    for group in get_recent_groups() {
        valid_cache_files.insert(cache_file_name(&group));
        let resolved = crate::scope::Scope::resolve_group(&group, &config);
        valid_cache_files.insert(cache_file_name(&resolved.cache_key()));
    }

    let cache_dir = get_cache_dir();
    if let Ok(entries) = fs::read_dir(&cache_dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().to_string();
            // Skip special files and anything glab-tui did not write. A
            // temporary file old enough to be left over from an interrupted
            // write is never a valid cache file, so it is removed below.
            let is_cache_file = file_name.ends_with(".json");
            let is_leftover_temp_file = file_name.ends_with(private_fs::TEMP_FILE_SUFFIX)
                && entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .is_ok_and(|modified| {
                        modified
                            .elapsed()
                            .is_ok_and(|age| age > LEFTOVER_TEMP_FILE_AGE)
                    });
            if file_name == "recent_repos.json"
                || file_name == "recent_groups.json"
                || !(is_cache_file || is_leftover_temp_file)
            {
                continue;
            }
            if valid_cache_files.contains(&file_name) {
                result.kept_files.push(file_name);
            } else {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                result.total_removed_size += size;
                result.removed_files.push(file_name.clone());
                if !dry_run {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }

    result
}

fn get_remote_url(repo_path: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["-C", repo_path, "remote", "get-url", "origin"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!url.is_empty()).then_some(url)
}

fn get_project_context_for_path(repo_path: &str) -> Option<String> {
    get_remote_url(repo_path).and_then(|url| crate::git_helpers::parse_project_path(&url))
}

pub fn is_git_repo(path: &str) -> bool {
    let mut p = PathBuf::from(path);
    p.push(".git");
    p.exists()
}

pub fn get_sibling_repos(current_dir: &str) -> Vec<String> {
    let mut sibling_repos = Vec::new();
    if let Ok(path) = PathBuf::from(current_dir).canonicalize()
        && let Some(parent) = path.parent()
        && let Ok(entries) = fs::read_dir(parent)
    {
        for entry in entries.flatten() {
            let entry_path = entry.path();
            if entry_path.is_dir() {
                let mut git_path = entry_path.clone();
                git_path.push(".git");
                if git_path.exists()
                    && let Some(p_str) = entry_path.to_str()
                {
                    sibling_repos.push(p_str.to_string());
                }
            }
        }
    }
    sibling_repos
}

pub fn get_repos_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("GLAB_TUI_REPOS_DIR") {
        PathBuf::from(dir)
    } else {
        std::env::current_dir()
            .ok()
            .and_then(|cwd| cwd.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

/// Returns the Switch Repository overlay's row list. Driven entirely by
/// `recent_repos.json` (every checkout glab-tui has ever been opened in):
/// each entry pairs the basename the user sees with the absolute path the
/// submit handler needs for `set_current_dir`. No on-disk directory scan —
/// the list is independent of where glab-tui is currently running, and
/// only contains repos the user has actually used.
pub fn get_switchable_repos() -> Vec<RepoEntry> {
    let mut entries: Vec<RepoEntry> = Vec::new();
    let mut seen_paths: std::collections::HashSet<String> = std::collections::HashSet::new();

    for abs_path in get_recent_repos() {
        if seen_paths.contains(&abs_path) || !is_git_repo(&abs_path) {
            continue;
        }
        seen_paths.insert(abs_path.clone());
        entries.push(RepoEntry {
            display: basename_of(&abs_path),
            absolute_path: abs_path,
        });
    }

    entries
}

/// The recently used checkout whose `origin` remote is `project`
/// (`namespace/project`, compared case-insensitively like the hosts do).
/// Runs one local `git remote get-url` per recent repo.
pub fn find_local_checkout(project: &str) -> Option<String> {
    get_recent_repos().into_iter().find(|path| {
        is_git_repo(path)
            && get_project_context_for_path(path)
                .is_some_and(|context| context.eq_ignore_ascii_case(project))
    })
}

/// Last path component of an absolute repo path. Falls back to the full
/// path when the basename is empty (e.g. trailing-slash inputs) so the
/// Switch Repository overlay always has a non-empty display label.
fn basename_of(abs_path: &str) -> String {
    std::path::Path::new(abs_path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| abs_path.to_string())
}

/// One row in the Switch Repository overlay. `display` is the basename
/// the user sees; `absolute_path` is the on-disk location the selection
/// actually switches into via `set_current_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoEntry {
    pub display: String,
    pub absolute_path: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::tempdir;

    #[test]
    fn test_is_git_repo() {
        let dir = tempdir().unwrap();
        let path_str = dir.path().to_str().unwrap();
        assert!(!is_git_repo(path_str));

        let git_dir = dir.path().join(".git");
        fs::create_dir_all(&git_dir).unwrap();
        assert!(is_git_repo(path_str));
    }

    #[test]
    fn test_get_sibling_repos() {
        let parent = tempdir().unwrap();
        let repo1 = parent.path().join("repo1");
        let repo2 = parent.path().join("repo2");
        let non_repo = parent.path().join("non_repo");

        fs::create_dir_all(repo1.join(".git")).unwrap();
        fs::create_dir_all(repo2.join(".git")).unwrap();
        fs::create_dir_all(&non_repo).unwrap();

        let repo1_str = repo1.to_str().unwrap();
        let siblings = get_sibling_repos(repo1_str);

        let has_repo2 = siblings.iter().any(|s| s.contains("repo2"));
        let has_non_repo = siblings.iter().any(|s| s.contains("non_repo"));

        assert!(has_repo2, "siblings should find repo2");
        assert!(!has_non_repo, "siblings should not find non_repo");
    }

    #[test]
    fn test_repos_dir_env_var() {
        let _guard = crate::config::lock_test_env();
        let temp_dir = tempdir().unwrap();
        let path_str = temp_dir.path().to_str().unwrap().to_string();

        unsafe {
            std::env::set_var("GLAB_TUI_REPOS_DIR", &path_str);
        }
        let repos_dir = get_repos_dir();
        assert_eq!(repos_dir, temp_dir.path().to_path_buf());
        unsafe {
            std::env::remove_var("GLAB_TUI_REPOS_DIR");
        }
    }

    #[test]
    fn the_last_save_loads_back_before_and_after_it_reaches_the_disk() {
        let _guard = crate::config::lock_test_env();
        let home = tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let mut first = ProjectCache::default();
        first.data.labels = vec!["first".to_string()];
        let mut last = ProjectCache::default();
        last.data.labels = vec!["last".to_string()];
        last.prefs.review_marks = HashMap::from([(
            "group/project".to_string(),
            HashMap::from([(
                7,
                HashMap::from([("src/lib.rs".to_string(), "fp".to_string())]),
            )]),
        )]);

        save_cache("group/project", &first);
        save_cache("group/project", &last);
        let before_flush = load_cache("group/project");
        flush_cache_writes();
        let cache_dir = get_cache_dir();
        let on_disk = ProjectCache::from_json(
            &fs::read_to_string(cache_dir.join("group_project.json")).unwrap(),
        );
        let mut files: Vec<String> = fs::read_dir(&cache_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();

        assert_eq!(before_flush.data.labels, ["last"]);
        assert_eq!(on_disk.data.labels, ["last"]);
        assert_eq!(on_disk.prefs.review_marks, last.prefs.review_marks);
        assert_eq!(load_cache("group/project").data.labels, ["last"]);
        assert_eq!(files, ["group_project.json"]);
    }

    #[test]
    fn test_get_switchable_repos_uses_recent_cache_only() {
        let _guard = crate::config::lock_test_env();
        let home = tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());

        // A nearby-but-never-opened repo must NOT appear in the switch
        // list. The overlay is driven entirely by recent_repos.json — the
        // on-disk directory layout should not influence it.
        let repos_root = tempdir().unwrap();
        let ghost = repos_root.path().join("ghost");
        fs::create_dir_all(ghost.join(".git")).unwrap();

        // But the actual repo was opened on a different root entirely
        // and recorded in the recent cache.
        let opened_root = tempdir().unwrap();
        let opened = opened_root.path().join("opened");
        fs::create_dir_all(opened.join(".git")).unwrap();
        let opened_str = opened.to_str().unwrap().to_string();
        add_recent_repo(&opened_str);

        let entries = get_switchable_repos();
        let paths: Vec<String> = entries.iter().map(|e| e.absolute_path.clone()).collect();

        // add_recent_repo persists the canonicalized form (symlinks resolved,
        // \\?\ prefix on Windows), so compare canonicalized-to-canonicalized.
        let opened_canon = opened.canonicalize().unwrap();
        let opened_canon_str = opened_canon.to_string_lossy().into_owned();
        assert!(paths.contains(&opened_canon_str));
        assert!(
            !paths.iter().any(|p| p.contains("ghost")),
            "never-opened sibling should not appear"
        );
    }

    #[test]
    fn test_get_switchable_repos_skips_non_git_entries() {
        let _guard = crate::config::lock_test_env();
        let home = tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());

        // The recent_repos.json cache should never hold a non-git path
        // (add_recent_repo filters those out), but defend in depth:
        // corrupt entries must not surface as rows in the overlay.
        let parent = tempdir().unwrap();
        let fake_repo = parent.path().join("fake_repo");
        fs::create_dir_all(&fake_repo).unwrap(); // no .git/

        let fake_str = fake_repo.to_str().unwrap().to_string();
        // Inject the entry directly via the cache file.
        let cache_path = get_recent_repos_file_path();
        let _ = std::fs::create_dir_all(cache_path.parent().unwrap());
        std::fs::write(&cache_path, format!("[\"{fake_str}\"]")).unwrap();

        let entries = get_switchable_repos();
        assert!(
            entries.iter().all(|e| e.absolute_path != fake_str),
            "non-git entries must be filtered out"
        );
    }

    #[test]
    fn test_get_available_groups_derives_from_cache_repos() {
        let _guard = crate::config::lock_test_env();
        // Isolate the cache dir so recent_repos.json / recent_groups.json
        // land under HOME/USERPROFILE.
        let home = tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());

        // A real GitLab-backed repo: its namespace prefix must surface as a
        // switchable group even though recent_groups.json is empty.
        let gitlab_repo = home.path().join("project_a");
        fs::create_dir_all(&gitlab_repo).unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&gitlab_repo)
            .status()
            .unwrap();
        assert!(status.success());
        let status = std::process::Command::new("git")
            .args([
                "remote",
                "add",
                "origin",
                "https://gitlab.com/mygroup/project_a.git",
            ])
            .current_dir(&gitlab_repo)
            .status()
            .unwrap();
        assert!(status.success());

        // A GitHub-backed repo: the owner behaves as a group scope on the
        // GH backend (org-scoped search listing), so it must surface too.
        let gh_repo = home.path().join("project_b");
        fs::create_dir_all(&gh_repo).unwrap();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&gh_repo)
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args([
                "remote",
                "add",
                "origin",
                "https://github.com/octo/project_b.git",
            ])
            .current_dir(&gh_repo)
            .status()
            .unwrap();

        add_recent_repo(&gitlab_repo.to_string_lossy());
        add_recent_repo(&gh_repo.to_string_lossy());

        let groups = get_available_groups();
        assert!(
            groups.iter().any(|g| g == "mygroup"),
            "GitLab group derived from cached repo must be available: {groups:?}"
        );
        assert!(
            groups.iter().any(|g| g == "octo"),
            "GitHub org derived from cached repo must be available: {groups:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cache_dir_and_files_are_owner_only() {
        use crate::utils::private_fs::mode_of;
        let _guard = crate::config::lock_test_env();
        let home = tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let repo = home.path().join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();

        save_cache("group/project", &ProjectCache::default());
        flush_cache_writes();
        add_recent_repo(&repo.to_string_lossy());
        add_recent_group("group");

        let cache_dir = get_cache_dir();
        assert_eq!(mode_of(&cache_dir), 0o700);
        assert_eq!(mode_of(&cache_dir.join("group_project.json")), 0o600);
        assert_eq!(mode_of(&cache_dir.join("recent_repos.json")), 0o600);
        assert_eq!(mode_of(&cache_dir.join("recent_groups.json")), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn cache_dir_left_world_readable_is_tightened_on_load() {
        use crate::utils::private_fs::mode_of;
        use std::os::unix::fs::PermissionsExt;
        let _guard = crate::config::lock_test_env();
        let home = tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let cache_dir = get_cache_dir();
        fs::create_dir_all(&cache_dir).unwrap();
        fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o755)).unwrap();

        load_cache("group/project");

        assert_eq!(mode_of(&cache_dir), 0o700);
    }

    #[test]
    fn clean_cache_removes_only_temporary_files_old_enough_to_be_leftovers() {
        let _guard = crate::config::lock_test_env();
        let home = tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let cache_dir = get_cache_dir();
        fs::create_dir_all(&cache_dir).unwrap();
        let being_written = cache_dir.join("group_project.json.111.tmp");
        let left_over = cache_dir.join("group_project.json.222.tmp");
        fs::write(&being_written, "{").unwrap();
        fs::File::create(&left_over)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - 2 * LEFTOVER_TEMP_FILE_AGE)
            .unwrap();

        let result = clean_cache(false);

        assert!(being_written.exists());
        assert!(!left_over.exists());
        assert_eq!(result.removed_files, ["group_project.json.222.tmp"]);
    }

    #[test]
    fn cache_file_name_sanitizes_windows_reserved_chars() {
        assert_eq!(
            cache_file_name("repo-group:a<b>\"c|d?e*f:1234"),
            "repo-group_a_b__c_d_e_f_1234.json"
        );
    }

    #[test]
    fn clean_cache_preserves_recent_repo_group_cache_files() {
        let _guard = crate::config::lock_test_env();
        let home = tempdir().unwrap();
        let _env = crate::config::EnvGuard::isolate_home(home.path());
        let config_dir = home.path().join(".config").join("glab-tui");
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(
            config_dir.join("config.toml"),
            "[groups.mine]\nrepos = [\"owner/a\", \"owner/b\"]\n",
        )
        .unwrap();

        let cfg = crate::config::Config::load();
        let scope = crate::scope::Scope::resolve_group("mine", &cfg);
        add_recent_group("mine");
        let cache_dir = get_cache_dir();
        fs::create_dir_all(&cache_dir).unwrap();
        let expected_name = cache_file_name(&scope.cache_key());
        let cache_path = cache_dir.join(&expected_name);
        fs::write(&cache_path, "{}").unwrap();

        let result = clean_cache(false);

        assert!(cache_path.exists());
        assert!(result.kept_files.contains(&expected_name));
        assert!(!result.removed_files.contains(&expected_name));
    }
}
