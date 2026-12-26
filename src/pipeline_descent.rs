//! The descent through child pipelines on the Pipelines tab.
//!
//! `Enter` on a parent pipeline descends one level into its children, `Esc`
//! ascends one level. `Descent` holds every level: the one on screen in a
//! `ListTab`, which sorts, filters and holds the cursor (`on_screen`), and
//! each level above it with its rows and cursor. Inside a descent the level on
//! screen is a child level, so code that needs the top-level pipelines reads
//! `top`, and code that needs every listed pipeline reads `all_rows`.
//!
//! Every change of level goes through `descend`, `ascend` and `reset`, which
//! move the rows between the `ListTab` and the levels above.

use crate::domain::pipelines::{ChildLevel, PendingTrigger, Pipeline};
use crate::ui::list_tab::ListTab;
use crate::ui::list_tab::pipelines::PipelineColumn;

#[derive(Default)]
pub struct Descent {
    /// The level on screen: the top level, or the children of the last
    /// pipeline descended into.
    on_screen: ListTab<PipelineColumn>,
    /// One per `Enter`, popped by `Esc`. The last one is the level on screen.
    path: Vec<Level>,
    /// The triggers of the level on screen that have not spawned a pipeline.
    pending: Vec<PendingTrigger>,
    /// How many level refetches began, the last one's number.
    requests_begun: u64,
}

/// A refetch of the level on screen: the pipeline whose children it lists and
/// the refetch's number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LevelRequest {
    parent_id: u64,
    number: u64,
}

impl LevelRequest {
    /// The pipeline whose children the request lists.
    pub fn parent_id(self) -> u64 {
        self.parent_id
    }
}

/// A child level: the children of `parent_id`, and the level `Enter` was
/// pressed on, with the rows and cursor it had on `Enter`.
#[derive(Debug)]
struct Level {
    parent_id: u64,
    /// The project of `parent_id`, where its children are listed.
    project: String,
    /// The number of the last refetch of this level that began.
    request: Option<u64>,
    /// Whether that refetch has not answered yet.
    awaiting: bool,
    /// Whether the last answered refetch of this level failed, so its rows
    /// may be out of date.
    refresh_failed: bool,
    above: Above,
}

/// The level a child level was entered from.
#[derive(Debug)]
struct Above {
    rows: Vec<Pipeline>,
    /// The id of the pipeline the cursor was on.
    cursor: Option<u64>,
    pending: Vec<PendingTrigger>,
}

impl Descent {
    /// The level on screen.
    pub fn on_screen(&self) -> &ListTab<PipelineColumn> {
        &self.on_screen
    }

    /// The level on screen, for changes that stay on that level. A change of
    /// level goes through `descend`, `ascend` or `reset`.
    pub fn on_screen_mut(&mut self) -> &mut ListTab<PipelineColumn> {
        &mut self.on_screen
    }

    /// How many levels below the top level the list is.
    pub fn depth(&self) -> usize {
        self.path.len()
    }

    /// The pipeline whose children are on screen, inside a descent.
    pub fn parent_id(&self) -> Option<u64> {
        self.path.last().map(|level| level.parent_id)
    }

    /// The project the children on screen are listed in, inside a descent.
    pub fn project(&self) -> Option<&str> {
        self.path.last().map(|level| level.project.as_str())
    }

