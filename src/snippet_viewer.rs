//! The Snippets tab's preview: the file of the highlighted snippet the side
//! panel shows, paged with `]` and `[`.
//!
//! * [`SnippetViewer`] (`App::snippet_viewer`) follows the highlighted row.
//!   `fetch::prefetch_highlighted` opens one for a row it does not follow
//!   yet, on its first file. It waits [`SnippetViewer::DEBOUNCE`] before
//!   anything is fetched, so holding `j` through the list reads one file per
//!   stop instead of one per row. Paging starts the read at once.
//! * A read goes through `fetch::read_viewed_snippet_file`, which highlights
//!   the file on a blocking thread ([`LoadedSnippetFile::new`]) and replies
//!   with `Event::SnippetFileFetched`. Every read takes a new request number
//!   from [`SnippetReadNumbers`] (`App::snippet_reads`), which numbers the
//!   reads of every viewer of the session, and [`SnippetViewer::apply`] drops
//!   a reply for another snippet or file, or for a read a later one
//!   replaced, so a slow read never lands under a row the cursor left, nor
//!   over the newer text of the same file, even once the cursor came back to
//!   that snippet and a new viewer reads it again.
//! * The panel draws [`SnippetViewer::document`]: numbered lines colored by
//!   [`crate::syntax`] tokens, resolved against the theme per frame, so a
//!   theme change recolors an open preview. Only the first
//!   [`PREVIEW_MAX_LINES`] lines are kept highlighted. The whole text stays
//!   in [`LoadedSnippetFile::text`] for the editor, unless the host cut it at
//!   [`crate::domain::snippets::MAX_SNIPPET_FILE_BYTES`]
//!   ([`LoadedSnippetFile::is_truncated`]) or it is not UTF-8
//!   ([`LoadedSnippetFile::is_lossy`]): such a file is shown but never
//!   edited, since pushing its text back would lose the rest or replace
//!   bytes the edit never touched.
//! * [`SnippetViewer::apply_listing`] keeps the viewer across a list refresh
//!   and starts the read again when the listed `updated_at` of its snippet
//!   changed, which is how a pushed edit shows up in the panel, or when its
//!   last read failed, so a refresh is also the retry.

use crate::app::{EntityDocument, InspectorContent};
use crate::config::Theme;
use crate::domain::snippets::{Snippet, SnippetFileContent};
use crate::syntax::{LineHighlighter, ScopeKinds, SyntaxToken, styled_tokens};
use crate::utils::format::{expand_tabs, sanitize_untrusted};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::time::{Duration, Instant};

/// Highlighted lines kept per file.
pub const PREVIEW_MAX_LINES: usize = 1000;
const TAB_WIDTH: usize = 4;

/// One preview line, cleaned of escape sequences and tabs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PreviewLine {
    text: String,
    tokens: Option<Vec<SyntaxToken>>,
}

/// A file read and prepared for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSnippetFile {
    /// The file as the host holds it (the start of it when truncated).
    pub text: String,
    pub is_truncated: bool,
    /// The text holds replacement characters for bytes that are not UTF-8.
    pub is_lossy: bool,
    lines: Vec<PreviewLine>,
    line_count: usize,
}

impl LoadedSnippetFile {
    /// Highlights the first [`PREVIEW_MAX_LINES`] lines of `text` with the
    /// grammar `file_name` (else the text's first line) names. The file is
    /// taken as whole and UTF-8.
    pub fn new(file_name: &str, text: String) -> Self {
        let syntax = crate::syntax::syntax_for_path(file_name)
            .or_else(|| crate::syntax::syntax_for_first_line(text.lines().next().unwrap_or("")));
        let mut highlighter = syntax.map(LineHighlighter::new);
        let mut scope_kinds = ScopeKinds::default();
        let mut lines = Vec::new();
        let mut line_count = 0;
        for line in text.lines() {
            line_count += 1;
            if lines.len() == PREVIEW_MAX_LINES {
                continue;
            }
            let cleaned = expand_tabs(&sanitize_untrusted(line), TAB_WIDTH);
            let tokens = highlighter
                .as_mut()
                .and_then(|highlighter| highlighter.highlight(&cleaned, &mut scope_kinds));
            lines.push(PreviewLine {
                text: cleaned,
                tokens,
            });
        }
        Self {
            text,
            is_truncated: false,
            is_lossy: false,
            lines,
            line_count,
        }
    }

