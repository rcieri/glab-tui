//! Markdown export of a review in progress: the pending draft comments and the
//! unresolved review threads, for pasting into a chat, an agent prompt or a
//! note. Bodies are the users' own markdown and are inserted as written, only
//! stripped of terminal escape sequences so nothing that reaches the clipboard
//! or stdout can drive the terminal.

use crate::domain::review::DraftComment;
use crate::domain::review_threads::{ReviewThread, ThreadAnchor};
use crate::utils::format::sanitize_untrusted;

const EMPTY_REVIEW: &str = "No draft comments or open threads.";
const OLD_SIDE_SUFFIX: &str = " (old)";
const OUTDATED_SUFFIX: &str = " (outdated)";
const GENERAL_HEADING: &str = "General";

/// Markdown of the pending drafts and the unresolved review threads.
/// `reference` names the MR/PR ("!12" on GitLab, "#12" on GitHub). Drafts keep
/// the order given, threads too. The text has no trailing newline.
pub fn review_markdown(
    reference: &str,
    drafts: &[DraftComment],
    threads: &[ReviewThread],
) -> String {
    let open_threads: Vec<&ReviewThread> = threads.iter().filter(|t| t.is_unresolved()).collect();
    let mut blocks = vec![format!("# Review of {}", sanitize_untrusted(reference))];

    if drafts.is_empty() && open_threads.is_empty() {
        blocks.push(EMPTY_REVIEW.to_string());
        return blocks.join("\n\n");
    }

    if !drafts.is_empty() {
        blocks.push(format!("## Draft comments ({})", drafts.len()));
        for draft in drafts {
            blocks.push(format!("### {}", draft_heading(draft)));
            push_text(&mut blocks, &draft.body);
        }
    }

    if !open_threads.is_empty() {
        blocks.push(format!("## Open threads ({})", open_threads.len()));
        for thread in open_threads {
            blocks.push(format!("### {}", thread_heading(thread)));
            for note in &thread.notes {
                blocks.push(quoted_note(&note.author.username, &note.body));
            }
        }
    }

    blocks.join("\n\n")
}

fn push_text(blocks: &mut Vec<String>, text: &str) {
    let text = sanitize_untrusted(text);
    let text = text.trim_end();
    if !text.is_empty() {
        blocks.push(text.to_string());
    }
}

fn draft_heading(draft: &DraftComment) -> String {
    let on_old_side_only = draft.line_num.is_none() && draft.old_line_num.is_some();
    let start = draft.line_num.or(draft.old_line_num);
    let end = draft.end_line_num.or(draft.end_old_line_num);
    let anchor = match (start, end) {
        (Some(start), Some(end)) if end != start => {
            format!("{}:{start}-{end}", sanitize_untrusted(&draft.file_path))
        }
        (Some(start), _) => format!("{}:{start}", sanitize_untrusted(&draft.file_path)),
        (None, _) => sanitize_untrusted(&draft.file_path).into_owned(),
    };
    let suffix = if on_old_side_only {
        OLD_SIDE_SUFFIX
    } else {
        ""
    };
    format!("{}{suffix}", inline_code(&anchor))
}

fn thread_heading(thread: &ReviewThread) -> String {
    let (file_path, line, outdated_suffix) = match &thread.anchor {
        ThreadAnchor::General => return GENERAL_HEADING.to_string(),
        ThreadAnchor::InDiff { file_path, line } => (file_path, line, ""),
        ThreadAnchor::Outdated { file_path, line } => (file_path, line, OUTDATED_SUFFIX),
    };
    let on_old_side_only = thread
        .root()
        .position
        .as_ref()
        .is_some_and(|position| position.new_line.is_none() && position.old_line.is_some());
    let side_suffix = if on_old_side_only {
        OLD_SIDE_SUFFIX
    } else {
        ""
    };
    let file_path = sanitize_untrusted(file_path);
    let location = match line {
        Some(line) => format!("{file_path}:{line}"),
        None => file_path.into_owned(),
    };
    format!("{}{side_suffix}{outdated_suffix}", inline_code(&location))
}

/// The author label is a paragraph of its own, so a body that opens with a
/// fence, a list or a heading still starts a Markdown block.
fn quoted_note(author: &str, body: &str) -> String {
    let body = sanitize_untrusted(body);
    let body = body.trim_end();
    let mut quoted = format!("> **@{}**:", sanitize_untrusted(author));
    if !body.is_empty() {
        quoted.push_str("\n>");
    }
    for line in body.lines() {
        if line.trim().is_empty() {
            quoted.push_str("\n>");
        } else {
            quoted.push_str("\n> ");
            quoted.push_str(line);
        }
    }
    quoted
}

