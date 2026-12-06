//! Where a project's files are on disk. Custom commands (`RepoPath`), the
//! diff view's open-in-editor key and the MR/PR worktree action all resolve
//! the checkout through [`for_project`], and the worktree beside it through
//! [`mr_worktree_path`], so they always agree on both.

use crate::backend::BackendKind;
use crate::scope::Scope;
use std::path::{Component, Path, PathBuf};

/// Local checkout of `project`. In repository scope that is the checkout
/// glab-tui runs in when it belongs to `project` (`checkout_names_project`):
/// the scope can name another project after drilling into one from a group,
/// or with `--repo`. Otherwise, and in group scope, it is the recently used
/// checkout whose `origin` matches.
/// Only local `git` reads, so it may run on the UI thread.
pub fn for_project(scope: &Scope, project: &str) -> Result<String, String> {
    if scope.is_repository()
        && let Some(root) = crate::git_helpers::repo_root()
        && checkout_names_project(&root, project)
    {
        return Ok(root);
    }
    crate::utils::cache::find_local_checkout(project).ok_or_else(|| {
        format!(
            "no local checkout of {project} is known; open it once with the repository switcher"
        )
    })
}

/// Whether `checkout` belongs to `project`: one of its remotes (`origin`, or
/// the `upstream` of a fork clone) has `project` in its URL, or `gh repo
/// set-default` points it at `project`, which in a fork clone may be no
/// remote at all.
fn checkout_names_project(checkout: &str, project: &str) -> bool {
    let Ok(output) = std::process::Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(["config", "--get-regexp", r"^remote\..*\.(url|gh-resolved)$"])
        .output()
    else {
        return false;
    };
    let config = String::from_utf8_lossy(&output.stdout);
    crate::git_helpers::remote_for_project(&config, project).is_some()
        || matches!(
            crate::git_helpers::parse_gh_resolved(&config),
            Some(crate::git_helpers::GhDefaultRepo::Project(path))
                if path.eq_ignore_ascii_case(project)
        )
}

/// The worktree of MR/PR `iid` beside `checkout`: `<checkout>-pr-<iid>` on
/// GitHub, `<checkout>-mr-<iid>` on GitLab. `None` when `checkout` has no
/// directory name to derive it from.
pub fn mr_worktree_path(checkout: &Path, kind: BackendKind, iid: u64) -> Option<PathBuf> {
    let name = checkout.file_name()?.to_string_lossy();
    let short = kind.term("mr_short").to_ascii_lowercase();
    Some(checkout.with_file_name(format!("{name}-{short}-{iid}")))
}

/// Where the files of MR/PR `iid` are opened from: its worktree once one was
/// added, else `checkout`. The worktree holds the head it was last checked
/// out at, which the worktree action moves to the current head. The path
/// counts only as a linked worktree of `checkout`, the rule the worktree
/// action checks before moving it. Only local `git` reads, so it may run on
/// the UI thread.
pub fn mr_files_root(checkout: &Path, kind: BackendKind, iid: u64) -> PathBuf {
    mr_worktree_path(checkout, kind, iid)
        .filter(|worktree| {
            worktree.join(".git").is_file()
                && crate::backend::is_linked_worktree_of(checkout, worktree)
        })
        .unwrap_or_else(|| checkout.to_path_buf())
}

