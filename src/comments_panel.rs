//! State of the comments panel (`Modal::Comments`): a second view on the
//! threads of one issue or MR/PR, for reading and answering a conversation
//! without loading the diff.
//!
//! The panel is opened with the tab's `view_comments` key (`handlers::comments`)
//! and starts in [`LoadState::Loading`]. `Event::CommentsFetched` fills it
//! through [`CommentsPanel::apply_notes`] and the refetch after every
//! mutation does the same, keeping the cursor on the thread it was on.
//! Threads come from `domain::comments::panel_threads`, which groups them
//! like the review threads overview does and lists open ones first.
//!
//! Rendering (`ui::comments_panel`) is the only writer of
//! [`CommentsPanel::geometry`], which the mouse handler reads. While
//! [`CommentsPanel::compose`] is set the panel is a text-entry mode: typed
//! keys go to its buffer, so `App::captures_text` is true.
//!
//! `Enter` on a thread anchored in the diff stores a [`DiffHandoff`] and
//! starts the diff fetch. The panel stays on screen until `DiffFetched`
//! lands the diff cursor on the anchor and closes the panel, so a failed
//! fetch leaves the conversation where it was. An answer typed meanwhile
//! keeps the panel open above the diff, so its text is not lost.

use crate::app::TextBuffer;
use crate::domain::comments::{CommentTarget, Posting, is_settled, panel_threads};
use crate::domain::mr::{DiscussionNote, NotePosition};
use crate::domain::review_threads::{ReviewThread, ThreadAnchor};
use crate::notice::RequestTag;
use ratatui::layout::Rect;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadState {
    Loading,
    Loaded,
    /// The first fetch failed: nothing to list yet.
    Failed(String),
}

const NEW_COMMENT_PROMPT: &str = "new comment";

/// An answer being typed in the panel's input row.
#[derive(Debug)]
pub struct Compose {
    pub posting: Posting,
    /// What the row asks for while empty, such as `reply to @li`.
    pub prompt: String,
    pub buffer: TextBuffer,
    /// The text is being posted: the row keeps it, and takes no keys, until
    /// the forge answers.
    pub sending: bool,
}

impl Compose {
    fn new(posting: Posting, prompt: String) -> Self {
        Self {
            posting,
            prompt,
            buffer: TextBuffer::default(),
            sending: false,
        }
    }
}

/// The diff line a thread was opened at, waiting for the diff to load.
#[derive(Debug, Clone)]
pub struct DiffHandoff {
    pub project: String,
    pub mr_iid: u64,
    pub position: NotePosition,
}

/// Where the last draw put the panel and its threads.
#[derive(Debug, Default, Clone)]
pub struct PanelGeometry {
    pub area: Rect,
    /// The rows each visible thread covers, with its index among them.
    pub threads: Vec<(Rect, usize)>,
}

#[derive(Debug)]
pub struct CommentsPanel {
    pub target: CommentTarget,
    /// The read whose reply the panel lists: replies to older reads are
    /// dropped.
    pub request: Option<RequestTag>,
    pub load: LoadState,
    threads: Vec<ReviewThread>,
    hide_resolved: bool,
    selected: usize,
    /// First rendered line shown. Draw clamps it and, after the selection
    /// moved, brings the selected thread into view.
    pub scroll: usize,
    pub follows_selection: bool,
    pub compose: Option<Compose>,
    pub awaiting_diff: Option<DiffHandoff>,
    pub geometry: PanelGeometry,
}

impl CommentsPanel {
    pub fn new(target: CommentTarget) -> Self {
        Self {
            target,
            request: None,
            load: LoadState::Loading,
            threads: Vec::new(),
            hide_resolved: false,
            selected: 0,
            scroll: 0,
            follows_selection: true,
            compose: None,
            awaiting_diff: None,
            geometry: PanelGeometry::default(),
        }
    }

    /// Replaces the threads with those of `notes`, keeping the cursor on the
    /// same thread when it still exists.
    pub fn apply_notes(&mut self, notes: &[DiscussionNote]) {
        let selected = self.selected_thread().map(|t| t.id.clone());
        self.threads = panel_threads(notes);
        self.load = LoadState::Loaded;
        self.reselect(selected);
    }

    /// A failed fetch only shows in the panel while there is nothing else to
    /// show: listed threads stay readable after a failed refetch.
    pub fn fail(&mut self, error: String) {
        if self.load == LoadState::Loading {
            self.load = LoadState::Failed(error);
        }
    }

    pub fn visible_threads(&self) -> impl Iterator<Item = &ReviewThread> {
        let hide_resolved = self.hide_resolved;
        self.threads
            .iter()
            .filter(move |thread| !(hide_resolved && is_settled(thread)))
    }