/// A code span that survives backticks inside the text: the fence is one
/// backtick longer than the longest run in it.
fn inline_code(text: &str) -> String {
    let longest_run = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest_run + 1);
    if text.starts_with('`') || text.ends_with('`') {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::mr::{Author, DiscussionNote, NoteKind, NotePosition};
    use crate::domain::review_threads::group_threads;

    fn draft(file_path: &str, line_num: Option<u32>, old_line_num: Option<u32>) -> DraftComment {
        DraftComment {
            file_path: file_path.to_string(),
            line_num,
            old_line_num,
            end_line_num: None,
            end_old_line_num: None,
            body: "Rename this.".to_string(),
        }
    }

    fn note(
        id: u64,
        discussion: &str,
        author: &str,
        body: &str,
        position: Option<NotePosition>,
        resolved: Option<bool>,
    ) -> DiscussionNote {
        DiscussionNote {
            id: Some(id),
            body: body.to_string(),
            author: Author {
                username: author.to_string(),
            },
            created_at: format!("2026-07-06T09:{id:02}:00Z"),
            system: false,
            position,
            discussion_id: Some(discussion.to_string()),
            resolved,
            resolvable: resolved.map(|_| true),
            thread_node_id: None,
            kind: NoteKind::Discussion,
        }
    }

    fn general_note(id: u64, discussion: &str, author: &str, body: &str) -> DiscussionNote {
        DiscussionNote {
            resolvable: Some(true),
            resolved: Some(false),
            ..note(id, discussion, author, body, None, None)
        }
    }

    fn position(path: &str, line: u64) -> NotePosition {
        NotePosition {
            new_path: Some(path.to_string()),
            old_path: Some(path.to_string()),
            new_line: Some(line),
            old_line: None,
            start_line: None,
            line_range: None,
        }
    }

    fn threads(notes: &[DiscussionNote]) -> Vec<ReviewThread> {
        group_threads(notes, |position| position.new_line != Some(90))
    }

    #[test]
    fn drafts_are_listed_in_the_given_order() {
        let drafts = [
            draft("src/b.rs", Some(7), Some(7)),
            DraftComment {
                body: "Second line\nof the body.\n".to_string(),
                ..draft("src/a.rs", Some(2), None)
            },
        ];

        assert_eq!(
            review_markdown("!12", &drafts, &[]),
            "# Review of !12\n\
             \n\
             ## Draft comments (2)\n\
             \n\
             ### `src/b.rs:7`\n\
             \n\
             Rename this.\n\
             \n\
             ### `src/a.rs:2`\n\
             \n\
             Second line\n\
             of the body."
        );
    }

    #[test]
    fn draft_ranges_and_old_side_anchors_are_marked_in_the_heading() {
        let drafts = [
            DraftComment {
                end_line_num: Some(5),
                ..draft("src/a.rs", Some(3), None)
            },
            DraftComment {
                end_old_line_num: Some(9),
                ..draft("src/a.rs", None, Some(8))
            },
            draft("src/a.rs", None, Some(4)),
        ];

        let markdown = review_markdown("#4", &drafts, &[]);

        let headings: Vec<&str> = markdown
            .lines()
            .filter(|line| line.starts_with("### "))
            .collect();
        assert_eq!(
            headings,
            [
                "### `src/a.rs:3-5`",
                "### `src/a.rs:8-9` (old)",
                "### `src/a.rs:4` (old)"
            ]
        );
    }

    #[test]
    fn open_threads_are_quoted_with_their_replies_and_resolved_ones_are_left_out() {
        let notes = [
            note(
                1,
                "in-diff",
                "reviewer",
                "Why this call?\n\nPlease explain.",
                Some(position("src/lib.rs", 3)),
                Some(false),
            ),
            note(2, "in-diff", "author", "Fixed.", None, Some(false)),
            note(
                3,
                "resolved",
                "reviewer",
                "Looks fine now.",
                Some(position("src/lib.rs", 4)),
                Some(true),
            ),
            note(
                4,
                "outdated",
                "reviewer",
                "Stale remark.",
                Some(position("src/lib.rs", 90)),
                Some(false),
            ),
            general_note(5, "general", "reviewer", "Overall remark."),
        ];

        assert_eq!(
            review_markdown("!12", &[], &threads(&notes)),
            "# Review of !12\n\
             \n\
             ## Open threads (3)\n\
             \n\
             ### `src/lib.rs:3`\n\
             \n\
             > **@reviewer**:\n\
             >\n\
             > Why this call?\n\
             >\n\
             > Please explain.\n\
             \n\
             > **@author**:\n\
             >\n\
             > Fixed.\n\
             \n\
             ### `src/lib.rs:90` (outdated)\n\
             \n\
             > **@reviewer**:\n\
             >\n\
             > Stale remark.\n\
             \n\
             ### General\n\
             \n\
             > **@reviewer**:\n\
             >\n\
             > Overall remark."
        );
    }

    #[test]
    fn a_note_opening_with_a_code_fence_keeps_the_fence_at_the_start_of_a_line() {
        let notes = [note(
            1,
            "open",
            "reviewer",
            "```suggestion\nlet page = fetch_page();\n```",
            Some(position("src/lib.rs", 3)),
            Some(false),
        )];

        assert_eq!(
            review_markdown("!12", &[], &threads(&notes)),
            "# Review of !12\n\
             \n\
             ## Open threads (1)\n\
             \n\
             ### `src/lib.rs:3`\n\
             \n\
             > **@reviewer**:\n\
             >\n\
             > ```suggestion\n\
             > let page = fetch_page();\n\
             > ```"
        );
    }

    #[test]
    fn old_side_threads_are_marked_in_the_heading() {
        let old_side = |line| NotePosition {
            new_line: None,
            old_line: Some(line),
            ..position("src/lib.rs", line)
        };
        let notes = [
            note(
                1,
                "old",
                "reviewer",
                "Why drop this?",
                Some(old_side(2)),
                Some(false),
            ),
            note(
                2,
                "new",
                "reviewer",
                "And this?",
                Some(position("src/lib.rs", 2)),
                Some(false),
            ),
            note(
                3,
                "gone",
                "reviewer",
                "Stale.",
                Some(old_side(90)),
                Some(false),
            ),
        ];
        let threads = group_threads(&notes, |position| {
            position.new_line.or(position.old_line) != Some(90)
        });

        let markdown = review_markdown("!12", &[], &threads);

        let headings: Vec<&str> = markdown
            .lines()
            .filter(|line| line.starts_with("### "))
            .collect();
        assert_eq!(
            headings,
            [
                "### `src/lib.rs:2` (old)",
                "### `src/lib.rs:2`",
                "### `src/lib.rs:90` (old) (outdated)"
            ]
        );
    }

    #[test]
    fn drafts_come_before_open_threads() {
        let notes = [note(
            1,
            "open",
            "reviewer",
            "Question.",
            Some(position("src/lib.rs", 3)),
            Some(false),
        )];

        assert_eq!(
            review_markdown(
                "#9",
                &[draft("src/lib.rs", Some(1), None)],
                &threads(&notes)
            ),
            "# Review of #9\n\
             \n\
             ## Draft comments (1)\n\
             \n\
             ### `src/lib.rs:1`\n\
             \n\
             Rename this.\n\
             \n\
             ## Open threads (1)\n\
             \n\
             ### `src/lib.rs:3`\n\
             \n\
             > **@reviewer**:\n\
             >\n\
             > Question."
        );
    }

    #[test]
    fn nothing_to_export_says_so_even_when_every_thread_is_resolved() {
        let notes = [note(
            1,
            "done",
            "reviewer",
            "Fine.",
            Some(position("src/lib.rs", 3)),
            Some(true),
        )];

        assert_eq!(
            review_markdown("!1", &[], &threads(&notes)),
            "# Review of !1\n\nNo draft comments or open threads."
        );
    }

    #[test]
    fn terminal_escapes_are_stripped_from_bodies_and_authors() {
        let drafts = [DraftComment {
            body: "red \u{1b}[31mtext\u{1b}[0m".to_string(),
            ..draft("src/lib.rs", Some(1), None)
        }];
        let notes = [note(
            1,
            "open",
            "evil\u{1b}]0;title\u{7}",
            "ok\u{1b}[2J",
            Some(position("src/lib.rs", 3)),
            Some(false),
        )];

        let markdown = review_markdown("!1", &drafts, &threads(&notes));

        assert!(!markdown.contains('\u{1b}'));
        assert!(markdown.contains("red text"));
        assert!(markdown.contains("> **@evil**:\n>\n> ok"));
    }

    #[test]
    fn a_path_with_backticks_gets_a_longer_fence() {
        let drafts = [draft("src/`odd`.rs", Some(1), None)];

        assert!(review_markdown("!1", &drafts, &[]).contains("### ``src/`odd`.rs:1``\n"));
    }

    #[test]
    fn trailing_spaces_of_body_lines_keep_their_hard_breaks() {
        assert_eq!(
            quoted_note("reviewer", "First  \nSecond  \n\nThird\n"),
            "> **@reviewer**:\n>\n> First  \n> Second  \n>\n> Third"
        );
    }
}