/// `file`, a path from a diff header, under `root`. `None` when it is
/// absolute or climbs out with `..`: the diff text comes from the host, and
/// `Path::join` would let either name a file outside `root`.
pub fn file_in(root: &Path, file: &str) -> Option<PathBuf> {
    Path::new(file)
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
        .then(|| root.join(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mr_worktree_sits_beside_the_checkout_named_after_the_host_term() {
        let checkout = Path::new("/src/glab-tui");
        assert_eq!(
            mr_worktree_path(checkout, BackendKind::GitHub, 602),
            Some(PathBuf::from("/src/glab-tui-pr-602"))
        );
        assert_eq!(
            mr_worktree_path(checkout, BackendKind::GitLab, 7),
            Some(PathBuf::from("/src/glab-tui-mr-7"))
        );
        assert_eq!(
            mr_worktree_path(Path::new("/"), BackendKind::GitLab, 7),
            None
        );
    }

    /// Runs git in `dir` with an identity and no signing, so the developer's
    /// global config cannot break commit creation.
    fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=glab-tui",
                "-c",
                "user.email=glab-tui@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn repository_with_a_commit(path: &Path) {
        std::fs::create_dir(path).unwrap();
        git(path, &["init", "-q"]);
        git(path, &["commit", "-q", "--allow-empty", "-m", "base"]);
    }

    #[test]
    fn checkout_belongs_to_the_project_a_remote_or_gh_set_default_names() {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path();
        let path = checkout.to_str().unwrap();
        git(checkout, &["init", "-q"]);
        git(
            checkout,
            &["remote", "add", "origin", "git@github.com:me/app.git"],
        );
        assert!(checkout_names_project(path, "me/app"));
        assert!(!checkout_names_project(path, "acme/app"));

        git(
            checkout,
            &[
                "remote",
                "add",
                "upstream",
                "https://github.com/Acme/App.git",
            ],
        );
        assert!(checkout_names_project(path, "acme/app"));
        assert!(!checkout_names_project(path, "acme/other"));

        git(
            checkout,
            &["config", "remote.origin.gh-resolved", "acme/other"],
        );
        assert!(checkout_names_project(path, "acme/other"));
    }

    #[test]
    fn repository_scope_uses_the_working_checkout_only_for_its_own_project() {
        let _config = crate::config::isolate_config();
        let cwd = std::env::current_dir().unwrap();
        git(&cwd, &["init", "-q"]);
        git(
            &cwd,
            &["remote", "add", "origin", "git@gitlab.com:org/a.git"],
        );
        let working_checkout = crate::git_helpers::repo_root().unwrap();

        assert_eq!(
            for_project(&Scope::Repository("org/a".to_string()), "org/a"),
            Ok(working_checkout)
        );
        assert_eq!(
            for_project(&Scope::Repository("org/b".to_string()), "org/b"),
            Err(
                "no local checkout of org/b is known; open it once with the repository switcher"
                    .to_string()
            )
        );
    }

    #[test]
    fn mr_files_come_from_the_worktree_only_once_it_is_a_worktree_of_the_checkout() {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("repo");
        repository_with_a_commit(&checkout);

        assert_eq!(mr_files_root(&checkout, BackendKind::GitHub, 3), checkout);

        let worktree = root.path().join("repo-pr-3");
        std::fs::create_dir(&worktree).unwrap();
        assert_eq!(mr_files_root(&checkout, BackendKind::GitHub, 3), checkout);

        std::fs::write(worktree.join(".git"), "gitdir: elsewhere\n").unwrap();
        assert_eq!(mr_files_root(&checkout, BackendKind::GitHub, 3), checkout);
        std::fs::remove_dir_all(&worktree).unwrap();

        let other = root.path().join("other");
        repository_with_a_commit(&other);
        let worktree_path = worktree.to_str().unwrap();
        git(
            &other,
            &["worktree", "add", "-q", "--detach", worktree_path],
        );
        assert_eq!(mr_files_root(&checkout, BackendKind::GitHub, 3), checkout);
        git(&other, &["worktree", "remove", worktree_path]);

        git(
            &checkout,
            &["worktree", "add", "-q", "--detach", worktree_path],
        );
        assert_eq!(mr_files_root(&checkout, BackendKind::GitHub, 3), worktree);
        assert_eq!(mr_files_root(&checkout, BackendKind::GitLab, 3), checkout);
    }

    #[test]
    fn diff_paths_stay_under_the_files_root() {
        let root = Path::new("/src/glab-tui");
        assert_eq!(
            file_in(root, "src/lib.rs"),
            Some(PathBuf::from("/src/glab-tui/src/lib.rs"))
        );
        assert_eq!(file_in(root, "/etc/passwd"), None);
        assert_eq!(file_in(root, "../other/secret"), None);
        assert_eq!(file_in(root, "src/../../other"), None);
    }
}