    pub fn selected_thread(&self) -> Option<&ReviewThread> {
        self.visible_threads().nth(self.selected)
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn hides_resolved(&self) -> bool {
        self.hide_resolved
    }

    pub fn unresolved_count(&self) -> usize {
        self.threads.iter().filter(|t| t.is_unresolved()).count()
    }

    pub fn comment_count(&self) -> usize {
        self.threads.iter().map(|t| t.notes.len()).sum()
    }

    pub fn hidden_count(&self) -> usize {
        self.threads.len() - self.visible_threads().count()
    }

    pub fn has_threads(&self) -> bool {
        !self.threads.is_empty()
    }

    /// Moves down one thread, wrapping from the last to the first.
    pub fn next(&mut self) {
        let count = self.visible_threads().count();
        if count > 0 {
            self.select((self.selected + 1) % count);
        }
    }

    /// Moves up one thread, wrapping from the first to the last.
    pub fn previous(&mut self) {
        let count = self.visible_threads().count();
        if count > 0 {
            self.select(self.selected.checked_sub(1).unwrap_or(count - 1));
        }
    }

    pub fn first(&mut self) {
        self.select(0);
    }

    pub fn last(&mut self) {
        self.select(self.visible_threads().count().saturating_sub(1));
    }

    /// Selects thread `index` of the visible ones. An index past the last
    /// (a click below the list) is ignored.
    pub fn select(&mut self, index: usize) {
        if index < self.visible_threads().count() {
            self.selected = index;
            self.follows_selection = true;
        }
    }

    pub fn toggle_hide_resolved(&mut self) {
        let selected = self.selected_thread().map(|t| t.id.clone());
        self.hide_resolved = !self.hide_resolved;
        self.reselect(selected);
    }

    pub fn scroll_by(&mut self, lines: isize) {
        self.scroll = self.scroll.saturating_add_signed(lines);
        self.follows_selection = false;
    }

    /// Opens the input row for an answer to the selected thread. `None`
    /// when no thread is selected.
    pub fn begin_reply(&mut self) -> Option<()> {
        let thread = self.selected_thread()?;
        self.compose = Some(Compose::new(
            Posting::for_reply(thread),
            reply_prompt(thread),
        ));
        Some(())
    }

    pub fn begin_new_comment(&mut self) {
        self.compose = Some(Compose::new(
            Posting::NewComment,
            NEW_COMMENT_PROMPT.to_string(),
        ));
    }

    /// Puts `body`, written in the editor, into the input row, so it stays
    /// there to retry when its post fails.
    pub fn hold_post(&mut self, posting: Posting, body: String) {
        let prompt = match self.compose.take() {
            Some(compose) => compose.prompt,
            None => self
                .selected_thread()
                .map_or_else(|| NEW_COMMENT_PROMPT.to_string(), reply_prompt),
        };
        let mut compose = Compose::new(posting, prompt);
        compose.buffer.set_value(body);
        self.compose = Some(compose);
    }

    /// The file position of the selected thread when it is attached to one.
    pub fn selected_diff_position(&self) -> Option<&NotePosition> {
        let thread = self.selected_thread()?;
        match thread.anchor {
            ThreadAnchor::General => None,
            ThreadAnchor::InDiff { .. } | ThreadAnchor::Outdated { .. } => {
                thread.root().position.as_ref()
            }
        }
    }

    /// Takes the pending diff position when it belongs to `project`'s
    /// MR/PR `mr_iid`.
    pub fn take_diff_handoff(&mut self, project: &str, mr_iid: u64) -> Option<DiffHandoff> {
        self.awaiting_diff
            .take_if(|handoff| handoff.project == project && handoff.mr_iid == mr_iid)
    }

    fn reselect(&mut self, thread_id: Option<String>) {
        let count = self.visible_threads().count();
        let position = thread_id.and_then(|id| self.visible_threads().position(|t| t.id == id));
        self.selected = position.unwrap_or_else(|| self.selected.min(count.saturating_sub(1)));
        self.follows_selection = true;
    }
}

fn reply_prompt(thread: &ReviewThread) -> String {
    format!("reply to @{}", thread.root().author.username)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::comments::CommentEntity;

    fn panel(entity: CommentEntity, notes: &str) -> CommentsPanel {
        let mut panel = CommentsPanel::new(CommentTarget {
            entity,
            project: "group/repo".to_string(),
            iid: 42,
        });
        let notes: Vec<DiscussionNote> = serde_json::from_str(notes).expect("notes parse");
        panel.apply_notes(&notes);
        panel
    }

    const NOTES: &str = r#"[
        {"id": 1, "body": "settled", "author": {"username": "ana"},
         "created_at": "2026-01-01T00:00:00Z", "system": false, "discussion_id": "d1",
         "resolvable": true, "resolved": true},
        {"id": 2, "body": "open", "author": {"username": "sam"},
         "created_at": "2026-01-02T00:00:00Z", "system": false, "discussion_id": "d2",
         "resolvable": true, "resolved": false,
         "position": {"new_path": "src/auth.rs", "old_path": "src/auth.rs", "new_line": 41}},
        {"id": 3, "body": "reply", "author": {"username": "li"},
         "created_at": "2026-01-03T00:00:00Z", "system": false, "discussion_id": "d2",
         "resolvable": true, "resolved": false,
         "position": {"new_path": "src/auth.rs", "old_path": "src/auth.rs", "new_line": 41}},
        {"id": 4, "body": "general", "author": {"username": "li"},
         "created_at": "2026-01-04T00:00:00Z", "system": false, "discussion_id": "d3"}
    ]"#;

