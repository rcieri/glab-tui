//! The review threads drawn under their anchor lines in the diff view: which
//! thread the cursor steps to next, and how a thread's resolved state flips
//! before the forge confirmed it.

use crate::domain::mr::DiscussionNote;
use crate::domain::viewed_files::SettleCount;
use std::collections::HashMap;

/// Where a thread is anchored in the whole diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadStop {
    pub thread_id: String,
    /// Place of the thread's first anchor line among every line of the diff,
    /// so a stop in another file orders after every line of the files before.
    /// Stops on one displayed row share it.
    pub row: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Next,
    Previous,
}

/// The stop one thread away from the cursor, or `None` past the last (or
/// before the first) thread. `stops` is in displayed order. A cursor on a thread
/// (`current`) steps from that thread, so several threads on one line are
/// visited one by one. Otherwise `cursor_row` picks the nearest stop on that
/// side of the cursor.
pub fn adjacent_stop<'a>(
    stops: &'a [ThreadStop],
    current: Option<&str>,
    cursor_row: usize,
    direction: Direction,
) -> Option<&'a ThreadStop> {
    let current = current.and_then(|id| stops.iter().position(|stop| stop.thread_id == id));
    match (direction, current) {
        (Direction::Next, Some(index)) => stops.get(index + 1),
        (Direction::Previous, Some(index)) => index.checked_sub(1).and_then(|i| stops.get(i)),
        (Direction::Next, None) => stops.iter().find(|stop| stop.row > cursor_row),
        (Direction::Previous, None) => stops.iter().rev().find(|stop| stop.row < cursor_row),
    }
}

/// Sets the resolved state of the resolvable notes of discussion
/// `discussion_id`, the way the forge will once it accepts the change.
/// Returns whether any note changed.
pub fn set_resolved(notes: &mut [DiscussionNote], discussion_id: &str, resolved: bool) -> bool {
    let mut changed = false;
    for note in notes.iter_mut().filter(|note| {
        !note.system
            && note.resolvable == Some(true)
            && note.discussion_id.as_deref() == Some(discussion_id)
    }) {
        changed |= note.resolved != Some(resolved);
        note.resolved = Some(resolved);
    }
    changed
}

/// The resolves and reopens of the session that fetched notes may predate, by
/// discussion id.
#[derive(Debug, Default)]
pub struct ThreadResolutions {
    /// The state asked for. A thread takes one request at a time: a second
    /// one could reach the forge first and leave the thread opposite to the
    /// last key pressed.
    in_flight: HashMap<String, bool>,
    /// The state each accepted request left on the forge and the count it
    /// settled at.
    settled: HashMap<String, (SettleCount, bool)>,
}

impl ThreadResolutions {
    pub fn is_in_flight(&self, discussion_id: &str) -> bool {
        self.in_flight.contains_key(discussion_id)
    }

    pub fn start(&mut self, discussion_id: String, resolved: bool) {
        self.in_flight.insert(discussion_id, resolved);
    }

    pub fn accept(&mut self, discussion_id: &str, settled_at: SettleCount) {
        if let Some((discussion_id, resolved)) = self.in_flight.remove_entry(discussion_id) {
            self.settled.insert(discussion_id, (settled_at, resolved));
        }
    }

    pub fn refuse(&mut self, discussion_id: &str) {
        self.in_flight.remove(discussion_id);
    }

