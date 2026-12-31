use std::cmp::Ordering;

use crate::domain::client::GitlabClient;
use crate::domain::issues::Issue;
use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Compares two strings with embedded ASCII digit runs compared as numbers
/// (e.g. `v0.9.5` < `v0.10.1` < `v0.10.2` < `v0.11.0`).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = 0;
    let mut ib = 0;
    let ba = a.as_bytes();
    let bb = b.as_bytes();

    while ia < ba.len() && ib < bb.len() {
        let da = ba[ia].is_ascii_digit();
        let db = bb[ib].is_ascii_digit();
        match (da, db) {
            (true, true) => {
                let ea = ba[ia..]
                    .iter()
                    .position(|c| !c.is_ascii_digit())
                    .map_or(ba.len(), |p| ia + p);
                let eb = bb[ib..]
                    .iter()
                    .position(|c| !c.is_ascii_digit())
                    .map_or(bb.len(), |p| ib + p);
                let na = &a[ia..ea];
                let nb = &b[ib..eb];
                let ta = na.trim_start_matches('0');
                let tb = nb.trim_start_matches('0');
                match ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb)) {
                    Ordering::Equal => match na.len().cmp(&nb.len()) {
                        Ordering::Equal => {
                            ia = ea;
                            ib = eb;
                        }
                        ord => return ord,
                    },
                    ord => return ord,
                }
            }
            (false, false) => {
                let ea = ba[ia..]
                    .iter()
                    .position(|c| c.is_ascii_digit())
                    .map_or(ba.len(), |p| ia + p);
                let eb = bb[ib..]
                    .iter()
                    .position(|c| c.is_ascii_digit())
                    .map_or(bb.len(), |p| ib + p);
                match a[ia..ea].cmp(&b[ib..eb]) {
                    Ordering::Equal => {
                        ia = ea;
                        ib = eb;
                    }
                    ord => return ord,
                }
            }
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
        }
    }
    ba.len().cmp(&bb.len())
}

/// Sort key that orders embedded numbers numerically via [`natural_cmp`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NaturalSortKey(pub String);

impl Ord for NaturalSortKey {
    fn cmp(&self, other: &Self) -> Ordering {
        natural_cmp(&self.0, &other.0)
    }
}

impl PartialOrd for NaturalSortKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Milestone titles for the picker: open milestones before closed ones,
/// ordered by [`natural_cmp`] on the title, omitting `"--"`.
pub fn picker_titles(milestones: &[Milestone]) -> Vec<String> {
    let mut ordered: Vec<&Milestone> = milestones.iter().filter(|m| m.title != "--").collect();
    ordered.sort_by(|a, b| {
        let a_closed = a.state.eq_ignore_ascii_case("closed");
        let b_closed = b.state.eq_ignore_ascii_case("closed");
        a_closed
            .cmp(&b_closed)
            .then_with(|| natural_cmp(&a.title, &b.title))
    });
    ordered.into_iter().map(|m| m.title.clone()).collect()
}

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

#[cfg(test)]
mod tests {
    use super::*;

    fn milestone(title: &str, state: &str) -> Milestone {
        Milestone {
            title: title.to_string(),
            state: state.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn natural_cmp_orders_embedded_numbers_numerically() {
        let mut versions = vec!["v0.11.0", "v0.10.2", "v0.9.5", "v0.10.1"];
        versions.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(versions, ["v0.9.5", "v0.10.1", "v0.10.2", "v0.11.0"]);

        let mut sprints = vec!["Sprint 10", "Sprint 2", "Sprint 1", "Sprint 20"];
        sprints.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(sprints, ["Sprint 1", "Sprint 2", "Sprint 10", "Sprint 20"]);

        assert_eq!(natural_cmp("v1", "v01"), Ordering::Less);
        assert_eq!(natural_cmp("v1.0", "v1.0.1"), Ordering::Less);
    }

    #[test]
    fn picker_titles_places_open_before_closed_and_sorts_naturally() {
        let milestones = vec![
            milestone("v0.9.5", "closed"),
            milestone("--", "active"),
            milestone("v0.11.0", "active"),
            milestone("v0.10.2", "active"),
            milestone("v0.10.1", "closed"),
            milestone("v0.9.9", "active"),
        ];

        assert_eq!(
            picker_titles(&milestones),
            ["v0.9.9", "v0.10.2", "v0.11.0", "v0.9.5", "v0.10.1"]
        );
    }
}