    fn visible_ids(panel: &CommentsPanel) -> Vec<&str> {
        panel.visible_threads().map(|t| t.id.as_str()).collect()
    }

    #[test]
    fn counts_every_comment_and_only_the_unresolved_threads() {
        let panel = panel(CommentEntity::MergeRequest, NOTES);

        assert_eq!(
            (panel.comment_count(), panel.unresolved_count()),
            (4, 1),
            "four notes, one thread still open"
        );
    }

    #[test]
    fn hiding_resolved_threads_keeps_the_cursor_on_the_same_thread() {
        let mut panel = panel(CommentEntity::MergeRequest, NOTES);
        assert_eq!(visible_ids(&panel), ["d2", "d3", "d1"]);
        panel.select(1);

        panel.toggle_hide_resolved();

        assert_eq!(visible_ids(&panel), ["d2", "d3"]);
        assert_eq!(panel.selected_thread().map(|t| t.id.as_str()), Some("d3"));
        assert_eq!(panel.hidden_count(), 1);
    }

    #[test]
    fn a_refetch_keeps_the_selected_thread_when_new_notes_arrive_above_it() {
        let mut panel = panel(CommentEntity::MergeRequest, NOTES);
        panel.select(2);
        let mut notes: Vec<DiscussionNote> = serde_json::from_str(NOTES).unwrap();
        notes.extend(
            serde_json::from_str::<Vec<DiscussionNote>>(
                r#"[{"id": 9, "body": "new", "author": {"username": "bo"},
                    "created_at": "2026-01-09T00:00:00Z", "system": false,
                    "discussion_id": "d9"}]"#,
            )
            .unwrap(),
        );

        panel.apply_notes(&notes);

        assert_eq!(panel.selected_thread().map(|t| t.id.as_str()), Some("d1"));
    }

    #[test]
    fn moving_wraps_around_both_ends() {
        let mut panel = panel(CommentEntity::MergeRequest, NOTES);

        panel.previous();
        assert_eq!(panel.selected_index(), 2);
        panel.next();
        assert_eq!(panel.selected_index(), 0);
    }

    #[test]
    fn a_failed_first_fetch_shows_in_the_panel_but_a_failed_refetch_does_not() {
        let mut empty = CommentsPanel::new(CommentTarget {
            entity: CommentEntity::Issue,
            project: "group/repo".to_string(),
            iid: 1,
        });
        empty.fail("boom".to_string());
        assert_eq!(empty.load, LoadState::Failed("boom".to_string()));

        let mut loaded = panel(CommentEntity::Issue, NOTES);
        loaded.fail("boom".to_string());
        assert_eq!(loaded.load, LoadState::Loaded);
    }

    #[test]
    fn replying_posts_into_the_thread_and_names_its_author() {
        let mut panel = panel(CommentEntity::MergeRequest, NOTES);

        panel.begin_reply().expect("a thread is selected");

        let compose = panel.compose.as_ref().expect("the input row is open");
        assert_eq!(compose.prompt, "reply to @sam");
        assert_eq!(
            compose.posting,
            Posting::Reply {
                thread_id: "d2".to_string()
            }
        );
    }

    #[test]
    fn only_a_thread_anchored_to_a_file_has_a_diff_position() {
        let mut panel = panel(CommentEntity::MergeRequest, NOTES);

        assert_eq!(
            panel
                .selected_diff_position()
                .and_then(|p| p.new_path.as_deref()),
            Some("src/auth.rs")
        );
        panel.select(1);
        assert!(panel.selected_diff_position().is_none());
    }

    #[test]
    fn a_diff_handoff_is_taken_only_by_the_diff_of_its_own_mr() {
        let mut panel = panel(CommentEntity::MergeRequest, NOTES);
        let position = panel.selected_diff_position().cloned().unwrap();
        panel.awaiting_diff = Some(DiffHandoff {
            project: "group/repo".to_string(),
            mr_iid: 42,
            position,
        });

        assert!(panel.take_diff_handoff("group/other", 42).is_none());
        assert!(panel.take_diff_handoff("group/repo", 7).is_none());
        assert!(panel.take_diff_handoff("group/repo", 42).is_some());
        assert!(panel.awaiting_diff.is_none());
    }
}