    /// The preview as numbered lines. `footer` closes them, muted.
    fn rendered(&self, theme: &Theme, footer: Option<String>) -> Vec<Line<'static>> {
        let number_width = self.line_count.max(1).to_string().len();
        let gutter = Style::default().fg(theme.text_muted);
        let mut rendered: Vec<Line<'static>> = self
            .lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let mut spans = vec![Span::styled(
                    format!("{:>number_width$} ", index + 1),
                    gutter,
                )];
                match &line.tokens {
                    Some(tokens) => spans.extend(
                        styled_tokens(tokens, &line.text, theme)
                            .map(|(style, text)| Span::styled(text.to_string(), style)),
                    ),
                    None => spans.push(Span::styled(
                        line.text.clone(),
                        Style::default().fg(theme.text_normal),
                    )),
                }
                Line::from(spans)
            })
            .collect();
        let hidden = self.line_count - self.lines.len();
        let muted = Style::default()
            .fg(theme.text_muted)
            .add_modifier(Modifier::ITALIC);
        if hidden > 0 {
            rendered.push(Line::from(Span::styled(
                format!("… {hidden} more lines"),
                muted,
            )));
        }
        if self.is_truncated {
            rendered.push(Line::from(Span::styled(
                "… the file is longer than the preview reads",
                muted,
            )));
        }
        if let Some(footer) = footer {
            rendered.push(Line::default());
            rendered.push(Line::from(Span::styled(footer, muted)));
        }
        rendered
    }
}

/// A file read for the preview, with the names of every file of its snippet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadFile {
    pub files: Vec<String>,
    pub file: LoadedSnippetFile,
}

/// What the viewer has of its current file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileBody {
    /// Not requested yet: a read starts once the debounce has passed.
    Waiting,
    Loading,
    Loaded(Box<LoadedSnippetFile>),
    Failed(String),
}

/// The snippet the Snippets tab previews and the file of it on show.
#[derive(Debug, Clone)]
pub struct SnippetViewer {
    snippet_id: String,
    /// The snippet's `updated_at` when the file was requested.
    listed_at: String,
    file_index: usize,
    files: Vec<String>,
    file_count: usize,
    body: FileBody,
    opened_at: Instant,
    /// The read the viewer waits for. Two reads of the same file can be in
    /// flight (a listing refresh rereads a changed snippet) and the older one
    /// usually replies first.
    request: u64,
}

/// Numbers the snippet file reads of the session. A viewer is replaced each
/// time the highlight moves to another snippet, and its reads keep running,
/// so numbers kept per viewer would repeat when the cursor comes back.
#[derive(Debug, Default)]
pub struct SnippetReadNumbers(u64);

impl SnippetReadNumbers {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(1);
        self.0
    }
}

impl SnippetViewer {
    /// How long a highlighted snippet stays highlighted before its first file
    /// is read.
    pub const DEBOUNCE: Duration = Duration::from_millis(300);

    /// A viewer on the first file of `snippet`.
    pub fn open(snippet: &Snippet) -> Self {
        Self {
            snippet_id: snippet.id.clone(),
            listed_at: snippet.updated_at.clone(),
            file_index: 0,
            files: snippet.files.clone(),
            file_count: snippet.file_count,
            body: FileBody::Waiting,
            opened_at: Instant::now(),
            request: 0,
        }
    }

    pub fn snippet_id(&self) -> &str {
        &self.snippet_id
    }

    pub fn file_index(&self) -> usize {
        self.file_index
    }

    pub fn body(&self) -> &FileBody {
        &self.body
    }

