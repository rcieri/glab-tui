//! The data behind the comments panel: which conversation it shows, how its
//! threads are ordered and where an answer goes.
//!
//! The panel reads the same notes the diff view does (MR/PR) or the issue's
//! own conversation, and groups them with `review_threads::group_threads`, so
//! the panel and the review threads overview agree on what a thread is. No
//! diff is loaded here, so every thread with a file position is classified as
//! in the diff and `Enter` finds out later whether the line still exists.
//!
//! An answer to a thread goes where the host takes it: into the thread when
//! the root note accepts replies, else as a new general comment (GitHub's
//! conversation comments and review summaries are not threads).

use crate::domain::client::GitlabClient;
use crate::domain::mr::DiscussionNote;
use crate::domain::review_threads::{ReviewThread, group_threads};
use anyhow::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentEntity {
    Issue,
    MergeRequest,
}

/// The issue or MR/PR whose conversation is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentTarget {
    pub entity: CommentEntity,
    pub project: String,
    pub iid: u64,
}

/// Where the text of an answer is posted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Posting {
    /// Into the discussion `thread_id`.
    Reply { thread_id: String },
    /// As a new general comment.
    NewComment,
}

impl Posting {
    pub fn for_reply(thread: &ReviewThread) -> Self {
        if thread.root().kind.accepts_replies() {
            Self::Reply {
                thread_id: thread.id.clone(),
            }
        } else {
            Self::NewComment
        }
    }
}

/// A thread the forge tracks as resolved. A plain comment never settles, so
/// it stays among the open threads.
pub fn is_settled(thread: &ReviewThread) -> bool {
    thread.is_resolvable() && !thread.is_unresolved()
}

/// The threads of `notes` in the order the panel lists them: open threads
/// first and settled ones last, each group oldest first.
pub fn panel_threads(notes: &[DiscussionNote]) -> Vec<ReviewThread> {
    let mut threads = group_threads(notes, |_| true);
    threads.sort_by_key(is_settled);
    threads
}

pub async fn list_notes(
    client: &GitlabClient,
    target: &CommentTarget,
) -> Result<Vec<DiscussionNote>> {
    match target.entity {
        CommentEntity::Issue => client.list_issue_notes(&target.project, target.iid).await,
        CommentEntity::MergeRequest => client.list_mr_notes(&target.project, target.iid).await,
    }
}

pub async fn post(
    client: &GitlabClient,
    target: &CommentTarget,
    posting: &Posting,
    body: &str,
) -> Result<()> {
    let CommentTarget {
        entity,
        project,
        iid,
    } = target;
    match (entity, posting) {
        (CommentEntity::Issue, Posting::NewComment) => {
            client.add_issue_comment(project, *iid, body).await
        }
        (CommentEntity::Issue, Posting::Reply { thread_id }) => {
            client
                .reply_to_issue_thread(project, *iid, thread_id, body)
                .await
        }
        (CommentEntity::MergeRequest, Posting::NewComment) => {
            client.add_mr_comment(project, *iid, body).await
        }
        (CommentEntity::MergeRequest, Posting::Reply { thread_id }) => {
            client.reply_to_thread(project, *iid, thread_id, body).await
        }
    }
}

pub async fn set_resolved(
    client: &GitlabClient,
    target: &CommentTarget,
    thread_id: &str,
    resolved: bool,
) -> Result<()> {
    match target.entity {
        CommentEntity::MergeRequest => {
            client
                .set_thread_resolved(&target.project, target.iid, thread_id, resolved)
                .await
        }
        CommentEntity::Issue => {
            anyhow::bail!("discussions on an issue have no resolved state")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notes(json: &str) -> Vec<DiscussionNote> {
        serde_json::from_str(json).expect("notes fixture parses")
    }

    const MIXED_THREADS: &str = r#"[
        {"id": 1, "body": "resolved thread", "author": {"username": "ana"},
         "created_at": "2026-01-01T00:00:00Z", "system": false, "discussion_id": "d1",
         "resolvable": true, "resolved": true},
        {"id": 2, "body": "open thread", "author": {"username": "sam"},
         "created_at": "2026-01-02T00:00:00Z", "system": false, "discussion_id": "d2",
         "resolvable": true, "resolved": false},
        {"id": 3, "body": "plain comment", "author": {"username": "li"},
         "created_at": "2026-01-03T00:00:00Z", "system": false, "discussion_id": "d3",
         "resolvable": false, "resolved": false},
        {"id": 4, "body": "added 1 commit", "author": {"username": "bot"},
         "created_at": "2026-01-04T00:00:00Z", "system": true, "discussion_id": "d4"}
    ]"#;

    #[test]
    fn open_threads_come_first_and_settled_ones_last_each_oldest_first() {
        let threads = panel_threads(&notes(MIXED_THREADS));

        assert_eq!(
            threads.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["d2", "d3", "d1"]
        );
    }

    #[test]
    fn a_thread_with_one_unresolved_note_is_not_settled() {
        let partly_resolved = notes(
            r#"[
            {"id": 1, "body": "a", "author": {"username": "ana"},
             "created_at": "2026-01-01T00:00:00Z", "system": false, "discussion_id": "d",
             "resolvable": true, "resolved": true},
            {"id": 2, "body": "b", "author": {"username": "sam"},
             "created_at": "2026-01-02T00:00:00Z", "system": false, "discussion_id": "d",
             "resolvable": true, "resolved": false}
        ]"#,
        );

        assert!(!is_settled(&panel_threads(&partly_resolved)[0]));
    }

    #[test]
    fn a_reply_goes_into_a_discussion_but_becomes_a_new_comment_on_a_conversation_comment() {
        let threads = panel_threads(&notes(
            r#"[
            {"id": 1, "body": "inline", "author": {"username": "ana"},
             "created_at": "2026-01-01T00:00:00Z", "system": false, "discussion_id": "201"},
            {"id": 2, "body": "conversation", "author": {"username": "sam"},
             "created_at": "2026-01-02T00:00:00Z", "system": false, "discussion_id": "IC_2",
             "kind": "Conversation"}
        ]"#,
        ));

        assert_eq!(
            threads.iter().map(Posting::for_reply).collect::<Vec<_>>(),
            [
                Posting::Reply {
                    thread_id: "201".to_string()
                },
                Posting::NewComment
            ]
        );
    }
}
