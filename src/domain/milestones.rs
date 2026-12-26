use crate::domain::client::GitlabClient;
use crate::domain::dashboard::days_until;
use crate::domain::issues::Issue;
use anyhow::Result;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct Milestone {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub iid: u64,
    #[serde(default)]
    pub title: String,
    pub description: Option<String>,
    #[serde(default)]
    pub state: String,
    pub start_date: Option<String>,
    pub due_date: Option<String>,
    #[serde(default)]
    pub created_at: String,
    /// Project context (`namespace/project`). Only meaningful in repository scope;
    /// in group scope this contains the group name and cannot be passed to
    /// per-project issue listing commands.
    #[serde(default)]
    pub project_path: String,
    /// The milestone's page as GitLab reports it. `None` on GitHub, whose
    /// milestone page `GhBackend` builds from the project and number.
    #[serde(default)]
    pub web_url: Option<String>,
    /// The milestone belongs to a group, not a project: GitLab reports a
    /// `group_id` for it. Its `project_path` is then the group path, which
    /// `glab milestone edit`/`delete` take as `--group`, not `-R`.
    #[serde(default)]
    pub group_milestone: bool,
}

pub async fn list_milestones(
    client: &GitlabClient,
    scope: &crate::scope::Scope,
) -> Result<Vec<Milestone>> {
    client
        .backend
        .list_milestones(scope, client.page_size)
        .await
}

pub async fn list_milestone_issues(
    client: &GitlabClient,
    project_path: &str,
    milestone_iid: u64,
    milestone_title: &str,
) -> Result<Vec<Issue>> {
    client
        .backend
        .list_milestone_issues(
            project_path,
            milestone_iid,
            milestone_title,
            client.page_size,
        )
        .await
}

pub async fn update_milestone_state(
    client: &GitlabClient,
    project_path: &str,
    milestone: &Milestone,
    close: bool,
) -> Result<()> {
    client
        .backend
        .update_milestone_state(project_path, milestone, close)
        .await
}

pub async fn update_milestone(
    client: &GitlabClient,
    project_path: &str,
    milestone: &Milestone,
    title: &str,
    description: &str,
    start_date: Option<&str>,
    due_date: Option<&str>,
) -> Result<()> {
    client
        .backend
        .update_milestone(
            project_path,
            milestone,
            title,
            description,
            start_date,
            due_date,
        )
        .await
}

pub async fn delete_milestone(
    client: &GitlabClient,
    project_path: &str,
    milestone: &Milestone,
) -> Result<()> {
    client
        .backend
        .delete_milestone(project_path, milestone)
        .await
}

use crate::domain::dashboard::DUE_SOON_DAYS;

/// Whether a milestone's raw API state represents an open/active milestone.
/// Missing/empty states (from very old cached data) are treated as active.
pub fn milestone_is_active(state: &str) -> bool {
    let lower = state.trim().to_ascii_lowercase();
    lower.is_empty() || matches!(lower.as_str(), "active" | "opened" | "open")
}

/// Urgency classification for a milestone's due date relative to `today`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DueUrgency {
    /// Past due date while still active (`days_late >= 1`).
    Overdue(i64),
    /// Due today while still active.
    DueToday,
    /// Due within `1..=DUE_SOON_DAYS` days while still active.
    DueSoon(i64),
    /// Due more than `DUE_SOON_DAYS` days out while still active.
    Upcoming(i64),
    /// Milestone is closed (no active urgency).
    Closed,
    /// Active milestone with no valid due date.
    NoDueDate,
}

impl DueUrgency {
    /// Classify a due date relative to `today` given whether the milestone is active.
    pub fn classify(is_active: bool, due_date: Option<&str>, today: NaiveDate) -> Self {
        if !is_active {
            return Self::Closed;
        }
        match days_until(due_date, today) {
            Some(days) if days < 0 => Self::Overdue(-days),
            Some(0) => Self::DueToday,
            Some(days) if days <= DUE_SOON_DAYS => Self::DueSoon(days),
            Some(days) => Self::Upcoming(days),
            None => Self::NoDueDate,
        }
    }