    pub fn follows(&self, snippet: &Snippet) -> bool {
        self.snippet_id == snippet.id
    }

    /// The name of file `index`, once it is known.
    fn file_name(&self, index: usize) -> Option<&str> {
        self.files.get(index).map(String::as_str)
    }

    /// The name of the file on show, once it is known.
    pub fn current_file_name(&self) -> Option<&str> {
        self.file_name(self.file_index)
    }

    /// Whether a read should start now: the first one of a snippet, after the
    /// debounce.
    pub fn is_due(&self) -> bool {
        self.body == FileBody::Waiting && self.opened_at.elapsed() >= Self::DEBOUNCE
    }

    /// Starts a read of the current file and returns its request number, the
    /// only one [`Self::apply`] takes a reply for.
    pub fn start_read(&mut self, numbers: &mut SnippetReadNumbers) -> u64 {
        self.request = numbers.next();
        self.body = FileBody::Loading;
        self.request
    }

    /// The request number of the latest read.
    pub fn request(&self) -> u64 {
        self.request
    }

    /// Moves `steps` files on (back when negative) without wrapping, and
    /// starts loading the new file. `None` at either end.
    pub fn page(&mut self, steps: isize, numbers: &mut SnippetReadNumbers) -> Option<usize> {
        let last = self.file_count.checked_sub(1)?;
        let target = self
            .file_index
            .checked_add_signed(steps)
            .filter(|&target| target <= last)?;
        if target == self.file_index {
            return None;
        }
        self.file_index = target;
        self.start_read(numbers);
        Some(target)
    }

    /// Takes the reply of a read, if it is the one the viewer waits for.
    pub fn apply(
        &mut self,
        request: u64,
        snippet_id: &str,
        file_index: usize,
        result: Result<ReadFile, String>,
    ) -> bool {
        if self.request != request
            || self.snippet_id != snippet_id
            || self.file_index != file_index
            || self.body != FileBody::Loading
        {
            return false;
        }
        self.body = match result {
            Ok(read) => {
                self.file_count = read.files.len();
                self.files = read.files;
                FileBody::Loaded(Box::new(read.file))
            }
            Err(message) => FileBody::Failed(message),
        };
        true
    }

    /// Reconciles the viewer with a refreshed listing. It follows its
    /// snippet to its new row, forgets a snippet that left the list, and
    /// reads the file again when the snippet changed or its last read
    /// failed. Returns whether a read should start now.
    pub fn apply_listing(
        viewer: &mut Option<Self>,
        snippets: &[Snippet],
        numbers: &mut SnippetReadNumbers,
    ) -> bool {
        let Some(current) = viewer else {
            return false;
        };
        let Some(snippet) = snippets.iter().find(|s| current.follows(s)) else {
            *viewer = None;
            return false;
        };
        let is_changed = snippet.updated_at != current.listed_at;
        current.listed_at = snippet.updated_at.clone();
        if !snippet.files.is_empty() {
            current.files = snippet.files.clone();
        }
        current.file_count = snippet.file_count;
        if current.file_index >= current.file_count.max(1) {
            current.file_index = 0;
        }
        let has_failed = matches!(current.body, FileBody::Failed(_));
        if has_failed || (is_changed && current.body != FileBody::Waiting) {
            current.start_read(numbers);
            return true;
        }
        false
    }

