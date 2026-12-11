//! `Tab`, the tabs glab-tui shows: their names, titles, column lists and
//! what listing each one needs. It holds no state.

use crate::backend::{BackendKind, Capabilities};
use crate::config::Icons;
use crate::ui::list_tab::branches::BranchColumn;
use crate::ui::list_tab::environments::EnvironmentColumn;
use crate::ui::list_tab::issues::IssueColumn;
use crate::ui::list_tab::jobs::JobColumn;
use crate::ui::list_tab::milestones::MilestoneColumn;
use crate::ui::list_tab::mrs::MrColumn;
use crate::ui::list_tab::pipelines::PipelineColumn;
use crate::ui::list_tab::releases::ReleaseColumn;
use crate::ui::list_tab::runners::RunnerColumn;
use crate::ui::list_tab::snippets::SnippetColumn;
use crate::ui::list_tab::todos::TodoColumn;
use crate::ui::list_tab::{column_labels, default_column_labels};

#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Tab {
    Dashboard,
    #[default]
    Issues,
    MergeRequests,
    Pipelines,
    Jobs,
    Runners,
    Releases,
    Todos,
    Milestones,
    Branches,
    Environments,
    Snippets,
    Terminal,
}

impl Tab {
    pub const ALL: [Tab; 13] = [
        Tab::Dashboard,
        Tab::Issues,
        Tab::MergeRequests,
        Tab::Pipelines,
        Tab::Jobs,
        Tab::Runners,
        Tab::Releases,
        Tab::Todos,
        Tab::Milestones,
        Tab::Branches,
        Tab::Environments,
        Tab::Snippets,
        Tab::Terminal,
    ];