    /// Classify `milestone` relative to `today`.
    pub fn of(milestone: &Milestone, today: NaiveDate) -> Self {
        Self::classify(
            milestone_is_active(&milestone.state),
            milestone.due_date.as_deref(),
            today,
        )
    }

    /// Short human-readable suffix for the due date cell/field (e.g. `"3d late"`).
    pub fn short_label(self) -> Option<String> {
        match self {
            Self::Overdue(days) => Some(format!("{days}d late")),
            Self::DueToday => Some("today".to_string()),
            Self::DueSoon(days) => Some(format!("{days}d")),
            Self::Upcoming(_) | Self::Closed | Self::NoDueDate => None,
        }
    }
}

/// Default sort key for milestones when no explicit column sort is active:
/// active milestones come first (with dated milestones ordered chronologically
/// ahead of undated ones), followed by closed milestones in their original order.
pub fn default_milestone_sort_key(m: &Milestone) -> (u8, u8, &str) {
    let state_rank = if milestone_is_active(&m.state) { 0 } else { 1 };
    if state_rank == 0 {
        match m
            .due_date
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(date) => (0, 0, date),
            None => (0, 1, ""),
        }
    } else {
        (1, 0, "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(iid: u64, state: &str, due_date: Option<&str>) -> Milestone {
        Milestone {
            iid,
            title: format!("m{iid}"),
            state: state.to_string(),
            due_date: due_date.map(str::to_string),
            ..Milestone::default()
        }
    }

    #[test]
    fn due_urgency_classifies_active_and_closed_milestones() {
        let today = NaiveDate::from_ymd_opt(2026, 6, 10).unwrap();

        assert_eq!(
            DueUrgency::of(&ms(1, "active", Some("2026-06-07")), today),
            DueUrgency::Overdue(3)
        );
        assert_eq!(
            DueUrgency::of(&ms(2, "open", Some("2026-06-10")), today),
            DueUrgency::DueToday
        );
        assert_eq!(
            DueUrgency::of(&ms(3, "active", Some("2026-06-15")), today),
            DueUrgency::DueSoon(5)
        );
        assert_eq!(
            DueUrgency::of(&ms(4, "active", Some("2026-06-25")), today),
            DueUrgency::Upcoming(15)
        );
        assert_eq!(
            DueUrgency::of(&ms(5, "active", None), today),
            DueUrgency::NoDueDate
        );
        assert_eq!(
            DueUrgency::of(&ms(6, "closed", Some("2026-06-01")), today),
            DueUrgency::Closed
        );
    }

    #[test]
    fn due_urgency_short_labels() {
        assert_eq!(
            DueUrgency::Overdue(4).short_label().as_deref(),
            Some("4d late")
        );
        assert_eq!(DueUrgency::DueToday.short_label().as_deref(), Some("today"));
        assert_eq!(DueUrgency::DueSoon(3).short_label().as_deref(), Some("3d"));
        assert_eq!(DueUrgency::Upcoming(14).short_label(), None);
        assert_eq!(DueUrgency::Closed.short_label(), None);
        assert_eq!(DueUrgency::NoDueDate.short_label(), None);
    }

    #[test]
    fn default_sort_orders_active_dated_then_undated_then_closed() {
        let m_closed = ms(1, "closed", Some("2026-01-01"));
        let m_undated = ms(2, "active", None);
        let m_later = ms(3, "active", Some("2026-07-01"));
        let m_sooner = ms(4, "active", Some("2026-06-01"));
        let m_closed_2 = ms(5, "closed", None);

        let mut list = [&m_closed, &m_undated, &m_later, &m_sooner, &m_closed_2];
        list.sort_by_key(|m| default_milestone_sort_key(m));

        let iids: Vec<u64> = list.iter().map(|m| m.iid).collect();
        assert_eq!(iids, vec![4, 3, 2, 1, 5]);
    }
}