    /// Lays over `notes`, fetched when the count was `fetched_at`, what they
    /// may predate: requests accepted since, then those in flight.
    pub fn lay_over(&self, notes: &mut [DiscussionNote], fetched_at: SettleCount) {
        for (discussion_id, (settled_at, resolved)) in &self.settled {
            if *settled_at > fetched_at {
                set_resolved(notes, discussion_id, *resolved);
            }
        }
        for (discussion_id, resolved) in &self.in_flight {
            set_resolved(notes, discussion_id, *resolved);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::mr::Author;

    fn stop(thread_id: &str, row: usize) -> ThreadStop {
        ThreadStop {
            thread_id: thread_id.to_string(),
            row,
        }
    }

    fn stops() -> Vec<ThreadStop> {
        vec![stop("a", 4), stop("b", 4), stop("c", 20)]
    }

    fn step(current: Option<&str>, cursor_row: usize, direction: Direction) -> Option<String> {
        adjacent_stop(&stops(), current, cursor_row, direction).map(|s| s.thread_id.clone())
    }

    #[test]
    fn stepping_from_a_thread_visits_the_threads_of_one_line_one_by_one() {
        assert_eq!(step(Some("a"), 4, Direction::Next).as_deref(), Some("b"));
        assert_eq!(step(Some("b"), 4, Direction::Next).as_deref(), Some("c"));
        assert_eq!(
            step(Some("b"), 4, Direction::Previous).as_deref(),
            Some("a")
        );
    }

    #[test]
    fn stepping_past_either_end_finds_no_thread() {
        assert_eq!(step(Some("c"), 20, Direction::Next), None);
        assert_eq!(step(Some("a"), 4, Direction::Previous), None);
    }

    #[test]
    fn a_cursor_between_threads_steps_to_the_nearest_one_on_that_side() {
        assert_eq!(step(None, 10, Direction::Next).as_deref(), Some("c"));
        assert_eq!(step(None, 10, Direction::Previous).as_deref(), Some("b"));
    }

    #[test]
    fn a_cursor_before_every_thread_steps_next_to_the_first_and_never_previous() {
        assert_eq!(step(None, 0, Direction::Next).as_deref(), Some("a"));
        assert_eq!(step(None, 0, Direction::Previous), None);
    }

    #[test]
    fn a_cursor_after_every_thread_steps_previous_to_the_last_and_never_next() {
        assert_eq!(step(None, 99, Direction::Previous).as_deref(), Some("c"));
        assert_eq!(step(None, 99, Direction::Next), None);
    }

    #[test]
    fn stepping_without_any_thread_finds_nothing() {
        assert_eq!(adjacent_stop(&[], None, 3, Direction::Next), None);
        assert_eq!(adjacent_stop(&[], None, 3, Direction::Previous), None);
    }

    #[test]
    fn a_current_thread_the_diff_no_longer_anchors_falls_back_to_the_cursor_row() {
        assert_eq!(
            step(Some("gone"), 10, Direction::Next).as_deref(),
            Some("c")
        );
    }

    fn note(id: u64, discussion: &str, resolvable: bool, resolved: bool) -> DiscussionNote {
        DiscussionNote {
            id: Some(id),
            body: String::new(),
            author: Author {
                username: "alice".to_string(),
            },
            created_at: String::new(),
            system: false,
            position: None,
            discussion_id: Some(discussion.to_string()),
            resolved: Some(resolved),
            resolvable: Some(resolvable),
            kind: Default::default(),
            thread_node_id: None,
        }
    }

    #[test]
    fn resolving_a_thread_marks_every_resolvable_note_of_it_and_no_other_thread() {
        let mut notes = vec![
            note(1, "a", true, false),
            note(2, "a", true, true),
            note(3, "a", false, false),
            note(4, "b", true, false),
        ];

        assert!(set_resolved(&mut notes, "a", true));

        let resolved: Vec<_> = notes.iter().map(|n| n.resolved).collect();
        assert_eq!(
            resolved,
            [Some(true), Some(true), Some(false), Some(false)],
            "the unresolvable note and the other thread keep their state"
        );
    }

    #[test]
    fn reopening_a_thread_that_is_already_open_changes_nothing() {
        let mut notes = vec![note(1, "a", true, false)];

        assert!(!set_resolved(&mut notes, "a", false));
        assert!(set_resolved(&mut notes, "a", true));
        assert!(!set_resolved(&mut notes, "a", true));
    }

    #[test]
    fn system_notes_are_never_resolved() {
        let mut system = note(1, "a", true, false);
        system.system = true;
        let mut notes = vec![system];

        assert!(!set_resolved(&mut notes, "a", true));
        assert_eq!(notes[0].resolved, Some(false));
    }
}