    pub fn to_str(self) -> &'static str {
        match self {
            Tab::Dashboard => "dashboard",
            Tab::Issues => "issues",
            Tab::MergeRequests => "mrs",
            Tab::Pipelines => "pipelines",
            Tab::Jobs => "jobs",
            Tab::Runners => "runners",
            Tab::Releases => "releases",
            Tab::Todos => "todos",
            Tab::Milestones => "milestones",
            Tab::Branches => "branches",
            Tab::Environments => "environments",
            Tab::Snippets => "snippets",
            Tab::Terminal => "terminal",
        }
    }

    pub fn can_zoom_preview(self) -> bool {
        self != Tab::Pipelines
    }

    /// Whether the preview pane is open the first time the tab is shown: the
    /// Snippets preview is what the tab is for, the others open on demand.
    pub fn previews_by_default(self) -> bool {
        self == Tab::Snippets
    }

    pub fn is_high_churn(&self) -> bool {
        match self {
            Tab::Dashboard
            | Tab::Issues
            | Tab::MergeRequests
            | Tab::Pipelines
            | Tab::Jobs
            | Tab::Todos => true,
            Tab::Runners
            | Tab::Releases
            | Tab::Milestones
            | Tab::Branches
            | Tab::Environments
            | Tab::Snippets
            | Tab::Terminal => false,
        }
    }

    /// What listing this tab's rows takes. Every backend lists the tabs
    /// that take nothing in every scope.
    pub fn listing_capability(&self) -> Capabilities {
        match self {
            Tab::Pipelines => Capabilities::LIST_PIPELINES,
            Tab::Runners => Capabilities::LIST_RUNNERS,
            Tab::Releases => Capabilities::LIST_RELEASES,
            Tab::Milestones => Capabilities::LIST_MILESTONES,
            Tab::Branches => Capabilities::LIST_BRANCHES,
            Tab::Environments => Capabilities::LIST_ENVIRONMENTS,
            Tab::Issues
            | Tab::MergeRequests
            | Tab::Jobs
            | Tab::Todos
            | Tab::Snippets
            | Tab::Terminal
            | Tab::Dashboard => Capabilities::empty(),
        }
    }

    /// Whether a backend with `capabilities` can list this tab's rows.
    pub fn is_listable_with(&self, capabilities: Capabilities) -> bool {
        capabilities.contains(self.listing_capability())
    }

    /// The tabs whose lists the Dashboard tab summarizes, and refreshes when
    /// it is refreshed. In group scope it leaves out the lists that can only
    /// fail there: releases on both backends, pipelines on GitLab and
    /// milestones on GitHub.
    pub fn dashboard_sources(scope: &crate::scope::Scope, kind: BackendKind) -> &'static [Tab] {
        const REPOSITORY: &[Tab] = &[
            Tab::MergeRequests,
            Tab::Issues,
            Tab::Pipelines,
            Tab::Milestones,
            Tab::Releases,
        ];
        const GITLAB_GROUP: &[Tab] = &[Tab::MergeRequests, Tab::Issues, Tab::Milestones];
        const GITHUB_ORG: &[Tab] = &[Tab::MergeRequests, Tab::Issues, Tab::Pipelines];
        match (scope.is_group(), kind.is_github()) {
            (false, _) => REPOSITORY,
            (true, false) => GITLAB_GROUP,
            (true, true) => GITHUB_ORG,
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "dashboard" => Some(Tab::Dashboard),
            "issues" => Some(Tab::Issues),
            "mrs" | "mergerequests" | "pr" | "prs" | "pullrequests" | "pull_requests" => {
                Some(Tab::MergeRequests)
            }
            "pipelines" => Some(Tab::Pipelines),
            "actions" => Some(Tab::Pipelines),
            "jobs" => Some(Tab::Jobs),
            "runners" => Some(Tab::Runners),
            "releases" => Some(Tab::Releases),
            "todos" => Some(Tab::Todos),
            "notifications" => Some(Tab::Todos),
            "milestones" => Some(Tab::Milestones),
            "branches" => Some(Tab::Branches),
            "environments" => Some(Tab::Environments),
            "snippets" | "gists" => Some(Tab::Snippets),
            "terminal" => Some(Tab::Terminal),
            _ => None,
        }
    }

    pub fn title(&self, kind: BackendKind, icons: &Icons) -> String {
        match self {
            Tab::Dashboard => format!("{} Dashboard", icons.tab_dashboard),
            Tab::Issues => format!("{} Issues", icons.tab_issue),
            Tab::MergeRequests => {
                if kind.is_github() {
                    format!("{} PRs", icons.tab_pr)
                } else {
                    format!("{} MRs", icons.tab_pr)
                }
            }
            Tab::Pipelines => {
                if kind.is_github() {
                    format!("{} Actions", icons.tab_pipeline)
                } else {
                    format!("{} Pipelines", icons.tab_pipeline)
                }
            }
            Tab::Jobs => format!("{} Jobs", icons.tab_job),
            Tab::Runners => format!("{} Runners", icons.tab_runner),
            Tab::Releases => format!("{} Releases", icons.tab_release),
            Tab::Todos => {
                if kind.is_github() {
                    format!("{} Notifications", icons.tab_todo)
                } else {
                    format!("{} Todos", icons.tab_todo)
                }
            }
            Tab::Milestones => format!("{} Milestones", icons.tab_milestone),
            Tab::Branches => format!("{} Branches", icons.tab_branch),
            Tab::Environments => format!("{} Environments", icons.tab_environment),
            Tab::Snippets => {
                if kind.is_github() {
                    format!("{} Gists", icons.tab_snippet)
                } else {
                    format!("{} Snippets", icons.tab_snippet)
                }
            }
            Tab::Terminal => format!("{} Terminal", icons.tab_terminal),
        }
    }

    pub fn columns(&self, kind: BackendKind, is_group: bool) -> Vec<&'static str> {
        match self {
            Tab::Issues => column_labels::<IssueColumn>(kind, is_group),
            Tab::MergeRequests => column_labels::<MrColumn>(kind, is_group),
            Tab::Pipelines => column_labels::<PipelineColumn>(kind, is_group),
            Tab::Jobs => column_labels::<JobColumn>(kind, is_group),
            Tab::Runners => column_labels::<RunnerColumn>(kind, is_group),
            Tab::Releases => column_labels::<ReleaseColumn>(kind, is_group),
            Tab::Todos => column_labels::<TodoColumn>(kind, is_group),
            Tab::Milestones => column_labels::<MilestoneColumn>(kind, is_group),
            Tab::Branches => column_labels::<BranchColumn>(kind, is_group),
            Tab::Environments => column_labels::<EnvironmentColumn>(kind, is_group),
            Tab::Snippets => column_labels::<SnippetColumn>(kind, is_group),
            Tab::Dashboard | Tab::Terminal => vec![],
        }
    }

    pub fn default_columns(&self, kind: BackendKind, is_group: bool) -> Vec<&'static str> {
        match self {
            Tab::Issues => default_column_labels::<IssueColumn>(kind, is_group),
            Tab::MergeRequests => default_column_labels::<MrColumn>(kind, is_group),
            Tab::Pipelines => default_column_labels::<PipelineColumn>(kind, is_group),
            Tab::Jobs => default_column_labels::<JobColumn>(kind, is_group),
            Tab::Runners => default_column_labels::<RunnerColumn>(kind, is_group),
            Tab::Releases => default_column_labels::<ReleaseColumn>(kind, is_group),
            Tab::Todos => default_column_labels::<TodoColumn>(kind, is_group),
            Tab::Milestones => default_column_labels::<MilestoneColumn>(kind, is_group),
            Tab::Branches => default_column_labels::<BranchColumn>(kind, is_group),
            Tab::Environments => default_column_labels::<EnvironmentColumn>(kind, is_group),
            Tab::Snippets => default_column_labels::<SnippetColumn>(kind, is_group),
            Tab::Dashboard | Tab::Terminal => vec![],
        }
    }

    pub fn available_on_platform(&self, _kind: BackendKind) -> bool {
        true
    }

    /// Whether the config turns this tab on: the Dashboard is opt-in.
    pub fn is_enabled_in(&self, config: &crate::config::Config) -> bool {
        *self != Tab::Dashboard || config.dashboard.enabled
    }
}