    /// The pipelines descended into, outermost first.
    pub fn parent_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.path.iter().map(|level| level.parent_id)
    }

    /// The triggers of the level on screen that have not spawned a pipeline.
    pub fn pending(&self) -> &[PendingTrigger] {
        &self.pending
    }

    /// The top-level pipelines: the rows on screen at the top level, the saved
    /// ones inside a descent.
    pub fn top(&self) -> &[Pipeline] {
        self.path
            .first()
            .map_or(self.on_screen.items(), |level| &level.above.rows)
    }

    /// Puts a fetched top-level list where the top level is: on screen at the
    /// top level, into the saved level inside a descent, so the child level on
    /// screen stays.
    pub fn set_top(&mut self, rows: Vec<Pipeline>) {
        match self.path.first_mut() {
            Some(level) => level.above.rows = rows,
            None => self.on_screen.set_items(rows),
        }
    }

    /// The pipelines on every level: the saved ones and those on screen.
    pub fn all_rows(&self) -> impl Iterator<Item = &Pipeline> {
        self.path
            .iter()
            .flat_map(|level| &level.above.rows)
            .chain(self.on_screen.items())
    }

    /// The saved pipelines of the levels above the one on screen, for an
    /// update that has to reach them too.
    pub fn saved_rows_mut(&mut self) -> impl Iterator<Item = &mut Pipeline> {
        self.path
            .iter_mut()
            .flat_map(|level| level.above.rows.iter_mut())
    }

    /// Begins a refetch of the level on screen. `None` at the top level,
    /// which is a tab fetch.
    pub fn begin_refetch(&mut self) -> Option<LevelRequest> {
        let level = self.path.last_mut()?;
        self.requests_begun += 1;
        level.request = Some(self.requests_begun);
        level.awaiting = true;
        Some(LevelRequest {
            parent_id: level.parent_id,
            number: self.requests_begun,
        })
    }

    /// Whether the reply to `request` is for the level on screen and its
    /// latest refetch.
    pub fn accepts(&self, request: LevelRequest) -> bool {
        self.path.last().is_some_and(|level| {
            level.parent_id == request.parent_id && level.request == Some(request.number)
        })
    }

    /// Settles the reply to `request`: whether it is for the level on screen
    /// and its latest refetch, which then no longer awaits an answer.
    pub fn settle(&mut self, request: LevelRequest) -> bool {
        let accepted = self.accepts(request);
        if accepted && let Some(level) = self.path.last_mut() {
            level.awaiting = false;
        }
        accepted
    }

    /// Whether the latest refetch of the level on screen has not answered.
    pub fn is_refetching(&self) -> bool {
        self.path.last().is_some_and(|level| level.awaiting)
    }

    /// Whether the child level on screen kept its rows because its last
    /// answered refetch failed. `false` at the top level, which is a tab
    /// fetch.
    pub fn refresh_failed(&self) -> bool {
        self.path.last().is_some_and(|level| level.refresh_failed)
    }

    /// The refetch of the level on screen failed, so the level keeps its rows.
    pub fn mark_refresh_failed(&mut self) {
        if let Some(level) = self.path.last_mut() {
            level.refresh_failed = true;
        }
    }

    /// Replaces the level on screen with a refetch of it.
    pub fn set_on_screen(&mut self, level: ChildLevel) {
        self.on_screen.set_items(level.children);
        self.pending = level.pending;
        if let Some(level) = self.path.last_mut() {
            level.refresh_failed = false;
        }
    }

    /// Shows the children of `parent_id` (listed in `project`), saving the
    /// level on screen with its cursor.
    pub fn descend(&mut self, parent_id: u64, project: String, level: ChildLevel) {
        let list = &mut self.on_screen;
        self.path.push(Level {
            parent_id,
            project,
            request: None,
            awaiting: false,
            refresh_failed: false,
            above: Above {
                rows: list.items().to_vec(),
                cursor: list.cursor_row().map(Pipeline::id),
                pending: std::mem::take(&mut self.pending),
            },
        });
        list.set_items(level.children);
        list.reset_cursor();
        self.pending = level.pending;
    }

    /// Shows the level above with the rows and cursor it had, not marked as
    /// failed, since `Esc` refetches it. Returns `false` at the top level.
    pub fn ascend(&mut self) -> bool {
        let Some(level) = self.path.pop() else {
            return false;
        };
        let list = &mut self.on_screen;
        list.set_items(level.above.rows);
        if !level.above.cursor.is_some_and(|id| list.select(&id)) {
            list.reset_cursor();
        }
        self.pending = level.above.pending;
        if let Some(shown) = self.path.last_mut() {
            shown.refresh_failed = false;
        }
        true
    }

    /// Ascends to the top level.
    pub fn reset(&mut self) {
        while self.ascend() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pipeline(id: u64) -> Pipeline {
        serde_json::from_value(serde_json::json!({
            "id": id, "status": "running", "ref": "main", "updated_at": "2026-01-01T00:00:00Z"
        }))
        .expect("pipeline fixture")
    }

    fn level(ids: &[u64]) -> ChildLevel {
        ChildLevel {
            children: ids.iter().copied().map(pipeline).collect(),
            pending: Vec::new(),
        }
    }

    fn ids(rows: &[Pipeline]) -> Vec<u64> {
        rows.iter().map(Pipeline::id).collect()
    }

    #[test]
    fn reset_shows_the_top_level() {
        let mut descent = Descent::default();
        descent.set_top(vec![pipeline(1001), pipeline(1002)]);
        descent.descend(1002, "group/project".into(), level(&[2001]));
        descent.descend(2001, "group/project".into(), level(&[3001]));

        descent.reset();

        assert_eq!(descent.depth(), 0);
        assert_eq!(ids(descent.on_screen().items()), vec![1001, 1002]);
    }
}
