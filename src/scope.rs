#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Scope {
    Repository(String),
    Group(String),
    RepoGroup { name: String, repos: Vec<String> },
}

impl Scope {
    /// Resolves a group name against `config.groups`, returning a `RepoGroup`
    /// when a matching `[groups.<name>]` table is configured, or a platform
    /// `Group` otherwise.
    pub fn resolve_group(name: &str, config: &crate::config::Config) -> Self {
        if let Some(group) = config.groups.get(name) {
            let mut seen = std::collections::HashSet::new();
            let repos = group
                .repos
                .iter()
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty() && seen.insert(r.to_ascii_lowercase()))
                .collect();
            Scope::RepoGroup {
                name: name.to_string(),
                repos,
            }
        } else {
            Scope::Group(name.to_string())
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Scope::Repository(s) | Scope::Group(s) => s,
            Scope::RepoGroup { name, .. } => name,
        }
    }

    /// Key used to store and restore offline caches in `utils::cache`.
    /// Custom repository groups include a digest of their normalized repository
    /// list so membership edits never serve stale rows from a prior definition.
    pub fn cache_key(&self) -> String {
        match self {
            Scope::Repository(s) | Scope::Group(s) => s.clone(),
            Scope::RepoGroup { name, repos } => {
                use sha2::{Digest, Sha256};
                let mut normalized: Vec<String> = repos
                    .iter()
                    .map(|r| r.trim().to_ascii_lowercase())
                    .filter(|r| !r.is_empty())
                    .collect();
                normalized.sort();
                normalized.dedup();
                let mut hasher = Sha256::new();
                for repo in &normalized {
                    hasher.update(repo.as_bytes());
                    hasher.update(b"\n");
                }
                let digest = hasher.finalize();
                let hex: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
                format!("repo-group-{name}-{hex}")
            }
        }
    }

    /// The project a listed issue, MR, milestone or pipeline belongs to. Rows fetched
    /// without a project of their own stand for the scope itself.
    pub fn project_of<'a>(&'a self, row_project_path: &'a str) -> &'a str {
        if row_project_path.is_empty() {
            self.as_str()
        } else {
            row_project_path
        }
    }

    pub fn is_group(&self) -> bool {
        matches!(self, Scope::Group(_) | Scope::RepoGroup { .. })
    }

    pub fn is_repository(&self) -> bool {
        matches!(self, Scope::Repository(_))
    }

    /// Whether `project` is the repository in scope, or a project inside the
    /// group in scope (subgroups included). Paths compare case-insensitively,
    /// as GitLab and GitHub both treat them.
    pub fn contains_project(&self, project: &str) -> bool {
        match self {
            Scope::Repository(repo) => repo.eq_ignore_ascii_case(project),
            Scope::Group(group) => {
                project
                    .get(..group.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(group))
                    && project[group.len()..].starts_with('/')
            }
            Scope::RepoGroup { repos, .. } => repos.iter().any(|r| r.eq_ignore_ascii_case(project)),
        }
    }

    pub fn cli_repo_arg(&self) -> Option<(&str, &str)> {
        match self {
            Scope::Repository(s) => Some(("-R", s.as_str())),
            Scope::Group(_) | Scope::RepoGroup { .. } => None,
        }
    }

    pub fn cli_group_arg(&self) -> Option<(&str, &str)> {
        match self {
            Scope::Repository(_) | Scope::RepoGroup { .. } => None,
            Scope::Group(s) => Some(("--group", s.as_str())),
        }
    }

    pub fn api_path_prefix(&self) -> Option<String> {
        match self {
            Scope::Repository(s) => Some(format!("projects/{}", s.replace('/', "%2F"))),
            Scope::Group(s) => Some(format!("groups/{}", s.replace('/', "%2F"))),
            Scope::RepoGroup { .. } => None,
        }
    }

    pub fn display(&self) -> String {
        match self {
            Scope::Repository(s) => s.clone(),
            Scope::Group(s) | Scope::RepoGroup { name: s, .. } => format!("Group: {s}"),
        }
    }
}

impl Default for Scope {
    fn default() -> Self {
        Scope::Repository(String::new())
    }
}

impl std::fmt::Display for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display())
    }
}