    /// What the loaded file offers the editor, or why it offers nothing.
    pub fn editable_file(&self) -> Result<(&str, &str), &'static str> {
        match &self.body {
            FileBody::Waiting | FileBody::Loading => Err("The file is still loading"),
            FileBody::Failed(_) => Err("The file could not be read"),
            FileBody::Loaded(file) if file.is_truncated => {
                Err("The file is too large to edit here")
            }
            FileBody::Loaded(file) if file.is_lossy => {
                Err("The file is not UTF-8 text, so it is not edited here")
            }
            FileBody::Loaded(file) => self
                .current_file_name()
                .map(|name| (name, file.text.as_str()))
                .ok_or("The file has no name"),
        }
    }

    /// The loaded file's text, for the clipboard.
    pub fn loaded_text(&self) -> Option<&str> {
        match &self.body {
            FileBody::Loaded(file) => Some(&file.text),
            _ => None,
        }
    }

    /// The panel's document: the file's lines under a title naming it, or a
    /// note while it is not there. `next_file_hint` is the keys that page on.
    pub fn document(&self, theme: &Theme, next_file_hint: &str) -> EntityDocument {
        let name = sanitize_untrusted(self.current_file_name().unwrap_or("")).into_owned();
        let position = format!(
            "{} of {} {}",
            self.file_index + 1,
            self.file_count.max(1),
            if self.file_count == 1 {
                "file"
            } else {
                "files"
            }
        );
        let title = if name.is_empty() {
            position
        } else {
            format!("{name} {position}")
        };
        let content = match &self.body {
            FileBody::Waiting | FileBody::Loading => InspectorContent::Empty("Loading…"),
            FileBody::Failed(message) => InspectorContent::Custom(vec![Line::from(Span::styled(
                format!("Could not read the file: {}", sanitize_untrusted(message)),
                Style::default().fg(theme.red),
            ))]),
            FileBody::Loaded(file) => {
                let next = self.file_name(self.file_index + 1).map(|next| {
                    format!("— {next_file_hint} next file: {}", sanitize_untrusted(next))
                });
                InspectorContent::Code(file.rendered(theme, next))
            }
        };
        EntityDocument {
            title,
            fields: Vec::new(),
            content,
        }
    }
}

