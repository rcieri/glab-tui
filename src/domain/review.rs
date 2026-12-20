/// The verdict a submitted review carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewEvent {
    Comment,
    Approve,
    /// GitLab has no request-changes verdict, so there the review only
    /// publishes its comments and summary.
    RequestChanges,
}

impl ReviewEvent {
    /// Whether a review would post nothing: an approval stands on its own,
    /// any other verdict needs a summary or an inline comment.
    pub fn is_empty_review(self, body: &str, comment_count: usize) -> bool {
        self != Self::Approve && comment_count == 0 && body.trim().is_empty()
    }
}

/// An inline comment waiting to be submitted as part of a review.
///
/// Lines are diff line numbers: `line_num` on the new side, `old_line_num` on
/// the old side. An unchanged line carries both. A range sets the matching
/// `end_*` field to its last line.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DraftComment {
    pub file_path: String,
    pub line_num: Option<u32>,
    pub old_line_num: Option<u32>,
    pub end_line_num: Option<u32>,
    pub end_old_line_num: Option<u32>,
    pub body: String,
}

impl DraftComment {
    /// The diff positions the draft is anchored to: its first line and, for a
    /// range, its last.
    pub fn anchor_positions(&self) -> impl Iterator<Item = crate::domain::mr::NotePosition> + '_ {
        let start = (self.line_num, self.old_line_num);
        let end = (self.end_line_num, self.end_old_line_num);
        std::iter::once(start)
            .chain((end != (None, None)).then_some(end))
            .map(|(new_line, old_line)| crate::domain::mr::NotePosition {
                new_path: Some(self.file_path.clone()),
                old_path: Some(self.file_path.clone()),
                new_line: new_line.map(u64::from),
                old_line: old_line.map(u64::from),
                start_line: None,
                line_range: None,
            })
    }
}

pub fn draft_comments_phrase(count: usize) -> String {
    if count == 1 {
        "1 draft comment".to_string()
    } else {
        format!("{count} draft comments")
    }
}

/// The head commit the viewer last submitted a review on, the MR/PR's current
/// head commit, and the base the whole MR/PR diff at that head is taken
/// against (`base_sha...head_sha`), so the range and the whole diff describe
/// the same head.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ReviewedRange {
    pub reviewed_sha: String,
    pub head_sha: String,
    pub base_sha: String,
}

impl ReviewedRange {
    /// `reviewed..head`, each commit abbreviated the way the hosts show them.
    pub fn label(&self) -> String {
        format!(
            "{}..{}",
            short_sha(&self.reviewed_sha),
            short_sha(&self.head_sha)
        )
    }

    /// This range moved to the head and base the MR/PR has now (`current`, as
    /// `find_reviewed_range` reads it), keeping its reviewed commit: a push
    /// shows up, and a review submitted meanwhile does not empty the range.
    pub fn following_head(self, current: Option<ReviewedRange>) -> ReviewedRange {
        match current {
            Some(current) => ReviewedRange {
                head_sha: current.head_sha,
                base_sha: current.base_sha,
                ..self
            },
            None => self,
        }
    }
}

/// A commit id abbreviated the way the hosts show it.
pub fn short_sha(sha: &str) -> &str {
    sha.get(..SHORT_SHA_LEN).unwrap_or(sha)
}

const SHORT_SHA_LEN: usize = 8;

#[cfg(test)]
mod tests {
    use super::*;

    fn range(reviewed: char, head: char, base: char) -> ReviewedRange {
        ReviewedRange {
            reviewed_sha: reviewed.to_string().repeat(40),
            head_sha: head.to_string().repeat(40),
            base_sha: base.to_string().repeat(40),
        }
    }

    #[test]
    fn a_range_follows_a_push_but_keeps_the_commit_it_was_reviewed_at() {
        let shown = range('a', 'b', '0');
        let after_push_and_review = range('c', 'c', '1');

        assert_eq!(
            shown.clone().following_head(Some(after_push_and_review)),
            range('a', 'c', '1')
        );
        assert_eq!(shown.clone().following_head(None), shown);
    }
}