#[cfg(test)]
mod tests {
    use super::Scope;

    #[test]
    fn repository_scope_contains_only_its_own_project() {
        let scope = Scope::Repository("Owner/Repo".to_string());
        assert!(scope.contains_project("owner/repo"));
        assert!(!scope.contains_project("owner/repo-fork"));
        assert!(!scope.contains_project("other/repo"));
    }

    #[test]
    fn group_scope_contains_projects_of_the_group_and_its_subgroups() {
        let scope = Scope::Group("acme".to_string());
        assert!(scope.contains_project("acme/api"));
        assert!(scope.contains_project("ACME/platform/api"));
        assert!(!scope.contains_project("acme"));
        assert!(!scope.contains_project("acme-labs/api"));
        assert!(!scope.contains_project("other/acme/api"));
    }

    #[test]
    fn repo_group_scope_contains_only_configured_projects() {
        let scope = Scope::RepoGroup {
            name: "mine".to_string(),
            repos: vec![
                "my-org/repo-a".to_string(),
                "my-org/repo-b".to_string(),
                "me/dotfiles".to_string(),
            ],
        };
        assert!(scope.is_group());
        assert!(!scope.is_repository());
        assert_eq!(scope.as_str(), "mine");
        assert_eq!(scope.display(), "Group: mine");
        assert!(scope.cli_repo_arg().is_none());
        assert!(scope.cli_group_arg().is_none());
        assert!(scope.api_path_prefix().is_none());
        assert!(scope.contains_project("MY-ORG/repo-a"));
        assert!(scope.contains_project("me/dotfiles"));
        assert!(!scope.contains_project("my-org/repo-c"));
    }

    #[test]
    fn api_path_prefix_returns_encoded_platform_prefix_or_none_for_repo_group() {
        assert_eq!(
            Scope::Repository("owner/repo".to_string()).api_path_prefix(),
            Some("projects/owner%2Frepo".to_string())
        );
        assert_eq!(
            Scope::Group("acme/sub".to_string()).api_path_prefix(),
            Some("groups/acme%2Fsub".to_string())
        );
        assert_eq!(
            Scope::RepoGroup {
                name: "mine".to_string(),
                repos: vec!["owner/repo".to_string()],
            }
            .api_path_prefix(),
            None
        );
    }

    #[test]
    fn resolve_group_returns_repo_group_when_configured_and_group_otherwise() {
        let mut config = crate::config::Config::default();
        config.groups.insert(
            "mine".to_string(),
            crate::config::GroupConfig {
                repos: vec![
                    " my-org/repo-a ".to_string(),
                    "".to_string(),
                    "me/dotfiles".to_string(),
                ],
            },
        );

        assert_eq!(
            Scope::resolve_group("mine", &config),
            Scope::RepoGroup {
                name: "mine".to_string(),
                repos: vec!["my-org/repo-a".to_string(), "me/dotfiles".to_string()],
            }
        );
        assert_eq!(
            Scope::resolve_group("other-org", &config),
            Scope::Group("other-org".to_string())
        );
    }

    #[test]
    fn resolve_group_deduplicates_repos_case_insensitively() {
        let mut config = crate::config::Config::default();
        config.groups.insert(
            "mine".to_string(),
            crate::config::GroupConfig {
                repos: vec![
                    " Owner/A ".to_string(),
                    "owner/a".to_string(),
                    "owner/b".to_string(),
                ],
            },
        );
        assert_eq!(
            Scope::resolve_group("mine", &config),
            Scope::RepoGroup {
                name: "mine".to_string(),
                repos: vec!["Owner/A".to_string(), "owner/b".to_string()],
            }
        );
    }

    #[test]
    fn repo_group_cache_key_is_portable_and_membership_sensitive() {
        let a = Scope::RepoGroup {
            name: "mine".to_string(),
            repos: vec!["owner/a".to_string()],
        }
        .cache_key();
        let b = Scope::RepoGroup {
            name: "mine".to_string(),
            repos: vec!["owner/b".to_string()],
        }
        .cache_key();
        assert_ne!(a, b);
        assert!(!a.contains(':'));
        assert!(a.starts_with("repo-group-mine-"));
    }
}