/// Highlights what a read returned, for [`SnippetViewer::apply`]. Runs on a
/// blocking thread.
pub fn prepare_read(content: SnippetFileContent) -> ReadFile {
    let name = content
        .files
        .get(content.index)
        .map(String::as_str)
        .unwrap_or_default();
    let file = LoadedSnippetFile {
        is_truncated: content.is_truncated,
        is_lossy: content.is_lossy,
        ..LoadedSnippetFile::new(name, content.text)
    };
    ReadFile {
        files: content.files,
        file,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::snippets::parse_gitlab_snippets;

    fn snippet(json: serde_json::Value) -> Snippet {
        parse_gitlab_snippets(&serde_json::json!([json]).to_string(), None)
            .expect("snippet fixture")
            .remove(0)
    }

    fn two_file_snippet(updated_at: &str) -> Snippet {
        snippet(serde_json::json!({
            "id": 2231, "title": "scratch", "visibility": "private", "updated_at": updated_at,
            "files": [{"path": "merge_args.rs"}, {"path": "test.rs"}]
        }))
    }

    fn loaded(viewer: &mut SnippetViewer, index: usize, text: &str) {
        let request = viewer.start_read(&mut SnippetReadNumbers::default());
        let content = SnippetFileContent {
            files: vec!["merge_args.rs".to_string(), "test.rs".to_string()],
            index,
            text: text.to_string(),
            is_truncated: false,
            is_lossy: false,
        };
        assert!(viewer.apply(request, "2231", index, Ok(prepare_read(content))));
    }

    #[test]
    fn paging_stops_at_the_first_and_last_file() {
        let mut viewer = SnippetViewer::open(&two_file_snippet("t1"));
        let mut numbers = SnippetReadNumbers::default();

        assert_eq!(viewer.page(-1, &mut numbers), None);
        assert_eq!(viewer.page(1, &mut numbers), Some(1));
        assert_eq!(viewer.page(1, &mut numbers), None);
        assert_eq!(viewer.page(-1, &mut numbers), Some(0));
        assert_eq!(viewer.file_index(), 0);
    }

    #[test]
    fn a_reply_for_another_file_or_snippet_is_dropped() {
        let mut viewer = SnippetViewer::open(&two_file_snippet("t1"));
        let request = viewer.start_read(&mut SnippetReadNumbers::default());
        let file = || LoadedSnippetFile::new("a.rs", "fn a() {}".to_string());
        let read_of = |file| ReadFile {
            files: Vec::new(),
            file,
        };

        assert!(!viewer.apply(request, "9", 0, Ok(read_of(file()))));
        assert!(!viewer.apply(request, "2231", 1, Ok(read_of(file()))));
        assert_eq!(viewer.body(), &FileBody::Loading);
    }

    #[test]
    fn the_first_read_waits_out_the_debounce() {
        let mut viewer = SnippetViewer::open(&two_file_snippet("t1"));
        assert!(!viewer.is_due());

        viewer.opened_at = Instant::now() - SnippetViewer::DEBOUNCE;
        assert!(viewer.is_due());

        viewer.start_read(&mut SnippetReadNumbers::default());
        assert!(!viewer.is_due());
    }

    #[test]
    fn a_listing_with_a_newer_update_starts_the_read_again() {
        let mut viewer = Some(SnippetViewer::open(&two_file_snippet("t1")));
        let mut numbers = SnippetReadNumbers::default();
        loaded(viewer.as_mut().unwrap(), 0, "fn a() {}");

        let unchanged =
            SnippetViewer::apply_listing(&mut viewer, &[two_file_snippet("t1")], &mut numbers);
        assert!(!unchanged);
        assert!(matches!(
            viewer.as_ref().unwrap().body(),
            FileBody::Loaded(_)
        ));

        let changed =
            SnippetViewer::apply_listing(&mut viewer, &[two_file_snippet("t2")], &mut numbers);
        assert!(changed);
        assert_eq!(viewer.as_ref().unwrap().body(), &FileBody::Loading);
    }

    #[test]
    fn a_listing_retries_a_failed_read_of_an_unchanged_snippet() {
        let mut numbers = SnippetReadNumbers::default();
        let mut viewer = Some(SnippetViewer::open(&two_file_snippet("t1")));
        let request = viewer.as_mut().unwrap().start_read(&mut numbers);
        viewer
            .as_mut()
            .unwrap()
            .apply(request, "2231", 0, Err("HTTP 502".to_string()));

        let retried =
            SnippetViewer::apply_listing(&mut viewer, &[two_file_snippet("t1")], &mut numbers);

        assert!(retried);
        assert_eq!(viewer.as_ref().unwrap().body(), &FileBody::Loading);
    }

    #[test]
    fn a_read_replaced_by_a_listing_refresh_cannot_land_over_the_newer_one() {
        let mut viewer = Some(SnippetViewer::open(&two_file_snippet("t1")));
        let mut numbers = SnippetReadNumbers::default();
        let first = viewer.as_mut().unwrap().start_read(&mut numbers);
        let read = |text: &str| {
            prepare_read(SnippetFileContent {
                files: vec!["merge_args.rs".to_string(), "test.rs".to_string()],
                index: 0,
                text: text.to_string(),
                is_truncated: false,
                is_lossy: false,
            })
        };

        assert!(SnippetViewer::apply_listing(
            &mut viewer,
            &[two_file_snippet("t2")],
            &mut numbers
        ));
        let viewer = viewer.as_mut().unwrap();
        let second = viewer.request();

        assert!(!viewer.apply(first, "2231", 0, Ok(read("fn old() {}"))));
        assert_eq!(viewer.body(), &FileBody::Loading);
        assert!(viewer.apply(second, "2231", 0, Ok(read("fn new() {}"))));
        assert_eq!(viewer.loaded_text(), Some("fn new() {}"));
    }

    #[test]
    fn a_read_of_a_viewer_the_cursor_left_cannot_land_in_the_next_viewer_of_that_snippet() {
        let mut numbers = SnippetReadNumbers::default();
        let mut left = SnippetViewer::open(&two_file_snippet("t1"));
        let left_read = left.start_read(&mut numbers);
        let read = |text: &str| {
            prepare_read(SnippetFileContent {
                files: vec!["merge_args.rs".to_string(), "test.rs".to_string()],
                index: 0,
                text: text.to_string(),
                is_truncated: false,
                is_lossy: false,
            })
        };

        let mut returned_to = SnippetViewer::open(&two_file_snippet("t1"));
        let current_read = returned_to.start_read(&mut numbers);

        assert!(!returned_to.apply(left_read, "2231", 0, Ok(read("fn old() {}"))));
        assert_eq!(returned_to.body(), &FileBody::Loading);
        assert!(returned_to.apply(current_read, "2231", 0, Ok(read("fn new() {}"))));
        assert_eq!(returned_to.loaded_text(), Some("fn new() {}"));
    }

    #[test]
    fn a_snippet_that_left_the_listing_closes_the_viewer() {
        let mut viewer = Some(SnippetViewer::open(&two_file_snippet("t1")));

        SnippetViewer::apply_listing(&mut viewer, &[], &mut SnippetReadNumbers::default());

        assert!(viewer.is_none());
    }

    #[test]
    fn a_truncated_file_is_never_offered_to_the_editor() {
        let mut viewer = SnippetViewer::open(&two_file_snippet("t1"));
        let request = viewer.start_read(&mut SnippetReadNumbers::default());
        let content = SnippetFileContent {
            files: vec!["merge_args.rs".to_string(), "test.rs".to_string()],
            index: 0,
            text: "fn a() {".to_string(),
            is_truncated: true,
            is_lossy: false,
        };
        viewer.apply(request, "2231", 0, Ok(prepare_read(content)));

        assert_eq!(
            viewer.editable_file(),
            Err("The file is too large to edit here")
        );
    }

    #[test]
    fn a_file_that_is_not_utf8_is_never_offered_to_the_editor() {
        let mut viewer = SnippetViewer::open(&two_file_snippet("t1"));
        let request = viewer.start_read(&mut SnippetReadNumbers::default());
        let content = SnippetFileContent::read(
            vec!["merge_args.rs".to_string(), "test.rs".to_string()],
            0,
            b"// caf\xe9\n",
            false,
        )
        .expect("file 1 exists");
        viewer.apply(request, "2231", 0, Ok(prepare_read(content)));

        assert_eq!(
            viewer.editable_file(),
            Err("The file is not UTF-8 text, so it is not edited here")
        );
    }

    #[test]
    fn a_loaded_file_is_offered_to_the_editor_with_its_whole_text() {
        let mut viewer = SnippetViewer::open(&two_file_snippet("t1"));
        loaded(&mut viewer, 0, "fn a() {\n    1\n}\n");

        assert_eq!(
            viewer.editable_file(),
            Ok(("merge_args.rs", "fn a() {\n    1\n}\n"))
        );
    }

    #[test]
    fn the_preview_numbers_lines_and_points_at_the_next_file() {
        let mut viewer = SnippetViewer::open(&two_file_snippet("t1"));
        loaded(&mut viewer, 0, "fn a() {\n}\n");

        let document = viewer.document(&Theme::default(), "]");

        assert_eq!(document.title, "merge_args.rs 1 of 2 files");
        let InspectorContent::Code(lines) = document.content else {
            panic!("a loaded file is drawn as code");
        };
        let text: Vec<String> = lines
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(text, ["1 fn a() {", "2 }", "", "— ] next file: test.rs"]);
    }

    #[test]
    fn preview_lines_hide_escape_sequences_and_expand_tabs() {
        let file = LoadedSnippetFile::new("notes.txt", "\u{1b}[31mred\u{1b}[0m\n\tx\n".to_string());

        let text: Vec<String> = file
            .rendered(&Theme::default(), None)
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();

        assert_eq!(text, ["1 red", "2     x"]);
    }

    #[test]
    fn a_long_file_keeps_only_the_first_lines_highlighted_and_says_how_many_it_hides() {
        let text = "x\n".repeat(PREVIEW_MAX_LINES + 5);
        let file = LoadedSnippetFile::new("notes.txt", text);

        let rendered = file.rendered(&Theme::default(), None);

        assert_eq!(rendered.len(), PREVIEW_MAX_LINES + 1);
        let last: String = rendered
            .last()
            .unwrap()
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(last, "… 5 more lines");
    }
}
