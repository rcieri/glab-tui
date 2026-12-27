//! `App`, the whole application state, and the models the overlays and the
//! diff view are drawn from (`DiffView`, `Selector`, `EditMenu`, `DatePicker`).
//!
//! # Since-review diffs, hunk marks, folds, comment types and export
//!
//! - `DiffView::since_review` is set on a diff of only the commits since the
//!   viewer's last review: `Alt+d` (`mrs.view_diff_since_review`) fetches with
//!   `fetch::DiffScope::SinceLastReview`, which takes the range from
//!   `ReviewOps::find_reviewed_range` and the diff from
//!   `MrOps::get_mr_diff_between`. A refetch passes the resolved range back as
//!   `DiffScope::Range`, which keeps its reviewed commit, so a review
//!   submitted meanwhile does not empty it, and moves to the MR/PR's current
//!   head (`ReviewedRange::following_head`), so what is shown is the head the
//!   host anchors a submitted comment on.
//! - Such a diff numbers its old side against the reviewed commit, while notes
//!   and drafts number theirs against the MR/PR base: `DiffView::anchors_note`
//!   ignores the old side there, and removed lines take no comment. A comment
//!   or a saved draft is also only accepted on a new-side line of the whole
//!   MR/PR diff (`DiffView::whole_diff_new_lines`, read by `is_in_whole_diff`
//!   and `contains_draft_anchor`), since the host refuses any other. That
//!   diff comes from `MrOps::get_mr_diff_at` at the range's own head, never
//!   from a second live read that a push could move to another head.
//! - Review marks made on such a diff describe the range, not the MR/PR's
//!   files, so `DiffView::persists_review_marks` is false and none is saved or
//!   synced. `App::since_review_marks` keeps them for the session, by project,
//!   MR/PR and range, so reopening the same range brings them back.
//! - `DiffView::reviewed_hunks` (`H`) holds the keys `hunk_keys` gives: a
//!   digest of the hunk's lines without its `@@` line, plus, when the file has
//!   identical hunks, its old-side start and a digest of its twins' starts.
//!   `App::store_hunk_marks` saves them in
//!   `CachePrefs::hunk_marks`, `DiffView::restore_hunk_marks` reads them back.
//! - `DiffView::folded_files` (`F`) lists the files whose hunks `fold_lines`
//!   replaces with one placeholder row. `App::apply_diff_folds` sets them on
//!   every `DiffFetched` from `[review] collapsed_files`, and the session's
//!   choices in `App::diff_fold_overrides` win over the globs.
//! - `[review] comment_types` makes `c`/`C`/`e` open a
//!   `SelectorPurpose::CommentType` first, and
//!   `handlers::diff_view::typed_comment_body` adds the `[type]` tag. `X`
//!   copies `domain::review_export::review_markdown` through
//!   `App::copy_review_markdown`.
//!
//! # Column filters across a scope change
//!
//! `App::reset_on_scope_change` drops the session's column filters and
//! exclusions and applies the ones in `App::config`. `App::save_layout` reads
//! those back after a save, so they match the config files. A jump to one row
//! clears its tab's filters (`App::clear_tab_filters`), saved ones included.

use crate::backend::{BackendKind, Capabilities};
use crate::command_log::{CommandLog, Invocation, LogRow, StatusFilter, TerminalCommand};
use crate::config::{Config, FilterPreset, FilterPresets, Icons, Theme, Upsert};
use crate::custom_commands::ConfigProblem;
use crate::domain::mr::{DiscussionNote, MergeMethod, NotePosition};
use crate::domain::review::DraftComment;
use crate::domain::review_threads::{ReviewThread, group_threads};
use crate::domain::state_query::{StateQueries, StateQuery};
use crate::domain::viewed_files::{
    FileViewedState, Fingerprint, PrViewedFiles, SettleCount, ViewedSync,
};
use crate::domain::workflow_inputs::WorkflowInput;
use crate::form::{
    Button, ButtonRow, ButtonTone, Form, Group, GroupId, GroupKind, ItemList, LineInput, ListEntry,
    Note, NoteLevel, Radio, Toggle, Toggles,
};
use crate::people_picker::PeoplePicker;
use crate::pipeline_jobs::StatusList;
use crate::project_board::{ProjectView, ProjectsTab};
use crate::syntax::{DiffHighlighter, DiffSide, SyntaxToken, styled_tokens};
use crate::tab::Tab;
use crate::templates::TemplateKind;
use crate::ui::list_tab::branches::BranchColumn;
use crate::ui::list_tab::environments::EnvironmentColumn;
use crate::ui::list_tab::issues::IssueColumn;
use crate::ui::list_tab::jobs::JobColumn;
use crate::ui::list_tab::milestones::{MilestoneCells, MilestoneColumn};
use crate::ui::list_tab::mrs::MrColumn;
use crate::ui::list_tab::pipelines::PipelineCells;
use crate::ui::list_tab::project_items::ProjectItemColumn;
use crate::ui::list_tab::releases::ReleaseColumn;
use crate::ui::list_tab::runners::RunnerColumn;
use crate::ui::list_tab::todos::TodoColumn;
use crate::ui::list_tab::{ListNavigation, ListTab, Row, RowFilter, ViewInputs};
use crate::utils::format::{expand_tabs, strip_ansi_escapes};
use crate::utils::ui::{StatefulTable, step_clamped};
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::ListState;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, LazyLock};

/// Single shared fuzzy matcher. Reusing one instance avoids allocating a
/// `SkimMatcherV2` on every filter keystroke (the search bar filters on each
/// key press).
pub(crate) static FUZZY_MATCHER: LazyLock<SkimMatcherV2> = LazyLock::new(SkimMatcherV2::default);

trait ClipboardWriter {
    fn set_text(&mut self, text: String) -> anyhow::Result<()>;
}

#[derive(Default)]
struct SystemClipboard {
    inner: Option<arboard::Clipboard>,
}

impl ClipboardWriter for SystemClipboard {
    fn set_text(&mut self, text: String) -> anyhow::Result<()> {
        if self.inner.is_none() {
            self.inner = Some(arboard::Clipboard::new()?);
        }
        self.inner
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Clipboard is unavailable"))?
            .set_text(text)?;
        Ok(())
    }
}

pub use crate::config::SaveMenu;

#[derive(Clone, Debug, PartialEq)]
pub enum EditEntityKind {
    CreateIssue,
    EditIssue,
    BulkEditIssues,
    CreateMr,
    EditMr,
    BulkEditMrs,
    CreateMilestone,
    EditMilestone,
    CreateRelease,
    EditRelease,
    CreatePipeline,
    CreateBranch,
}

impl EditEntityKind {
    /// Which description templates this form's template pickers list.
    pub fn template_kind(&self) -> TemplateKind {
        match self {
            Self::CreateMr | Self::EditMr | Self::BulkEditMrs => TemplateKind::Mr,
            _ => TemplateKind::Issue,
        }
    }

    pub fn is_create(&self) -> bool {
        matches!(
            self,
            Self::CreateIssue
                | Self::CreateMr
                | Self::CreateMilestone
                | Self::CreateRelease
                | Self::CreatePipeline
                | Self::CreateBranch
                | Self::BulkEditIssues
                | Self::BulkEditMrs
        )
    }

    pub fn needs_submit(&self) -> bool {
        matches!(
            self,
            Self::CreateIssue
                | Self::EditIssue
                | Self::CreateMr
                | Self::EditMr
                | Self::CreateMilestone
                | Self::EditMilestone
                | Self::CreateRelease
                | Self::EditRelease
                | Self::CreatePipeline
                | Self::CreateBranch
        )
    }

    pub fn entity_name(&self) -> &str {
        match self {
            Self::CreateIssue | Self::EditIssue | Self::BulkEditIssues => "issue",
            Self::CreateMr | Self::EditMr | Self::BulkEditMrs => "mr",
            Self::CreateMilestone | Self::EditMilestone => "milestone",
            Self::CreateRelease | Self::EditRelease => "release",
            Self::CreatePipeline => "pipeline",
            Self::CreateBranch => "branch",
        }
    }

    /// Return the legacy entity_type string for backward compat.
    pub fn legacy_string(&self) -> String {
        match self {
            Self::CreateIssue => "new_issue",
            Self::EditIssue => "issue",
            Self::BulkEditIssues => "new_bulk_edit_issues",
            Self::CreateMr => "new_mr",
            Self::EditMr => "mr",
            Self::BulkEditMrs => "new_bulk_edit_mrs",
            Self::CreateMilestone => "new_milestone",
            Self::EditMilestone => "milestone",
            Self::CreateRelease => "new_release",
            Self::EditRelease => "release",
            Self::CreatePipeline => "new_pipeline",
            Self::CreateBranch => "new_branch",
        }
        .to_string()
    }
}

#[derive(Clone, Debug)]
pub struct EditMenu {
    pub title: String,
    pub entity_project: String,
    pub fields: Vec<Field>,
    pub initial_fields: std::collections::HashMap<String, String>,
    pub selected_idx: usize,
    pub entity_iid: u64,
    pub entity_kind: EditEntityKind,
    pub state: ListState,
    pub workflow_inputs: Vec<WorkflowInput>,
    pub cursor_pos: usize,
    pub editing: bool,
    pub desc_scroll: u16,
    /// When true, the source branch already exists on the forge (e.g. opened from Branches tab).
    pub source_on_forge: bool,
}

impl EditMenu {
    pub fn is_new(&self) -> bool {
        self.entity_kind.needs_submit()
    }

    pub fn get_description_value(&self) -> String {
        self.fields
            .iter()
            .find(|f| {
                (f.label == "Description" || f.label == "Release Notes")
                    && f.kind == FieldType::Text
            })
            .map(|f| f.value.clone())
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldType {
    Text,
    MultiSelect,
    Date,
    Toggle,
    Ref,
    Section,
    ReadOnly,
}

#[derive(Clone, Debug)]
pub enum InspectorContent {
    Markdown(String),
    /// Milestone preview: description markdown followed by a `Related Issues`
    /// header and one styled row per linked issue. Carries the description
    /// raw so the renderer can lay it out at the actual content area width
    /// (vs. guessing in advance).
    MilestoneRelated {
        description: String,
        issues: Option<Vec<crate::domain::issues::Issue>>,
    },
    PipelineStages(Vec<crate::domain::pipelines::Job>),
    Custom(Vec<ratatui::text::Line<'static>>),
    Empty(&'static str),
}

#[derive(Clone, Debug)]
pub struct EntityDocument {
    pub title: String,
    pub fields: Vec<Field>,
    pub content: InspectorContent,
}

/// Semantic tone used to give a preview field a colored background, mirroring
/// the table's tone→color mapping (e.g. Approval/Mergeable columns). `None`
/// means "render with the default field styling".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldTone {
    Muted,
    Red,
    Yellow,
    Green,
    Blue,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub label: String,
    pub kind: FieldType,
    pub value: String,
    pub tone: Option<FieldTone>,
}

impl Field {
    pub fn text(label: &str, value: String) -> Self {
        Self {
            label: label.to_string(),
            kind: FieldType::Text,
            value,
            tone: None,
        }
    }
    pub fn multi_select(label: &str, value: String) -> Self {
        Self {
            label: label.to_string(),
            kind: FieldType::MultiSelect,
            value,
            tone: None,
        }
    }
    pub fn toggle(label: &str, value: String) -> Self {
        Self {
            label: label.to_string(),
            kind: FieldType::Toggle,
            value,
            tone: None,
        }
    }
    pub fn ref_field(label: &str, value: String) -> Self {
        Self {
            label: label.to_string(),
            kind: FieldType::Ref,
            value,
            tone: None,
        }
    }
    pub fn date(label: &str, value: String) -> Self {
        Self {
            label: label.to_string(),
            kind: FieldType::Date,
            value,
            tone: None,
        }
    }
    pub fn section(label: &str) -> Self {
        Self {
            label: label.to_string(),
            kind: FieldType::Section,
            value: String::new(),
            tone: None,
        }
    }
    pub fn read_only(label: &str, value: String) -> Self {
        Self {
            label: label.to_string(),
            kind: FieldType::ReadOnly,
            value,
            tone: None,
        }
    }
    /// Read-only field carrying a semantic `FieldTone` so the inspector renders
    /// it with a tone-driven colored background, matching the table's styling
    /// for the Approval/Mergeable columns.
    pub fn read_only_toned(label: &str, value: String, tone: FieldTone) -> Self {
        Self {
            label: label.to_string(),
            kind: FieldType::ReadOnly,
            value,
            tone: Some(tone),
        }
    }
    pub fn is_editable(&self) -> bool {
        self.kind != FieldType::Section && self.kind != FieldType::ReadOnly
    }
}

/// What a [`Selector`] picks, carrying the ids its submit acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectorPurpose {
    /// A field of the entity named by `Selector::entity_type` / `entity_iid`,
    /// written to the open edit menu, or straight to the entity without one.
    Field(SelectorField),
    JumpToId,
    ColumnFilter {
        tab: Tab,
        column: String,
        /// The values marked to be hidden. `Selector::selected_items` holds
        /// the ones to keep, and a value is never in both.
        excluded: HashSet<String>,
    },
    SwitchRepo,
    Theme,
    /// A creation form's description template picker, opened from the
    /// "Description Template" row or on an empty Description.
    DescriptionTemplate {
        kind: TemplateKind,
    },
    CreateMrFromIssue,
    RelatedMrs,
    StackEntries,
    LinkedIssues,
    PipelineSelect,
    CommentChoice {
        mr_iid: u64,
    },
    CommentActions {
        comment_id: u64,
        mr_iid: u64,
    },
    DraftActions {
        index: usize,
    },
    /// The Projects tab's project picker. Its rows start with `#<number>`.
    ProjectPick,
    /// The Projects tab's field picker, before the dialog that edits it.
    ProjectField {
        item_id: String,
    },
    /// The `[review] comment_types` tag of the diff comment about to be
    /// written at `draft`'s anchor.
    CommentType {
        draft: DraftComment,
        entry: CommentEntry,
    },
    /// The saved views of `tab`, after a row that saves the current one.
    FilterPresets {
        tab: Tab,
    },
    /// The assignees of the listed issues or MRs/PRs the picker carries.
    People(PeoplePicker),
}

/// How a diff comment gets written once its type is picked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommentEntry {
    /// The comment text box.
    TextBox,
    /// `$EDITOR`.
    Editor,
    /// `$EDITOR` opened on the anchored lines, posted as a suggestion.
    Suggestion { code: String, file_suffix: String },
}

/// The comment type picker's choice for a comment without a tag.
pub const NO_COMMENT_TYPE: &str = "(no type)";

impl SelectorPurpose {
    /// Whether the selector shows a filter box. A short fixed list does not.
    pub fn has_filter_bar(&self) -> bool {
        !matches!(
            self,
            SelectorPurpose::CommentActions { .. }
                | SelectorPurpose::DraftActions { .. }
                | SelectorPurpose::CommentType { .. }
                | SelectorPurpose::RelatedMrs
                | SelectorPurpose::LinkedIssues
                | SelectorPurpose::ProjectField { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectorField {
    Labels,
    Assignees,
    Reviewers,
    Milestone,
    Confidential,
    DraftStatus,
    MrPipeline,
    SourceBranch,
    TargetBranch,
    PipelineBranch,
    WorkflowFile,
    Tag,
    CreateFrom,
    Project,
    WorkflowInput(String),
}

impl SelectorField {
    /// Every variant without a payload.
    pub const FIXED: [SelectorField; 14] = [
        SelectorField::Labels,
        SelectorField::Assignees,
        SelectorField::Reviewers,
        SelectorField::Milestone,
        SelectorField::Confidential,
        SelectorField::DraftStatus,
        SelectorField::MrPipeline,
        SelectorField::SourceBranch,
        SelectorField::TargetBranch,
        SelectorField::PipelineBranch,
        SelectorField::WorkflowFile,
        SelectorField::Tag,
        SelectorField::CreateFrom,
        SelectorField::Project,
    ];

    pub fn label(&self) -> String {
        match self {
            SelectorField::Labels => "Labels".to_string(),
            SelectorField::Assignees => "Assignees".to_string(),
            SelectorField::Reviewers => "Reviewers".to_string(),
            SelectorField::Milestone => "Milestone".to_string(),
            SelectorField::Confidential => "Confidential".to_string(),
            SelectorField::DraftStatus => "Status (Draft/Ready)".to_string(),
            SelectorField::MrPipeline => "Merge Request Pipeline".to_string(),
            SelectorField::SourceBranch => "Source Branch".to_string(),
            SelectorField::TargetBranch => "Target Branch".to_string(),
            SelectorField::PipelineBranch => "Branch / Ref".to_string(),
            SelectorField::WorkflowFile => "Workflow File".to_string(),
            SelectorField::Tag => "Tag".to_string(),
            SelectorField::CreateFrom => "Create From".to_string(),
            SelectorField::Project => "Project".to_string(),
            SelectorField::WorkflowInput(name) => format!("Input: {name}"),
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        if let Some(name) = label.strip_prefix("Input: ") {
            return Some(SelectorField::WorkflowInput(name.to_string()));
        }
        Self::FIXED.into_iter().find(|field| field.label() == label)
    }
}

#[derive(Clone, Debug)]
pub struct Selector {
    pub title: String,
    pub all_items: Vec<String>,
    pub selected_items: std::collections::HashSet<String>,
    pub cursor_idx: usize,
    pub search_query: String,
    pub is_filtering: bool,
    pub is_loading: bool,
    pub entity_iid: u64,
    pub entity_type: String, // "issue", "mr"
    pub purpose: SelectorPurpose,
    pub multi_select: bool,
    pub state: ListState,
    /// The item fetch this selector started. Its notices are drawn inside
    /// the selector rather than as a toast.
    pub request: Option<crate::notice::RequestTag>,
}

impl Selector {
    pub fn get_filtered_items_with_indices(&self) -> Vec<(String, Option<Vec<usize>>)> {
        let query = self.search_query.trim();
        if query.is_empty() {
            return self
                .all_items
                .iter()
                .map(|item| (item.clone(), None))
                .collect();
        }

        let picks_people = matches!(self.purpose, SelectorPurpose::People(_));
        // The matcher takes capitals literally, and a login has no case.
        let pattern = if picks_people {
            Cow::Owned(query.to_lowercase())
        } else {
            Cow::Borrowed(query)
        };
        let matcher = &*FUZZY_MATCHER;
        let mut scored: Vec<(i64, String, Option<Vec<usize>>)> = self
            .all_items
            .iter()
            .filter_map(|item| {
                matcher
                    .fuzzy_indices(item, &pattern)
                    .map(|(score, indices)| (score, item.clone(), Some(indices)))
            })
            .collect();
        scored.sort_by_key(|a| std::cmp::Reverse(a.0));

        let mut items: Vec<(String, Option<Vec<usize>>)> = scored
            .into_iter()
            .map(|(_, item, indices)| (item, indices))
            .collect();

        // People are listed as `@login` and typed with or without the `@`.
        let typed = if picks_people {
            format!("@{}", query.trim_start_matches('@'))
        } else {
            query.to_string()
        };
        let exact_match = self
            .all_items
            .iter()
            .any(|item| item.to_lowercase() == typed.to_lowercase());
        let is_lone_at = picks_people && typed == "@";
        if !exact_match && !is_lone_at {
            match self.purpose {
                SelectorPurpose::JumpToId => {
                    if let Some((kind, id)) = parse_jump_input(query) {
                        let loaded = self.all_items.iter().any(|item| {
                            let parsed = item.split(':').next().and_then(parse_jump_input);
                            matches!(parsed, Some((k, iid)) if iid == id && (kind.is_none() || k == kind))
                        });
                        if !loaded {
                            let label = match kind {
                                Some(JumpKind::Issue) => format!("#{id}"),
                                Some(JumpKind::Mr) => format!("!{id}"),
                                None => format!("#{id} / !{id}"),
                            };
                            items.push((format!("+ Fetch {label} from API"), None));
                        }
                    }
                }
                // A picked row is read back as a project number (`number_of_label`);
                // a Create row would carry none, so confirming it only errors.
                SelectorPurpose::ProjectPick => {}
                _ => {
                    items.push((format!("+ Create \"{query}\""), None));
                }
            }
        }
        items
    }

    pub fn get_filtered_items(&self) -> Vec<String> {
        self.get_filtered_items_with_indices()
            .into_iter()
            .map(|(item, _)| item)
            .collect()
    }

    /// The value the row `item` stands for: the typed text for the
    /// `+ Create` row, `None` when that text is blank. A listed value that
    /// reads like that row stands for itself.
    pub fn value_of(&self, item: &str) -> Option<String> {
        if !item.starts_with("+ Create \"") || self.all_items.iter().any(|listed| listed == item) {
            return Some(item.to_string());
        }
        let typed = self.search_query.trim();
        (!typed.is_empty()).then(|| typed.to_string())
    }

    /// Selects or unselects `value`, replacing the choice of a single-select
    /// selector. Selecting it lifts its exclusion.
    pub fn toggle_item(&mut self, value: String) {
        if self.selected_items.remove(&value) {
            return;
        }
        if !self.multi_select {
            self.selected_items.clear();
        }
        if let SelectorPurpose::ColumnFilter {
            column, excluded, ..
        } = &mut self.purpose
        {
            excluded.retain(|other| !excludes_alike(column, other, &value));
        }
        self.selected_items.insert(value);
    }

    /// Excludes `value` from a column filter, or lifts its exclusion. Other
    /// selectors have nothing to exclude.
    pub fn toggle_exclusion(&mut self, value: String) {
        let SelectorPurpose::ColumnFilter {
            column, excluded, ..
        } = &mut self.purpose
        else {
            return;
        };
        let before = excluded.len();
        excluded.retain(|other| !excludes_alike(column, other, &value));
        if excluded.len() == before {
            self.selected_items
                .retain(|other| !excludes_alike(column, other, &value));
            excluded.insert(value);
        }
    }

    pub fn is_excluded(&self, value: &str) -> bool {
        matches!(
            &self.purpose,
            SelectorPurpose::ColumnFilter { column, excluded, .. }
                if excluded.iter().any(|other| excludes_alike(column, other, value))
        )
    }

    pub fn move_by(&mut self, down: bool, rows: usize) {
        let len = self.get_filtered_items().len();
        if len == 0 {
            return;
        }
        self.cursor_idx = step_clamped(self.cursor_idx, len, down, rows);
        self.state.select(Some(self.cursor_idx));
    }

    fn single_choice(title: String, items: Vec<String>, purpose: SelectorPurpose) -> Self {
        Self {
            title,
            all_items: items,
            selected_items: HashSet::new(),
            cursor_idx: 0,
            search_query: String::new(),
            is_filtering: false,
            is_loading: false,
            entity_iid: 0,
            entity_type: String::new(),
            purpose,
            multi_select: false,
            state: ListState::default(),
            request: None,
        }
    }

    /// The people picker over `picker`'s rows, loading until `show_people`.
    pub fn people(title: String, picker: PeoplePicker) -> Self {
        let selected_items = picker.assigned_to_all();
        let mut selector = Self::single_choice(title, Vec::new(), SelectorPurpose::People(picker));
        selector.selected_items = selected_items;
        selector.multi_select = true;
        selector.is_loading = true;
        selector.state.select(Some(0));
        selector
    }

    /// Lists `members` in a people picker, after the people already assigned.
    pub fn show_people(&mut self, members: Vec<String>) {
        if let SelectorPurpose::People(picker) = &self.purpose {
            self.all_items = picker.people(members);
            self.is_loading = false;
        }
    }

    /// Steps the row under a people picker's cursor to its next state. A typed
    /// name joins the list, so it stays visible once the filter is cleared.
    pub fn toggle_person(&mut self) {
        if self.is_loading {
            return;
        }
        let Some(mut person) = self.get_filtered_items().into_iter().nth(self.cursor_idx) else {
            return;
        };
        if !self.all_items.contains(&person) {
            person = format!("@{}", self.search_query.trim().trim_start_matches('@'));
            self.all_items.push(person.clone());
            self.cursor_idx = self
                .get_filtered_items()
                .iter()
                .position(|item| *item == person)
                .unwrap_or(0);
            self.state.select(Some(self.cursor_idx));
        }
        if let SelectorPurpose::People(picker) = &mut self.purpose {
            picker.toggle(&person, &mut self.selected_items);
        }
    }

    pub fn theme_picker(presets: Vec<String>, current: &str) -> Self {
        let cursor = presets
            .iter()
            .position(|preset| preset == current)
            .or_else(|| presets.iter().position(|preset| preset == "default"))
            .unwrap_or(0);
        let mut picker = Self::single_choice(
            " Select Theme ".to_string(),
            presets,
            SelectorPurpose::Theme,
        );
        picker.cursor_idx = cursor;
        picker.state.select(Some(cursor));
        picker
    }

    /// The project picker `p` opens, still waiting for its list. Tagged
    /// with the request so a reply for a picker that has since closed or
    /// been replaced is dropped (`App::apply_project_list`).
    pub fn loading_project_picker(request: crate::notice::RequestTag) -> Self {
        let mut picker = Self::single_choice(
            " Pick Project ".to_string(),
            Vec::new(),
            SelectorPurpose::ProjectPick,
        );
        picker.is_loading = true;
        picker.request = Some(request);
        picker
    }

    /// Fills a loading project picker with the owner's projects. The cursor
    /// lands on the shown project among the rows a search typed while
    /// loading leaves, else on the first of them.
    pub fn fill_projects(&mut self, rows: Vec<String>, shown_number: Option<u64>) {
        self.all_items = rows;
        self.is_loading = false;
        let cursor = shown_number
            .and_then(|shown| {
                self.get_filtered_items()
                    .iter()
                    .position(|row| crate::domain::projects::number_of_label(row) == Some(shown))
            })
            .unwrap_or(0);
        self.cursor_idx = cursor;
        self.state.select(Some(cursor));
    }

    /// The fields of the highlighted card the dialog can edit.
    pub fn project_field_picker(names: Vec<String>, item_id: String) -> Self {
        Self::single_choice(
            " Edit Field ".to_string(),
            names,
            SelectorPurpose::ProjectField { item_id },
        )
    }

    /// The preset under a theme picker's cursor. `None` for any other
    /// selector and on the `+ Create` row a search appends.
    pub fn highlighted_theme(&self) -> Option<String> {
        if self.purpose != SelectorPurpose::Theme {
            return None;
        }
        let item = self.get_filtered_items().into_iter().nth(self.cursor_idx)?;
        self.all_items.contains(&item).then_some(item)
    }

    /// Actions on one pushed review comment. `None` for a note without a
    /// REST id (a GitHub review summary): nothing can be done with it.
    pub fn comment_actions(comment: &DiscussionNote, mr_iid: u64, is_github: bool) -> Option<Self> {
        let comment_id = comment.id?;
        let mut actions = Vec::new();
        if comment.kind.accepts_replies() {
            actions.push("Reply to Thread".to_string());
            if !is_github {
                actions.push(if comment.resolved.unwrap_or(false) {
                    "Unresolve Thread".to_string()
                } else {
                    "Resolve Thread".to_string()
                });
            }
        }
        actions.push("Edit Comment".to_string());
        actions.push("Delete Comment".to_string());
        Some(Self::single_choice(
            format!(" Actions for Comment {comment_id} "),
            actions,
            SelectorPurpose::CommentActions { comment_id, mr_iid },
        ))
    }

    /// Picks the tag of the comment being written, or none.
    pub fn comment_type(
        comment_types: &[String],
        draft: DraftComment,
        entry: CommentEntry,
    ) -> Self {
        let items = comment_types
            .iter()
            .map(|tag| tag.trim().to_string())
            .filter(|tag| !tag.is_empty())
            .chain(std::iter::once(NO_COMMENT_TYPE.to_string()))
            .collect();
        Self::single_choice(
            " Comment Type ".to_string(),
            items,
            SelectorPurpose::CommentType { draft, entry },
        )
    }

    /// Actions on a local draft.
    pub fn draft_actions(draft_idx: usize) -> Self {
        Self::single_choice(
            format!(" Actions for Draft #{} ", draft_idx + 1),
            vec!["Edit Draft".to_string(), "Delete Draft".to_string()],
            SelectorPurpose::DraftActions { index: draft_idx },
        )
    }

    /// `SAVE_FILTER_PRESET_ITEM`, then the names of `tab`'s saved views.
    pub fn filter_presets<'a>(
        title: String,
        tab: Tab,
        names: impl Iterator<Item = &'a str>,
    ) -> Self {
        let items = std::iter::once(SAVE_FILTER_PRESET_ITEM)
            .chain(names)
            .map(str::to_string)
            .collect();
        let mut picker = Self::single_choice(title, items, SelectorPurpose::FilterPresets { tab });
        picker.state.select(Some(0));
        picker
    }

    /// Picker over several comments/drafts built from `comment_choice_item`
    /// and `draft_choice_item`, whose prefixes the
    /// [`SelectorPurpose::CommentChoice`] submit parses.
    pub fn comment_choice(items: Vec<String>, mr_iid: u64) -> Self {
        Self::single_choice(
            " Select Comment to Interact ".to_string(),
            items,
            SelectorPurpose::CommentChoice { mr_iid },
        )
    }

    /// `None` for a note without a REST id, which the
    /// [`SelectorPurpose::CommentChoice`] submit could not find again.
    pub fn comment_choice_item(comment: &DiscussionNote) -> Option<String> {
        Some(format!(
            "ID: {} | @{}: {}",
            comment.id?,
            comment.author.username,
            crate::utils::format::truncate(&comment.body.replace('\n', " "), COMMENT_EXCERPT_CHARS)
        ))
    }

    pub fn draft_choice_item(draft_idx: usize, body: &str) -> String {
        format!(
            "DRAFT #{} | {}",
            draft_idx + 1,
            crate::utils::format::truncate(&body.replace('\n', " "), COMMENT_EXCERPT_CHARS)
        )
    }
}

const COMMENT_EXCERPT_CHARS: usize = 40;

/// The filter preset selector's first row: it asks for a name and saves the
/// tab's current view under it.
pub const SAVE_FILTER_PRESET_ITEM: &str = "+ Save current view as…";

/// The Terminal tab's detail modal over one log entry. It follows `row`, so
/// it keeps showing the same entry while newer ones are logged, and closes
/// once that entry leaves the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalInspector {
    pub row: LogRow,
    /// First visible line; the render clamps it to the content.
    pub scroll: usize,
    /// Text rows visible at the last render, the step of a half-page scroll.
    pub page_height: usize,
}

impl TerminalInspector {
    pub fn new(row: LogRow) -> Self {
        Self {
            row,
            scroll: 0,
            page_height: 0,
        }
    }
}

/// The review threads overlay opened from the diff view. `threads` is a
/// snapshot of the MR's notes classified against the loaded diff; it is
/// rebuilt whenever the diff and its notes are re-fetched.
#[derive(Debug, Default)]
pub struct ReviewThreadsOverview {
    pub threads: Vec<ReviewThread>,
    pub unresolved_only: bool,
    pub cursor_idx: usize,
    pub preview_scroll: u16,
    pub state: ListState,
    /// Inner list area from the last render, for mouse hit-testing.
    pub list_rect: Option<Rect>,
}

impl ReviewThreadsOverview {
    pub fn new(comments: &[DiscussionNote], diff_view: &DiffView) -> Self {
        let mut overview = Self::default();
        overview.refresh(comments, diff_view);
        overview
    }

    /// Rebuilds the threads, keeping the cursor on the same thread when it
    /// still exists.
    pub fn refresh(&mut self, comments: &[DiscussionNote], diff_view: &DiffView) {
        let selected_thread = self.selected_thread().map(|t| t.id.clone());
        self.threads = group_threads(comments, |position| diff_view.contains_anchor(position));
        self.select_thread_or_clamp(selected_thread);
    }

    pub fn visible_threads(&self) -> impl Iterator<Item = &ReviewThread> {
        let unresolved_only = self.unresolved_only;
        self.threads
            .iter()
            .filter(move |t| !unresolved_only || t.is_unresolved())
    }

    pub fn selected_thread(&self) -> Option<&ReviewThread> {
        self.visible_threads().nth(self.cursor_idx)
    }

    pub fn unresolved_count(&self) -> usize {
        self.threads.iter().filter(|t| t.is_unresolved()).count()
    }

    /// Moves down one thread, wrapping from the last to the first like
    /// `Selector` and the entity tables.
    pub fn next(&mut self) {
        let count = self.visible_threads().count();
        if count == 0 {
            return;
        }
        self.select((self.cursor_idx + 1) % count);
    }

    /// Moves up one thread, wrapping from the first to the last.
    pub fn previous(&mut self) {
        let count = self.visible_threads().count();
        if count == 0 {
            return;
        }
        self.select(self.cursor_idx.checked_sub(1).unwrap_or(count - 1));
    }

    pub fn first(&mut self) {
        self.select(0);
    }

    pub fn last(&mut self) {
        let count = self.visible_threads().count();
        self.select(count.saturating_sub(1));
    }

    /// Selects a row by index; out-of-range rows (clicks below the list) are ignored.
    pub fn select(&mut self, idx: usize) {
        if idx < self.visible_threads().count() {
            self.cursor_idx = idx;
            self.state.select(Some(idx));
            self.preview_scroll = 0;
        }
    }

    pub fn toggle_unresolved_only(&mut self) {
        let selected_thread = self.selected_thread().map(|t| t.id.clone());
        self.unresolved_only = !self.unresolved_only;
        self.select_thread_or_clamp(selected_thread);
    }

    fn select_thread_or_clamp(&mut self, thread_id: Option<String>) {
        let count = self.visible_threads().count();
        let position = thread_id.and_then(|id| self.visible_threads().position(|t| t.id == id));
        match position {
            Some(idx) => {
                self.cursor_idx = idx;
                self.state.select(Some(idx));
            }
            None => {
                self.cursor_idx = self.cursor_idx.min(count.saturating_sub(1));
                self.state.select((count > 0).then_some(self.cursor_idx));
                self.preview_scroll = 0;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineType {
    Normal,
    Addition,
    Deletion,
    Meta,
    HunkHeader,
}

#[derive(Clone, Debug)]
pub struct DiffLine {
    pub content: String,
    pub line_type: DiffLineType,
    pub file_path: String,
    pub old_line_num: Option<u32>,
    pub new_line_num: Option<u32>,
    /// Token runs over [`DiffLine::code`]; colours are resolved from the
    /// theme at render time by [`DiffLine::syntax_spans`].
    pub syntax_highlighted: Option<Vec<SyntaxToken>>,
    /// Byte ranges of [`DiffLine::code`] that differ from the line it was
    /// paired with: the added line replacing a removed one, or the reverse.
    /// Empty for context rows and for changed lines left unpaired.
    pub changed_ranges: Vec<Range<usize>>,
    pub fuzzy_indices: Option<Vec<usize>>,
}

impl DiffLine {
    /// The line's source text, without its `+`/`-`/space diff marker.
    pub fn code(&self) -> &str {
        strip_diff_marker(&self.content)
    }

    /// The highlighted runs of [`DiffLine::code`], styled by `theme`.
    pub fn syntax_spans<'a>(
        &'a self,
        theme: &'a Theme,
    ) -> Option<impl Iterator<Item = (Style, &'a str)> + 'a> {
        let tokens = self.syntax_highlighted.as_deref()?;
        Some(styled_tokens(tokens, self.code(), theme))
    }
}

pub fn strip_diff_marker(line: &str) -> &str {
    line.strip_prefix(['+', '-', ' ']).unwrap_or(line)
}

/// Pairs each run of removed lines with the added lines that follow it, the
/// first removed line with the first added one and so on, and marks the words
/// each pair changed. A run ends at any row other than a change or a
/// missing-newline note. Runs of different lengths get no marks: which
/// removed line an added one replaces is then unknown, and pairing them by
/// position marks renames that never happened.
fn mark_changed_words(lines: &mut [DiffLine]) {
    let mut removed: Vec<usize> = Vec::new();
    let mut added: Vec<usize> = Vec::new();
    for idx in 0..lines.len() {
        match lines[idx].line_type {
            DiffLineType::Deletion => {
                if !added.is_empty() {
                    mark_changed_pairs(lines, &removed, &added);
                    removed.clear();
                    added.clear();
                }
                removed.push(idx);
            }
            DiffLineType::Addition => added.push(idx),
            _ if is_missing_newline_note(&lines[idx]) => {}
            _ => {
                mark_changed_pairs(lines, &removed, &added);
                removed.clear();
                added.clear();
            }
        }
    }
    mark_changed_pairs(lines, &removed, &added);
}

/// `\ No newline at end of file`, which git puts between the two halves of a
/// last-line edit.
fn is_missing_newline_note(line: &DiffLine) -> bool {
    line.line_type == DiffLineType::Meta && line.content.starts_with('\\')
}

/// Keys each hunk header, by its file path and header text, with a digest of
/// the hunk's raw lines. The `@@` line is left out of the digest: its line
/// numbers move whenever an earlier hunk of the file grows or shrinks, which
/// leaves the hunk itself as reviewed. Identical hunks of one file also carry
/// their own old-side start and a digest of the old-side starts of every
/// identical hunk, so a mark never moves to a twin the user did not mark:
/// neither when a push replaces one twin with another, nor when a new base
/// shifts the twins onto each other's old-side starts. A hunk that gains or
/// loses a twin, or whose twins move on the old side, changes key and drops its
/// mark. The digest keeps every key a fixed size however many twins there are.
fn hunk_keys(lines: &[DiffLine], raw_lines: &[&str]) -> HashMap<(String, String), String> {
    let mut digests: Vec<(&DiffLine, String)> = Vec::new();
    let mut finish = |header, fingerprint: Fingerprint| {
        digests.push((header, fingerprint.finish()));
    };
    let mut open: Option<(&DiffLine, Fingerprint)> = None;
    for (line, raw) in lines.iter().zip(raw_lines) {
        match line.line_type {
            DiffLineType::HunkHeader => {
                if let Some((header, fingerprint)) = open.take() {
                    finish(header, fingerprint);
                }
                open = Some((line, Fingerprint::default()));
            }
            DiffLineType::Meta if !is_missing_newline_note(line) => {
                if let Some((header, fingerprint)) = open.take() {
                    finish(header, fingerprint);
                }
            }
            _ => {
                if let Some((_, fingerprint)) = open.as_mut() {
                    fingerprint.update(raw);
                }
            }
        }
    }
    if let Some((header, fingerprint)) = open {
        finish(header, fingerprint);
    }
    let old_starts: Vec<u32> = digests
        .iter()
        .map(|(header, _)| parse_hunk_header(&header.content).map_or(0, |r| r.old_start))
        .collect();
    let mut twins: HashMap<(&str, &str), (usize, Fingerprint)> = HashMap::new();
    for ((header, digest), old_start) in digests.iter().zip(&old_starts) {
        let (count, starts) = twins
            .entry((header.file_path.as_str(), digest.as_str()))
            .or_default();
        *count += 1;
        starts.update(&old_start.to_string());
    }
    digests
        .iter()
        .zip(&old_starts)
        .map(|((header, digest), old_start)| {
            let (count, starts) = twins[&(header.file_path.as_str(), digest.as_str())];
            let key = if count == 1 {
                digest.clone()
            } else {
                format!("{digest}@{old_start}of{}", starts.finish())
            };
            ((header.file_path.clone(), header.content.clone()), key)
        })
        .collect()
}

/// The row standing in for the hunks of a folded file.
fn folded_placeholder(file_path: String, changed_lines: usize) -> DiffLine {
    DiffLine {
        content: format!("{changed_lines} changed line(s) folded"),
        line_type: DiffLineType::Meta,
        file_path,
        old_line_num: None,
        new_line_num: None,
        syntax_highlighted: None,
        changed_ranges: Vec::new(),
        fuzzy_indices: None,
    }
}

/// What `DiffView::toggle_hunk_reviewed` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HunkReviewToggle {
    pub file_path: String,
    pub is_reviewed: bool,
    pub reviewed_in_file: usize,
    pub hunks_in_file: usize,
}

fn mark_changed_pairs(lines: &mut [DiffLine], removed: &[usize], added: &[usize]) {
    if removed.len() != added.len() {
        return;
    }
    for (&old, &new) in removed.iter().zip(added) {
        if let Some(changed) =
            crate::word_diff::changed_ranges(lines[old].code(), lines[new].code())
        {
            lines[old].changed_ranges = changed.old;
            lines[new].changed_ranges = changed.new;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffTreeNode {
    Directory {
        name: String,
        is_expanded: bool,
        children: Vec<DiffTreeNode>,
    },
    File {
        name: String,
        file_path: String,
        old_file_path: Option<String>,
        is_new_file: bool,
        is_deleted_file: bool,
        line_idx: usize,
        additions: u32,
        deletions: u32,
    },
}

/// One changed file placed into the diff tree by `DiffTreeNode::insert`.
pub struct DiffFileEntry<'a> {
    pub full_path: &'a str,
    pub old_path: Option<&'a str>,
    pub is_new_file: bool,
    pub is_deleted_file: bool,
    pub additions: u32,
    pub deletions: u32,
    pub line_idx: usize,
}

impl DiffTreeNode {
    pub fn insert(&mut self, path_parts: &[&str], entry: &DiffFileEntry) {
        if path_parts.is_empty() {
            return;
        }
        let name = path_parts[0].to_string();
        if path_parts.len() == 1 {
            if let DiffTreeNode::Directory { children, .. } = self {
                let file_exists = children.iter().any(|child| match child {
                    DiffTreeNode::File { file_path: p, .. } => p == entry.full_path,
                    _ => false,
                });
                if !file_exists {
                    children.push(DiffTreeNode::File {
                        name,
                        file_path: entry.full_path.to_string(),
                        old_file_path: entry.old_path.map(|s| s.to_string()),
                        is_new_file: entry.is_new_file,
                        is_deleted_file: entry.is_deleted_file,
                        line_idx: entry.line_idx,
                        additions: entry.additions,
                        deletions: entry.deletions,
                    });
                }
            }
        } else if let DiffTreeNode::Directory { children, .. } = self {
            if let Some(pos) = children.iter().position(|child| match child {
                DiffTreeNode::Directory { name: n, .. } => n == &name,
                _ => false,
            }) {
                children[pos].insert(&path_parts[1..], entry);
            } else {
                let mut new_dir = DiffTreeNode::Directory {
                    name,
                    is_expanded: true,
                    children: Vec::new(),
                };
                new_dir.insert(&path_parts[1..], entry);
                children.push(new_dir);
            }
        }
    }

    pub fn flatten(&self, depth: usize, prefix: &str, out: &mut Vec<FlatDiffTreeNode>) {
        self.flatten_ex(depth, prefix, &HashSet::new(), false, out);
    }

    /// Like `flatten`, but review-aware: every node carries `is_reviewed` (for a
    /// directory: every file below it is reviewed), and when `hide_reviewed` is
    /// set, reviewed files — plus directories left with nothing to show — are
    /// dropped from the flattened list.
    pub fn flatten_ex(
        &self,
        depth: usize,
        prefix: &str,
        reviewed: &HashSet<String>,
        hide_reviewed: bool,
        out: &mut Vec<FlatDiffTreeNode>,
    ) {
        match self {
            DiffTreeNode::Directory {
                name,
                is_expanded,
                children,
            } => {
                let path_id = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                if hide_reviewed && !self.has_unreviewed_file(reviewed) {
                    return;
                }
                if name != "root" {
                    out.push(FlatDiffTreeNode {
                        name: name.clone(),
                        depth,
                        is_dir: true,
                        is_expanded: *is_expanded,
                        file_path: None,
                        old_file_path: None,
                        is_new_file: false,
                        is_deleted_file: false,
                        line_idx: None,
                        path_id: path_id.clone(),
                        additions: 0,
                        deletions: 0,
                        is_reviewed: self.is_fully_reviewed(reviewed),
                    });
                }
                if name == "root" || *is_expanded {
                    let mut sorted_children = children.clone();
                    sorted_children.sort_by(|a, b| {
                        let a_is_dir = matches!(a, DiffTreeNode::Directory { .. });
                        let b_is_dir = matches!(b, DiffTreeNode::Directory { .. });
                        b_is_dir.cmp(&a_is_dir).then_with(|| a.name().cmp(b.name()))
                    });
                    for child in sorted_children {
                        child.flatten_ex(
                            if name == "root" { 0 } else { depth + 1 },
                            &path_id,
                            reviewed,
                            hide_reviewed,
                            out,
                        );
                    }
                }
            }
            DiffTreeNode::File {
                name,
                file_path,
                old_file_path,
                is_new_file,
                is_deleted_file,
                line_idx,
                additions,
                deletions,
            } => {
                let is_reviewed = reviewed.contains(file_path);
                if hide_reviewed && is_reviewed {
                    return;
                }
                let path_id = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                out.push(FlatDiffTreeNode {
                    name: name.clone(),
                    depth,
                    is_dir: false,
                    is_expanded: false,
                    file_path: Some(file_path.clone()),
                    old_file_path: old_file_path.clone(),
                    is_new_file: *is_new_file,
                    is_deleted_file: *is_deleted_file,
                    line_idx: Some(*line_idx),
                    path_id,
                    additions: *additions,
                    deletions: *deletions,
                    is_reviewed,
                });
            }
        }
    }

    /// Collects the paths of every file at or below this node.
    pub fn collect_file_paths(&self, out: &mut Vec<String>) {
        match self {
            DiffTreeNode::Directory { children, .. } => {
                for child in children {
                    child.collect_file_paths(out);
                }
            }
            DiffTreeNode::File { file_path, .. } => out.push(file_path.clone()),
        }
    }

    /// True when at least one file at or below this node is not reviewed.
    /// An empty directory counts as having nothing left to review.
    fn has_unreviewed_file(&self, reviewed: &HashSet<String>) -> bool {
        match self {
            DiffTreeNode::Directory { children, .. } => {
                children.iter().any(|c| c.has_unreviewed_file(reviewed))
            }
            DiffTreeNode::File { file_path, .. } => !reviewed.contains(file_path),
        }
    }

    /// True when this node holds at least one file and all of them are reviewed.
    fn is_fully_reviewed(&self, reviewed: &HashSet<String>) -> bool {
        match self {
            DiffTreeNode::Directory { children, .. } => {
                let mut has_file = false;
                for child in children {
                    match child {
                        DiffTreeNode::File { file_path, .. } => {
                            has_file = true;
                            if !reviewed.contains(file_path) {
                                return false;
                            }
                        }
                        DiffTreeNode::Directory { .. } => {
                            let mut paths = Vec::new();
                            child.collect_file_paths(&mut paths);
                            if !paths.is_empty() {
                                has_file = true;
                                if paths.iter().any(|p| !reviewed.contains(p)) {
                                    return false;
                                }
                            }
                        }
                    }
                }
                has_file
            }
            DiffTreeNode::File { file_path, .. } => reviewed.contains(file_path),
        }
    }

    /// Folds directories that just became fully reviewed, and unfolds those that
    /// stopped being fully reviewed, cascading up through parents. Only
    /// *transitions* between the two review sets are acted on, so a reviewed
    /// directory the user reopened by hand stays open until its state changes.
    fn sync_expansion_to_review(&mut self, before: &HashSet<String>, after: &HashSet<String>) {
        if !matches!(self, DiffTreeNode::Directory { .. }) {
            return;
        }
        let was_reviewed = self.is_fully_reviewed(before);
        let is_reviewed = self.is_fully_reviewed(after);
        if let DiffTreeNode::Directory {
            children,
            is_expanded,
            ..
        } = self
        {
            for child in children.iter_mut() {
                child.sync_expansion_to_review(before, after);
            }
            if is_reviewed && !was_reviewed {
                *is_expanded = false;
            } else if was_reviewed && !is_reviewed {
                *is_expanded = true;
            }
        }
    }

    pub fn name(&self) -> &str {
        match self {
            DiffTreeNode::Directory { name, .. } => name,
            DiffTreeNode::File { name, .. } => name,
        }
    }

    pub fn toggle_expanded(&mut self, target_path_id: &str, current_prefix: &str) -> bool {
        if let DiffTreeNode::Directory {
            name,
            is_expanded,
            children,
        } = self
        {
            let path_id = if current_prefix.is_empty() {
                name.clone()
            } else {
                format!("{current_prefix}/{name}")
            };
            if path_id == target_path_id {
                *is_expanded = !*is_expanded;
                return true;
            }
            for child in children {
                if child.toggle_expanded(target_path_id, &path_id) {
                    return true;
                }
            }
        }
        false
    }

    /// Unfolds every directory on the way to `file_path`. Returns whether the
    /// file is at or below this node.
    fn expand_path_to(&mut self, file_path: &str) -> bool {
        match self {
            DiffTreeNode::File {
                file_path: path, ..
            } => path == file_path,
            DiffTreeNode::Directory {
                is_expanded,
                children,
                ..
            } => {
                let contains = children.iter_mut().any(|c| c.expand_path_to(file_path));
                if contains {
                    *is_expanded = true;
                }
                contains
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlatDiffTreeNode {
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub is_expanded: bool,
    pub file_path: Option<String>,
    pub old_file_path: Option<String>,
    pub is_new_file: bool,
    pub is_deleted_file: bool,
    pub line_idx: Option<usize>,
    pub path_id: String,
    pub additions: u32,
    pub deletions: u32,
    /// File marked as reviewed; on a directory, every file below it is reviewed.
    pub is_reviewed: bool,
}

#[derive(Clone, Debug)]
pub struct SideBySideLine {
    pub left: Option<DiffLine>,
    pub right: Option<DiffLine>,
    pub line_type: DiffLineType,
}

/// Whether a note's position points at this diff row. `left` carries the old
/// side and `right` the new side; unified rows pass the same line for both.
/// Callers holding a `DiffView` go through `DiffView::anchors_note`, which
/// knows when the old side cannot be compared.
fn note_position_anchors(
    position: &NotePosition,
    left: Option<&DiffLine>,
    right: Option<&DiffLine>,
) -> bool {
    let path_matches = left
        .is_some_and(|l| position.old_path.as_deref() == Some(l.file_path.as_str()))
        || right.is_some_and(|r| position.new_path.as_deref() == Some(r.file_path.as_str()));
    let new_line_matches = position.new_line.is_some()
        && right.and_then(|r| r.new_line_num).map(u64::from) == position.new_line;
    let old_line_matches = position.old_line.is_some()
        && left.and_then(|l| l.old_line_num).map(u64::from) == position.old_line;
    path_matches && (new_line_matches || old_line_matches)
}

/// The session's diff layout: picked from the diff pane width, or pinned by a layout key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DiffLayout {
    /// Side by side when the diff pane is wide enough, unified otherwise.
    #[default]
    Auto,
    SideBySide,
    Unified,
}

impl DiffLayout {
    /// Whether a diff pane `columns` wide shows its rows side by side.
    pub fn is_side_by_side(self, columns: u16) -> bool {
        match self {
            Self::Auto => crate::ui::compaction::fits_side_by_side_diff(columns),
            Self::SideBySide => true,
            Self::Unified => false,
        }
    }
}

/// The marks of one since-review range: reviewed files (path → fingerprint)
/// and reviewed hunks (path → hunk keys), as `DiffView` hands them out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SinceReviewMarks {
    pub files: HashMap<String, String>,
    pub hunks: HashMap<String, Vec<String>>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct DiffView {
    pub mr_iid: u64,
    pub project_path: String,
    pub raw_diff: String,
    pub all_lines: Vec<DiffLine>,
    pub lines: Vec<DiffLine>,
    pub cursor_idx: usize,
    pub hunks: Vec<usize>,
    pub scroll_offset: usize,
    pub file_tree_scroll_offset: usize,
    pub root_node: DiffTreeNode,
    pub visible_nodes: Vec<FlatDiffTreeNode>,
    pub selected_visible_idx: usize,
    pub focus_on_files: bool,
    pub selection_start: Option<usize>,
    pub selection_end: Option<usize>,
    pub side_by_side: bool,
    pub side_by_side_lines: Vec<SideBySideLine>,
    /// Unified row the cursor left when the view last went side by side. A row
    /// pairing a removal with an addition shows two unified lines, so the row
    /// alone cannot say which one to return to.
    unified_cursor_before_split: Option<usize>,
    pub viewport_height: usize,
    pub search_query: String,
    pub search_matches: Vec<usize>,
    pub search_cursor: usize,
    pub search_active: bool,
    pub file_tree_visible: bool,
    /// Cells the line-number column needs, so the separator after it lands in
    /// the same column on every row. Derived from the widest line number in the
    /// diff, never below [`MIN_LINE_NUMBER_WIDTH`].
    pub line_number_width: usize,
    /// Paths of files the user marked as reviewed (`m`), persisted per MR/PR in
    /// the project cache.
    pub reviewed_files: HashSet<String>,
    /// Fingerprint of each file's diff text. A cached mark only survives a
    /// re-fetch while the file's fingerprint still matches the reviewed one.
    pub file_fingerprints: HashMap<String, String>,
    /// Files reviewed in an earlier version that changed since — a local mark
    /// whose fingerprint no longer matches, or GitHub's `DISMISSED` state.
    /// They count as unreviewed.
    pub changed_since_review: HashSet<String>,
    /// The mismatching local marks, kept with the reviewed version's
    /// fingerprint so the indicator survives re-fetches until the file is
    /// toggled.
    stale_marks: HashMap<String, String>,
    /// GraphQL node id of the pull request, set once GitHub's viewed state
    /// loaded; it keys the session's `App::viewed_syncs` entry.
    pub pull_request_id: Option<String>,
    /// Filter reviewed files out of the tree (`M`).
    pub hide_reviewed: bool,
    /// Each hunk header, by its file path and header text, mapped to the key
    /// its reviewed mark is stored under (see `hunk_keys`).
    hunk_keys: HashMap<(String, String), String>,
    /// Hunks marked as reviewed (`H`): file path to hunk keys, persisted per
    /// MR/PR in the project cache.
    pub reviewed_hunks: HashMap<String, HashSet<String>>,
    /// Files whose hunks the diff pane folds into one placeholder row.
    pub folded_files: HashSet<String>,
    /// Set when the diff shows only what changed since the viewer's last
    /// review instead of the whole MR/PR.
    pub since_review: Option<crate::domain::review::ReviewedRange>,
    /// On a since-review diff, the new-side line numbers of the whole MR/PR
    /// diff by file path. The hosts only accept comments on those, and a rebase
    /// or a revert can bring lines into the range that the whole diff lacks.
    pub whole_diff_new_lines: Option<HashMap<String, HashSet<u32>>>,
}

/// Narrowest line-number column, and what any diff under 10 000 lines gets —
/// the width the gutter always had before it was computed at all.
pub const MIN_LINE_NUMBER_WIDTH: usize = 4;

/// Cells needed to print the widest line number in `lines` without pushing the
/// separator that follows it out of column.
///
/// `{:>4}` is a *minimum* width, so a five-digit number silently took a fifth
/// cell and shifted the separator and the whole content of that row one column
/// right of its neighbours. Any diff touching a large file — a generated
/// OpenAPI spec, a lockfile — is full of such rows.
fn line_number_width(lines: &[DiffLine]) -> usize {
    lines
        .iter()
        .flat_map(|line| [line.old_line_num, line.new_line_num])
        .flatten()
        .max()
        .map_or(MIN_LINE_NUMBER_WIDTH, |widest| {
            MIN_LINE_NUMBER_WIDTH.max(widest.to_string().len())
        })
}

/// Columns per tab in the diff view. A literal tab occupies a single cell in
/// the rendered buffer, so a tab-indented file (Go, Makefiles) would otherwise
/// display with no indentation at all.
const DIFF_TAB_WIDTH: usize = 4;

/// Expands the tabs in one diff line, keeping its `+`/`-`/space marker.
///
/// The marker is part of the diff, not of the source line, so tab stops are
/// measured from the character after it. Counting the marker as column 0 would
/// make a single leading tab three spaces wide instead of four, and shift every
/// alignment tab on the line with it.
fn expand_diff_line_tabs(line: &str) -> String {
    match line.chars().next() {
        Some(marker @ ('+' | '-' | ' ')) => {
            let mut out = String::with_capacity(line.len());
            out.push(marker);
            out.push_str(&expand_tabs(&line[1..], DIFF_TAB_WIDTH));
            out
        }
        _ => expand_tabs(line, DIFF_TAB_WIDTH),
    }
}

impl DiffView {
    pub fn new(mr_iid: u64, project_path: String, raw_diff: String) -> Self {
        Self::parse(
            mr_iid,
            project_path,
            raw_diff,
            Some(DiffHighlighter::default()),
        )
    }

    /// Parses the diff without syntax highlighting or word marks, for callers
    /// that only read its structure (anchors, line numbers) and never render it.
    pub fn without_highlighting(mr_iid: u64, project_path: String, raw_diff: String) -> Self {
        Self::parse(mr_iid, project_path, raw_diff, None)
    }

    #[allow(clippy::too_many_lines)]
    fn parse(
        mr_iid: u64,
        project_path: String,
        raw_diff: String,
        mut highlighter: Option<DiffHighlighter>,
    ) -> Self {
        // Expand tabs once, here: everything downstream — the stored line
        // content, the syntect highlighting computed from it, the search's
        // fuzzy match indices, the side-by-side pairs — is derived from these
        // strings, so expanding at the single point where they are produced
        // keeps all of them agreeing on where a character sits. Fingerprints
        // hash the raw lines instead: a push that only swaps a tab for spaces,
        // or flips CRLF and LF, still changes the file.
        let stripped_diff = strip_ansi_escapes(&raw_diff);
        let mut raw_lines: Vec<&str> = stripped_diff.split_terminator('\n').collect();
        if raw_lines
            .last()
            .is_some_and(|line| line.trim_end_matches('\r').is_empty())
        {
            raw_lines.pop();
        }
        let expanded_lines: Vec<String> = raw_lines
            .iter()
            .map(|line| expand_diff_line_tabs(line.strip_suffix('\r').unwrap_or(line)))
            .collect();
        let mut all_lines = Vec::new();
        let mut current_file = String::new();
        let mut old_line_num = None;
        let mut new_line_num = None;
        let mut files: Vec<(String, Option<String>, bool, bool, usize)> = Vec::new();
        let mut change_counts: std::collections::HashMap<String, (u32, u32)> =
            std::collections::HashMap::new();

        // State tracking for renames
        let mut rename_from: Option<String> = None;
        let mut rename_to: Option<String> = None;

        struct DiffChunkMeta {
            new_path: Option<String>,
            is_new_file: bool,
            is_deleted_file: bool,
        }
        let mut chunk_meta: Option<DiffChunkMeta> = None;
        // Lines still owed by the current hunk. While any are owed, a line is
        // hunk content whatever it looks like: a removed `-- comment` reads
        // `--- comment` and must not be taken for a file header. A hunk ends
        // early at `diff --git`, or at a `---`/`+++`/`@@` run, which content
        // cannot produce (no content line starts with `@@`) but a diff with
        // short hunks and no `diff --git` lines (`glab mr diff`) can.
        let mut hunk_old_left: u32 = 0;
        let mut hunk_new_left: u32 = 0;

        enum Row {
            FileStart,
            Meta,
            HunkHeader,
            Addition,
            Deletion,
            Context,
        }

        let diff_lines: Vec<&str> = expanded_lines.iter().map(String::as_str).collect();
        for (index, &line) in diff_lines.iter().enumerate() {
            let starts_file = line.starts_with("diff --git ")
                || (line.starts_with("--- ")
                    && diff_lines
                        .get(index + 1)
                        .is_some_and(|l| l.starts_with("+++ "))
                    && diff_lines
                        .get(index + 2)
                        .is_some_and(|l| l.starts_with("@@ ")));
            if starts_file {
                hunk_old_left = 0;
                hunk_new_left = 0;
            }
            let in_hunk_body = hunk_old_left > 0 || hunk_new_left > 0;

            // --- File header detection ---
            let mut detected_file: Option<String> = None;

            if in_hunk_body {
                // Hunk content never names a file.
            } else if let Some(rest) = line.strip_prefix("diff --git ") {
                chunk_meta = None;
                rename_from = None;
                rename_to = None;
                if let Some((a_path, b_path)) = parse_diff_git_paths(rest) {
                    if a_path != b_path {
                        rename_from = Some(a_path);
                        rename_to = Some(b_path.clone());
                    }
                    detected_file = Some(b_path);
                }
            } else if let Some(rest) = line.strip_prefix("rename from ") {
                rename_from = Some(unquote_git_path(rest));
                chunk_meta = Some(DiffChunkMeta {
                    new_path: chunk_meta
                        .as_ref()
                        .and_then(|m| m.new_path.clone())
                        .or_else(|| rename_to.clone()),
                    is_new_file: false,
                    is_deleted_file: false,
                });
            } else if let Some(rest) = line.strip_prefix("rename to ") {
                rename_to = Some(unquote_git_path(rest));
                let new_path = rename_to.clone();
                if let Some(new) = &new_path {
                    current_file = new.clone();
                    let already_exists = files.iter().any(|(f, _, _, _, _)| f == new);
                    if !already_exists {
                        files.push((
                            new.clone(),
                            rename_from.clone(),
                            false,
                            false,
                            all_lines.len(),
                        ));
                    }
                }
                chunk_meta = Some(DiffChunkMeta {
                    new_path,
                    is_new_file: false,
                    is_deleted_file: false,
                });
            } else if line.starts_with("new file mode ") {
                chunk_meta = Some(DiffChunkMeta {
                    new_path: rename_to.clone(),
                    is_new_file: true,
                    is_deleted_file: false,
                });
            } else if line.starts_with("deleted file mode ") {
                chunk_meta = Some(DiffChunkMeta {
                    new_path: None,
                    is_new_file: false,
                    is_deleted_file: true,
                });
            } else if let Some(rest) = line.strip_prefix("--- ") {
                if let Some(cleaned_path) = parse_patch_header_path(rest, "a/") {
                    // Don't override current_file with old path during renames
                    if rename_from.as_deref() != Some(cleaned_path.as_str()) {
                        detected_file = Some(cleaned_path);
                    }
                }
            } else if let Some(rest) = line.strip_prefix("+++ ")
                && let Some(cleaned_path) = parse_patch_header_path(rest, "b/")
            {
                detected_file = Some(cleaned_path.clone());
                // Grow chunk_meta new_path if we don't have it yet
                if chunk_meta.as_ref().is_none_or(|m| m.new_path.is_none()) {
                    chunk_meta = Some(DiffChunkMeta {
                        new_path: Some(cleaned_path),
                        is_new_file: chunk_meta.as_ref().is_some_and(|m| m.is_new_file),
                        is_deleted_file: chunk_meta.as_ref().is_some_and(|m| m.is_deleted_file),
                    });
                }
            }

            if let Some(fp) = &detected_file {
                current_file = fp.clone();
                let is_new = chunk_meta.as_ref().is_some_and(|m| m.is_new_file);
                let is_del = chunk_meta.as_ref().is_some_and(|m| m.is_deleted_file);
                let old_path = rename_from.clone();
                if let Some(existing) = files.iter_mut().find(|(f, _, _, _, _)| f == fp) {
                    if old_path.is_some() {
                        existing.1 = old_path;
                    }
                    if is_new {
                        existing.2 = true;
                    }
                    if is_del {
                        existing.3 = true;
                    }
                } else {
                    files.push((fp.clone(), old_path, is_new, is_del, all_lines.len()));
                }
            }

            // --- Line classification ---
            let row = match line.as_bytes().first() {
                Some(b'+') if in_hunk_body => Row::Addition,
                Some(b'-') if in_hunk_body => Row::Deletion,
                Some(b' ') | None if in_hunk_body => Row::Context,
                // `\ No newline at end of file` annotates the previous line;
                // it is not a line of either file.
                Some(b'\\') => Row::Meta,
                _ if line.starts_with("diff --git ") => Row::FileStart,
                _ if DIFF_HEADER_PREFIXES.iter().any(|p| line.starts_with(p)) => Row::Meta,
                _ if line.starts_with("@@ ") => Row::HunkHeader,
                Some(b'+') => Row::Addition,
                Some(b'-') => Row::Deletion,
                _ => Row::Context,
            };
            let (line_type, line_old, line_new, highlighted) = match row {
                Row::FileStart => {
                    old_line_num = None;
                    new_line_num = None;
                    (DiffLineType::Meta, None, None, None)
                }
                Row::Meta => (DiffLineType::Meta, None, None, None),
                Row::HunkHeader => {
                    if let Some(highlighter) = highlighter.as_mut() {
                        highlighter.start_hunk();
                    }
                    let range = parse_hunk_header(line);
                    old_line_num = range.map(|r| r.old_start);
                    new_line_num = range.map(|r| r.new_start);
                    hunk_old_left = range.map_or(0, |r| r.old_count);
                    hunk_new_left = range.map_or(0, |r| r.new_count);
                    (DiffLineType::HunkHeader, None, None, None)
                }
                Row::Addition => {
                    let line_new = new_line_num;
                    new_line_num = new_line_num.map(|n| n + 1);
                    hunk_new_left = hunk_new_left.saturating_sub(1);
                    change_counts
                        .entry(current_file.clone())
                        .or_insert((0, 0))
                        .1 += 1;
                    let highlighted = highlighter.as_mut().and_then(|h| {
                        h.highlight_row(
                            &current_file,
                            DiffSide::New,
                            strip_diff_marker(line),
                            line_new,
                        )
                    });
                    (DiffLineType::Addition, None, line_new, highlighted)
                }
                Row::Deletion => {
                    let line_old = old_line_num;
                    old_line_num = old_line_num.map(|n| n + 1);
                    hunk_old_left = hunk_old_left.saturating_sub(1);
                    change_counts
                        .entry(current_file.clone())
                        .or_insert((0, 0))
                        .0 += 1;
                    let highlighted = highlighter.as_mut().and_then(|h| {
                        h.highlight_row(
                            &current_file,
                            DiffSide::Old,
                            strip_diff_marker(line),
                            line_old,
                        )
                    });
                    (DiffLineType::Deletion, line_old, None, highlighted)
                }
                Row::Context => {
                    let (line_old, line_new) = (old_line_num, new_line_num);
                    old_line_num = old_line_num.map(|n| n + 1);
                    new_line_num = new_line_num.map(|n| n + 1);
                    hunk_old_left = hunk_old_left.saturating_sub(1);
                    hunk_new_left = hunk_new_left.saturating_sub(1);
                    let highlighted = highlighter.as_mut().and_then(|h| {
                        h.highlight_row(
                            &current_file,
                            DiffSide::Both,
                            strip_diff_marker(line),
                            line_new,
                        )
                    });
                    (DiffLineType::Normal, line_old, line_new, highlighted)
                }
            };
            all_lines.push(DiffLine {
                content: line.to_string(),
                line_type,
                file_path: current_file.clone(),
                old_line_num: line_old,
                new_line_num: line_new,
                syntax_highlighted: highlighted,
                changed_ranges: Vec::new(),
                fuzzy_indices: None,
            });
        }
        if highlighter.is_some() {
            mark_changed_words(&mut all_lines);
        }

        let mut root_node = DiffTreeNode::Directory {
            name: "root".to_string(),
            is_expanded: true,
            children: Vec::new(),
        };

        for (file_path, old_path, is_new, is_del, line_idx) in &files {
            let parts: Vec<&str> = file_path.split(['/', '\\']).collect();
            let counts = change_counts.get(file_path).copied().unwrap_or((0, 0));
            root_node.insert(
                &parts,
                &DiffFileEntry {
                    full_path: file_path,
                    old_path: old_path.as_deref(),
                    is_new_file: *is_new,
                    is_deleted_file: *is_del,
                    additions: counts.1,
                    deletions: counts.0,
                    line_idx: *line_idx,
                },
            );
        }

        // Propagate counts up to directory nodes
        Self::compute_dir_counts(&mut root_node);

        let mut visible_nodes = Vec::new();
        root_node.flatten(0, "", &mut visible_nodes);

        // Copy directory counts to flat dir nodes
        Self::copy_dir_counts_to_flat(&root_node, &mut visible_nodes);

        let number_width = line_number_width(&all_lines);

        let mut fingerprints: HashMap<&str, Fingerprint> = HashMap::new();
        for (line, raw) in all_lines.iter().zip(&raw_lines) {
            if !line.file_path.is_empty() {
                fingerprints
                    .entry(line.file_path.as_str())
                    .or_default()
                    .update(raw);
            }
        }
        let file_fingerprints = fingerprints
            .into_iter()
            .map(|(path, fingerprint)| (path.to_string(), fingerprint.finish()))
            .collect();
        let hunk_keys = hunk_keys(&all_lines, &raw_lines);

        let mut view = Self {
            mr_iid,
            project_path,
            raw_diff,
            all_lines,
            lines: Vec::new(),
            cursor_idx: 0,
            hunks: Vec::new(),
            scroll_offset: 0,
            file_tree_scroll_offset: 0,
            root_node,
            visible_nodes,
            selected_visible_idx: 0,
            focus_on_files: true,
            selection_start: None,
            selection_end: None,
            side_by_side: false,
            side_by_side_lines: Vec::new(),
            unified_cursor_before_split: None,
            viewport_height: 15,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_cursor: 0,
            search_active: false,
            file_tree_visible: true,
            line_number_width: number_width,
            reviewed_files: HashSet::new(),
            file_fingerprints,
            changed_since_review: HashSet::new(),
            stale_marks: HashMap::new(),
            pull_request_id: None,
            hide_reviewed: false,
            hunk_keys,
            reviewed_hunks: HashMap::new(),
            folded_files: HashSet::new(),
            since_review: None,
            whole_diff_new_lines: None,
        };

        view.update_active_lines();
        view
    }

    /// Seeds the review state and the hide-reviewed filter, then rebuilds the
    /// tree around them.
    ///
    /// `saved` maps each locally reviewed path to the fingerprint of the
    /// version reviewed; a mark whose file changed since comes back
    /// unreviewed, flagged in `changed_since_review`. `server`, GitHub's
    /// viewed state when synced, replaces the local marks altogether. Paths no
    /// longer in the diff are dropped either way.
    pub fn restore_review_state(
        &mut self,
        saved: &HashMap<String, String>,
        server: Option<PrViewedFiles>,
        hide_reviewed: bool,
    ) {
        self.reviewed_files.clear();
        self.changed_since_review.clear();
        self.stale_marks.clear();
        self.pull_request_id = None;
        match server {
            Some(server) => {
                for (path, state) in server.files {
                    if !self.file_fingerprints.contains_key(&path) {
                        continue;
                    }
                    match state {
                        FileViewedState::Viewed => {
                            self.reviewed_files.insert(path);
                        }
                        FileViewedState::Dismissed => {
                            self.changed_since_review.insert(path);
                        }
                        FileViewedState::Unviewed => {}
                    }
                }
                self.pull_request_id = Some(server.pull_request_id);
            }
            None => {
                for (path, reviewed_fingerprint) in saved {
                    match self.file_fingerprints.get(path) {
                        Some(current) if current == reviewed_fingerprint => {
                            self.reviewed_files.insert(path.clone());
                        }
                        Some(_) => {
                            self.changed_since_review.insert(path.clone());
                            self.stale_marks
                                .insert(path.clone(), reviewed_fingerprint.clone());
                        }
                        None => {}
                    }
                }
            }
        }
        self.hide_reviewed = hide_reviewed;
        // Directories already fully reviewed on a previous pass open folded.
        self.root_node
            .sync_expansion_to_review(&HashSet::new(), &self.reviewed_files);
        self.rebuild_visible_nodes_keep_position();
    }

    /// The marks to persist: each reviewed file with its current fingerprint,
    /// plus the marks that went stale, with the fingerprint they were made on.
    pub fn review_marks(&self) -> HashMap<String, String> {
        let mut marks = self.stale_marks.clone();
        for path in &self.reviewed_files {
            if let Some(fingerprint) = self.file_fingerprints.get(path) {
                marks.insert(path.clone(), fingerprint.clone());
            }
        }
        marks
    }

    /// Marks for `paths` as if they had been reviewed on this exact diff.
    #[cfg(test)]
    pub(crate) fn marks_on_this_diff(&self, paths: &[&str]) -> HashMap<String, String> {
        paths
            .iter()
            .map(|path| {
                let fingerprint = self.file_fingerprints.get(*path).cloned();
                (path.to_string(), fingerprint.unwrap_or_default())
            })
            .collect()
    }

    /// Forces the reviewed state of the given files (sync results); returns how
    /// many actually changed. A file forced to reviewed loses its "changed
    /// since review" flag, as a toggle does. One forced back to unreviewed (a
    /// failed sync) keeps whatever flag the server state gave it.
    pub fn apply_review_corrections(&mut self, corrections: &[(String, bool)]) -> usize {
        let before = self.reviewed_files.clone();
        for (path, reviewed) in corrections {
            if !self.file_fingerprints.contains_key(path) {
                continue;
            }
            if *reviewed {
                self.reviewed_files.insert(path.clone());
                self.changed_since_review.remove(path);
                self.stale_marks.remove(path);
            } else {
                self.reviewed_files.remove(path);
            }
        }
        let changed = before.symmetric_difference(&self.reviewed_files).count();
        if changed > 0 {
            self.root_node
                .sync_expansion_to_review(&before, &self.reviewed_files);
            self.rebuild_visible_nodes_keep_position();
        }
        changed
    }

    /// Files covered by the current tree selection: the selected file itself, or
    /// every file below the selected directory.
    pub fn selected_file_paths(&self) -> Vec<String> {
        let Some(node) = self.visible_nodes.get(self.selected_visible_idx) else {
            return Vec::new();
        };
        if !node.is_dir {
            return node.file_path.clone().into_iter().collect();
        }
        let rel_path = node.path_id.strip_prefix("root/").unwrap_or(&node.path_id);
        let prefix1 = format!("{rel_path}/");
        let prefix2 = format!("{rel_path}\\");
        let mut paths = Vec::new();
        self.root_node.collect_file_paths(&mut paths);
        paths.retain(|p| p.starts_with(&prefix1) || p.starts_with(&prefix2));
        paths
    }

    /// Marks or unmarks the current selection. A directory flips as a whole:
    /// fully reviewed → unmark everything, otherwise mark everything. Either
    /// way the files lose their "changed since review" flag.
    /// Returns the affected file count and the new state.
    pub fn toggle_reviewed(&mut self) -> Option<(usize, bool)> {
        let paths = self.selected_file_paths();
        if paths.is_empty() {
            return None;
        }
        let mark = !paths.iter().all(|p| self.reviewed_files.contains(p));
        let before = self.reviewed_files.clone();
        for path in &paths {
            if mark {
                self.reviewed_files.insert(path.clone());
            } else {
                self.reviewed_files.remove(path);
            }
            self.changed_since_review.remove(path);
            self.stale_marks.remove(path);
        }
        self.root_node
            .sync_expansion_to_review(&before, &self.reviewed_files);
        self.rebuild_visible_nodes_keep_position();
        Some((paths.len(), mark))
    }

    /// Toggles the "hide reviewed files" tree filter.
    pub fn toggle_hide_reviewed(&mut self) -> bool {
        self.hide_reviewed = !self.hide_reviewed;
        self.rebuild_visible_nodes_keep_position();
        self.hide_reviewed
    }

    /// Whether review marks made on this diff are saved and synced. Marks
    /// made on a since-last-review diff stay in the session: its fingerprints
    /// describe the commits since the review, not the files of the MR/PR.
    pub fn persists_review_marks(&self) -> bool {
        self.since_review.is_none()
    }

    /// The hunk the active row `idx` belongs to, as (file path, hunk key):
    /// the nearest hunk header at or above it in the same file.
    fn hunk_at(&self, idx: usize) -> Option<(String, String)> {
        for row in (0..=idx).rev() {
            let line = self.layout_line(row)?;
            match line.line_type {
                DiffLineType::HunkHeader => {
                    let key = self
                        .hunk_keys
                        .get(&(line.file_path.clone(), line.content.clone()))?;
                    return Some((line.file_path.clone(), key.clone()));
                }
                DiffLineType::Meta if !is_missing_newline_note(line) => return None,
                _ => {}
            }
        }
        None
    }

    /// Whether `header` is the header row of a hunk marked as reviewed.
    pub fn is_hunk_header_reviewed(&self, header: &DiffLine) -> bool {
        header.line_type == DiffLineType::HunkHeader
            && self
                .hunk_keys
                .get(&(header.file_path.clone(), header.content.clone()))
                .is_some_and(|key| {
                    self.reviewed_hunks
                        .get(&header.file_path)
                        .is_some_and(|keys| keys.contains(key))
                })
    }

    /// Marks or unmarks the hunk under the diff cursor.
    pub fn toggle_hunk_reviewed(&mut self) -> Option<HunkReviewToggle> {
        let (file_path, key) = self.hunk_at(self.cursor_idx)?;
        let keys = self.reviewed_hunks.entry(file_path.clone()).or_default();
        let is_reviewed = !keys.remove(&key);
        if is_reviewed {
            keys.insert(key);
        }
        let reviewed_in_file = keys.len();
        if keys.is_empty() {
            self.reviewed_hunks.remove(&file_path);
        }
        let hunks_in_file = self
            .hunk_keys
            .keys()
            .filter(|(path, _)| *path == file_path)
            .count();
        Some(HunkReviewToggle {
            file_path,
            is_reviewed,
            reviewed_in_file,
            hunks_in_file,
        })
    }

    /// The hunk marks to persist, each file's keys sorted.
    pub fn hunk_marks(&self) -> HashMap<String, Vec<String>> {
        self.reviewed_hunks
            .iter()
            .map(|(path, keys)| {
                let mut keys: Vec<String> = keys.iter().cloned().collect();
                keys.sort();
                (path.clone(), keys)
            })
            .collect()
    }

    /// Seeds the hunk marks from `saved`, keeping only hunks still in the
    /// diff unchanged: a hunk whose lines changed has a new key.
    pub fn restore_hunk_marks(&mut self, saved: &HashMap<String, Vec<String>>) {
        self.reviewed_hunks.clear();
        for ((path, _), key) in &self.hunk_keys {
            if saved.get(path).is_some_and(|keys| keys.contains(key)) {
                self.reviewed_hunks
                    .entry(path.clone())
                    .or_default()
                    .insert(key.clone());
            }
        }
    }

    /// Folds every file `patterns` match, unless `overrides` holds the
    /// session's own choice for it, then rebuilds the diff pane.
    pub fn fold_matching(&mut self, patterns: &[String], overrides: &HashMap<String, bool>) {
        let mut paths = Vec::new();
        self.root_node.collect_file_paths(&mut paths);
        self.folded_files = paths
            .into_iter()
            .filter(|path| {
                overrides
                    .get(path)
                    .copied()
                    .unwrap_or_else(|| crate::path_glob::matches_any(patterns, path))
            })
            .collect();
        self.update_active_lines();
    }

    /// Folds or unfolds the files of the current tree selection: all of them
    /// fold unless they all are folded already. Returns the affected paths and
    /// whether they are folded now.
    pub fn toggle_fold(&mut self) -> Option<(Vec<String>, bool)> {
        let paths = self.selected_file_paths();
        if paths.is_empty() {
            return None;
        }
        let fold = !paths.iter().all(|path| self.folded_files.contains(path));
        for path in &paths {
            if fold {
                self.folded_files.insert(path.clone());
            } else {
                self.folded_files.remove(path);
            }
        }
        self.selection_start = None;
        self.selection_end = None;
        self.update_active_lines();
        Some((paths, fold))
    }

    /// `lines` with the hunks of every folded file replaced by one
    /// placeholder row after the file's header rows.
    fn fold_lines(&self, lines: Vec<DiffLine>) -> Vec<DiffLine> {
        if self.folded_files.is_empty() {
            return lines;
        }
        let mut out = Vec::with_capacity(lines.len());
        let mut folding: Option<(String, usize)> = None;
        for line in lines {
            if folding
                .as_ref()
                .is_some_and(|(path, _)| *path != line.file_path)
                && let Some((path, changed)) = folding.take()
            {
                out.push(folded_placeholder(path, changed));
            }
            let is_file_header =
                line.line_type == DiffLineType::Meta && !is_missing_newline_note(&line);
            if is_file_header || !self.folded_files.contains(&line.file_path) {
                out.push(line);
                continue;
            }
            let (_, changed) = folding.get_or_insert_with(|| (line.file_path.clone(), 0));
            if matches!(
                line.line_type,
                DiffLineType::Addition | DiffLineType::Deletion
            ) {
                *changed += 1;
            }
        }
        if let Some((path, changed)) = folding {
            out.push(folded_placeholder(path, changed));
        }
        out
    }

    /// (reviewed, total) file counts for the whole diff, ignoring the filter.
    pub fn review_progress(&self) -> (usize, usize) {
        let mut paths = Vec::new();
        self.root_node.collect_file_paths(&mut paths);
        let reviewed = paths
            .iter()
            .filter(|p| self.reviewed_files.contains(*p))
            .count();
        (reviewed, paths.len())
    }

    /// Whether a note's position points at this row of the diff. A since-review
    /// diff numbers its old side against the reviewed commit while notes number
    /// theirs against the MR/PR base, so there only the new side can anchor and
    /// a note on a removed line counts as outdated.
    pub fn anchors_note(
        &self,
        position: &NotePosition,
        left: Option<&DiffLine>,
        right: Option<&DiffLine>,
    ) -> bool {
        let left = left.filter(|_| self.since_review.is_none());
        note_position_anchors(position, left, right)
    }

    /// Whether the note's anchor line exists anywhere in the diff, regardless
    /// of which file the tree currently shows.
    pub fn contains_anchor(&self, position: &NotePosition) -> bool {
        self.all_lines
            .iter()
            .any(|line| self.anchors_note(position, Some(line), Some(line)))
    }

    /// Whether every line the draft is anchored to is still in the diff and,
    /// on a since-review diff, also in the whole MR/PR diff.
    pub fn contains_draft_anchor(&self, draft: &DraftComment) -> bool {
        draft
            .anchor_positions()
            .all(|position| self.contains_anchor(&position))
            && self.is_in_whole_diff(draft)
    }

    /// Whether the host can anchor a comment like `draft`: always on a whole
    /// diff, and on a since-review diff only when every line it names is a
    /// new-side line of the whole MR/PR diff.
    pub fn is_in_whole_diff(&self, draft: &DraftComment) -> bool {
        let Some(lines_by_path) = &self.whole_diff_new_lines else {
            return true;
        };
        let Some(lines) = lines_by_path.get(&draft.file_path) else {
            return false;
        };
        let Some(start) = draft.line_num else {
            return false;
        };
        let end = draft.end_line_num.unwrap_or(start);
        (start.min(end)..=start.max(end)).all(|line| lines.contains(&line))
    }

    /// The new-side line numbers of a whole MR/PR diff by file path, for
    /// `whole_diff_new_lines`.
    pub fn new_side_lines(raw_diff: String) -> HashMap<String, HashSet<u32>> {
        let mut lines_by_path: HashMap<String, HashSet<u32>> = HashMap::new();
        for line in Self::without_highlighting(0, String::new(), raw_diff).all_lines {
            if let Some(new_line) = line.new_line_num {
                lines_by_path
                    .entry(line.file_path)
                    .or_default()
                    .insert(new_line);
            }
        }
        lines_by_path
    }

    /// Opens the anchor's file and puts the diff cursor on the anchor line, or
    /// on the file's first row when that line is no longer in the diff. A file
    /// out of reach in the tree is revealed first: its folded parent
    /// directories are unfolded and, when the reviewed filter hides it, the
    /// filter is turned off. Returns the file it opened, which it leaves
    /// unfolded, or `None` when the file is not in the diff.
    pub fn jump_to_anchor(&mut self, position: &NotePosition) -> Option<String> {
        let file_path = [position.new_path.as_deref(), position.old_path.as_deref()]
            .into_iter()
            .flatten()
            .find(|path| self.all_lines.iter().any(|l| l.file_path == *path))
            .map(str::to_string)?;

        self.reveal_file_in_tree(&file_path);
        self.update_active_lines();

        let row = if self.side_by_side {
            self.side_by_side_lines
                .iter()
                .position(|s| self.anchors_note(position, s.left.as_ref(), s.right.as_ref()))
                .or_else(|| {
                    self.side_by_side_lines.iter().position(|s| {
                        s.right
                            .as_ref()
                            .or(s.left.as_ref())
                            .is_some_and(|l| l.file_path == file_path)
                    })
                })
        } else {
            self.lines
                .iter()
                .position(|l| self.anchors_note(position, Some(l), Some(l)))
                .or_else(|| self.lines.iter().position(|l| l.file_path == file_path))
        };

        self.cursor_idx = row.unwrap_or(0);
        self.scroll_offset = self.cursor_idx.saturating_sub(5);
        self.focus_on_files = false;
        self.selection_start = None;
        self.selection_end = None;
        Some(file_path)
    }

    /// Makes the file's tree row visible and selects it.
    fn reveal_file_in_tree(&mut self, file_path: &str) {
        if self.hide_reviewed && self.reviewed_files.contains(file_path) {
            self.hide_reviewed = false;
        }
        self.folded_files.remove(file_path);
        self.root_node.expand_path_to(file_path);
        self.rebuild_visible_nodes_keep_position();
        if let Some(idx) = self
            .visible_nodes
            .iter()
            .position(|n| n.file_path.as_deref() == Some(file_path))
        {
            self.selected_visible_idx = idx;
        }
    }

    /// Rebuilds the tree after a review-state change. Unlike
    /// `rebuild_visible_nodes`, a selection that got filtered out falls back to
    /// the node that took its place instead of jumping back to the top.
    fn rebuild_visible_nodes_keep_position(&mut self) {
        let old_path = self
            .visible_nodes
            .get(self.selected_visible_idx)
            .map(|n| n.path_id.clone());
        let old_idx = self.selected_visible_idx;

        let mut visible = Vec::new();
        self.root_node.flatten_ex(
            0,
            "",
            &self.reviewed_files,
            self.hide_reviewed,
            &mut visible,
        );
        Self::copy_dir_counts_to_flat(&self.root_node, &mut visible);
        self.visible_nodes = visible;

        if self.visible_nodes.is_empty() {
            self.selected_visible_idx = 0;
            self.file_tree_scroll_offset = 0;
            self.cursor_idx = 0;
            self.scroll_offset = 0;
            self.update_active_lines();
            return;
        }

        if let Some(pos) = old_path
            .as_deref()
            .and_then(|p| self.visible_nodes.iter().position(|n| n.path_id == p))
        {
            self.selected_visible_idx = pos;
            self.update_active_lines();
            return;
        }

        // The selection is gone: it either folded into a parent that just became
        // fully reviewed, or the filter hid it. Follow the fold onto that parent
        // when there is one; otherwise hold the cursor slot so the next pending
        // file slides under it.
        let ancestor = old_path.as_deref().and_then(|old| {
            let mut path = old;
            while let Some((parent, _)) = path.rsplit_once('/') {
                if let Some(pos) = self
                    .visible_nodes
                    .iter()
                    .position(|n| n.path_id == parent && n.is_dir && !n.is_expanded)
                {
                    return Some(pos);
                }
                path = parent;
            }
            None
        });
        self.selected_visible_idx = ancestor.unwrap_or(old_idx.min(self.visible_nodes.len() - 1));
        self.cursor_idx = 0;
        self.scroll_offset = 0;
        self.update_active_lines();
    }

    pub fn update_active_lines(&mut self) {
        let new_lines = if self.visible_nodes.is_empty() {
            self.all_lines.clone()
        } else {
            let selected_node = &self.visible_nodes[self.selected_visible_idx];
            let rel_path = if selected_node.path_id == "root" {
                ""
            } else {
                selected_node
                    .path_id
                    .strip_prefix("root/")
                    .unwrap_or(&selected_node.path_id)
            };

            if selected_node.is_dir {
                if rel_path.is_empty() {
                    self.all_lines.clone()
                } else {
                    let prefix1 = format!("{rel_path}/");
                    let prefix2 = format!("{rel_path}\\");
                    self.all_lines
                        .iter()
                        .filter(|line| {
                            line.file_path.starts_with(&prefix1)
                                || line.file_path.starts_with(&prefix2)
                                || line.file_path == rel_path
                        })
                        .cloned()
                        .collect()
                }
            } else if !rel_path.is_empty() {
                self.all_lines
                    .iter()
                    .filter(|line| line.file_path == rel_path)
                    .cloned()
                    .collect()
            } else {
                self.all_lines.clone()
            }
        };

        self.lines = self.fold_lines(new_lines);
        self.side_by_side_lines = build_side_by_side_lines(&self.lines);

        self.index_active_rows();
    }

    /// Clamps the cursor to the active layout's rows and rebuilds its hunk
    /// list and search matches: everything that depends on the layout once
    /// both row lists are built.
    fn index_active_rows(&mut self) {
        let active_len = if self.side_by_side {
            self.side_by_side_lines.len()
        } else {
            self.lines.len()
        };

        if self.cursor_idx >= active_len {
            self.cursor_idx = active_len.saturating_sub(1);
        }

        self.hunks = if self.side_by_side {
            self.side_by_side_lines
                .iter()
                .enumerate()
                .filter(|(_, l)| l.line_type == DiffLineType::HunkHeader)
                .map(|(i, _)| i)
                .collect()
        } else {
            self.lines
                .iter()
                .enumerate()
                .filter(|(_, l)| l.line_type == DiffLineType::HunkHeader)
                .map(|(i, _)| i)
                .collect()
        };

        // Rebuild search matches for the new active lines
        if !self.search_query.is_empty() {
            let query = self.search_query.clone();
            self.search(&query);
        }
    }

    /// Switches between side-by-side and unified rows, keeping the cursor on
    /// the same diff line. A line selection is dropped, since its row indices
    /// refer to the layout being left.
    pub fn set_side_by_side(&mut self, side_by_side: bool) {
        if self.side_by_side == side_by_side {
            return;
        }
        let old_cursor = self.cursor_idx;
        self.side_by_side = side_by_side;
        self.selection_start = None;
        self.selection_end = None;
        self.index_active_rows();

        let new_cursor = if side_by_side {
            self.unified_cursor_before_split = Some(old_cursor);
            self.side_by_side_row_of(old_cursor)
        } else {
            self.unified_cursor_before_split
                .take()
                .filter(|&line| self.side_by_side_row_of(line) == Some(old_cursor))
                .or_else(|| self.unified_line_of(old_cursor))
        };
        if let Some(new_cursor) = new_cursor {
            self.cursor_idx = new_cursor;
        }
        if let Some(position) = self
            .search_matches
            .iter()
            .position(|&m| m == self.cursor_idx)
        {
            self.search_cursor = position;
        }
        self.scroll_offset = self.cursor_idx.saturating_sub(5);
    }

    /// Moves the file-tree selection or the diff cursor `rows` down or up,
    /// stopping at the ends.
    pub fn move_by(&mut self, down: bool, rows: usize, extend_selection: bool) {
        if self.focus_on_files {
            if self.visible_nodes.is_empty() {
                return;
            }
            let old_idx = self.selected_visible_idx;
            self.selected_visible_idx = step_clamped(old_idx, self.visible_nodes.len(), down, rows);
            if self.selected_visible_idx != old_idx {
                self.cursor_idx = 0;
                self.scroll_offset = 0;
                self.file_tree_scroll_offset = 0;
                self.update_active_lines();
            }
        } else {
            let len = if self.side_by_side {
                self.side_by_side_lines.len()
            } else {
                self.lines.len()
            };
            if len == 0 {
                return;
            }
            let new_idx = step_clamped(self.cursor_idx, len, down, rows);
            if extend_selection {
                self.selection_end = Some(new_idx);
            }
            self.cursor_idx = new_idx;
            self.update_selected_file_from_cursor();
        }
    }

    pub fn update_selected_file_from_cursor(&mut self) {
        if self.visible_nodes.is_empty() {
            return;
        }
        let line_opt = if self.side_by_side {
            self.side_by_side_lines
                .get(self.cursor_idx)
                .and_then(|sline| sline.right.as_ref().or(sline.left.as_ref()).cloned())
        } else {
            self.lines.get(self.cursor_idx).cloned()
        };
        if let Some(line) = line_opt {
            let active_path = &line.file_path;
            if let Some(pos) = self.visible_nodes.iter().position(|node| {
                !node.is_dir
                    && node
                        .file_path
                        .as_ref()
                        .map(|p| p == active_path)
                        .unwrap_or(false)
            }) {
                self.selected_visible_idx = pos;
            }
        }
    }

    fn compute_dir_counts(node: &mut DiffTreeNode) -> (u32, u32) {
        match node {
            DiffTreeNode::Directory { children, .. } => {
                let mut total_adds = 0u32;
                let mut total_dels = 0u32;
                for child in children.iter_mut() {
                    let (a, d) = Self::compute_dir_counts(child);
                    total_adds += a;
                    total_dels += d;
                }
                (total_adds, total_dels)
            }
            DiffTreeNode::File {
                additions,
                deletions,
                ..
            } => (*additions, *deletions),
        }
    }

    fn compute_dir_counts_raw(node: &DiffTreeNode) -> (u32, u32) {
        match node {
            DiffTreeNode::Directory { children, .. } => {
                let mut total_adds = 0u32;
                let mut total_dels = 0u32;
                for child in children {
                    let (a, d) = Self::compute_dir_counts_raw(child);
                    total_adds += a;
                    total_dels += d;
                }
                (total_adds, total_dels)
            }
            DiffTreeNode::File {
                additions,
                deletions,
                ..
            } => (*additions, *deletions),
        }
    }

    fn copy_dir_counts_to_flat(root: &DiffTreeNode, flat: &mut [FlatDiffTreeNode]) {
        let mut stack: Vec<(&DiffTreeNode, String)> = vec![(root, String::new())];
        while let Some((node, prefix)) = stack.pop() {
            if let DiffTreeNode::Directory { name, children, .. } = node {
                let path_id = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                let (adds, dels) = Self::compute_dir_counts_raw(node);
                if let Some(fnode) = flat.iter_mut().find(|n| n.is_dir && n.path_id == path_id) {
                    fnode.additions = adds;
                    fnode.deletions = dels;
                }
                for child in children.iter().rev() {
                    stack.push((child, path_id.clone()));
                }
            }
        }
    }

    pub fn rebuild_visible_nodes(&mut self) {
        // Preserve selected file path so cursor doesn't jump on dir expand/collapse
        let old_file_path = self
            .visible_nodes
            .get(self.selected_visible_idx)
            .and_then(|n| n.file_path.clone().or_else(|| Some(n.path_id.clone())));

        let mut visible = Vec::new();
        self.root_node.flatten_ex(
            0,
            "",
            &self.reviewed_files,
            self.hide_reviewed,
            &mut visible,
        );
        Self::copy_dir_counts_to_flat(&self.root_node, &mut visible);
        self.visible_nodes = visible;

        if let Some(ref old_path) = old_file_path
            && let Some(pos) = self.visible_nodes.iter().position(|n| {
                n.file_path.as_deref() == Some(old_path.as_str()) || n.path_id == *old_path
            })
        {
            // Same file/dir still selected — keep scroll offset, try keep cursor
            self.selected_visible_idx = pos;
            self.update_active_lines();
            return;
        }
        // Selected node disappeared (e.g. collapsed directory) — reset
        self.selected_visible_idx = 0;
        self.file_tree_scroll_offset = 0;
        self.cursor_idx = 0;
        self.scroll_offset = 0;
        self.update_active_lines();
    }

    pub fn collapse_all(&mut self) {
        fn collapse_recursive(node: &mut DiffTreeNode) {
            if let DiffTreeNode::Directory {
                is_expanded,
                children,
                ..
            } = node
                && *is_expanded
            {
                *is_expanded = false;
                for child in children {
                    collapse_recursive(child);
                }
            }
        }
        collapse_recursive(&mut self.root_node);
        self.rebuild_visible_nodes();
    }

    pub fn expand_all(&mut self) {
        fn expand_recursive(node: &mut DiffTreeNode) {
            if let DiffTreeNode::Directory {
                is_expanded,
                children,
                ..
            } = node
            {
                *is_expanded = true;
                for child in children {
                    expand_recursive(child);
                }
            }
        }
        expand_recursive(&mut self.root_node);
        self.rebuild_visible_nodes();
    }

    /// Ranks the rows of the active layout against `query`: a side-by-side row
    /// matches once, with the better score of its two sides.
    pub fn search(&mut self, query: &str) {
        self.search_query = query.to_string();
        self.clear_fuzzy_indices();

        let matcher = &*FUZZY_MATCHER;
        let score = |line: &mut DiffLine| {
            let (score, indices) = matcher.fuzzy_indices(&line.content, query)?;
            line.fuzzy_indices = Some(indices);
            Some(score)
        };
        let mut scored: Vec<(i64, usize)> = if self.side_by_side {
            self.side_by_side_lines
                .iter_mut()
                .enumerate()
                .filter_map(|(i, row)| {
                    let left = row.left.as_mut().and_then(score);
                    let right = row.right.as_mut().and_then(score);
                    Some((left.max(right)?, i))
                })
                .collect()
        } else {
            self.lines
                .iter_mut()
                .enumerate()
                .filter_map(|(i, line)| Some((score(line)?, i)))
                .collect()
        };
        scored.sort_by_key(|(score, _)| -(*score));
        self.search_matches = scored.into_iter().map(|(_, i)| i).collect();
        self.search_cursor = 0;
        if let Some(&first_match) = self.search_matches.first() {
            self.cursor_idx = first_match;
            self.scroll_offset = self.cursor_idx.saturating_sub(5);
        }
    }

    pub fn search_next(&mut self) {
        if self.search_matches.is_empty() {
            return;
        }
        self.search_cursor = (self.search_cursor + 1) % self.search_matches.len();
        if let Some(&pos) = self.search_matches.get(self.search_cursor) {
            self.cursor_idx = pos;
            self.scroll_offset = self.cursor_idx.saturating_sub(5);
        }
    }

    pub fn search_prev(&mut self) {
        if self.search_matches.is_empty() {
            return;
        }
        self.search_cursor = self
            .search_cursor
            .checked_sub(1)
            .unwrap_or(self.search_matches.len() - 1);
        if let Some(&pos) = self.search_matches.get(self.search_cursor) {
            self.cursor_idx = pos;
            self.scroll_offset = self.cursor_idx.saturating_sub(5);
        }
    }

    pub fn clear_search(&mut self) {
        self.search_query.clear();
        self.search_matches.clear();
        self.search_cursor = 0;
        self.search_active = false;
        self.clear_fuzzy_indices();
    }

    fn clear_fuzzy_indices(&mut self) {
        let halves = self
            .side_by_side_lines
            .iter_mut()
            .flat_map(|row| row.left.iter_mut().chain(row.right.iter_mut()));
        for line in self.lines.iter_mut().chain(halves) {
            line.fuzzy_indices = None;
        }
    }

    pub fn get_comment_range(&self) -> Option<CommentRange> {
        let selection = self.selection_start.zip(self.selection_end);

        if let Some((s, e)) = selection
            && s != e
        {
            let min_idx = s.min(e);
            let max_idx = s.max(e);
            if self.side_by_side {
                if min_idx >= self.side_by_side_lines.len()
                    || max_idx >= self.side_by_side_lines.len()
                {
                    return None;
                }
                let has_any_right =
                    self.side_by_side_lines[min_idx..=max_idx]
                        .iter()
                        .any(|sline| {
                            sline
                                .right
                                .as_ref()
                                .is_some_and(|r| r.new_line_num.is_some())
                        });

                if has_any_right {
                    // Gather only right side lines (new file)
                    let right_lines: Vec<DiffLine> = self.side_by_side_lines[min_idx..=max_idx]
                        .iter()
                        .filter_map(|sline| sline.right.clone())
                        .collect();

                    let start_line = right_lines.first()?;
                    let end_line = right_lines.last()?;

                    return Some(CommentRange {
                        file_path: start_line.file_path.clone(),
                        line_num: start_line.new_line_num,
                        old_line_num: None,
                        end_line_num: end_line.new_line_num,
                        end_old_line_num: None,
                        lines: right_lines,
                    });
                } else {
                    // Gather only left side lines (old file / deletions)
                    let left_lines: Vec<DiffLine> = self.side_by_side_lines[min_idx..=max_idx]
                        .iter()
                        .filter_map(|sline| sline.left.clone())
                        .collect();

                    let start_line = left_lines.first()?;
                    let end_line = left_lines.last()?;

                    return Some(CommentRange {
                        file_path: start_line.file_path.clone(),
                        line_num: None,
                        old_line_num: start_line.old_line_num,
                        end_line_num: None,
                        end_old_line_num: end_line.old_line_num,
                        lines: left_lines,
                    });
                }
            } else {
                // Unified view range
                if min_idx >= self.lines.len() || max_idx >= self.lines.len() {
                    return None;
                }
                let lines = &self.lines[min_idx..=max_idx];
                let has_any_addition_or_normal = lines.iter().any(|line| {
                    line.line_type != DiffLineType::Deletion && line.new_line_num.is_some()
                });

                if has_any_addition_or_normal {
                    let filtered_lines: Vec<DiffLine> = lines
                        .iter()
                        .filter(|line| {
                            line.line_type != DiffLineType::Deletion && line.new_line_num.is_some()
                        })
                        .cloned()
                        .collect();
                    let start_line = filtered_lines.first()?;
                    let end_line = filtered_lines.last()?;
                    return Some(CommentRange {
                        file_path: start_line.file_path.clone(),
                        line_num: start_line.new_line_num,
                        old_line_num: None,
                        end_line_num: end_line.new_line_num,
                        end_old_line_num: None,
                        lines: filtered_lines,
                    });
                } else {
                    let filtered_lines: Vec<DiffLine> = lines
                        .iter()
                        .filter(|line| {
                            line.line_type == DiffLineType::Deletion && line.old_line_num.is_some()
                        })
                        .cloned()
                        .collect();
                    let start_line = filtered_lines.first()?;
                    let end_line = filtered_lines.last()?;
                    return Some(CommentRange {
                        file_path: start_line.file_path.clone(),
                        line_num: None,
                        old_line_num: start_line.old_line_num,
                        end_line_num: None,
                        end_old_line_num: end_line.old_line_num,
                        lines: filtered_lines,
                    });
                }
            }
        }

        // Single line (no selection)
        let sline_opt = if self.side_by_side {
            let sline = self.side_by_side_lines.get(self.cursor_idx)?;
            // Prefer right (new file) if it has a line number
            if let Some(ref r) = sline.right {
                if r.new_line_num.is_some() {
                    Some(r.clone())
                } else if let Some(ref l) = sline.left {
                    Some(l.clone())
                } else {
                    Some(r.clone())
                }
            } else {
                sline.left.clone()
            }
        } else {
            self.lines.get(self.cursor_idx).cloned()
        };

        let line = sline_opt.filter(|l| l.new_line_num.is_some() || l.old_line_num.is_some())?;
        if line.line_type == DiffLineType::Deletion {
            Some(CommentRange {
                file_path: line.file_path.clone(),
                line_num: None,
                old_line_num: line.old_line_num,
                end_line_num: None,
                end_old_line_num: None,
                lines: vec![line],
            })
        } else {
            Some(CommentRange {
                file_path: line.file_path.clone(),
                line_num: line.new_line_num,
                old_line_num: None,
                end_line_num: None,
                end_old_line_num: None,
                lines: vec![line],
            })
        }
    }

    /// Repo-relative path and new-side line number under the cursor, for
    /// opening that spot in an editor. A file row in the tree gives the file's
    /// first line; a directory row falls back to the diff cursor. A deleted
    /// line has no new-side number, so it maps to the next surviving line of
    /// its file (where it was removed), else the previous one; the line is
    /// `None` only when nothing of the file survives.
    pub fn cursor_file_position(&self) -> Option<(String, Option<u32>)> {
        let tree_file = self
            .focus_on_files
            .then(|| self.visible_nodes.get(self.selected_visible_idx))
            .flatten()
            .and_then(|node| node.file_path.clone());
        if let Some(path) = tree_file {
            let line = self
                .lines
                .iter()
                .filter(|line| line.file_path == path)
                .find_map(|line| line.new_line_num);
            return Some((path, line));
        }

        let cursor = self.layout_line(self.cursor_idx)?;
        if let Some(number) = cursor.new_line_num {
            return Some((cursor.file_path.clone(), Some(number)));
        }
        let in_cursor_file =
            |line: &DiffLine| cursor.file_path.is_empty() || line.file_path == cursor.file_path;
        let row_count = if self.side_by_side {
            self.side_by_side_lines.len()
        } else {
            self.lines.len()
        };
        let nearest = (self.cursor_idx + 1..row_count)
            .chain((0..self.cursor_idx).rev())
            .filter_map(|idx| self.layout_line(idx))
            .filter(|line| in_cursor_file(line))
            .find_map(|line| {
                line.new_line_num
                    .map(|number| (line.file_path.clone(), number))
            });
        match nearest {
            Some((path, number)) => Some((path, Some(number))),
            None if !cursor.file_path.is_empty() => Some((cursor.file_path.clone(), None)),
            None => None,
        }
    }

    /// The line shown at row `idx` of the active layout; in side-by-side mode
    /// the new-side half when it has a line number.
    fn layout_line(&self, idx: usize) -> Option<&DiffLine> {
        if !self.side_by_side {
            return self.lines.get(idx);
        }
        let row = self.side_by_side_lines.get(idx)?;
        match (&row.right, &row.left) {
            (Some(right), _) if right.new_line_num.is_some() => Some(right),
            (_, Some(left)) => Some(left),
            (right, None) => right.as_ref(),
        }
    }

    /// Side-by-side row showing the unified line `line`.
    fn side_by_side_row_of(&self, line: usize) -> Option<usize> {
        let unified = self.lines.get(line)?;
        if is_marker(unified.line_type) {
            let nth = self.lines[..line]
                .iter()
                .filter(|l| is_marker(l.line_type))
                .count();
            return nth_marker(self.side_by_side_lines.iter().map(|row| row.line_type), nth);
        }
        self.side_by_side_lines
            .iter()
            .position(|row| side_by_side_row_shows(row, unified))
    }

    /// Unified line shown by the side-by-side row `row_idx`.
    fn unified_line_of(&self, row_idx: usize) -> Option<usize> {
        let row = self.side_by_side_lines.get(row_idx)?;
        if is_marker(row.line_type) {
            let nth = self.side_by_side_lines[..row_idx]
                .iter()
                .filter(|r| is_marker(r.line_type))
                .count();
            return nth_marker(self.lines.iter().map(|line| line.line_type), nth);
        }
        unified_row_of(row, &self.lines)
    }
}

/// Hunk headers and meta lines carry no line numbers, but
/// `build_side_by_side_lines` gives each exactly one row, in order, so they
/// map between the layouts by ordinal.
fn is_marker(line_type: DiffLineType) -> bool {
    matches!(line_type, DiffLineType::HunkHeader | DiffLineType::Meta)
}

fn nth_marker(types: impl Iterator<Item = DiffLineType>, nth: usize) -> Option<usize> {
    types
        .enumerate()
        .filter(|&(_, line_type)| is_marker(line_type))
        .nth(nth)
        .map(|(i, _)| i)
}

/// Whether the side-by-side `row` shows the unified content line `unified`.
fn side_by_side_row_shows(row: &SideBySideLine, unified: &DiffLine) -> bool {
    let same_line = |side: &Option<DiffLine>| {
        side.as_ref().is_some_and(|l| {
            l.old_line_num == unified.old_line_num
                && l.new_line_num == unified.new_line_num
                && l.file_path == unified.file_path
        })
    };
    same_line(&row.left) || same_line(&row.right)
}

/// Unified row of the line `row` shows on its new side, else on its old side.
fn unified_row_of(row: &SideBySideLine, lines: &[DiffLine]) -> Option<usize> {
    let target = row.right.as_ref().or(row.left.as_ref())?;
    lines.iter().position(|line| {
        line.file_path == target.file_path
            && line.old_line_num == target.old_line_num
            && line.new_line_num == target.new_line_num
            && line.line_type == target.line_type
    })
}

pub fn build_side_by_side_lines(lines: &[DiffLine]) -> Vec<SideBySideLine> {
    let mut side_lines = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = &lines[i];
        match line.line_type {
            DiffLineType::Meta | DiffLineType::HunkHeader => {
                side_lines.push(SideBySideLine {
                    left: Some(line.clone()),
                    right: Some(line.clone()),
                    line_type: line.line_type,
                });
                i += 1;
            }
            DiffLineType::Normal => {
                side_lines.push(SideBySideLine {
                    left: Some(line.clone()),
                    right: Some(line.clone()),
                    line_type: DiffLineType::Normal,
                });
                i += 1;
            }
            DiffLineType::Deletion | DiffLineType::Addition => {
                let mut deletions = Vec::new();
                while i < lines.len() && lines[i].line_type == DiffLineType::Deletion {
                    deletions.push(lines[i].clone());
                    i += 1;
                }
                let mut additions = Vec::new();
                while i < lines.len() && lines[i].line_type == DiffLineType::Addition {
                    additions.push(lines[i].clone());
                    i += 1;
                }

                let max_len = std::cmp::max(deletions.len(), additions.len());
                for j in 0..max_len {
                    let left = deletions.get(j).cloned();
                    let right = additions.get(j).cloned();
                    side_lines.push(SideBySideLine {
                        left,
                        right,
                        line_type: DiffLineType::Normal,
                    });
                }
            }
        }
    }
    side_lines
}

/// `@@ -old_start[,old_count] +new_start[,new_count] @@`; an omitted count
/// is 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HunkRange {
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
}

fn parse_hunk_header(header: &str) -> Option<HunkRange> {
    fn side(part: &str) -> Option<(u32, u32)> {
        let (start, count) = match part.split_once(',') {
            Some((start, count)) => (start, count.parse().ok()?),
            None => (part, 1),
        };
        Some((start.parse().ok()?, count))
    }
    let mut parts = header.split_whitespace().skip(1);
    let (old_start, old_count) = side(parts.next()?.strip_prefix('-')?)?;
    let (new_start, new_count) = side(parts.next()?.strip_prefix('+')?)?;
    Some(HunkRange {
        old_start,
        old_count,
        new_start,
        new_count,
    })
}

/// Header lines between `diff --git` and the first hunk.
const DIFF_HEADER_PREFIXES: &[&str] = &[
    "--- ",
    "+++ ",
    "index ",
    "similarity index ",
    "dissimilarity index ",
    "rename from ",
    "rename to ",
    "new file mode ",
    "deleted file mode ",
    "Binary files ",
    "old mode ",
    "new mode ",
    "copy from ",
    "copy to ",
    "Subproject commit ",
];

/// Reads a C-style quoted git path (`"docs/caf\303\251 \"x\".md"`) from the
/// start of `s`, returning it and the text after the closing quote.
fn take_quoted_git_path(s: &str) -> Option<(String, &str)> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut out = Vec::new();
    let mut i = 1;
    while let Some(&byte) = bytes.get(i) {
        i += 1;
        match byte {
            b'"' => return Some((String::from_utf8_lossy(&out).into_owned(), &s[i..])),
            b'\\' => {
                let escaped = *bytes.get(i)?;
                i += 1;
                out.push(match escaped {
                    b'0'..=b'7' => {
                        let mut value = u32::from(escaped - b'0');
                        for _ in 0..2 {
                            match bytes.get(i) {
                                Some(&d @ b'0'..=b'7') => {
                                    value = value * 8 + u32::from(d - b'0');
                                    i += 1;
                                }
                                _ => break,
                            }
                        }
                        u8::try_from(value).ok()?
                    }
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 0x0b,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    other => other,
                });
            }
            other => out.push(other),
        }
    }
    None
}

/// A path as git prints it: verbatim, or C-style quoted when it holds
/// characters git escapes.
fn unquote_git_path(s: &str) -> String {
    match take_quoted_git_path(s) {
        Some((path, "")) => path,
        _ => s.to_string(),
    }
}

fn strip_diff_prefix(path: String, prefix: &str) -> String {
    match path.strip_prefix(prefix) {
        Some(stripped) => stripped.to_string(),
        None => path,
    }
}

/// Old and new path of a `diff --git <a> <b>` line (`rest` is what follows
/// `diff --git `). Unquoted paths may contain spaces, so the split is the
/// ` b/` whose two sides name the same file; for a rename the sides differ
/// and the `rename from`/`rename to` lines that follow are authoritative.
fn parse_diff_git_paths(rest: &str) -> Option<(String, String)> {
    if let Some((old, after)) = take_quoted_git_path(rest) {
        let new = unquote_git_path(after.strip_prefix(' ')?);
        return Some((strip_diff_prefix(old, "a/"), strip_diff_prefix(new, "b/")));
    }
    if rest.ends_with('"') {
        let split = rest.rfind(" \"")?;
        let new = unquote_git_path(&rest[split + 1..]);
        return Some((
            strip_diff_prefix(rest[..split].to_string(), "a/"),
            strip_diff_prefix(new, "b/"),
        ));
    }
    let split = rest
        .match_indices(" b/")
        .map(|(i, _)| i)
        .find(|&i| rest[..i].strip_prefix("a/") == Some(&rest[i + 3..]))
        .or_else(|| rest.find(" b/"))
        .or_else(|| {
            // No `a/`/`b/` prefixes: both halves are the same path.
            let half = rest.len().checked_sub(1)? / 2;
            (rest.is_char_boundary(half)
                && rest.as_bytes().get(half) == Some(&b' ')
                && rest[..half] == rest[half + 1..])
                .then_some(half)
        })
        .or_else(|| rest.find(' '))?;
    Some((
        strip_diff_prefix(rest[..split].to_string(), "a/"),
        strip_diff_prefix(rest[split + 1..].to_string(), "b/"),
    ))
}

/// Path on a `--- ` / `+++ ` line, `None` for `/dev/null`. Git appends a tab
/// to names containing spaces (and classic diffs a timestamp after it); by
/// the time this runs tab expansion may have turned that tab into spaces.
fn parse_patch_header_path(rest: &str, prefix: &str) -> Option<String> {
    let name = rest.split('\t').next().unwrap_or(rest).trim_end();
    let path = unquote_git_path(name);
    if path.is_empty() || path == "/dev/null" {
        return None;
    }
    Some(strip_diff_prefix(path, prefix))
}

#[derive(Clone, Debug)]
pub struct CommentRange {
    pub file_path: String,
    pub line_num: Option<u32>,
    pub old_line_num: Option<u32>,
    pub end_line_num: Option<u32>,
    pub end_old_line_num: Option<u32>,
    pub lines: Vec<DiffLine>,
}

impl DraftComment {
    /// Matches a draft comment against the currently-focused diff line, sharing
    /// the line-matching logic in `main.rs`'s `KeyCode::Char('a')` handler so
    /// `a` can interact with drafts in addition to pushed comments (#483).
    pub fn matches_side(&self, line: &SideBySideLine) -> bool {
        let path_matches = line
            .left
            .as_ref()
            .is_some_and(|l| l.file_path == self.file_path)
            || line
                .right
                .as_ref()
                .is_some_and(|r| r.file_path == self.file_path);
        if !path_matches {
            return false;
        }
        let new_line_match = self
            .line_num
            .zip(line.right.as_ref().and_then(|r| r.new_line_num))
            .is_some_and(|(a, b)| a == b);
        let old_line_match = self
            .old_line_num
            .zip(line.left.as_ref().and_then(|l| l.old_line_num))
            .is_some_and(|(a, b)| a == b);
        new_line_match || old_line_match
    }
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub enum TextInputAction {
    EditField {
        entity_iid: u64,
        entity_type: String,
        field_type: String,
    },
    /// Edit a field inside a "new entity" EditMenu (iid=0). The value is
    /// written back to `edit_menu.fields[field_idx]` on confirm.
    EditNewField {
        field_idx: usize,
    },
    CreateIssue,
    AddReviewComment {
        draft: DraftComment,
        comment_type: Option<String>,
    },
    EnterPipelineId,
    CreateMilestone,
    ReplyToComment {
        mr_iid: u64,
        comment_id: u64,
        discussion_id: String,
    },
    CreateBranch(String), // ref_branch name
    EditPageSize,
    /// Names the active view of `tab` to save it as a filter preset.
    SaveFilterPreset {
        tab: Tab,
    },
    /// The new name of the preset `name` of `tab`.
    RenameFilterPreset {
        tab: Tab,
        name: String,
    },
}

/// Text being edited, with a cursor counted in characters so
/// multibyte text edits whole characters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextBuffer {
    value: String,
    cursor_char_idx: usize,
}

impl TextBuffer {
    /// Starts with the cursor after the last character of `value`.
    pub fn new(value: String) -> Self {
        let cursor_char_idx = value.chars().count();
        Self {
            value,
            cursor_char_idx,
        }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    /// Replaces the whole value and moves the cursor to its end.
    pub fn set_value(&mut self, value: String) {
        *self = Self::new(value);
    }

    pub fn insert_char(&mut self, c: char) {
        let at = self.byte_offset(self.cursor_char_idx);
        self.value.insert(at, c);
        self.cursor_char_idx += 1;
    }

    pub fn delete_char_before_cursor(&mut self) {
        let Some(previous) = self.cursor_char_idx.checked_sub(1) else {
            return;
        };
        let at = self.byte_offset(previous);
        self.value.remove(at);
        self.cursor_char_idx = previous;
    }

    pub fn delete_char_at_cursor(&mut self) {
        let at = self.byte_offset(self.cursor_char_idx);
        if at < self.value.len() {
            self.value.remove(at);
        }
    }

    pub fn move_cursor_left(&mut self) {
        self.cursor_char_idx = self.cursor_char_idx.saturating_sub(1);
    }

    pub fn move_cursor_right(&mut self) {
        if self.byte_offset(self.cursor_char_idx) < self.value.len() {
            self.cursor_char_idx += 1;
        }
    }

    /// The value with `cursor` inserted between the characters around the cursor.
    #[cfg(test)]
    pub fn value_with_cursor(&self, cursor: char) -> String {
        let mut rendered = self.value.clone();
        rendered.insert(self.byte_offset(self.cursor_char_idx), cursor);
        rendered
    }

    pub fn cursor_byte_offset(&self) -> usize {
        self.byte_offset(self.cursor_char_idx)
    }

    pub fn apply_edit_key(&mut self, code: crossterm::event::KeyCode) {
        use crossterm::event::KeyCode;
        match code {
            KeyCode::Char(c) => self.insert_char(c),
            KeyCode::Backspace => self.delete_char_before_cursor(),
            KeyCode::Delete => self.delete_char_at_cursor(),
            KeyCode::Left => self.move_cursor_left(),
            KeyCode::Right => self.move_cursor_right(),
            _ => {}
        }
    }

    fn byte_offset(&self, char_idx: usize) -> usize {
        self.value
            .char_indices()
            .nth(char_idx)
            .map_or(self.value.len(), |(offset, _)| offset)
    }
}

/// A one-line prompt: a form holding a single wrapped line input, typed
/// into from the start.
#[derive(Clone, Debug)]
pub struct TextInput {
    pub title: String,
    pub form: Form,
    pub action: TextInputAction,
}

impl TextInput {
    const INPUT: GroupId = GroupId("input");

    /// Opens the input with the cursor after the last character of `value`.
    pub fn new(title: impl Into<String>, value: String, action: TextInputAction) -> Self {
        let title = title.into();
        let input = crate::form::LineInput::new(value, None).wrapped();
        let mut form = Form::panel(vec![
            Group::new(GroupKind::LineInput(input)).with_id(Self::INPUT),
        ]);
        form.edit(Self::INPUT);
        Self {
            title,
            form,
            action,
        }
    }

    pub fn value(&self) -> &str {
        self.form
            .line_input(Self::INPUT)
            .map(|input| input.buffer.value())
            .unwrap_or_default()
    }

    pub fn buffer_mut(&mut self) -> Option<&mut TextBuffer> {
        self.form
            .line_input_mut(Self::INPUT)
            .map(|input| &mut input.buffer)
    }
}

/// Target kind parsed from the "go to issue/MR by ID" prompt value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JumpKind {
    Issue,
    Mr,
}

/// Parse a "jump to issue/MR by ID" prompt value into an optional target kind
/// plus a numeric ID. Supported forms: `#123` / `issue 123` (issue),
/// `!123` / `mr 123` / `pr 123` (merge request), and a bare `123` which stays
/// scoped to the active tab (`None` kind). Returns `None` when the value
/// cannot be interpreted as an ID.
pub fn parse_jump_input(input: &str) -> Option<(Option<JumpKind>, u64)> {
    let raw = input.trim();
    if raw.is_empty() {
        return None;
    }
    let (kind, digits) = if let Some(rest) = raw.strip_prefix('#') {
        (Some(JumpKind::Issue), rest)
    } else if let Some(rest) = raw.strip_prefix('!') {
        (Some(JumpKind::Mr), rest)
    } else if let Some((word, num)) = raw.split_once(char::is_whitespace) {
        if word.eq_ignore_ascii_case("issue") || word.eq_ignore_ascii_case("issues") {
            (Some(JumpKind::Issue), num)
        } else if word.eq_ignore_ascii_case("mr")
            || word.eq_ignore_ascii_case("mrs")
            || word.eq_ignore_ascii_case("pr")
            || word.eq_ignore_ascii_case("prs")
        {
            (Some(JumpKind::Mr), num)
        } else {
            return None;
        }
    } else {
        (None, raw)
    };
    let id: u64 = digits.trim().parse().ok()?;
    if id == 0 {
        return None;
    }
    Some((kind, id))
}

#[derive(Clone, Debug)]
pub struct DatePicker {
    pub title: String,
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub action: DatePickerAction,
    /// Written by every draw; the calendar is its only group.
    pub layout: Option<crate::form::FormLayout>,
}

#[derive(Clone, Debug)]
pub enum DatePickerAction {
    EditField {
        entity_iid: u64,
        entity_type: String,
        field_type: String,
    },
    EditNewField {
        field_idx: usize,
    },
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

impl DatePicker {
    pub fn new(title: String, initial_date_str: &str, action: DatePickerAction) -> Self {
        use chrono::Datelike;
        let parsed_date = chrono::NaiveDate::parse_from_str(initial_date_str.trim(), "%Y-%m-%d")
            .ok()
            .or_else(|| {
                let now = chrono::Local::now();
                chrono::NaiveDate::from_ymd_opt(now.year(), now.month(), now.day())
            })
            .unwrap_or_else(|| chrono::NaiveDate::from_ymd_opt(2026, 7, 3).unwrap());

        Self {
            title,
            year: parsed_date.year(),
            month: parsed_date.month(),
            day: parsed_date.day(),
            action,
            layout: None,
        }
    }

    pub fn value_string(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn move_day(&mut self, offset: i32) {
        use chrono::Datelike;
        if let Some(current_date) = chrono::NaiveDate::from_ymd_opt(self.year, self.month, self.day)
        {
            let duration = chrono::Duration::days(offset as i64);
            if let Some(new_date) = current_date.checked_add_signed(duration) {
                self.year = new_date.year();
                self.month = new_date.month();
                self.day = new_date.day();
            }
        }
    }

    pub fn move_month(&mut self, offset: i32) {
        let mut new_month = self.month as i32 + offset;
        let mut new_year = self.year;
        while new_month > 12 {
            new_month -= 12;
            new_year += 1;
        }
        while new_month < 1 {
            new_month += 12;
            new_year -= 1;
        }
        self.year = new_year;
        self.month = new_month as u32;
        let max_days = days_in_month(self.year, self.month);
        if self.day > max_days {
            self.day = max_days;
        }
    }

    /// The day the grid shows in the cell at `weekday` (0 is Sunday) of
    /// `week`, `None` for a cell before the first or after the last day.
    pub fn day_in_cell(&self, weekday: u32, week: u32) -> Option<u32> {
        use chrono::Datelike;
        let first = chrono::NaiveDate::from_ymd_opt(self.year, self.month, 1)?;
        (week * 7 + weekday + 1)
            .checked_sub(first.weekday().num_days_from_sunday())
            .filter(|day| (1..=days_in_month(self.year, self.month)).contains(day))
    }
}

/// Prefix of every terminal-log entry written for a custom keybinding.
pub const CUSTOM_COMMAND_LOG_PREFIX: &str = "Custom command: ";

/// Prefix of every terminal-log entry written for a re-run from the Terminal
/// tab. Like custom commands, those entries settle their own row.
pub const RERUN_LOG_PREFIX: &str = "Rerun: ";

/// Prefix of the terminal-log entry written while the submit-review overlay
/// posts a review. The overlay settles that row itself once the post ends.
pub const REVIEW_SUBMIT_LOG_PREFIX: &str = "Submit review: ";

fn settles_own_row(cmd: &TerminalCommand) -> bool {
    [
        CUSTOM_COMMAND_LOG_PREFIX,
        RERUN_LOG_PREFIX,
        REVIEW_SUBMIT_LOG_PREFIX,
    ]
    .iter()
    .any(|prefix| cmd.command.starts_with(prefix))
}

fn outcome_status(outcome: &Result<(), String>) -> String {
    match outcome {
        Ok(()) => "Success".to_string(),
        Err(error) => format!("Failed: {error}"),
    }
}

#[derive(Debug)]
pub enum GroupItem {
    Header(String),
    Item(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    EditMenu,
    Selector,
    DatePicker,
    Help,
    Configure,
    SaveMenu,
    ConfirmPopup,
    ReviewThreads,
    ReviewSubmit,
    TerminalInspector,
    TextInput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalKind {
    EditMenu,
    Selector,
    Text,
    Date,
    Submit,
    ReviewThreads,
    Diff,
    ReviewSubmit,
    Configure,
    Help,
}

#[derive(Debug, Clone, Default)]
pub struct ConfigureOverlay {
    pub focused_row: usize,
    /// The settings list's scroll offset, kept across draws and clamped by each one.
    pub state: ListState,
    pub save_menu_open: bool,
    pub save_menu_selection: Option<SaveMenu>,
    pub editing_page_size: bool,
    /// Written by every draw: the settings list is the form's only group.
    pub layout: Option<crate::form::FormLayout>,
    /// The save submenu's layout from the last draw, while it is open.
    pub save_menu_layout: Option<crate::form::FormLayout>,
    /// The `configure_rows` index each visible row of the list stands for,
    /// top to bottom; `None` for headings and spacers.
    pub visible_rows: Vec<Option<usize>>,
}

#[derive(Debug)]
pub enum Modal {
    EditMenu(Box<EditMenu>),
    Selector(Box<Selector>),
    Text(Box<TextInput>),
    Date(Box<DatePicker>),
    Submit(Box<SubmitDialog>),
    ReviewThreads(Box<ReviewThreadsOverview>),
    Diff(Box<DiffView>),
    ReviewSubmit(Box<crate::review_submit::ReviewSubmit>),
    Configure(Box<ConfigureOverlay>),
    Help,
}

impl Modal {
    pub fn kind(&self) -> ModalKind {
        match self {
            Modal::EditMenu(_) => ModalKind::EditMenu,
            Modal::Selector(_) => ModalKind::Selector,
            Modal::Text(_) => ModalKind::Text,
            Modal::Date(_) => ModalKind::Date,
            Modal::Submit(_) => ModalKind::Submit,
            Modal::ReviewThreads(_) => ModalKind::ReviewThreads,
            Modal::Diff(_) => ModalKind::Diff,
            Modal::ReviewSubmit(_) => ModalKind::ReviewSubmit,
            Modal::Configure(_) => ModalKind::Configure,
            Modal::Help => ModalKind::Help,
        }
    }

    pub fn captures_text(&self) -> bool {
        match self {
            Modal::Text(_) => true,
            Modal::EditMenu(m) => m.editing,
            Modal::Selector(s) => s.is_filtering,
            Modal::Date(_) => false,
            Modal::Diff(d) => d.search_active,
            Modal::Configure(c) => c.editing_page_size,
            Modal::ReviewSubmit(rs) => rs.focus == crate::review_submit::ReviewSubmitFocus::Summary,
            Modal::Help => true,
            Modal::Submit(s) => s.form.is_editing(),
            Modal::ReviewThreads(_) => false,
        }
    }
}

/// A PR action that needs the PR's stack, so it waits for an on-demand stack
/// fetch when the session does not know the stack yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackAction {
    /// Open the selector over the stack (`view_stack`).
    Browse,
    /// Open the merge dialog, which merges a stacked PR with its downstack.
    Merge,
}

#[derive(Clone, Debug)]
pub enum ConfirmAction {
    DeleteMilestone(crate::domain::milestones::Milestone),
    DeleteRelease(String), // release tag_name
    DeleteBranch(String),  // branch name
    DeleteIssue(u64),      // issue iid
    DeleteMr(u64),         // mr iid
    CloseIssue(u64),       // issue iid
    CloseMr(u64),          // mr iid
    CloseMilestone(crate::domain::milestones::Milestone),
    ReopenIssue(u64), // issue iid
    ReopenMr(u64),    // mr iid
    ReopenMilestone(crate::domain::milestones::Milestone),
    MergeMr(u64),                     // mr iid
    MergeStack(u64),                  // pr number: merges it with every open PR below it
    BulkMergeMrs(Vec<(String, u64)>), // (project_path, mr iid) (multiple selected)
    BulkDeleteBranches(Vec<String>),
    RevokeMr(u64),     // mr iid
    RebaseMr(u64),     // mr iid
    SubmitReview(u64), // mr iid
    MarkAllTodosRead,
    CancelPipeline(u64), // pipeline id
    CancelJobs {
        pipeline_id: u64,
        job_ids: Vec<u64>,
    },
    RerunCommand(Invocation),
    StopEnvironment(Box<crate::domain::deployments::Environment>),
    RollbackDeployment {
        environment: String,
        deployment: Box<crate::domain::deployments::Deployment>,
    },
    /// Sets one field of a project item, `Status` being a card's move.
    EditProjectField(Box<crate::domain::projects::ProjectFieldEdit>),
    DeleteFilterPreset {
        tab: Tab,
        name: String,
    },
}

impl ConfirmAction {
    pub fn is_destructive(&self) -> bool {
        matches!(
            self,
            Self::DeleteMilestone(_)
                | Self::DeleteRelease(_)
                | Self::DeleteBranch(_)
                | Self::BulkDeleteBranches(_)
                | Self::DeleteIssue(_)
                | Self::DeleteMr(_)
                | Self::CloseIssue(_)
                | Self::CloseMr(_)
                | Self::CloseMilestone(_)
                | Self::ReopenIssue(_)
                | Self::ReopenMr(_)
                | Self::ReopenMilestone(_)
                | Self::RevokeMr(_)
                | Self::MarkAllTodosRead
                | Self::CancelPipeline(_)
                | Self::CancelJobs { .. }
                | Self::StopEnvironment(_)
                | Self::RollbackDeployment { .. }
                | Self::DeleteFilterPreset { .. }
        )
    }
}

/// A button between Submit and Cancel in a [`SubmitDialog`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogChoice {
    /// Close the diff view and leave the review drafts saved for later.
    KeepDrafts,
    /// Throw the review drafts away and close the diff view.
    DiscardDrafts,
}

impl DialogChoice {
    pub fn label(self) -> &'static str {
        match self {
            Self::KeepDrafts => "Keep drafts",
            Self::DiscardDrafts => "Discard",
        }
    }

    pub fn is_destructive(self) -> bool {
        matches!(self, Self::DiscardDrafts)
    }
}

/// What the method radio and the option toggles of a merge dialog chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergeChoices {
    pub method: MergeMethod,
    pub delete_branch: bool,
    pub auto_merge: bool,
}

impl MergeChoices {
    /// The flags `Backend::merge_mr` takes for these choices, with `sha` the
    /// head commit the merge must find and `squashes_every_merge` whether the
    /// merged project squashes whatever method it is asked for.
    pub fn options<'a>(
        &self,
        sha: Option<&'a str>,
        squashes_every_merge: bool,
    ) -> crate::backend::MergeOptions<'a> {
        crate::backend::MergeOptions {
            method: self.method,
            delete_branch: self.delete_branch,
            auto_merge: self.auto_merge,
            sha,
            squashes_every_merge,
        }
    }
}

/// The toggles of a merge dialog's Options group, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MergeToggle {
    DeleteSourceBranch,
    AutoMerge,
}

impl MergeToggle {
    const ALL: [Self; 2] = [Self::DeleteSourceBranch, Self::AutoMerge];

    fn label(self) -> &'static str {
        match self {
            Self::DeleteSourceBranch => "Delete source branch",
            Self::AutoMerge => "Auto-merge",
        }
    }

    fn is_on_by_default(self) -> bool {
        self == Self::DeleteSourceBranch
    }
}

/// A [`Form`] that gates a mutating API call behind an explicit Submit
/// button: the body text, any choices the action takes (for a merge the
/// methods its projects allow, then the merge options) and the buttons
/// Submit, then any extra choices the action offers, then Cancel.
/// Destructive actions open in the form's danger tone, on Cancel.
#[derive(Clone, Debug)]
pub struct SubmitDialog {
    pub action: ConfirmAction,
    pub project_path: String,
    /// Buttons between Submit and Cancel, left to right.
    extra_buttons: Vec<DialogChoice>,
    /// The merge methods the method radio offers, in its order. Empty until
    /// the methods of every project in `merge_projects` are known.
    methods: Vec<MergeMethod>,
    /// The merged MR's own squash flag: its author asked for a squash, so
    /// the radio preselects Squash when the project allows it.
    mr_asks_for_squash: bool,
    /// The projects a merge acts on, whose merge methods its form offers.
    /// Empty for every other action.
    pub merge_projects: Vec<String>,
    pub form: Form,
}

impl SubmitDialog {
    pub const SUBMIT_BUTTON_INDEX: usize = 0;
    const BODY: GroupId = GroupId("body");
    const METHODS: GroupId = GroupId("merge_methods");
    const MERGE_OPTIONS: GroupId = GroupId("merge_options");
    const PROJECT_VALUE: GroupId = GroupId("project_value");
    const PROJECT_TYPE: GroupId = GroupId("project_type");
    const LOADING_METHODS: &str = "The merge methods are still loading.";

    /// The extra button at form button index `button`, if it is one.
    pub fn choice_at(&self, button: usize) -> Option<DialogChoice> {
        button
            .checked_sub(Self::SUBMIT_BUTTON_INDEX + 1)
            .and_then(|i| self.extra_buttons.get(i).copied())
    }

    /// The merge method picked in the form; `None` until the projects'
    /// methods are known, and for actions that do not merge.
    pub fn merge_method(&self) -> Option<MergeMethod> {
        let radio = self.form.radio(Self::METHODS)?;
        self.methods.get(radio.selected).copied()
    }

    /// The merge the dialog's method and options ask for, `None` until a
    /// method is picked. A dialog without the options group merges with
    /// their defaults.
    pub fn merge_choices(&self) -> Option<MergeChoices> {
        let is_on = |toggle: MergeToggle| {
            let row = MergeToggle::ALL.iter().position(|&t| t == toggle);
            self.form
                .toggles(Self::MERGE_OPTIONS)
                .and_then(|toggles| toggles.items.get(row?))
                .map_or(toggle.is_on_by_default(), |item| item.is_on)
        };
        Some(MergeChoices {
            method: self.merge_method()?,
            delete_branch: is_on(MergeToggle::DeleteSourceBranch),
            auto_merge: is_on(MergeToggle::AutoMerge),
        })
    }

    /// Why Submit cannot merge yet, `None` once a method is picked or when
    /// the action does not merge.
    pub fn merge_blocker(&self) -> Option<String> {
        if self.merge_projects.is_empty() || self.merge_method().is_some() {
            return None;
        }
        Some(
            match self.form.group(Self::METHODS).map(|group| &group.kind) {
                Some(GroupKind::Note(note)) => note.text.clone(),
                _ => Self::LOADING_METHODS.to_string(),
            },
        )
    }

    /// A merge whose methods are neither known nor known to be unreadable.
    pub fn is_waiting_for_merge_methods(&self) -> bool {
        self.form
            .group(Self::METHODS)
            .is_some_and(Group::is_loading)
    }

    /// Fills the method radio once the session knows the methods of every
    /// project the merge spans. The toggles and the focus are kept, so an
    /// answer arriving late never undoes an edit.
    pub fn refresh_merge_methods(
        &mut self,
        known: &HashMap<String, crate::domain::mr::MergeMethods>,
    ) {
        if !self.is_waiting_for_merge_methods() {
            return;
        }
        let mut methods = self.merge_projects.iter().map(|project| known.get(project));
        let Some(Some(first)) = methods.next() else {
            return;
        };
        let mut shared = Some(first.clone());
        for next in methods {
            let Some(next) = next else {
                return;
            };
            shared = shared.and_then(|s| s.intersect(next));
        }
        let Some(shared) = shared else {
            self.methods.clear();
            self.form.apply_loaded(Self::METHODS, |kind| {
                *kind = GroupKind::Note(Note {
                    level: NoteLevel::Error,
                    text: "These projects share no merge method.".to_string(),
                });
            });
            return;
        };
        let labels = shared
            .allowed()
            .iter()
            .map(|&method| shared.label(method).to_string())
            .collect();
        let preselected =
            if self.mr_asks_for_squash && shared.allowed().contains(&MergeMethod::Squash) {
                MergeMethod::Squash
            } else {
                shared.preferred()
            };
        let preselected_index = shared
            .allowed()
            .iter()
            .position(|&method| method == preselected)
            .unwrap_or(0);
        self.methods = shared.allowed().to_vec();
        self.form.apply_loaded(Self::METHODS, |kind| {
            *kind = GroupKind::Radio(Radio::new(labels, preselected_index));
        });
    }

    /// Records that `project`'s merge methods could not be read.
    pub fn fail_merge_methods(&mut self, project: &str, error: &str) {
        if !self.merge_projects.iter().any(|p| p == project) {
            return;
        }
        let failure = format!("Could not read the merge methods {project} allows: {error}");
        self.methods.clear();
        self.form.apply_loaded(Self::METHODS, |kind| {
            *kind = GroupKind::Note(Note {
                level: NoteLevel::Error,
                text: failure,
            });
        });
    }

    /// Build the dialog for an action whose target carries no project of
    /// its own (a branch, a bulk merge whose items each name theirs): it
    /// acts on the current scope. Actions on a listed issue, MR, milestone
    /// or release go through [`Self::build_with_project`] instead.
    pub fn build(action: ConfirmAction, app: &App) -> Self {
        Self::build_with_project(action, app.scope.as_str().to_string(), app)
    }

    /// Build the default SubmitDialog for a [`ConfirmAction`] on
    /// `project_path`, the project of the row the user selected: in group
    /// scope the same iid recurs across projects, so the iid alone does not
    /// identify the target. Body text comes from the live `App` (e.g. the
    /// merge target branch, the release tag, the issue/MR iid).
    ///
    /// Destructive actions default the cursor to Cancel; reversible
    /// actions (merge, rebase, submit review) default to Submit.
    pub fn build_with_project(action: ConfirmAction, project_path: String, app: &App) -> Self {
        let kind = app.kind();
        let mr = kind.term("mr");
        let mr_short = kind.term("mr_short");
        let marker = kind.mr_reference_prefix();

        let action_clone = action.clone();
        let (title, body, submit_label, options) = match &action {
            ConfirmAction::DeleteMilestone(milestone) => (
                format!("Delete Milestone #{}", milestone.iid),
                format!(
                    "Are you sure you want to delete milestone #{}?",
                    milestone.iid
                ),
                "Delete".to_string(),
                vec![],
            ),
            ConfirmAction::DeleteRelease(tag_name) => (
                format!("Delete Release {tag_name}"),
                format!("Are you sure you want to delete release {tag_name}?"),
                "Delete".to_string(),
                vec![],
            ),
            ConfirmAction::DeleteBranch(branch_name) => (
                format!("Delete Branch '{branch_name}'"),
                format!("Are you sure you want to delete branch \'{branch_name}\'?"),
                "Delete".to_string(),
                vec![],
            ),
            ConfirmAction::BulkDeleteBranches(branch_names) => (
                format!("Delete {} Branches", branch_names.len()),
                format!(
                    "Are you sure you want to delete {} selected branches?",
                    branch_names.len()
                ),
                "Delete All".to_string(),
                vec![Group::new(GroupKind::ItemList(ItemList {
                    entries: branch_names
                        .iter()
                        .cloned()
                        .map(ListEntry::queued)
                        .collect(),
                }))],
            ),
            ConfirmAction::CloseIssue(iid) => (
                format!("Close Issue #{iid}"),
                format!("Are you sure you want to close issue #{iid}?"),
                "Close".to_string(),
                vec![],
            ),
            ConfirmAction::DeleteIssue(iid) => (
                format!("Delete Issue #{iid}"),
                format!("Are you sure you want to delete issue #{iid}? This action is permanent."),
                "Delete".to_string(),
                vec![],
            ),
            ConfirmAction::CloseMr(iid) => (
                format!("Close {mr} #{iid}"),
                format!("Are you sure you want to close {mr_short} #{iid}?"),
                "Close".to_string(),
                vec![],
            ),
            ConfirmAction::CloseMilestone(milestone) => (
                format!("Close Milestone #{}", milestone.iid),
                format!(
                    "Are you sure you want to close milestone #{}?",
                    milestone.iid
                ),
                "Close".to_string(),
                vec![],
            ),
            ConfirmAction::ReopenIssue(iid) => (
                format!("Reopen Issue #{iid}"),
                format!("Are you sure you want to reopen issue #{iid}?"),
                "Reopen".to_string(),
                vec![],
            ),
            ConfirmAction::ReopenMr(iid) => (
                format!("Reopen {mr} #{iid}"),
                format!("Are you sure you want to reopen {mr_short} #{iid}?"),
                "Reopen".to_string(),
                vec![],
            ),
            ConfirmAction::ReopenMilestone(milestone) => (
                format!("Reopen Milestone #{}", milestone.iid),
                format!(
                    "Are you sure you want to reopen milestone #{}?",
                    milestone.iid
                ),
                "Reopen".to_string(),
                vec![],
            ),
            ConfirmAction::DeleteMr(iid) => (
                format!("Delete {mr} #{iid}"),
                format!(
                    "Are you sure you want to delete {mr_short} #{iid}? This action is permanent."
                ),
                "Delete".to_string(),
                vec![],
            ),
            ConfirmAction::MergeMr(iid) => {
                let (source, target) = app
                    .listed_mr(&project_path, *iid)
                    .map(|m| (m.source_branch.clone(), m.target_branch.clone()))
                    .unwrap_or_default();
                let body = if source.is_empty() && target.is_empty() {
                    String::new()
                } else {
                    format!("Merging: {source} \u{2192} {target}")
                };
                let options = vec![Self::methods_group(), Self::merge_options_group()];
                (
                    format!("Merge {mr} #{iid}"),
                    body,
                    "Merge".to_string(),
                    options,
                )
            }
            ConfirmAction::MergeStack(iid) => {
                let stack = match app.pr_stack(&project_path, *iid) {
                    Some(crate::domain::mr::StackLookup::Full(stack)) => Some(stack),
                    _ => None,
                };
                let title = match stack {
                    Some(stack) => format!("Merge Stack #{} through #{iid}", stack.info.number),
                    None => format!("Merge Stack through #{iid}"),
                };
                let (body, mut options) = match stack {
                    Some(stack) => {
                        let entries: Vec<ListEntry> = stack
                            .downstack_open_entries()
                            .map(|e| {
                                ListEntry::queued(format!(
                                    "#{}: {}{}",
                                    e.number,
                                    e.title,
                                    if e.is_draft { " [draft]" } else { "" }
                                ))
                            })
                            .collect();
                        (
                            format!("Merges {} PRs together, all or nothing:", entries.len()),
                            vec![Group::new(GroupKind::ItemList(ItemList { entries }))],
                        )
                    }
                    None => (String::new(), Vec::new()),
                };
                options.push(Self::methods_group());
                (title, body, "Merge".to_string(), options)
            }
            ConfirmAction::BulkMergeMrs(iids) => {
                let options = vec![
                    Self::bulk_merge_items(app, iids, marker),
                    Self::methods_group(),
                    Self::merge_options_group(),
                ];
                (
                    format!("Merge {} {}s", iids.len(), mr),
                    format!("Merging {} {}s", iids.len(), mr_short),
                    "Merge".to_string(),
                    options,
                )
            }
            ConfirmAction::RevokeMr(iid) => (
                "Revoke Approval".to_string(),
                format!("Are you sure you want to revoke your approval on {mr_short} #{iid}?"),
                "Revoke".to_string(),
                vec![],
            ),
            ConfirmAction::RebaseMr(iid) => {
                let target = app
                    .listed_mr(&project_path, *iid)
                    .map(|m| m.target_branch.clone())
                    .unwrap_or_else(|| "target".to_string());
                (
                    format!("Rebase {mr_short} {marker}{iid}"),
                    format!(
                        "Rebase {marker}{iid} onto {target}?\n\nThis rewrites the commit history."
                    ),
                    "Rebase".to_string(),
                    vec![],
                )
            }
            ConfirmAction::SubmitReview(iid) => {
                let count = app.draft_comments.len();
                let noun = if count == 1 { "comment" } else { "comments" };
                (
                    "Submit Review".to_string(),
                    format!(
                        "You have {count} draft {noun} on {mr_short} #{iid}.\n\
                         Submit them as a review, keep them for later or discard them. \
                         Cancel returns to the diff."
                    ),
                    "Submit".to_string(),
                    vec![],
                )
            }
            ConfirmAction::CancelPipeline(id) => {
                let pipeline = kind.term("pipeline");
                (
                    format!("Cancel {pipeline} #{id}"),
                    format!(
                        "Are you sure you want to cancel {} #{id}?",
                        pipeline.to_lowercase()
                    ),
                    format!("Cancel {pipeline}"),
                    vec![],
                )
            }
            ConfirmAction::CancelJobs {
                pipeline_id,
                job_ids,
            } => {
                let pipeline = kind.term("pipeline").to_lowercase();
                let count = job_ids.len();
                let jobs = if count == 1 { "Job" } else { "Jobs" };
                (
                    format!("Cancel {count} {jobs}"),
                    format!(
                        "Are you sure you want to cancel {count} {} in {pipeline} #{pipeline_id}?",
                        jobs.to_lowercase()
                    ),
                    format!("Cancel {jobs}"),
                    vec![],
                )
            }
            ConfirmAction::RerunCommand(invocation) => {
                let body_note = if invocation.stdin.is_some() {
                    " with its recorded request body"
                } else {
                    ""
                };
                (
                    "Re-run Command".to_string(),
                    format!(
                        "Run again{body_note}: {}",
                        crate::utils::format::sanitize_untrusted(&invocation.command_line())
                    ),
                    "Re-run".to_string(),
                    vec![],
                )
            }
            ConfirmAction::MarkAllTodosRead => {
                let todos = kind.term("todo_plural");
                let body = if kind.is_github() {
                    "Mark every notification in your inbox as read, across all repositories?"
                        .to_string()
                } else {
                    "Mark every pending todo as done, across all projects?".to_string()
                };
                (
                    format!("Mark All {todos} Read"),
                    body,
                    "Mark All".to_string(),
                    vec![],
                )
            }
            ConfirmAction::StopEnvironment(environment) => {
                let name = crate::utils::format::sanitize_untrusted(&environment.name);
                let body = if kind.is_github() {
                    format!(
                        "Mark environment '{name}' inactive? GitHub has no stop action, so its \
                         live deployment, the newest that succeeded, is marked inactive."
                    )
                } else {
                    format!(
                        "Stop environment '{name}'? GitLab runs its stop action, which tears \
                         down review and other ephemeral environments."
                    )
                };
                (
                    format!("Stop Environment '{name}'"),
                    body,
                    "Stop".to_string(),
                    vec![],
                )
            }
            ConfirmAction::RollbackDeployment {
                environment,
                deployment,
            } => {
                let environment = crate::utils::format::sanitize_untrusted(environment);
                let sha = deployment.short_sha();
                let ref_name = crate::utils::format::sanitize_untrusted(&deployment.ref_name);
                let how = match &deployment.deployable {
                    Some(job) if !kind.is_github() => format!(
                        "re-runs its job '{}'",
                        crate::utils::format::sanitize_untrusted(&job.name)
                    ),
                    _ => "creates a deployment record of that commit, which only deploys if a \
                          workflow runs on the `deployment` event"
                        .to_string(),
                };
                (
                    format!("Roll Back '{environment}' to {sha}"),
                    format!(
                        "Re-deploy {sha} ({ref_name}) from deployment #{} to '{environment}'? \
                         This {how}.",
                        deployment.iid
                    ),
                    "Roll Back".to_string(),
                    vec![],
                )
            }
            ConfirmAction::EditProjectField(edit) => Self::project_field_dialog(edit),
            ConfirmAction::DeleteFilterPreset { tab, name } => {
                let name = crate::utils::format::sanitize_untrusted(name);
                (
                    "Delete Filter Preset".to_string(),
                    format!(
                        "Delete the {} filter preset \"{name}\"? It is removed from the config \
                         file it was saved in.",
                        tab.to_str()
                    ),
                    "Delete".to_string(),
                    vec![],
                )
            }
        };
        let merge_projects: Vec<String> = match &action {
            ConfirmAction::MergeMr(_) | ConfirmAction::MergeStack(_) => vec![project_path.clone()],
            ConfirmAction::BulkMergeMrs(items) => {
                let mut projects: Vec<String> = items
                    .iter()
                    .map(|(project, _)| app.scope.project_of(project).to_string())
                    .collect();
                projects.sort();
                projects.dedup();
                projects
            }
            _ => Vec::new(),
        };
        let mr_asks_for_squash = matches!(action, ConfirmAction::MergeMr(iid)
            if app.listed_mr(&project_path, iid).is_some_and(|mr| mr.squash));
        let extra_buttons = match &action {
            ConfirmAction::SubmitReview(_) => {
                vec![DialogChoice::KeepDrafts, DialogChoice::DiscardDrafts]
            }
            _ => Vec::new(),
        };

        let mut groups = Vec::new();
        if !body.is_empty() {
            groups.push(Group::note(NoteLevel::Info, body).with_id(Self::BODY));
        }
        groups.extend(options);
        let is_destructive = action.is_destructive();
        let submit_tone = if is_destructive {
            ButtonTone::Destructive
        } else {
            ButtonTone::Positive
        };
        let extras = extra_buttons.iter().map(|choice| {
            let tone = if choice.is_destructive() {
                ButtonTone::Destructive
            } else {
                ButtonTone::Neutral
            };
            Button::new(choice.label(), tone)
        });
        let buttons = ButtonRow::new(
            Button::new(submit_label, submit_tone),
            extras,
            Button::new("Cancel", ButtonTone::Neutral),
        );
        let mut form = Form::new(title, groups, buttons);
        if let ConfirmAction::EditProjectField(edit) = &action {
            if edit.editor == crate::domain::projects::FieldEditor::UnknownType {
                form.focus_group(Self::PROJECT_TYPE);
            } else {
                form.edit(Self::PROJECT_VALUE);
            }
        }

        let mut dialog = Self {
            action: action_clone,
            project_path,
            extra_buttons,
            methods: Vec::new(),
            mr_asks_for_squash,
            merge_projects,
            form: if is_destructive { form.danger() } else { form },
        };
        dialog.refresh_merge_methods(&app.merge_methods);
        dialog
    }

    /// The title, body, submit label and groups of the dialog that sets one
    /// field of a project item. Text, number and date values are typed in a
    /// line input that starts focused, a choice is a radio on the current
    /// value. A field whose values do not tell its type gets a `Type` radio
    /// before the input, focused instead when no item holds a value.
    fn project_field_dialog(
        edit: &crate::domain::projects::ProjectFieldEdit,
    ) -> (String, String, String, Vec<Group>) {
        use crate::domain::projects::FieldEditor;
        let item = crate::utils::format::sanitize_untrusted(&edit.item_label);
        let field = crate::utils::format::sanitize_untrusted(&edit.field.name);
        let (title, submit) = if edit.is_move {
            (format!("Move {item}"), "Move")
        } else {
            (format!("Set {field} of {item}"), "Set")
        };
        let current = if edit.current.is_empty() {
            "empty"
        } else {
            &edit.current
        };
        let mut body = format!(
            "{field} is {}.",
            crate::utils::format::sanitize_untrusted(current)
        );
        let mut groups = Vec::new();
        let value = match &edit.editor {
            FieldEditor::Choice(options) | FieldEditor::Iteration(options) if edit.is_move => {
                let selected = options
                    .iter()
                    .position(|option| option.name == edit.current)
                    .unwrap_or(0);
                let choices = options
                    .iter()
                    .map(|option| {
                        crate::utils::format::sanitize_untrusted(&option.name).into_owned()
                    })
                    .collect();
                Group::new(GroupKind::Radio(Radio::new(choices, selected)))
            }
            FieldEditor::Choice(options) | FieldEditor::Iteration(options) => {
                let selected = options
                    .iter()
                    .position(|option| option.name == edit.current)
                    .map_or(0, |index| index + 1);
                let choices = std::iter::once("Clear".to_string())
                    .chain(options.iter().map(|option| {
                        crate::utils::format::sanitize_untrusted(&option.name).into_owned()
                    }))
                    .collect();
                Group::new(GroupKind::Radio(Radio::new(choices, selected)))
            }
            typed @ (FieldEditor::Text | FieldEditor::Number | FieldEditor::Date) => {
                body.push_str(match typed {
                    FieldEditor::Number => " Type a number, empty clears it.",
                    FieldEditor::Date => " Type a date as YYYY-MM-DD, empty clears it.",
                    _ => " Type a value, empty clears it.",
                });
                Group::new(GroupKind::LineInput(LineInput::new(
                    edit.current.clone(),
                    None,
                )))
            }
            untyped @ (FieldEditor::UnknownType | FieldEditor::DateOrText) => {
                body.push_str(match untyped {
                    FieldEditor::DateOrText => {
                        " Type a date as YYYY-MM-DD or pick Text, empty clears it."
                    }
                    _ => " Pick its type and type a value, empty clears it.",
                });
                let types = untyped
                    .value_types()
                    .iter()
                    .map(|value_type| value_type.label().to_string())
                    .collect();
                groups.push(
                    Group::new(GroupKind::Radio(Radio::new(types, 0)))
                        .with_id(Self::PROJECT_TYPE)
                        .with_label("Type"),
                );
                Group::new(GroupKind::LineInput(LineInput::new(
                    edit.current.clone(),
                    None,
                )))
            }
        };
        groups.push(value.with_id(Self::PROJECT_VALUE).with_label(field));
        (title, body, submit.to_string(), groups)
    }

    /// The call a project field dialog's value asks for. `Err` names why
    /// what was typed cannot be sent. `None` for any other dialog.
    pub fn project_item_edit(
        &self,
    ) -> Option<Result<crate::domain::projects::ProjectItemEdit, String>> {
        let ConfirmAction::EditProjectField(edit) = &self.action else {
            return None;
        };
        let choice = self
            .form
            .radio(Self::PROJECT_VALUE)
            .or_else(|| self.form.radio(Self::PROJECT_TYPE))
            .map_or(0, |radio| radio.selected);
        let typed = self
            .form
            .line_input(Self::PROJECT_VALUE)
            .map(|input| input.buffer.value())
            .unwrap_or_default();
        Some(edit.edit_with(choice, typed))
    }

    /// Why Submit cannot go through yet: a merge without a method, or a
    /// project value that does not fit its field. `None` when it can.
    pub fn submit_blocker(&self) -> Option<String> {
        self.merge_blocker()
            .or_else(|| self.project_item_edit()?.err())
    }

    /// The method radio, empty and loading until the projects' merge
    /// settings are read: their methods arrive through
    /// [`Self::refresh_merge_methods`].
    fn methods_group() -> Group {
        Group::new(GroupKind::Radio(Radio::new(Vec::new(), 0)))
            .with_id(Self::METHODS)
            .with_label("Merge method")
            .loading()
    }

    fn merge_options_group() -> Group {
        let toggles = MergeToggle::ALL
            .iter()
            .map(|toggle| Toggle::new(toggle.label(), toggle.is_on_by_default()))
            .collect();
        Group::new(GroupKind::Toggles(Toggles::new(toggles)))
            .with_id(Self::MERGE_OPTIONS)
            .with_label("Options")
    }

    /// The items of a bulk merge, by title when the row is listed, else by
    /// reference alone. The reference names the project in group scope,
    /// where the same iid recurs across projects, and for an unlisted row.
    fn bulk_merge_items(app: &App, items: &[(String, u64)], marker: &str) -> Group {
        let entries = items
            .iter()
            .map(|(project_path, iid)| {
                let title = app.listed_mr(project_path, *iid).map(|mr| &mr.title);
                let project = if app.scope.is_group() || title.is_none() {
                    project_path.as_str()
                } else {
                    ""
                };
                let reference = format!("{project}{marker}{iid}");
                ListEntry::queued(match title {
                    Some(title) => format!("{reference}: {title}"),
                    None => reference,
                })
            })
            .collect();
        Group::new(GroupKind::ItemList(ItemList { entries }))
    }
}

#[cfg(test)]
impl App {
    /// Replaces the system clipboard with one that keeps the last text
    /// copied, in the returned cell.
    pub(crate) fn record_clipboard(&mut self) -> std::rc::Rc<std::cell::RefCell<Option<String>>> {
        struct RecordingClipboard(std::rc::Rc<std::cell::RefCell<Option<String>>>);

        impl ClipboardWriter for RecordingClipboard {
            fn set_text(&mut self, text: String) -> anyhow::Result<()> {
                *self.0.borrow_mut() = Some(text);
                Ok(())
            }
        }

        let copied = std::rc::Rc::new(std::cell::RefCell::new(None));
        self.clipboard = Box::new(RecordingClipboard(copied.clone()));
        copied
    }
}

#[cfg(test)]
impl SubmitDialog {
    pub(crate) fn is_on_submit(&self) -> bool {
        self.form.focused_button() == Some(Self::SUBMIT_BUTTON_INDEX)
    }

    pub(crate) fn is_on_cancel(&self) -> bool {
        self.form.cancel().is_some() && self.form.focused_button() == self.form.cancel()
    }

    pub(crate) fn body(&self) -> &str {
        match self.form.group(Self::BODY).map(|group| &group.kind) {
            Some(GroupKind::Note(note)) => &note.text,
            _ => "",
        }
    }
}

/// Every key sequence bound to any action.
fn key_sequences(keybindings: &crate::keymap::Keymap) -> crate::keybinding::KeySequences {
    crate::keybinding::KeySequences::new(keybindings.all_bindings())
}

/// Why a tab shows rows that may be out of date. Kept per tab in
/// `TabFetches::stale` until that tab's own fetch succeeds. A child list on
/// the Pipelines tab has its own record, `Descent::refresh_failed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaleData {
    /// Loaded from the offline cache; the tab's refresh has not landed yet.
    FromCache,
    /// The tab's refresh failed, so the cached rows are still on screen.
    RefreshFailed,
}

impl StaleData {
    pub fn label(self) -> &'static str {
        match self {
            StaleData::FromCache => "Loaded from offline cache",
            StaleData::RefreshFailed => "Offline: refresh failed, showing cached data",
        }
    }
}

/// Deployments fetched for one environment, shown in the Environments detail
/// pane only while that environment stays highlighted.
pub struct EnvironmentDeployments {
    pub environment: String,
    pub table: StatefulTable<crate::domain::deployments::Deployment>,
    /// Navigation keys move through the deployments instead of the
    /// environment list.
    pub is_focused: bool,
}

impl EnvironmentDeployments {
    pub fn selected(&self) -> Option<&crate::domain::deployments::Deployment> {
        self.table
            .state
            .selected()
            .and_then(|idx| self.table.items.get(idx))
    }
}

/// A pull request's GitHub "Viewed" sync with what it needs once its diff is
/// closed or the scope switched. Batches go out through the client that
/// opened the diff: after a scope switch `App::gitlab_client` is being
/// rebuilt, or reaches another host. `project_path` and `mr_iid` name the
/// saved marks a settled request corrects, and `scopes` every cache a diff
/// of the pull request saved them in.
pub struct PullRequestViewedSync {
    pub sync: ViewedSync,
    pub client: crate::domain::client::GitlabClient,
    pub scopes: HashSet<crate::scope::Scope>,
    pub project_path: String,
    pub mr_iid: u64,
}

/// Drops the marks of an MR/PR that a settled viewed sync left unviewed on
/// GitHub. Returns whether any was dropped.
fn drop_unviewed_marks(
    review_marks: &mut HashMap<String, HashMap<u64, HashMap<String, String>>>,
    project_path: &str,
    mr_iid: u64,
    corrections: &[(String, bool)],
) -> bool {
    let Some(project_marks) = review_marks.get_mut(project_path) else {
        return false;
    };
    let Some(marks) = project_marks.get_mut(&mr_iid) else {
        return false;
    };
    let saved = marks.len();
    for (path, viewed) in corrections {
        if !viewed {
            marks.remove(path);
        }
    }
    if marks.len() == saved {
        return false;
    }
    if marks.is_empty() {
        project_marks.remove(&mr_iid);
        if project_marks.is_empty() {
            review_marks.remove(project_path);
        }
    }
    true
}

/// A pipeline opening in flight on the Jobs tab, what it opens, and whether
/// a refetch of Jobs waits for its reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpeningPipeline {
    /// The Jobs request that fetches what lies below the pipeline.
    pub request: crate::tab_fetches::RequestId,
    /// The same fetch as a request for the pipeline's cached jobs.
    pub jobs_request: crate::pipeline_jobs::JobsRequest,
    pub pipeline_id: u64,
    /// The project the pipeline belongs to.
    pub project: String,
    pub opening: crate::handlers::tabs::PipelineOpening,
    /// A mutation refetch of the Jobs tab waits until the opening's reply is
    /// applied, in the `PipelineOpened` arm of `events::apply`.
    pub refetch_jobs: bool,
    /// This opening, or an opening it replaced, superseded a Jobs fetch in
    /// flight, which begins again once the opening's reply is applied unless
    /// that reply puts the pipeline's jobs on the Jobs tab.
    pub superseded_jobs_fetch: bool,
}

pub struct App {
    pub config: Config,
    /// Resolved from `config.theme_preset`, `config.theme` and
    /// `terminal_appearance`. Only `apply_config`, `set_terminal_appearance`
    /// and the theme picker's preview (`sync_theme_preview`) refresh it.
    pub theme: Theme,
    /// What the terminal reported about its background at startup. Only
    /// asked when the startup config follows it.
    pub terminal_appearance: Option<crate::config::Appearance>,
    /// The preset the open theme picker paints `theme` with.
    pub theme_preview: Option<String>,
    /// Built from `config.icons`. Only `apply_config` refreshes it.
    pub icons: Arc<Icons>,
    /// Keys typed towards a key sequence. The event loop feeds every
    /// keypress through `receive_key` and dispatches what it resolves to.
    pub key_buffer: crate::keybinding::KeyBuffer,
    /// Validated `[[custom_keybindings.<pane>]]` entries, rebuilt whenever
    /// the config is loaded.
    pub custom_commands: crate::custom_commands::CustomCommands,
    pub active_tab: Tab,
    pub scope: crate::scope::Scope,
    pub prev_scope: Option<crate::scope::Scope>,
    /// Bumped on every repository/group switch; background fetches carry the
    /// value current when they started (see `scoped_sender`).
    pub scope_generation: crate::event::ScopeGeneration,
    pub group_repos: Vec<String>,
    pub project_cache: crate::utils::cache::ProjectCache,
    pub gitlab_client: Option<crate::domain::client::GitlabClient>,
    pub terminal_commands: CommandLog,
    pub terminal_wrap: bool,
    pub terminal_status_filter: StatusFilter,
    pub terminal_inspector: Option<TerminalInspector>,
    pub issues: ListTab<IssueColumn>,
    pub mrs: ListTab<MrColumn>,
    pub search_query: String,
    pub is_typing_search: bool,
    pub active_pipeline_id: Option<u64>,
    pub active_pipeline_project: Option<String>,
    pub pending_pipeline_select: Option<u64>,
    pub pending_mr_select: Option<u64>,
    pub pending_issue_select: Option<u64>,
    pub job_trace: Option<crate::ui::job_trace::JobTraceView>,
    notices: crate::notice::NoticeQueue,
    last_request_tag: crate::notice::RequestTag,
    pub runners: ListTab<RunnerColumn>,
    pub releases: ListTab<ReleaseColumn>,
    pub pipeline_jobs: crate::pipeline_jobs::PipelineJobs,
    pub pipeline_descent: crate::pipeline_descent::Descent,
    /// Issue iids whose `related_mrs` is currently being fetched. Distinct
    /// from `Issue::related_mrs == None` (genuinely not fetched) — only set
    /// once a `spawn_fetch_related_mrs` task is in flight.
    pub fetching_related_mrs: std::collections::HashSet<u64>,
    /// Issue iid whose related-MRs fetch has been *requested* by a keypress
    /// but not yet dispatched. Set by `maybe_fetch_related_mrs`; cleared by
    /// `dispatch_pending_related_mrs_fetch` once the debounce elapses. Lets
    /// j/k scrolling request fetches cheaply without firing one
    /// `gh api graphql` call per issue scrolled past.
    pub pending_related_mrs_iid: Option<u64>,
    /// Wall-clock timestamp of the most recent request in
    /// `pending_related_mrs_iid`. The dispatcher only fires the actual fetch
    /// once this is older than the debounce window, so the GraphQL call lands
    /// for the issue the user actually stopped on.
    pub pending_related_mrs_since: Option<std::time::Instant>,
    /// MR iids whose `related_issues` is currently being fetched.
    pub fetching_mr_related_issues: std::collections::HashSet<u64>,
    /// MR iid whose related-issues fetch has been *requested* by a keypress
    /// but not yet dispatched.
    pub pending_mr_related_issues_iid: Option<u64>,
    /// Wall-clock timestamp of the most recent request in `pending_mr_related_issues_iid`.
    pub pending_mr_related_issues_since: Option<std::time::Instant>,
    /// Stack knowledge gathered this session, by project path then PR number.
    /// List fetches return PRs without stack data, so this is what survives a
    /// refresh; `apply_pr_stacks` copies it onto `mrs.items`.
    pub pr_stacks: std::collections::HashMap<
        String,
        std::collections::HashMap<u64, crate::domain::mr::StackLookup>,
    >,
    /// PRs (project path, number) whose on-demand stack fetch is in flight.
    pub fetching_pr_stacks: std::collections::HashSet<(String, u64)>,
    /// PR whose stack fetch a key press is waiting on, and what to do once it
    /// lands: the key was pressed before the session knew the stack.
    pub pending_stack_action: Option<((String, u64), StackAction)>,
    /// The merge methods each project allows, read once per session when a
    /// merge dialog first needs them.
    pub merge_methods: HashMap<String, crate::domain::mr::MergeMethods>,
    /// Projects whose merge methods are being read.
    pub fetching_merge_methods: HashSet<String>,
    /// Worktree paths an MR/PR head is being checked out in.
    pub checking_out_worktrees: HashSet<String>,
    /// PR open in the inspector and when it got there. Its stack is fetched
    /// only once it has stayed selected for the debounce window.
    pub pr_stack_candidate: Option<((String, u64), std::time::Instant)>,
    pub tab_fetches: crate::tab_fetches::TabFetches,
    /// The server state queries in effect when `take_state_query_refetches`
    /// last ran; `None` until it first runs for the current scope.
    pub observed_state_queries: Option<StateQueries>,
    /// Mapping from the `all_items` display strings to the absolute on-disk
    /// path for the active `switch_repo` selector. Lets the overlay render
    /// the basename (and a muted absolute path) in each row while the
    /// submit handler still gets the path it needs for `set_current_dir`.
    /// Rebuilt on every `handle_switch_repo`; stale entries left behind
    /// after the overlay closes are harmless (nothing reads them until
    /// the next switcher open).
    pub switch_repo_paths: std::collections::HashMap<String, String>,
    /// Display strings in the active `switch_repo` selector that are groups
    /// (not repos). Lets the overlay render group rows with an icon and the
    /// submit handler decide group-vs-repo without parsing prefixes.
    /// Rebuilt on every `handle_switch_repo`, same lifecycle as
    /// `switch_repo_paths`.
    pub switch_repo_groups: std::collections::HashSet<String>,
    pub page_size_input: String,
    pub jobs: ListTab<JobColumn>,
    pub detail_scroll: u16,
    pub selected_pipelines: std::collections::HashSet<u64>,
    pub selected_jobs: std::collections::HashSet<u64>,
    pub selected_issues: std::collections::HashSet<(String, u64)>,
    pub selected_mrs: std::collections::HashSet<(String, u64)>,
    /// Rows whose assignee calls are running, by key. The people picker does
    /// not open on them. A scope change empties the set, though calls started
    /// before it run on.
    pub assigning: HashSet<(crate::people_picker::Assignable, (String, u64))>,
    pub selected_branches: std::collections::HashSet<String>,
    /// Notification ids picked for a batch read/done on the Todos tab.
    pub selected_todos: std::collections::HashSet<String>,
    /// GitHub notifications whose detail fetch is in flight.
    pub fetching_todo_details: std::collections::HashSet<String>,
    /// Why a notification's detail fetch failed, by id. Kept so the
    /// inspector says so instead of fetching again on every tick.
    pub failed_todo_details: std::collections::HashMap<String, String>,
    /// Notification in the inspector whose detail fetch waits for the cursor
    /// to rest, and since when.
    pub todo_detail_candidate: Option<(String, std::time::Instant)>,
    /// When true, moving the cursor through Issues/MRs marks each visited
    /// item into the selection set (yazi-style "select mode"). `Space` still
    /// toggles the current item individually regardless of this flag.
    pub select_mode: bool,
    pub details_zoomed: bool,
    /// Captured when the edit menu opens so Esc can restore the previous
    /// zoom state (e.g. back to the zoomed PREVIEW if the user entered
    /// edit via double-Enter, back to NORMAL if they entered via `e`).
    pub prev_details_zoomed: bool,
    pub detail_visible: bool,
    /// Preview visibility of the tabs not on screen, restored by
    /// `set_active_tab` when the user comes back to them.
    pub preview_visible_by_tab: std::collections::HashMap<Tab, bool>,
    /// Column order per tab, from the saved column list or the Configure
    /// View. Columns it does not list follow the listed ones in their
    /// built-in order. Tabs without an entry use the built-in order.
    pub column_order: std::collections::HashMap<Tab, Vec<String>>,
    /// Set by the handler when a keypress should jump the detail pane to
    /// its last rendered line. Only the render pass knows the pane's actual
    /// `max`, so it resolves the flag in the same frame and clears it.
    pub detail_scroll_to_bottom: bool,
    pub job_trace_loading: bool,
    /// The pipeline opening in flight on the Jobs tab, until its reply is
    /// applied. See `waits_for_pipeline_opening`.
    pub opening_pipeline: Option<OpeningPipeline>,
    /// Job whose trace opens in the editor once its in-flight fetch lands.
    pub pending_job_trace_editor: Option<u64>,
    /// Deployment whose job log opens in the editor once its in-flight fetch
    /// lands.
    pub pending_deployment_log: Option<u64>,
    /// Job whose log scrolls to its first failure once its in-flight fetch
    /// lands.
    pub pending_job_trace_failure: Option<u64>,
    /// Log line the job trace pane scrolls to on its next draw, which alone
    /// knows the row a line starts at once wrapped.
    pub job_trace_scroll_to_line: Option<usize>,
    pub job_trace_wrap: bool,
    pub job_trace_search_query: String,
    pub job_trace_searching: bool,
    pub job_trace_follow: bool,
    /// A follow-mode read of the shown job log is in flight. Unlike
    /// `job_trace_loading` it keeps the log on screen.
    pub job_trace_poll_in_flight: bool,
    pub job_trace_last_refresh: std::time::Instant,

    pub modal_stack: Vec<Modal>,
    pub help_search_query: String,
    /// Highlighted entry of the help list, clamped by the renderer to the
    /// entries the current context and filter show.
    pub help_selected: usize,
    /// Scroll offset of the help table, kept across frames.
    pub help_table_state: ratatui::widgets::TableState,
    /// Where the last draw put the help overlay's filter box and table.
    pub help_layout: Option<crate::form::FormLayout>,
    /// Where the last draw put the open selector's filter box and list.
    pub selector_layout: Option<crate::form::FormLayout>,
    pub current_comments: Vec<crate::domain::mr::DiscussionNote>,
    pub last_fetched_mr_iid: Option<u64>,

    pub diff_loading: bool,
    pub todos: ListTab<TodoColumn>,
    clipboard: Box<dyn ClipboardWriter>,
    /// Where background tasks report. `App::default()` holds a sender whose
    /// receiver is already gone, so whatever is sent before the event loop
    /// installs its own is dropped.
    pub tx: tokio::sync::mpsc::UnboundedSender<crate::event::Event>,
    pub enabled_columns: std::collections::HashMap<Tab, std::collections::HashSet<String>>,
    pub in_review_mode: bool,
    /// Session-wide "hide reviewed files" preference for the diff file tree.
    pub hide_reviewed_files: bool,
    /// Files folded or unfolded by hand (`F`) this session, by project path
    /// and MR/PR iid, overriding `review.collapsed_files` when the diff is
    /// opened again.
    pub diff_fold_overrides: HashMap<(String, u64), HashMap<String, bool>>,
    /// File and hunk marks made on since-review diffs this session, by
    /// project path, MR/PR iid and range. Never saved or synced.
    pub since_review_marks:
        HashMap<(String, u64, crate::domain::review::ReviewedRange), SinceReviewMarks>,
    /// Session-wide diff layout, `Auto` until a layout key pins one.
    pub diff_layout: DiffLayout,
    /// GitHub "Viewed" sync of each pull request opened this session, by
    /// GraphQL node id. It outlives the diff view and the scope it was opened
    /// in, so intents queued just before closing the diff or switching scope
    /// still go out, and a reopened diff waits for the request the closed one
    /// sent.
    pub viewed_syncs: HashMap<String, PullRequestViewedSync>,
    /// Pipelines watched with `w`, for the session: a scope switch keeps them.
    pub pipeline_watches: crate::pipeline_watch::PipelineWatches,
    /// Viewed-sync requests settled this session, across pull requests. A
    /// diff fetch carries the count it started at back on `DiffFetched`.
    pub viewed_settles: SettleCount,
    pub draft_comments: Vec<DraftComment>,
    /// Saved drafts of the open diff whose lines are no longer in it. They
    /// are never shown or submitted, and are written back with
    /// `draft_comments` so the cache keeps them until they match again or
    /// the user discards.
    pub stale_draft_comments: Vec<DraftComment>,
    pub page_size: usize,
    pub milestones: ListTab<MilestoneColumn>,
    pub selected_milestone_issues: Option<Vec<crate::domain::issues::Issue>>,
    pub selected_milestone_iid: Option<u64>,
    pub milestone_prefetch: Option<crate::effect::CancelHandle>,
    pub milestone_issues_cache: std::collections::HashMap<u64, Vec<crate::domain::issues::Issue>>,
    /// `(closed, total)` issue counts per milestone iid, derived from
    /// `issues.items.iter().filter_map(|i| i.milestone.as_ref())`.
    /// Populated on every IssuesFetched and on cache load. Used by the
    /// Milestones progress column to avoid per-row API calls.
    pub milestone_progress_cache: std::collections::HashMap<u64, (usize, usize)>,
    pub terminal_scroll: usize,
    pub dashboard: crate::dashboard::DashboardState,
    /// The moment the Dashboard's cards and queue tables count from, moved
    /// on by `advance_dashboard_clock` once a minute.
    pub dashboard_clock: crate::domain::dashboard::Now,
    pub branches: ListTab<BranchColumn>,
    pub environments: ListTab<EnvironmentColumn>,
    pub project_items: ListTab<ProjectItemColumn>,
    /// The Projects tab's board and its view.
    pub projects: ProjectsTab,
    pub environment_deployments: Option<EnvironmentDeployments>,
    pub group_by_column: std::collections::HashMap<Tab, Option<String>>,
    pub group_ascending: std::collections::HashMap<Tab, bool>,
    pub group_list_state: ratatui::widgets::ListState,
    pub group_items: Vec<GroupItem>,
    pub column_filters: std::collections::HashMap<
        Tab,
        std::collections::HashMap<String, std::collections::HashSet<String>>,
    >,
    /// The values each column hides, beside the ones `column_filters` keeps.
    pub column_exclusions: std::collections::HashMap<
        Tab,
        std::collections::HashMap<String, std::collections::HashSet<String>>,
    >,
    pub layout: Option<crate::ui::layout::LayoutPlan>,
    pub content_rect: Option<Rect>,
    pub detail_rect: Option<Rect>,
    pub top_nav_hits: Vec<(Rect, Tab)>,
    pub overlay_stack: Vec<(OverlayKind, Rect)>,
    pub cached_labels: Vec<String>,
    /// Real per-label colors fetched from the API (name → color).
    pub label_colors: std::collections::HashMap<String, ratatui::style::Color>,
    pub cached_members: Vec<String>,
    pub last_attr_refresh: std::time::Instant,
    /// When the active tab's list was last refreshed, by the user or by the
    /// periodic refresh of `refresh_timer_tab`.
    pub last_list_refresh: std::time::Instant,
    /// The tab `last_list_refresh` times. Switching tabs restarts the timer.
    pub refresh_timer_tab: Tab,
    /// The time the latest `Event::Tick` carried. Code outside the tick
    /// that needs the time, such as a fetch failure's backoff, reads it here.
    pub last_tick: std::time::Instant,
    /// (project path, iid) of the milestone whose deletion is in flight.
    pub pending_delete_milestone: Option<(String, u64)>,
    /// (project path, tag) of the release whose deletion is in flight.
    pub pending_delete_release: Option<(String, String)>,
}

impl Default for App {
    fn default() -> Self {
        Self::with_config(Config::default())
    }
}

impl App {
    fn with_config(config: Config) -> Self {
        let key_buffer = crate::keybinding::KeyBuffer::new(key_sequences(&config.keybindings));
        Self {
            theme: config.resolve_theme(None),
            terminal_appearance: None,
            theme_preview: None,
            icons: Arc::new(config.icons.icons()),
            config: config.clone(),
            key_buffer,
            custom_commands: crate::custom_commands::CustomCommands::default(),
            active_tab: Tab::default(),
            scope: crate::scope::Scope::default(),
            prev_scope: None,
            scope_generation: crate::event::ScopeGeneration::default(),
            group_repos: vec![],
            project_cache: crate::utils::cache::ProjectCache::default(),
            gitlab_client: None,
            terminal_commands: CommandLog::default(),
            terminal_wrap: false,
            terminal_status_filter: StatusFilter::default(),
            terminal_inspector: None,
            issues: ListTab::default(),
            mrs: ListTab::default(),
            search_query: String::new(),
            is_typing_search: false,
            active_pipeline_id: None,
            active_pipeline_project: None,
            pending_pipeline_select: None,
            pending_mr_select: None,
            pending_issue_select: None,
            job_trace: None,
            notices: crate::notice::NoticeQueue::default(),
            last_request_tag: crate::notice::RequestTag::default(),
            runners: ListTab::default(),
            releases: ListTab::default(),
            pipeline_jobs: crate::pipeline_jobs::PipelineJobs::default(),
            pipeline_descent: Default::default(),
            fetching_related_mrs: std::collections::HashSet::new(),
            pending_related_mrs_iid: None,
            pending_related_mrs_since: None,
            fetching_mr_related_issues: std::collections::HashSet::new(),
            pending_mr_related_issues_iid: None,
            pending_mr_related_issues_since: None,
            pr_stacks: std::collections::HashMap::new(),
            fetching_pr_stacks: std::collections::HashSet::new(),
            pending_stack_action: None,
            merge_methods: HashMap::new(),
            fetching_merge_methods: HashSet::new(),
            checking_out_worktrees: HashSet::new(),
            pr_stack_candidate: None,
            tab_fetches: crate::tab_fetches::TabFetches::default(),
            observed_state_queries: None,
            switch_repo_paths: std::collections::HashMap::new(),
            switch_repo_groups: std::collections::HashSet::new(),
            page_size_input: String::new(),
            jobs: ListTab::default(),
            detail_scroll: 0,
            selected_pipelines: std::collections::HashSet::new(),
            selected_jobs: std::collections::HashSet::new(),
            selected_issues: std::collections::HashSet::new(),
            selected_mrs: std::collections::HashSet::new(),
            assigning: HashSet::new(),
            selected_branches: std::collections::HashSet::new(),
            selected_todos: std::collections::HashSet::new(),
            fetching_todo_details: std::collections::HashSet::new(),
            failed_todo_details: std::collections::HashMap::new(),
            todo_detail_candidate: None,
            select_mode: false,
            details_zoomed: false,
            prev_details_zoomed: false,
            detail_visible: false,
            preview_visible_by_tab: std::collections::HashMap::new(),
            column_order: std::collections::HashMap::new(),
            detail_scroll_to_bottom: false,
            job_trace_loading: false,
            opening_pipeline: None,
            pending_job_trace_editor: None,
            pending_deployment_log: None,
            pending_job_trace_failure: None,
            job_trace_scroll_to_line: None,
            job_trace_wrap: false,
            job_trace_search_query: String::new(),
            job_trace_searching: false,
            job_trace_follow: false,
            job_trace_poll_in_flight: false,
            job_trace_last_refresh: std::time::Instant::now(),

            modal_stack: Vec::new(),
            help_search_query: String::new(),
            help_selected: 0,
            help_table_state: ratatui::widgets::TableState::default(),
            help_layout: None,
            selector_layout: None,
            current_comments: Vec::new(),
            last_fetched_mr_iid: None,
            diff_loading: false,
            todos: ListTab::default(),
            clipboard: Box::new(SystemClipboard::default()),
            tx: tokio::sync::mpsc::unbounded_channel().0,
            enabled_columns: {
                let mut ec = std::collections::HashMap::new();
                for tab in Tab::ALL {
                    let set: std::collections::HashSet<String> = tab
                        .default_columns(BackendKind::GitLab, false)
                        .iter()
                        .map(|s| s.to_string())
                        .collect();
                    ec.insert(tab, set);
                }
                ec
            },
            in_review_mode: false,
            hide_reviewed_files: false,
            diff_fold_overrides: HashMap::new(),
            since_review_marks: HashMap::new(),
            diff_layout: DiffLayout::Auto,
            viewed_syncs: HashMap::new(),
            pipeline_watches: crate::pipeline_watch::PipelineWatches::default(),
            viewed_settles: SettleCount::default(),
            draft_comments: Vec::new(),
            stale_draft_comments: Vec::new(),
            page_size: config.page_size,
            milestones: ListTab::default(),
            selected_milestone_issues: None,
            selected_milestone_iid: None,
            milestone_prefetch: None,
            milestone_issues_cache: std::collections::HashMap::new(),
            milestone_progress_cache: std::collections::HashMap::new(),
            terminal_scroll: 0,
            dashboard: crate::dashboard::DashboardState::default(),
            dashboard_clock: crate::domain::dashboard::Now::current(config.dashboard.idle_days()),
            branches: ListTab::default(),
            environments: ListTab::default(),
            project_items: ListTab::default(),
            projects: ProjectsTab::default(),
            environment_deployments: None,
            group_by_column: std::collections::HashMap::new(),
            group_ascending: std::collections::HashMap::new(),
            group_list_state: ratatui::widgets::ListState::default(),
            group_items: Vec::new(),
            column_filters: std::collections::HashMap::new(),
            column_exclusions: std::collections::HashMap::new(),
            layout: None,
            content_rect: None,
            detail_rect: None,
            top_nav_hits: Vec::new(),
            overlay_stack: vec![],
            cached_labels: Vec::new(),
            label_colors: std::collections::HashMap::new(),
            cached_members: Vec::new(),
            last_attr_refresh: std::time::Instant::now(),
            last_list_refresh: std::time::Instant::now(),
            refresh_timer_tab: Tab::default(),
            last_tick: std::time::Instant::now(),
            pending_delete_milestone: None,
            pending_delete_release: None,
        }
    }
}

/// Map a milestone's raw `state` field to the uppercase display text the
/// Milestones State column shows, filters and searches by.
pub(crate) fn milestone_state_display(raw: &str) -> &'static str {
    match raw {
        "active" => "ACTIVE",
        "closed" => "CLOSED",
        // Unknown or missing states (very old cached data may lack the
        // field) render as an empty cell.
        _ => "",
    }
}

/// The Runners Status filters the `cycle_status` key steps through, in order,
/// before it shows every status again.
const RUNNER_STATUS_CYCLE: &[crate::domain::runners::RunnerStatus] = &[
    crate::domain::runners::RunnerStatus::Online,
    crate::domain::runners::RunnerStatus::Paused,
    crate::domain::runners::RunnerStatus::Offline,
];

/// `RUNNER_STATUS_CYCLE` without `Paused`, for a backend whose runners can
/// never be paused, where the step would otherwise empty the table.
const UNPAUSABLE_RUNNER_STATUS_CYCLE: &[crate::domain::runners::RunnerStatus] = &[
    crate::domain::runners::RunnerStatus::Online,
    crate::domain::runners::RunnerStatus::Offline,
];

const PIPELINE_STATUS_COLUMN: &str = "Status";

/// The Status cell texts the pipeline status filter key steps through.
const PIPELINE_STATUS_FILTER_CYCLE: [&str; 3] = ["RUNNING", "FAILED", "SUCCESS"];

pub(crate) fn is_text_column(col: &str) -> bool {
    matches!(
        col,
        "Project" | "Title" | "Name" | "Ref" | "Tag" | "Release Name"
    )
}

/// Whether `a` and `b` are the same value to an exclusion of `col`: text
/// columns ignore case, runner tags match exactly, the rest accept the raw
/// API values older configs saved.
fn excludes_alike(col: &str, a: &str, b: &str) -> bool {
    if is_text_column(col) {
        a.to_lowercase() == b.to_lowercase()
    } else if col == crate::ui::list_tab::ColumnDef::label(RunnerColumn::Tags) {
        a == b
    } else {
        column_filter_matches(col, &[a.to_string()], &HashSet::from([b.to_string()]))
    }
}

/// Whether a row whose `col` cell has `values` is hidden by the column
/// exclusion `excluded`. Text columns compare whole values ignoring case,
/// since the substring match of `column_filter_matches` would hide rows the
/// user never picked. The rest match like the filter does.
pub(crate) fn column_filter_excludes(
    col: &str,
    values: &[String],
    excluded: &HashSet<String>,
) -> bool {
    if is_text_column(col) {
        values
            .iter()
            .any(|v| excluded.iter().any(|s| excludes_alike(col, s, v)))
    } else {
        column_filter_matches(col, values, excluded)
    }
}

/// Whether a row whose `col` cell has `values` passes the column filter
/// `selected`. Text columns match case-insensitive substrings; the rest
/// match exactly, also accepting the raw API values older configs saved.
pub(crate) fn column_filter_matches(
    col: &str,
    values: &[String],
    selected: &HashSet<String>,
) -> bool {
    if is_text_column(col) {
        values.iter().any(|v| {
            selected.contains(v)
                || selected.iter().any(|s| {
                    let norm_v = v.to_lowercase();
                    let norm_s = s.to_lowercase();
                    norm_v == norm_s || norm_v.contains(&norm_s) || norm_s.contains(&norm_v)
                })
        })
    } else {
        values.iter().any(|v| {
            let norm_v = App::normalize_filter_value(v);
            selected.contains(v)
                || selected.contains(norm_v)
                || selected.iter().any(|s| {
                    let norm_s = App::normalize_filter_value(s);
                    norm_s == v.as_str() || norm_s == norm_v
                })
        })
    }
}

/// The Runners `Active` cell text, matching the `YES`/`NO` of the Branches
/// boolean columns. The column filter picker, search, group-by and the
/// inspector all read it so they agree with what the table shows.
pub(crate) fn runner_active_display(active: bool) -> &'static str {
    if active { "YES" } else { "NO" }
}

macro_rules! define_modal_accessors {
    ($getter:ident, $getter_mut:ident, $closer:ident, $popper:ident, $variant:ident, $kind:ident, $ty:ty) => {
        pub fn $getter(&self) -> Option<&$ty> {
            self.modal_stack.iter().rev().find_map(|m| match m {
                Modal::$variant(val) => Some(val.as_ref()),
                _ => None,
            })
        }

        pub fn $getter_mut(&mut self) -> Option<&mut $ty> {
            self.modal_stack.iter_mut().rev().find_map(|m| match m {
                Modal::$variant(val) => Some(val.as_mut()),
                _ => None,
            })
        }

        pub fn $closer(&mut self) {
            self.close_modal_kind(ModalKind::$kind);
        }

        pub fn $popper(&mut self) -> Option<Box<$ty>> {
            let idx = self
                .modal_stack
                .iter()
                .rposition(|m| matches!(m, Modal::$variant(_)))?;
            match self.modal_stack.remove(idx) {
                Modal::$variant(val) => Some(val),
                _ => None,
            }
        }
    };
    ($getter:ident, $getter_mut:ident, $opener:ident, $closer:ident, $popper:ident, $variant:ident, $kind:ident, $ty:ty) => {
        define_modal_accessors!($getter, $getter_mut, $closer, $popper, $variant, $kind, $ty);

        pub fn $opener(&mut self, val: $ty) {
            self.$closer();
            self.push_modal(Modal::$variant(Box::new(val)));
        }
    };
}

impl App {
    pub fn captures_text(&self) -> bool {
        self.modal_stack.last().is_some_and(|m| m.captures_text())
    }

    pub fn layout_state(&self) -> crate::ui::layout::LayoutState {
        crate::ui::layout::LayoutState {
            active_tab: self.active_tab,
            detail_visible: self.detail_visible,
            details_zoomed: self.preview_zoomed(),
            edit_zoomed: self.edit_menu().is_some(),
        }
    }

    pub fn compute_layout(&self, size: Rect) -> crate::ui::layout::LayoutPlan {
        crate::ui::layout::LayoutPlan::compute(crate::ui::layout::LayoutInputs {
            size,
            panes: crate::ui::layout::PaneSettings::from(&self.config.layout),
            state: self.layout_state(),
        })
    }

    pub fn has_modal(&self) -> bool {
        !self.modal_stack.is_empty()
    }

    pub fn push_modal(&mut self, modal: Modal) {
        self.modal_stack.push(modal);
    }

    pub fn top_modal(&self) -> Option<&Modal> {
        self.modal_stack.last()
    }

    pub fn close_modal_kind(&mut self, kind: ModalKind) {
        self.modal_stack.retain(|m| m.kind() != kind);
    }

    define_modal_accessors!(
        edit_menu,
        edit_menu_mut,
        close_edit_menu,
        pop_edit_menu,
        EditMenu,
        EditMenu,
        EditMenu
    );
    define_modal_accessors!(
        selector,
        selector_mut,
        open_selector,
        close_selector,
        pop_selector,
        Selector,
        Selector,
        Selector
    );
    define_modal_accessors!(
        text_input,
        text_input_mut,
        open_text_input,
        close_text_input,
        pop_text_input,
        Text,
        Text,
        TextInput
    );
    define_modal_accessors!(
        date_picker,
        date_picker_mut,
        open_date_picker,
        close_date_picker,
        pop_date_picker,
        Date,
        Date,
        DatePicker
    );
    define_modal_accessors!(
        submit_dialog,
        submit_dialog_mut,
        open_submit_dialog,
        close_submit_dialog,
        pop_submit_dialog,
        Submit,
        Submit,
        SubmitDialog
    );
    define_modal_accessors!(
        review_threads,
        review_threads_mut,
        open_review_threads,
        close_review_threads,
        pop_review_threads,
        ReviewThreads,
        ReviewThreads,
        ReviewThreadsOverview
    );
    define_modal_accessors!(
        diff_view,
        diff_view_mut,
        close_diff_view,
        pop_diff_view,
        Diff,
        Diff,
        DiffView
    );
    define_modal_accessors!(
        review_submit,
        review_submit_mut,
        open_review_submit,
        close_review_submit,
        pop_review_submit,
        ReviewSubmit,
        ReviewSubmit,
        crate::review_submit::ReviewSubmit
    );
    define_modal_accessors!(
        configure,
        configure_mut,
        close_configure,
        pop_configure,
        Configure,
        Configure,
        ConfigureOverlay
    );

    pub fn show_help(&self) -> bool {
        self.modal_stack.iter().any(|m| matches!(m, Modal::Help))
    }

    pub fn focus_column_checklist(&self) -> bool {
        self.modal_stack
            .iter()
            .any(|m| matches!(m, Modal::Configure(_)))
    }

    pub fn open_edit_menu(&mut self, mut menu: EditMenu) {
        if menu.initial_fields.is_empty() {
            menu.initial_fields = menu
                .fields
                .iter()
                .map(|f| (f.label.clone(), f.value.clone()))
                .collect();
        }
        self.prev_details_zoomed = self.details_zoomed;
        self.close_edit_menu();
        self.push_modal(Modal::EditMenu(Box::new(menu)));
    }

    /// Takes the answer to a merge-methods read: remembers a success for the
    /// session and redraws the open merge dialog either way.
    pub fn apply_merge_methods(
        &mut self,
        project: String,
        result: Result<crate::domain::mr::MergeMethods, String>,
    ) {
        self.fetching_merge_methods.remove(&project);
        let failure = match result {
            Ok(methods) => {
                self.merge_methods.insert(project, methods);
                None
            }
            Err(error) => Some((project, error)),
        };
        let App {
            modal_stack,
            merge_methods,
            ..
        } = self;
        for modal in modal_stack.iter_mut() {
            if let Modal::Submit(dialog) = modal {
                match &failure {
                    Some((project, error)) => dialog.fail_merge_methods(project, error),
                    None => dialog.refresh_merge_methods(merge_methods),
                }
            }
        }
    }

    /// Projects the open merge dialog waits on that nobody is reading yet;
    /// marks them as being read.
    pub fn take_merge_methods_to_fetch(&mut self) -> Vec<String> {
        let Some(dialog) = self.submit_dialog() else {
            return Vec::new();
        };
        if !dialog.is_waiting_for_merge_methods() {
            return Vec::new();
        }
        let missing: Vec<String> = dialog
            .merge_projects
            .iter()
            .filter(|project| {
                !self.merge_methods.contains_key(*project)
                    && !self.fetching_merge_methods.contains(*project)
            })
            .cloned()
            .collect();
        self.fetching_merge_methods.extend(missing.iter().cloned());
        missing
    }

    pub fn open_diff_view(&mut self, diff: DiffView) {
        match self.diff_view_mut() {
            Some(open) => *open = diff,
            None => self.modal_stack.insert(0, Modal::Diff(Box::new(diff))),
        }
    }

    pub fn open_configure(&mut self) {
        if !self.focus_column_checklist() {
            self.push_modal(Modal::Configure(Box::default()));
        }
    }

    pub fn open_help(&mut self) {
        if !self.show_help() {
            self.push_modal(Modal::Help);
        }
    }

    pub fn close_help(&mut self) {
        self.close_modal_kind(ModalKind::Help);
    }

    pub fn project_path(&self) -> &str {
        match &self.scope {
            crate::scope::Scope::Repository(p) => p.as_str(),
            crate::scope::Scope::Group(_) => "",
        }
    }

    pub fn scope_label(&self) -> String {
        self.scope.display()
    }

    /// The sender for a background fetch started now: its results are dropped
    /// if the scope changes before they arrive.
    pub fn scoped_sender(
        &self,
        tx: tokio::sync::mpsc::UnboundedSender<crate::event::Event>,
    ) -> crate::event::ScopedSender {
        crate::event::ScopedSender::new(tx, self.scope_generation)
    }

    /// Begins a new request for `tab`'s list and returns the sender its
    /// fetch reports on. The request replaces the one in flight, whose
    /// replies `update` then drops.
    pub fn tab_sender(
        &mut self,
        tab: Tab,
        tx: tokio::sync::mpsc::UnboundedSender<crate::event::Event>,
    ) -> crate::event::TabSender {
        let request = self.tab_fetches.begin(tab);
        crate::event::TabSender::new(self.scoped_sender(tx), tab, request)
    }

    /// Marks `tab` loading and begins a new request for its list, returning
    /// the sender its fetch reports on.
    pub fn start_tab_fetch(
        &mut self,
        tab: Tab,
        tx: tokio::sync::mpsc::UnboundedSender<crate::event::Event>,
    ) -> crate::event::TabSender {
        self.start_loading_tab(tab);
        self.tab_sender(tab, tx)
    }

    pub fn reset_on_scope_change(&mut self) {
        self.scope_generation = self.scope_generation.next();
        self.fetching_merge_methods.clear();
        if self.scope.is_group() {
            for tab in [Tab::Issues, Tab::MergeRequests, Tab::Pipelines] {
                self.enabled_columns
                    .entry(tab)
                    .or_default()
                    .insert("Project".to_string());
            }
        }
        self.modal_stack.clear();
        self.clear_info_notices();
        self.search_query.clear();
        self.column_filters.clear();
        self.column_exclusions.clear();
        self.apply_saved_column_filters();
        self.selected_issues.clear();
        self.selected_mrs.clear();
        self.assigning.clear();
        self.selected_branches.clear();
        self.selected_todos.clear();
        self.fetching_todo_details.clear();
        self.failed_todo_details.clear();
        self.todo_detail_candidate = None;
        self.select_mode = false;
        self.tab_fetches.reset();
        self.opening_pipeline = None;
        self.projects.clear();
        self.project_items = ListTab::default();
        self.observed_state_queries = None;
        let person = self.configured_dashboard_person();
        if self.dashboard.queue_table.is_some() {
            self.set_active_tab(Tab::Dashboard);
        }
        self.dashboard.reset_for_scope(person);
        self.pipeline_descent.reset();
        self.pipeline_jobs.reset();
        self.fetching_related_mrs.clear();
        self.pending_related_mrs_iid = None;
        self.pending_related_mrs_since = None;
        self.fetching_mr_related_issues.clear();
        self.pending_mr_related_issues_iid = None;
        self.pending_mr_related_issues_since = None;
        self.fetching_pr_stacks.clear();
        self.pending_stack_action = None;
        self.pr_stack_candidate = None;
        self.diff_loading = false;
        self.job_trace_loading = false;
        self.job_trace_follow = false;
        self.job_trace_poll_in_flight = false;
        self.pending_issue_select = None;
        self.pending_mr_select = None;
        self.pending_pipeline_select = None;
        self.pending_job_trace_editor = None;
        self.pending_deployment_log = None;
        self.pending_job_trace_failure = None;
        self.active_pipeline_project = None;
        self.selected_milestone_issues = None;
        self.selected_milestone_iid = None;
        self.milestone_prefetch = None;
        self.issues.reset_cursor();
        self.mrs.reset_cursor();
        self.pipeline_descent.on_screen_mut().reset_cursor();
        self.runners.reset_cursor();
        self.releases.reset_cursor();
        self.todos.reset_cursor();
        self.milestones.reset_cursor();
        self.branches.reset_cursor();
        self.environments.reset_cursor();
    }

    pub fn drill_into(&mut self, repo: String) {
        let old = std::mem::replace(&mut self.scope, crate::scope::Scope::Repository(repo));
        self.prev_scope = Some(old);
        self.reset_on_scope_change();
    }

    /// Clear the fuzzy-search query and the given tab's column filters so a
    /// target row stays visible regardless of active filtering.
    pub(crate) fn clear_tab_filters(&mut self, tab: Tab) {
        self.search_query.clear();
        self.column_filters.remove(&tab);
        self.column_exclusions.remove(&tab);
    }

    /// Switch to the Issues tab, drop filters that would hide the target, and
    /// select `iid` (in `project` when given). A preview open on the tab
    /// being left stays open. Returns whether the item is already loaded.
    pub fn focus_issue(&mut self, project: Option<&str>, iid: u64) -> bool {
        self.set_active_tab_keeping_preview(Tab::Issues);
        self.clear_tab_filters(Tab::Issues);
        let found = self.select_visible_issue(project, iid);
        if found {
            self.detail_scroll = 0;
            self.details_zoomed = false;
        }
        found
    }

    /// Switch to the MergeRequests tab, drop filters that would hide the
    /// target, and select `iid` (in `project` when given). A preview open on
    /// the tab being left stays open. Returns whether the item is already
    /// loaded.
    pub fn focus_mr(&mut self, project: Option<&str>, iid: u64) -> bool {
        self.set_active_tab_keeping_preview(Tab::MergeRequests);
        self.clear_tab_filters(Tab::MergeRequests);
        let found = self.select_visible_mr(project, iid);
        if found {
            self.detail_scroll = 0;
            self.details_zoomed = false;
        }
        found
    }

    /// Switch to the Pipelines tab at its top level, drop filters that would
    /// hide the target, and select pipeline `id`. Returns whether it is listed.
    pub fn focus_pipeline(&mut self, id: u64) -> bool {
        while self.ascend() {}
        self.clear_tab_filters(Tab::Pipelines);
        self.switch_to_tab(Tab::Pipelines);
        self.refresh_list_view(Tab::Pipelines);
        self.pipeline_descent
            .on_screen()
            .view_rows()
            .any(|p| p.id() == id)
            && self.pipeline_descent.on_screen_mut().select(&id)
    }

    /// Switch to the Milestones tab, drop filters that would hide the
    /// target, and select milestone `iid`. Returns whether it is listed.
    pub fn focus_milestone(&mut self, iid: u64) -> bool {
        self.clear_tab_filters(Tab::Milestones);
        self.switch_to_tab(Tab::Milestones);
        self.refresh_list_view(Tab::Milestones);
        let key = self
            .milestones
            .view_rows()
            .find(|m| m.iid == iid)
            .map(Row::key);
        key.is_some_and(|key| self.milestones.select(&key))
    }

    /// Switch to the Releases tab, drop filters that would hide the target,
    /// and select the release tagged `tag`. Returns whether it is listed.
    pub fn focus_release(&mut self, tag: &str) -> bool {
        self.clear_tab_filters(Tab::Releases);
        self.switch_to_tab(Tab::Releases);
        self.releases.select(&tag.to_string())
    }

    /// Highlight issue `iid` (in `project` when given) among the rows the
    /// Issues table shows. Returns false, leaving the selection alone, when no
    /// visible row matches.
    pub fn select_visible_issue(&mut self, project: Option<&str>, iid: u64) -> bool {
        self.refresh_list_view(Tab::Issues);
        let key = self
            .issues
            .view_rows()
            .find(|issue| issue.iid == iid && self.is_listed_in(&issue.project_path, project))
            .map(crate::ui::list_tab::Row::key);
        key.is_some_and(|key| self.issues.select(&key))
    }

    /// Highlight MR/PR `iid` (in `project` when given) among the rows the
    /// MergeRequests table shows. Returns false, leaving the selection alone,
    /// when no visible row matches.
    pub fn select_visible_mr(&mut self, project: Option<&str>, iid: u64) -> bool {
        self.refresh_list_view(Tab::MergeRequests);
        let key = self
            .mrs
            .view_rows()
            .find(|mr| mr.iid == iid && self.is_listed_in(&mr.project_path, project))
            .map(crate::ui::list_tab::Row::key);
        key.is_some_and(|key| self.mrs.select(&key))
    }

    /// Whether a row listed with `row_project` belongs to `project`; `None`
    /// accepts every project.
    pub fn is_listed_in(&self, row_project: &str, project: Option<&str>) -> bool {
        // GitHub and GitLab resolve project paths case-insensitively, so the
        // remote URL's spelling may differ from the one the API returns.
        project.is_none_or(|project| {
            self.scope
                .project_of(row_project)
                .eq_ignore_ascii_case(project)
        })
    }

    pub fn project_path_for_issue(&self, iid: u64) -> String {
        self.issues
            .items()
            .iter()
            .find(|i| i.iid == iid)
            .map(|i| i.project_path.clone())
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| self.scope.as_str().to_string())
    }

    pub fn project_path_for_mr(&self, iid: u64) -> String {
        self.mrs
            .items()
            .iter()
            .find(|m| m.iid == iid)
            .map(|m| m.project_path.clone())
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| self.scope.as_str().to_string())
    }

    /// The project of MR `iid`, read from the open diff when it shows that
    /// MR. In group scope the iid alone can match another project's MR.
    pub fn project_path_for_open_mr(&self, iid: u64) -> String {
        self.diff_view()
            .filter(|diff| diff.mr_iid == iid)
            .map(|diff| diff.project_path.clone())
            .unwrap_or_else(|| self.project_path_for_mr(iid))
    }

    /// The row key of issue `iid` of `project_path` in `issues`. Matching
    /// on the iid alone would hit another project's issue in group scope.
    pub fn issue_key(&self, project_path: &str, iid: u64) -> Option<(String, u64)> {
        self.issues
            .items()
            .iter()
            .find(|i| i.iid == iid && self.scope.project_of(&i.project_path) == project_path)
            .map(crate::ui::list_tab::Row::key)
    }

    /// MR/PR `iid` of `project_path` in `mrs`. Matching on the iid alone
    /// would hit another project's MR/PR in group scope.
    pub fn listed_mr(
        &self,
        project_path: &str,
        iid: u64,
    ) -> Option<&crate::domain::mr::MergeRequest> {
        self.mrs
            .items()
            .iter()
            .find(|m| m.iid == iid && self.scope.project_of(&m.project_path) == project_path)
    }

    /// The key of milestone `iid` of `project_path` in `milestones`.
    pub fn milestone_key(&self, project_path: &str, iid: u64) -> Option<(String, u64)> {
        self.milestones
            .items()
            .iter()
            .find(|m| m.iid == iid && self.scope.project_of(&m.project_path) == project_path)
            .map(Row::key)
    }

    /// Milestone `iid` of `project_path` from `milestones`.
    pub fn listed_milestone(
        &self,
        project_path: &str,
        iid: u64,
    ) -> anyhow::Result<crate::domain::milestones::Milestone> {
        self.milestone_key(project_path, iid)
            .and_then(|key| self.milestones.get(&key).cloned())
            .ok_or_else(|| {
                anyhow::anyhow!("Milestone {iid} is not listed; refresh the Milestones tab")
            })
    }

    /// An MR/PR as (project path, number), the key of the session's stack
    /// knowledge.
    pub fn mr_ref(&self, mr: &crate::domain::mr::MergeRequest) -> (String, u64) {
        (self.scope.project_of(&mr.project_path).to_string(), mr.iid)
    }

    /// The highlighted MR/PR as (project path, number).
    pub fn selected_mr_ref(&self) -> Option<(String, u64)> {
        Some(self.mr_ref(self.mrs.cursor_row()?))
    }

    pub fn pr_stack(
        &self,
        project: &str,
        pr_number: u64,
    ) -> Option<&crate::domain::mr::StackLookup> {
        self.pr_stacks.get(project)?.get(&pr_number)
    }

    /// Whether the batch stack positions are on screen: the Stack column is
    /// shown, or the PR list is grouped by it. Stacks exist only for GitHub
    /// repositories.
    pub fn is_stack_column_needed(&self) -> bool {
        self.is_github()
            && self.scope.is_repository()
            && (self.is_column_visible(Tab::MergeRequests, "Stack")
                || self
                    .group_by_column
                    .get(&Tab::MergeRequests)
                    .and_then(Option::as_deref)
                    == Some("Stack"))
    }

    /// Record the result of an on-demand stack fetch; `None` means the PR is
    /// not in a stack.
    pub fn record_pr_stack(
        &mut self,
        project: &str,
        pr_number: u64,
        stack: Option<crate::domain::mr::PrStack>,
    ) {
        let lookup = match stack {
            Some(stack) => crate::domain::mr::StackLookup::Full(stack),
            None => crate::domain::mr::StackLookup::NotStacked,
        };
        self.pr_stacks
            .entry(project.to_string())
            .or_default()
            .insert(pr_number, lookup);
        self.apply_pr_stacks();
    }

    /// Fold a batch of stack positions for `pr_numbers` into the session. A
    /// queried PR missing from `stacks` is not stacked. Fetched entries are
    /// kept while the PR's position is unchanged and dropped once it moves.
    pub fn record_pr_stack_summaries(
        &mut self,
        project: &str,
        pr_numbers: &[u64],
        mut stacks: std::collections::HashMap<u64, crate::domain::mr::StackInfo>,
    ) {
        use crate::domain::mr::StackLookup;
        let known = self.pr_stacks.entry(project.to_string()).or_default();
        for &pr_number in pr_numbers {
            let lookup = match stacks.remove(&pr_number) {
                None => StackLookup::NotStacked,
                Some(info) => match known.get(&pr_number) {
                    Some(StackLookup::Full(stack)) if stack.info == info => continue,
                    _ => StackLookup::Summary(info),
                },
            };
            known.insert(pr_number, lookup);
        }
        self.apply_pr_stacks();
    }

    /// Copy the session's stack knowledge onto the listed MRs/PRs. PRs the session
    /// knows nothing about keep what the list or the cache gave them.
    pub fn apply_pr_stacks(&mut self) {
        use crate::domain::mr::StackLookup;
        let Self {
            ref mut mrs,
            ref pr_stacks,
            ref scope,
            ..
        } = *self;
        mrs.update_all(|mrs| {
            for mr in mrs.iter_mut() {
                let Some(lookup) = pr_stacks
                    .get(scope.project_of(&mr.project_path))
                    .and_then(|prs| prs.get(&mr.iid))
                else {
                    continue;
                };
                match lookup {
                    StackLookup::NotStacked => {
                        mr.stack = None;
                        mr.stack_entries = None;
                    }
                    StackLookup::Summary(info) => {
                        mr.stack = Some(info.clone());
                        mr.stack_entries = None;
                    }
                    StackLookup::Full(stack) => {
                        mr.stack = Some(stack.info.clone());
                        mr.stack_entries = Some(stack.entries.clone());
                    }
                }
            }
        });
    }

    /// The project a pipeline belongs to, when known: its own row's path,
    /// then the project the Jobs tab was opened with when `id` is the active
    /// pipeline. A listed row always wins so an older Jobs-tab project never
    /// redirects actions on other pipelines.
    pub fn pipeline_project(&self, id: u64) -> Option<&str> {
        self.pipeline_descent
            .on_screen()
            .get(&id)
            .map(|p| p.project_path.as_str())
            .filter(|p| !p.is_empty())
            .or_else(|| {
                self.active_pipeline_project
                    .as_deref()
                    .filter(|p| !p.is_empty() && self.active_pipeline_id == Some(id))
            })
    }

    pub fn project_path_for_pipeline(&self, id: u64) -> String {
        self.pipeline_project(id)
            .unwrap_or(self.scope.as_str())
            .to_string()
    }

    /// The project of the jobs on the Jobs tab, when known. Jobs carry no
    /// project of their own: they all belong to the active pipeline.
    pub fn jobs_project(&self) -> Option<&str> {
        self.pipeline_project(self.active_pipeline_id?)
    }

    pub fn project_path_for_jobs(&self) -> String {
        self.jobs_project()
            .unwrap_or(self.scope.as_str())
            .to_string()
    }

    /// Shows pipeline `id` on the Jobs tab. Refreshes fetch it until
    /// `close_opened_pipeline`.
    pub fn open_pipeline_in_jobs_tab(&mut self, id: u64) {
        self.active_pipeline_project = self.pipeline_project(id).map(str::to_owned);
        self.active_pipeline_id = Some(id);
        let project = self.project_path_for_jobs();
        let parents = self.pipeline_descent.parent_ids().collect();
        if let Some(client) = self.gitlab_client.as_mut() {
            client.opened_pipeline = Some(Box::new(crate::domain::client::OpenedPipeline {
                id,
                project,
                parents,
            }));
        }
    }

    /// Whether a refetch of `tab` after a mutation waits for the pipeline
    /// opening in flight: `tab` is Jobs and the opening's request is the
    /// Jobs tab's current one, so a Jobs request begun since, `forget` and
    /// `reset` end the wait too. A refetch begun now would supersede the
    /// opening and drop its reply, and the opening may have read the server
    /// before the mutation landed, so the refetch begins after that reply
    /// (`OpeningPipeline::refetch_jobs`).
    pub fn waits_for_pipeline_opening(&self, tab: Tab) -> bool {
        tab == Tab::Jobs
            && self
                .opening_pipeline
                .as_ref()
                .is_some_and(|opening| self.tab_fetches.is_current(Tab::Jobs, opening.request))
    }

    /// Sets the page size of the app, its config and its client, and
    /// invalidates every tab, which drops the replies of the fetches in
    /// flight. Returns the pipeline opening in flight: its listing reads the
    /// page size, so the caller begins it again.
    pub fn change_page_size(&mut self, size: usize) -> Option<OpeningPipeline> {
        self.page_size = size;
        self.config.page_size = size;
        if let Some(client) = self.gitlab_client.as_mut() {
            client.page_size = size;
        }
        let opening = self
            .opening_pipeline
            .take()
            .filter(|opening| self.tab_fetches.is_current(Tab::Jobs, opening.request));
        self.tab_fetches.invalidate_refreshed();
        opening
    }

    /// Puts the Jobs tab back on the checked-out branch's pipeline, fetched
    /// when the tab is next shown.
    pub fn close_opened_pipeline(&mut self) {
        if let Some(client) = self.gitlab_client.as_mut() {
            client.opened_pipeline = None;
        }
        self.tab_fetches.forget(Tab::Jobs);
    }

    pub fn project_path_for_milestone(&self, iid: u64) -> String {
        self.milestones
            .items()
            .iter()
            .find(|m| m.iid == iid)
            .map(|m| m.project_path.clone())
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| self.scope.as_str().to_string())
    }

    pub fn project_path_for_runner(&self, _id: u64) -> String {
        self.scope.as_str().to_string()
    }

    /// Drop the trailing whitespace and the preceding word from
    /// `search_query`, mirroring readline's `Ctrl+W` semantics. Splits on
    /// Unicode whitespace so multi-byte spaces and tabs are stripped too.
    /// No-ops on an empty query or one made entirely of whitespace.
    pub fn pop_search_word(&mut self) {
        let trimmed_len = self.search_query.trim_end().len();
        self.search_query.truncate(trimmed_len);
        let cut = self
            .search_query
            .trim_end()
            .rfind(|c: char| c.is_whitespace())
            .map(|idx| idx + 1)
            .unwrap_or(0);
        self.search_query.truncate(cut);
        self.update_filter_selection();
    }

    /// Wipe the active search query. Mirrors readline's `Ctrl+U`; also
    /// called by the Esc cascade to drop the active filter when no other
    /// modal action consumes the press.
    pub fn clear_search_query(&mut self) {
        if !self.search_query.is_empty() {
            self.search_query.clear();
            self.update_filter_selection();
        }
    }

    /// Insert every row currently visible in the active tab's filtered list
    /// into the bulk-selection set. Returns the number of items added.
    /// Honours the active search query and column filters so a `Ctrl+A` after
    /// typing a search term selects only the matching rows.
    pub fn select_all_filtered(&mut self) -> usize {
        self.sync_list_views();
        match self.active_tab {
            Tab::Issues => {
                let keys: Vec<(String, u64)> = self
                    .issues
                    .view_rows()
                    .map(|i| (i.project_path.clone(), i.iid))
                    .collect();
                let before = self.selected_issues.len();
                for key in keys {
                    self.selected_issues.insert(key);
                }
                self.selected_issues.len().saturating_sub(before)
            }
            Tab::MergeRequests => {
                let keys: Vec<(String, u64)> = self
                    .mrs
                    .view_rows()
                    .map(|m| (m.project_path.clone(), m.iid))
                    .collect();
                let before = self.selected_mrs.len();
                for key in keys {
                    self.selected_mrs.insert(key);
                }
                self.selected_mrs.len().saturating_sub(before)
            }
            Tab::Pipelines => {
                let keys: Vec<u64> = self
                    .pipeline_descent
                    .on_screen()
                    .view_rows()
                    .map(|p| p.id())
                    .collect();
                let before = self.selected_pipelines.len();
                for key in keys {
                    self.selected_pipelines.insert(key);
                }
                self.selected_pipelines.len().saturating_sub(before)
            }
            Tab::Jobs => {
                let keys: Vec<u64> = self.jobs.view_rows().map(|j| j.id()).collect();
                let before = self.selected_jobs.len();
                for key in keys {
                    self.selected_jobs.insert(key);
                }
                self.selected_jobs.len().saturating_sub(before)
            }
            Tab::Branches => {
                let keys: Vec<String> = self.branches.view_rows().map(|b| b.name.clone()).collect();
                let before = self.selected_branches.len();
                for key in keys {
                    self.selected_branches.insert(key);
                }
                self.selected_branches.len().saturating_sub(before)
            }
            Tab::Todos => {
                let keys: Vec<String> = self.todos.view_rows().map(|t| t.id.clone()).collect();
                let before = self.selected_todos.len();
                self.selected_todos.extend(keys);
                self.selected_todos.len().saturating_sub(before)
            }
            _ => 0,
        }
    }

    /// Drop every bulk-selected entity across all supported tabs and exit
    /// select mode. Mirrors the behaviour of `Esc` in the main key handler.
    /// Returns `true` when there was at least one selection to clear.
    pub fn clear_selections(&mut self) -> bool {
        let cleared = !self.selected_issues.is_empty()
            || !self.selected_mrs.is_empty()
            || !self.selected_pipelines.is_empty()
            || !self.selected_jobs.is_empty()
            || !self.selected_branches.is_empty()
            || !self.selected_todos.is_empty();
        self.selected_issues.clear();
        self.selected_mrs.clear();
        self.selected_pipelines.clear();
        self.selected_jobs.clear();
        self.selected_branches.clear();
        self.selected_todos.clear();
        self.select_mode = false;
        cleared
    }

    /// Toggle visual select mode on or off. When enabled, anchors the range
    /// at the cursor row and initializes the selection.
    pub fn toggle_select_mode(&mut self) {
        self.select_mode = !self.select_mode;
        if self.select_mode {
            match self.active_tab {
                Tab::Issues => self.issues.anchor_at_cursor(),
                Tab::MergeRequests => self.mrs.anchor_at_cursor(),
                Tab::Pipelines => self.pipeline_descent.on_screen_mut().anchor_at_cursor(),
                Tab::Jobs => self.jobs.anchor_at_cursor(),
                Tab::Branches => self.branches.anchor_at_cursor(),
                Tab::Todos => self.todos.anchor_at_cursor(),
                _ => {}
            }
            self.update_visual_selection();
        }
    }

    /// Update the contiguous selection range between the anchor and the
    /// current cursor position. Scrolling down expands the selection;
    /// scrolling back shrinks it so only items between anchor and cursor
    /// remain selected.
    pub fn update_visual_selection(&mut self) {
        if !self.select_mode {
            return;
        }
        match self.active_tab {
            Tab::Issues => {
                if let Some(range) = self.issues.visual_range() {
                    self.selected_issues = self
                        .issues
                        .view_rows_in(range)
                        .map(|i| (i.project_path.clone(), i.iid))
                        .collect();
                }
            }
            Tab::MergeRequests => {
                if let Some(range) = self.mrs.visual_range() {
                    self.selected_mrs = self
                        .mrs
                        .view_rows_in(range)
                        .map(|m| (m.project_path.clone(), m.iid))
                        .collect();
                }
            }
            Tab::Pipelines => {
                if let Some(range) = self.pipeline_descent.on_screen_mut().visual_range() {
                    self.selected_pipelines = self
                        .pipeline_descent
                        .on_screen()
                        .view_rows_in(range)
                        .map(|p| p.id())
                        .collect();
                }
            }
            Tab::Jobs => {
                if let Some(range) = self.jobs.visual_range() {
                    self.selected_jobs = self.jobs.view_rows_in(range).map(|j| j.id()).collect();
                }
            }
            Tab::Branches => {
                if let Some(range) = self.branches.visual_range() {
                    self.selected_branches = self
                        .branches
                        .view_rows_in(range)
                        .map(|b| b.name.clone())
                        .collect();
                }
            }
            Tab::Todos => {
                if let Some(range) = self.todos.visual_range() {
                    self.selected_todos = self
                        .todos
                        .view_rows_in(range)
                        .map(|t| t.id.clone())
                        .collect();
                }
            }
            _ => {}
        }
    }
    pub fn selected_issue_reference(&self) -> Option<String> {
        let issue = self.issues.cursor_row()?;
        let mut issue_copy = issue.clone();
        if issue_copy.web_url.is_empty() {
            let project = if !issue.project_path.is_empty() {
                &issue.project_path
            } else {
                self.scope.as_str()
            };
            if !project.is_empty() {
                issue_copy.web_url = match self.kind() {
                    BackendKind::GitHub => {
                        format!("https://github.com/{project}/issues/{}", issue.iid)
                    }
                    BackendKind::GitLab => {
                        format!("https://gitlab.com/{project}/-/issues/{}", issue.iid)
                    }
                };
            }
        }
        if issue_copy.web_url.is_empty() {
            None
        } else {
            Some(issue_copy.markdown_reference())
        }
    }

    pub fn copy_selected_issue_reference(&mut self) -> anyhow::Result<()> {
        let reference = self
            .selected_issue_reference()
            .ok_or_else(|| anyhow::anyhow!("Issue URL unavailable; refresh the Issues tab"))?;
        self.clipboard.set_text(reference)?;
        Ok(())
    }

    pub fn selected_mr_reference(&self) -> Option<String> {
        let kind = self.kind();
        let mr = self.mrs.cursor_row()?;
        let web_url = mr
            .web_url
            .clone()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| {
                let project = if !mr.project_path.is_empty() {
                    mr.project_path.clone()
                } else {
                    self.scope.as_str().to_string()
                };
                if !project.is_empty() {
                    match kind {
                        BackendKind::GitHub => {
                            format!("https://github.com/{project}/pull/{}", mr.iid)
                        }
                        BackendKind::GitLab => {
                            format!("https://gitlab.com/{project}/-/merge_requests/{}", mr.iid)
                        }
                    }
                } else {
                    String::new()
                }
            });
        if web_url.is_empty() {
            None
        } else {
            let mut mr_copy = mr.clone();
            mr_copy.web_url = Some(web_url);
            Some(mr_copy.markdown_reference(kind))
        }
    }

    pub fn copy_selected_mr_reference(&mut self) -> anyhow::Result<()> {
        let reference = self
            .selected_mr_reference()
            .ok_or_else(|| anyhow::anyhow!("MR URL unavailable; refresh the Merge Requests tab"))?;
        self.clipboard.set_text(reference)?;
        Ok(())
    }

    fn cursor_pipeline(&self) -> Option<&crate::domain::pipelines::Pipeline> {
        self.pipeline_descent.on_screen().cursor_row()
    }

    pub fn selected_pipeline_sha(&self) -> Option<String> {
        self.cursor_pipeline()
            .map(|p| p.head_sha().to_string())
            .filter(|sha| !sha.is_empty())
    }

    /// Copies the open diff's draft comments and unresolved threads as
    /// Markdown. Returns how many of each it copied.
    pub fn copy_review_markdown(&mut self) -> anyhow::Result<(usize, usize)> {
        let diff_view = self
            .diff_view()
            .ok_or_else(|| anyhow::anyhow!("no diff is open"))?;
        let reference = format!("{}{}", self.kind().mr_reference_prefix(), diff_view.mr_iid);
        let threads = group_threads(&self.current_comments, |position| {
            diff_view.contains_anchor(position)
        });
        let open_threads = threads.iter().filter(|t| t.is_unresolved()).count();
        let markdown = crate::domain::review_export::review_markdown(
            &reference,
            &self.draft_comments,
            &threads,
        );
        let drafts = self.draft_comments.len();
        self.clipboard.set_text(markdown)?;
        Ok((drafts, open_threads))
    }

    pub fn copy_selected_pipeline_sha(&mut self) -> anyhow::Result<()> {
        let sha = self
            .selected_pipeline_sha()
            .ok_or_else(|| anyhow::anyhow!("Commit SHA unavailable; refresh the Pipelines tab"))?;
        self.clipboard.set_text(sha)?;
        Ok(())
    }

    pub fn copy_selected_pipeline_url(&mut self) -> anyhow::Result<()> {
        let url = self
            .cursor_pipeline()
            .and_then(|p| p.web_url.clone())
            .filter(|url| !url.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("Pipeline URL unavailable; refresh the Pipelines tab")
            })?;
        self.clipboard.set_text(url)?;
        Ok(())
    }

    pub fn copy_selected_pipeline_id(&mut self) -> anyhow::Result<()> {
        let id = self
            .cursor_pipeline()
            .map(|p| format!("#{}", p.id()))
            .ok_or_else(|| anyhow::anyhow!("No pipeline is selected"))?;
        self.clipboard.set_text(id)?;
        Ok(())
    }

    /// Moves the Pipelines Status filter to the next step of
    /// `PIPELINE_STATUS_FILTER_CYCLE`, after its last step back to every
    /// status. A filter set from the column picker that is not one of the
    /// steps counts as every status. Returns the status now shown.
    pub fn cycle_pipeline_status_filter(&mut self) -> Option<&'static str> {
        let current = self
            .get_column_filter(Tab::Pipelines, PIPELINE_STATUS_COLUMN)
            .filter(|selected| selected.len() == 1)
            .and_then(|selected| selected.iter().next())
            .and_then(|value| {
                let value = Self::normalize_filter_value(value);
                PIPELINE_STATUS_FILTER_CYCLE
                    .iter()
                    .position(|status| *status == value)
            });
        let next = match current {
            None => PIPELINE_STATUS_FILTER_CYCLE.first(),
            Some(index) => PIPELINE_STATUS_FILTER_CYCLE.get(index + 1),
        }
        .copied();
        self.set_column_exclusion(Tab::Pipelines, PIPELINE_STATUS_COLUMN, Default::default());
        match next {
            Some(status) => self.set_column_filter(
                Tab::Pipelines,
                PIPELINE_STATUS_COLUMN,
                std::collections::HashSet::from([status.to_string()]),
            ),
            None => self.remove_column_filter(Tab::Pipelines, PIPELINE_STATUS_COLUMN),
        }
        self.update_filter_selection();
        next
    }

    /// The job a fetched log is shown for: the selected job of the Jobs tab.
    pub fn trace_job_id(&self) -> Option<u64> {
        match self.active_tab {
            Tab::Jobs => self.selected_job().map(|job| job.id()),
            _ => None,
        }
    }

    pub fn selected_job_sha(&self) -> Option<String> {
        self.active_pipeline_id
            .and_then(|pipe_id| self.pipeline_descent.on_screen().get(&pipe_id))
            .map(|p| p.head_sha().to_string())
            .filter(|sha| !sha.is_empty())
    }

    pub fn copy_selected_job_sha(&mut self) -> anyhow::Result<()> {
        let sha = self
            .selected_job_sha()
            .ok_or_else(|| anyhow::anyhow!("Commit SHA unavailable; refresh the Jobs tab"))?;
        self.clipboard.set_text(sha)?;
        Ok(())
    }

    /// The highlighted row of the Jobs tab.
    pub fn selected_job(&self) -> Option<&crate::domain::pipelines::Job> {
        self.jobs.cursor_row()
    }

    /// The web page of the highlighted row of the Jobs tab.
    pub fn selected_job_url(&self) -> anyhow::Result<String> {
        self.selected_job()
            .and_then(|job| job.web_url.clone())
            .filter(|url| !url.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Job URL unavailable; refresh the Jobs tab"))
    }

    pub fn copy_selected_job_url(&mut self) -> anyhow::Result<()> {
        let url = self.selected_job_url()?;
        self.clipboard.set_text(url)?;
        Ok(())
    }

    pub fn copy_selected_job_id(&mut self) -> anyhow::Result<()> {
        let id = self
            .selected_job()
            .map(|job| job.id)
            .ok_or_else(|| anyhow::anyhow!("No job is selected"))?;
        self.clipboard.set_text(id.to_string())?;
        Ok(())
    }

    /// Closes the shown job log, ending follow mode and any pending jump in it.
    pub fn close_job_trace(&mut self) {
        self.job_trace = None;
        self.job_trace_follow = false;
        self.detail_scroll_to_bottom = false;
        self.job_trace_scroll_to_line = None;
    }

    /// Scrolls the shown job log to the first failure line after line
    /// `after` (from the top when `None`), wrapping around.
    pub fn jump_to_trace_failure(&mut self, after: Option<usize>) {
        let Some(view) = &self.job_trace else {
            return;
        };
        match view.trace().next_failure_line(after) {
            Some(line) => self.scroll_job_trace_to_line(line),
            None => self.show_notice("No failure line in the job log"),
        }
    }

    /// Scrolls the shown job log to `line`. A pending jump to the bottom is
    /// cleared because it would override the target.
    pub fn scroll_job_trace_to_line(&mut self, line: usize) {
        self.job_trace_scroll_to_line = Some(line);
        self.detail_scroll_to_bottom = false;
    }

    pub fn selected_branch_name(&self) -> Option<String> {
        self.branches
            .cursor_row()
            .map(|b| b.name.clone())
            .filter(|name| !name.is_empty())
    }

    pub fn copy_selected_branch_name(&mut self) -> anyhow::Result<()> {
        let branch = self
            .selected_branch_name()
            .ok_or_else(|| anyhow::anyhow!("Branch name unavailable; refresh the Branches tab"))?;
        self.clipboard.set_text(branch)?;
        Ok(())
    }

    pub fn copy_selected_runner_url(&mut self) -> anyhow::Result<()> {
        let url = self
            .runners
            .cursor_row()
            .and_then(|runner| runner.web_url.clone())
            .ok_or_else(|| anyhow::anyhow!("Runner URL unavailable; refresh the Runners tab"))?;
        self.clipboard.set_text(url)?;
        Ok(())
    }

    /// The highlighted environment's external URL, stripped of escape
    /// sequences: it is set by whoever writes the CI config and ends up pasted
    /// into a terminal.
    pub fn selected_environment_url(&self) -> Option<String> {
        self.environments
            .cursor_row()
            .and_then(|env| env.external_url.as_deref())
            .map(|url| crate::utils::format::sanitize_untrusted(url).into_owned())
            .filter(|url| !url.is_empty())
    }

    pub fn copy_selected_environment_url(&mut self) -> anyhow::Result<()> {
        let url = self
            .selected_environment_url()
            .ok_or_else(|| anyhow::anyhow!("environment has no external URL"))?;
        self.clipboard.set_text(url)?;
        Ok(())
    }

    pub fn copy_selected_runner_id(&mut self) -> anyhow::Result<()> {
        let id = self
            .runners
            .cursor_row()
            .map(|runner| runner.id.to_string())
            .ok_or_else(|| anyhow::anyhow!("No runner selected"))?;
        self.clipboard.set_text(id)?;
        Ok(())
    }

    /// Step the Runners Status column filter to the next entry of the
    /// backend's status cycle (`RUNNER_STATUS_CYCLE`, or
    /// `UNPAUSABLE_RUNNER_STATUS_CYCLE` where runners cannot be paused),
    /// then back to every status. A Status filter that is not exactly one
    /// cycle entry restarts the cycle at its first entry.
    pub fn cycle_runner_status_filter(&mut self) {
        let cycle = self.runner_status_cycle();
        let column = crate::ui::list_tab::ColumnDef::label(RunnerColumn::Status);
        let position = self
            .get_column_filter(Tab::Runners, column)
            .filter(|selected| selected.len() == 1)
            .and_then(|selected| {
                cycle
                    .iter()
                    .position(|status| selected.contains(status.label()))
            });
        let next = match position {
            None => cycle.first(),
            Some(index) => cycle.get(index + 1),
        };
        self.set_column_exclusion(Tab::Runners, column, Default::default());
        match next {
            Some(status) => {
                self.set_column_filter(Tab::Runners, column, [status.label().to_string()].into());
                self.show_notice(format!("Runners: {} only", status.label()));
            }
            None => {
                self.remove_column_filter(Tab::Runners, column);
                self.show_notice("Runners: all statuses");
            }
        }
        self.update_filter_selection();
    }

    fn runner_status_cycle(&self) -> &'static [crate::domain::runners::RunnerStatus] {
        if self.capabilities().contains(Capabilities::MANAGE_RUNNERS) {
            RUNNER_STATUS_CYCLE
        } else {
            UNPAUSABLE_RUNNER_STATUS_CYCLE
        }
    }
    /// Ids and titles of the current bulk selection, sorted by iid. Built from
    /// the full item collections — not the filtered views — so the list shown
    /// before a bulk update matches the set the update actually applies to,
    /// even when a search or column filter hides selected rows.
    pub fn bulk_selection_summary(&self) -> Vec<(u64, String)> {
        let mut rows: Vec<(u64, String)> = if !self.selected_issues.is_empty() {
            self.issues
                .items()
                .iter()
                .filter(|i| {
                    self.selected_issues
                        .contains(&(i.project_path.clone(), i.iid))
                })
                .map(|i| (i.iid, i.title.clone()))
                .collect()
        } else {
            self.mrs
                .items()
                .iter()
                .filter(|m| self.selected_mrs.contains(&(m.project_path.clone(), m.iid)))
                .map(|m| (m.iid, m.title.clone()))
                .collect()
        };
        rows.sort_unstable_by_key(|(iid, _)| *iid);
        rows
    }

    /// Single entry point for non-error feedback in the header bar. Stale
    /// data has its own badge (`TabFetches::stale`), so a notice never hides it.
    pub fn show_notice(&mut self, text: impl Into<String>) {
        self.push_notice(crate::notice::Notice::info(text));
    }

    /// Takes down the header-bar notices, e.g. a "Loading…" notice once the
    /// load it announced has landed. Error toasts stay until they expire, and
    /// the open modal keeps the notices about its own request.
    pub fn clear_info_notices(&mut self) {
        let open_request = self.open_modal_request();
        self.notices
            .dismiss(crate::notice::NoticeLevel::Info, open_request);
    }

    /// Queues a notice as built, for one that names its own request or
    /// detail. Errors raised this way mark no terminal entry failed.
    pub fn push_notice(&mut self, notice: crate::notice::Notice) {
        self.notices.push(notice);
    }

    /// Single entry point for surfacing a runtime error. Raises the error
    /// toast and marks the failed terminal command so both UI surfaces stay
    /// in sync.
    ///
    /// The failed command is matched with the same two-tier preference the
    /// `CommandCompleted` handler used before this helper: a still-running
    /// command whose description names the underlying CLI (`glab`/`gh`) or a
    /// bulk/submit operation takes precedence, falling back to the most
    /// recent running command.
    pub fn show_error(&mut self, msg: String) {
        self.report_error(crate::notice::Notice::error(msg));
    }

    /// `show_error` for a failed glab/gh call whose stderr is in the
    /// Terminal tab: the toast points there. Guard rejections that never ran
    /// a CLI command use `show_error`.
    pub fn show_cli_error(&mut self, msg: String) {
        self.report_error(
            crate::notice::Notice::error(msg).with_detail(crate::notice::CLI_LOG_HINT),
        );
    }

    fn report_error(&mut self, notice: crate::notice::Notice) {
        let failed_status = format!("Failed: {}", notice.text());
        self.push_notice(notice);
        let row = self
            .terminal_commands
            .find_latest(|cmd| {
                (cmd.command.contains("glab")
                    || cmd.command.contains("gh")
                    || cmd.command.contains("submit")
                    || cmd.command.contains("bulk"))
                    && cmd.status == "Running"
                    && !settles_own_row(cmd)
            })
            .or_else(|| self.latest_running_cli_command());
        if let Some(row) = row {
            self.terminal_commands.set_status(row, failed_status);
        }
    }

    /// Shows the error toast without marking any terminal entry failed, for
    /// failures already recorded with `record_command_outcome`.
    pub fn raise_error_toast(&mut self, msg: String) {
        self.push_notice(crate::notice::Notice::error(msg));
    }

    /// A fresh tag for a request a modal is about to start.
    pub fn next_request_tag(&mut self) -> crate::notice::RequestTag {
        self.last_request_tag = self.last_request_tag.next();
        self.last_request_tag
    }

    /// The request of the modal on screen, whose notices it draws itself.
    pub fn open_modal_request(&self) -> Option<crate::notice::RequestTag> {
        self.selector().and_then(|selector| selector.request)
    }

    /// The newest notice about the open modal's request.
    pub fn modal_notice(&self) -> Option<&crate::notice::Notice> {
        self.open_modal_request()
            .and_then(|request| self.notices.latest_for(request))
    }

    /// The newest error for the toast: one the open modal does not draw.
    pub fn toast_notice(&self) -> Option<&crate::notice::Notice> {
        self.notices.latest_outside(
            crate::notice::NoticeLevel::Error,
            self.open_modal_request(),
            std::time::Instant::now(),
        )
    }

    /// The newest non-error notice for the header bar.
    pub fn header_notice(&self) -> Option<&crate::notice::Notice> {
        self.notices.latest_outside(
            crate::notice::NoticeLevel::Info,
            self.open_modal_request(),
            std::time::Instant::now(),
        )
    }

    /// Appends a finished command to the terminal log. A failure also raises
    /// the error toast; unlike `show_error`, the entry it marks failed is
    /// this one rather than whichever command is still running.
    pub fn log_command_outcome(&mut self, command: String, outcome: Result<(), String>) {
        self.record_command_outcome(command, &outcome, crate::command_log::Execution::default());
        if let Err(error) = outcome {
            self.raise_error_toast(error);
        }
    }

    /// Appends a finished command to the terminal log without a toast.
    /// `execution` holds when it ran; a command refused before running has
    /// none.
    pub fn record_command_outcome(
        &mut self,
        command: String,
        outcome: &Result<(), String>,
        execution: crate::command_log::Execution,
    ) {
        self.terminal_commands.push(TerminalCommand {
            timestamp: chrono::Local::now().format("%H:%M:%S").to_string(),
            command,
            status: outcome_status(outcome),
            execution,
        });
    }

    /// Appends a command still running to the terminal log and returns its
    /// row for `settle_command`. The row stays valid when older entries are
    /// dropped; it stops resolving once its own entry is dropped or cleared.
    pub fn start_command(&mut self, command: String) -> LogRow {
        let started_at = chrono::Local::now();
        self.terminal_commands.push(TerminalCommand {
            timestamp: started_at.format("%H:%M:%S").to_string(),
            command,
            status: "Running".to_string(),
            execution: crate::command_log::Execution {
                started_at: Some(started_at),
                ..Default::default()
            },
        })
    }

    /// Stamps the outcome on a row returned by `start_command`. `execution`
    /// replaces what the row knew about its run; without one, the row is
    /// timed from when it started.
    pub fn settle_command(
        &mut self,
        row: LogRow,
        outcome: &Result<(), String>,
        execution: Option<crate::command_log::Execution>,
    ) {
        self.terminal_commands
            .settle(row, outcome_status(outcome), execution);
    }

    /// Most recent running entry started by the `glab`/`gh` event plumbing.
    /// Custom commands, re-runs and review submissions are skipped: they
    /// settle their own row, and an unrelated completion must not stamp them
    /// finished.
    pub fn latest_running_cli_command(&self) -> Option<LogRow> {
        self.terminal_commands
            .find_latest(|cmd| cmd.status == "Running" && !settles_own_row(cmd))
    }

    /// Logs a call a backend finished. It settles the running entry with the
    /// same text. Otherwise the call is appended as its own row, and the most
    /// recent running CLI entry (an action logged by `CommandStarted`) only
    /// takes its status: nothing ties that action to this particular call, so
    /// its invocation and output stay on the call's row.
    pub fn log_cli_command(&mut self, entry: TerminalCommand) {
        if entry.status == "Running" {
            self.terminal_commands.push(entry);
            return;
        }
        match self
            .terminal_commands
            .find_latest(|cmd| cmd.command == entry.command && cmd.status == "Running")
        {
            Some(row) => self
                .terminal_commands
                .settle(row, entry.status, Some(entry.execution)),
            None => {
                if let Some(action) = self.latest_running_cli_command() {
                    self.terminal_commands
                        .set_status(action, entry.status.clone());
                }
                self.terminal_commands.push(entry);
            }
        }
    }

    /// Terminal-log entries the Terminal tab lists: those passing the status
    /// filter and matching the search bar, oldest first.
    fn filtered_terminal_rows(&self) -> impl Iterator<Item = (LogRow, &TerminalCommand)> {
        let query = self.search_query.trim();
        let status_filter = self.terminal_status_filter;
        let matcher = &*FUZZY_MATCHER;
        self.terminal_commands.rows().filter(move |(_, cmd)| {
            status_filter.admits(cmd)
                && (query.is_empty()
                    || matcher.fuzzy_match(&cmd.command, query).is_some()
                    || matcher.fuzzy_match(&cmd.status, query).is_some())
        })
    }

    pub fn filtered_terminal_commands(&self) -> Vec<&TerminalCommand> {
        self.filtered_terminal_rows().map(|(_, cmd)| cmd).collect()
    }

    /// Position, within `filtered_terminal_commands`, of the highlighted
    /// entry: the bottom row of the unwrapped view, which is the newest
    /// entry unless the log is scrolled back. Wrapped mode scrolls by screen
    /// line rather than by entry, so there it is always the newest entry.
    pub fn terminal_cursor(&self, filtered_len: usize) -> Option<usize> {
        let scrolled_back = if self.terminal_wrap {
            0
        } else {
            self.terminal_scroll
        };
        filtered_len.checked_sub(scrolled_back + 1)
    }

    pub fn selected_terminal_row(&self) -> Option<LogRow> {
        let rows: Vec<LogRow> = self.filtered_terminal_rows().map(|(row, _)| row).collect();
        self.terminal_cursor(rows.len())
            .and_then(|index| rows.get(index).copied())
    }

    /// The entry the Terminal tab's actions apply to: the inspected one
    /// while the inspector is open, else the highlighted one.
    fn terminal_action_target(&self) -> anyhow::Result<&TerminalCommand> {
        let row = match self.terminal_inspector {
            Some(inspector) => Some(inspector.row),
            None => self.selected_terminal_row(),
        };
        row.and_then(|row| self.terminal_commands.get(row))
            .ok_or_else(|| anyhow::anyhow!("no terminal log entry selected"))
    }

    pub fn copy_terminal_command(&mut self) -> anyhow::Result<()> {
        let line = self.terminal_action_target()?.command_line().into_owned();
        self.clipboard.set_text(line)?;
        Ok(())
    }

    pub fn copy_terminal_output(&mut self) -> anyhow::Result<()> {
        let output = self
            .terminal_action_target()?
            .output()
            .ok_or_else(|| anyhow::anyhow!("the command has no captured output"))?;
        self.clipboard.set_text(output)?;
        Ok(())
    }

    pub fn open_terminal_inspector(&mut self) -> anyhow::Result<()> {
        let row = self
            .selected_terminal_row()
            .ok_or_else(|| anyhow::anyhow!("no terminal log entry to inspect"))?;
        self.terminal_inspector = Some(TerminalInspector::new(row));
        Ok(())
    }

    /// Asks to run the selected entry's CLI call again.
    pub fn confirm_terminal_rerun(&mut self) -> anyhow::Result<()> {
        let invocation = self
            .terminal_action_target()?
            .execution
            .invocation
            .clone()
            .ok_or_else(|| {
                anyhow::anyhow!("this entry records no glab, gh or git call to re-run")
            })?;
        self.open_submit_dialog(SubmitDialog::build(
            ConfirmAction::RerunCommand(invocation),
            self,
        ));
        Ok(())
    }

    /// Logs a re-run as running and returns its row for `finish_rerun`.
    pub fn start_rerun(&mut self, invocation: &Invocation) -> LogRow {
        self.start_command(format!("{RERUN_LOG_PREFIX}{}", invocation.command_line()))
    }

    pub fn finish_rerun(
        &mut self,
        row: LogRow,
        status: String,
        execution: crate::command_log::Execution,
    ) {
        let failure = status.strip_prefix("Failed: ").map(str::to_string);
        self.terminal_commands.settle(row, status, Some(execution));
        match failure {
            Some(reason) => self.raise_error_toast(format!("Re-run failed: {reason}")),
            None => self.show_notice("Re-run succeeded"),
        }
    }

    pub fn cycle_terminal_status_filter(&mut self) {
        self.terminal_status_filter = self.terminal_status_filter.next();
        self.terminal_scroll = 0;
    }

    pub fn clear_terminal_log(&mut self) {
        self.terminal_commands.clear();
        self.terminal_scroll = 0;
    }

    /// Rebuilds `custom_commands` from the current config. Returns every
    /// `[keybindings]` entry that binds nothing and every ignored or
    /// shadowed custom keybinding, for `report_config_problems`.
    pub fn load_keybindings(&mut self) -> Vec<(&'static str, ConfigProblem)> {
        let (commands, custom_problems) =
            crate::custom_commands::CustomCommands::load(&self.config);
        self.custom_commands = commands;
        self.config
            .keybindings
            .problems()
            .iter()
            .cloned()
            .map(|problem| ("Keybinding", problem))
            .chain(
                custom_problems
                    .into_iter()
                    .map(|problem| ("Custom keybinding", problem)),
            )
            .collect()
    }

    /// Logs `problems`, what `Config::load` left out of `[layout]` (bad
    /// values, unknown tab names) and the filter presets that cannot be
    /// picked as failed Terminal-tab entries, with one toast for all of
    /// them: a second toast would replace the first before it is drawn.
    pub fn report_config_problems(&mut self, mut problems: Vec<(&'static str, ConfigProblem)>) {
        problems.extend(
            std::mem::take(&mut self.config.layout.problems)
                .into_iter()
                .map(|problem| ("Layout", problem)),
        );
        problems.extend(
            self.config
                .filter_presets
                .problems()
                .into_iter()
                .map(|problem| ("Filter preset", problem)),
        );
        if problems.is_empty() {
            return;
        }
        let timestamp = chrono::Local::now().format("%H:%M:%S").to_string();
        for (kind, problem) in &problems {
            self.terminal_commands.push(TerminalCommand {
                timestamp: timestamp.clone(),
                command: format!("{kind}: {}", problem.binding),
                status: format!("Failed: {}", problem.problem),
                ..Default::default()
            });
        }
        self.raise_error_toast(format!(
            "{} config problem(s); see the Terminal tab",
            problems.len()
        ));
    }

    pub fn kind(&self) -> BackendKind {
        self.gitlab_client
            .as_ref()
            .map(|c| c.backend.kind())
            .unwrap_or(BackendKind::GitLab)
    }

    /// What the backend can do in the current scope.
    pub fn capabilities(&self) -> Capabilities {
        self.kind().capabilities(&self.scope)
    }

    /// Whether `action` can act in the current scope: a tab action needs its
    /// tab listable (bar `UNLISTED_TAB_ACTIONS`), and runner edits need
    /// `MANAGE_RUNNERS`.
    pub fn offers(&self, action: crate::keymap::Action) -> bool {
        use crate::keymap::{Action, KeyContext, UNLISTED_TAB_ACTIONS};
        let capabilities = self.capabilities();
        let KeyContext::Tab(tab) = action.context() else {
            return true;
        };
        if !tab.is_listable_with(capabilities) {
            return UNLISTED_TAB_ACTIONS.contains(&action);
        }
        let edits_runner = matches!(
            action,
            Action::RunnersPause | Action::RunnersResume | Action::RunnersEditDescription
        );
        !edits_runner || capabilities.contains(Capabilities::MANAGE_RUNNERS)
    }

    /// The `ListTab` behind `tab`. Only the active tab's view is brought up
    /// to date, so pass `self.active_tab`.
    pub fn list_navigation_mut(&mut self, tab: Tab) -> Option<&mut dyn ListNavigation> {
        self.sync_list_views();
        match tab {
            Tab::Issues => Some(&mut self.issues),
            Tab::MergeRequests => Some(&mut self.mrs),
            Tab::Pipelines => Some(self.pipeline_descent.on_screen_mut()),
            Tab::Jobs => Some(&mut self.jobs),
            Tab::Todos => Some(&mut self.todos),
            Tab::Milestones => Some(&mut self.milestones),
            Tab::Runners => Some(&mut self.runners),
            Tab::Releases => Some(&mut self.releases),
            Tab::Branches => Some(&mut self.branches),
            Tab::Environments => Some(&mut self.environments),
            Tab::Projects if self.projects.view == ProjectView::Table => {
                Some(&mut self.project_items)
            }
            _ => None,
        }
    }

    /// Whether `tab` is a list with a highlighted row.
    pub fn has_cursor_row(&self, tab: Tab) -> bool {
        self.list_navigation(tab)
            .is_some_and(|list| list.has_cursor_row())
    }

    fn list_navigation(&self, tab: Tab) -> Option<&dyn ListNavigation> {
        match tab {
            Tab::Issues => Some(&self.issues),
            Tab::MergeRequests => Some(&self.mrs),
            Tab::Pipelines => Some(self.pipeline_descent.on_screen()),
            Tab::Jobs => Some(&self.jobs),
            Tab::Todos => Some(&self.todos),
            Tab::Milestones => Some(&self.milestones),
            Tab::Runners => Some(&self.runners),
            Tab::Releases => Some(&self.releases),
            Tab::Branches => Some(&self.branches),
            Tab::Environments => Some(&self.environments),
            Tab::Projects => Some(&self.project_items),
            _ => None,
        }
    }

    /// Rebuild the active tab's `ListTab` view if its rows or view inputs
    /// changed, and on the Dashboard the view of the tab whose table
    /// previews the selected queue. Other hidden tabs are left alone: the
    /// search query is shared by every tab, and rebuilding a hidden view
    /// with it would move that tab's cursor off a row the search hides.
    pub fn sync_list_views(&mut self) {
        self.refresh_list_view(self.active_tab);
        if let Some(queue) = self.shown_queue()
            && queue.tab() != self.active_tab
        {
            self.refresh_list_view(queue.tab());
        }
    }

    /// Rebuild `tab`'s `ListTab` view if its rows or view inputs changed,
    /// whether or not `tab` is shown. The Jobs tab's refetch calls it while
    /// the tab may be hidden, to close a kept log whose job the view no
    /// longer shows, so the log never sits under another job.
    pub fn refresh_list_view(&mut self, tab: Tab) {
        if self.list_navigation(tab).is_none() {
            return;
        }
        let kind = self.kind();
        // Resolving a queue reads the Dashboard rows, so only the tab whose
        // table can show it does.
        let issue_queue = (tab == Tab::Issues)
            .then(|| self.shown_issue_queue())
            .flatten();
        let mr_queue = (tab == Tab::MergeRequests)
            .then(|| self.shown_mr_queue())
            .flatten();
        // The Dashboard previews a queue without the cursor until `Enter`
        // opens its table.
        let previews_queue = self.dashboard.queue_table.is_none();
        let offered = tab.columns(kind, self.scope.is_group());
        // A saved or default column the host offers no data for, under
        // neither host's name, is not drawn.
        let is_offered = |col: &String| {
            offered
                .iter()
                .any(|label| crate::column_order::same_column(label, col))
        };
        let offered_enabled: Option<HashSet<String>> = self
            .enabled_columns
            .get(&tab)
            .filter(|set| !set.iter().all(is_offered))
            .map(|set| set.iter().filter(|col| is_offered(col)).cloned().collect());
        let Self {
            ref mut issues,
            ref mut mrs,
            ref mut pipeline_descent,
            ref mut jobs,
            ref mut todos,
            ref mut milestones,
            ref mut runners,
            ref mut releases,
            ref mut branches,
            ref mut environments,
            ref mut project_items,
            ref pipeline_jobs,
            ref pipeline_watches,
            ref milestone_progress_cache,
            ref milestone_issues_cache,
            ref selected_milestone_iid,
            ref search_query,
            ref enabled_columns,
            ref column_order,
            ref column_filters,
            ref column_exclusions,
            ref group_by_column,
            ref group_ascending,
            ref scope,
            ..
        } = *self;
        let inputs = ViewInputs {
            kind,
            is_group: scope.is_group(),
            query: search_query,
            enabled_columns: offered_enabled
                .as_ref()
                .or_else(|| enabled_columns.get(&tab)),
            column_order: column_order.get(&tab).map(Vec::as_slice),
            column_filters: column_filters.get(&tab),
            column_exclusions: column_exclusions.get(&tab),
            sort: group_by_column
                .get(&tab)
                .and_then(Option::as_deref)
                .map(|col| (col, group_ascending.get(&tab).copied().unwrap_or(true))),
        };
        match tab {
            Tab::Issues => match &issue_queue {
                Some(queue) => {
                    let holds = |issue: &crate::domain::issues::Issue| queue.holds(issue);
                    let filter = RowFilter::new(queue, &holds);
                    issues.refresh_filtered(
                        inputs,
                        Some(if previews_queue {
                            filter.keeping_cursor()
                        } else {
                            filter
                        }),
                    );
                }
                None => issues.refresh(inputs),
            },
            Tab::MergeRequests => match &mr_queue {
                Some(queue) => {
                    let holds = |mr: &crate::domain::mr::MergeRequest| queue.holds(mr);
                    let filter = RowFilter::new(queue, &holds);
                    mrs.refresh_filtered(
                        inputs,
                        Some(if previews_queue {
                            filter.keeping_cursor()
                        } else {
                            filter
                        }),
                    );
                }
                None => mrs.refresh(inputs),
            },
            Tab::Pipelines => {
                let cells = PipelineCells {
                    pipeline_jobs,
                    watches: pipeline_watches,
                };
                let key = if search_query.trim().is_empty() {
                    0
                } else {
                    cells.search_key(pipeline_descent.on_screen().items())
                };
                pipeline_descent
                    .on_screen_mut()
                    .refresh_with_extra(inputs, &cells, &key);
            }
            Tab::Jobs => jobs.refresh(inputs),
            Tab::Todos => todos.refresh(inputs),
            Tab::Milestones => {
                let cells = MilestoneCells {
                    progress: milestone_progress_cache,
                    issues: milestone_issues_cache,
                    selected: *selected_milestone_iid,
                };
                let key = cells.sort_key(milestones.items());
                milestones.refresh_with_extra(inputs, &cells, &key);
            }
            Tab::Runners => runners.refresh(inputs),
            Tab::Releases => releases.refresh(inputs),
            Tab::Branches => branches.refresh(inputs),
            Tab::Environments => environments.refresh(inputs),
            Tab::Projects => project_items.refresh(inputs),
            _ => {}
        }
    }

    /// Mouse wheel over the active table: move the selection one row.
    pub fn scroll_active_table(&mut self, down: bool) {
        let job = self.selected_job().map(|job| job.id);
        if let Some(list) = self.list_navigation_mut(self.active_tab) {
            list.step(down);
        }
        self.close_job_trace_if_highlight_moved(job);
    }

    /// Mouse click on the `row`-th drawn line of the active table.
    pub fn click_active_table_row(&mut self, row: usize) {
        let job = self.selected_job().map(|job| job.id);
        if let Some(list) = self.list_navigation_mut(self.active_tab) {
            list.select_visible_row(row);
        }
        self.close_job_trace_if_highlight_moved(job);
    }

    /// Closes the job log once the Jobs tab highlights another job than
    /// `before`, as moving the highlight with the keyboard does.
    fn close_job_trace_if_highlight_moved(&mut self, before: Option<u64>) {
        if self.active_tab == Tab::Jobs && self.selected_job().map(|job| job.id) != before {
            self.close_job_trace();
        }
    }

    pub fn is_github(&self) -> bool {
        self.kind().is_github()
    }

    /// Whether a diff fetch should load GitHub's viewed state: GitLab has no
    /// API for it.
    pub fn syncs_viewed_files(&self) -> bool {
        self.config.sync_viewed_files && self.is_github()
    }

    pub fn start_loading_tab(&mut self, tab: Tab) {
        let client_cannot_list = self
            .gitlab_client
            .as_ref()
            .is_some_and(|client| !tab.is_listable_with(client.capabilities(&self.scope)));
        if !client_cannot_list {
            self.tab_fetches.start(tab);
        }
    }

    /// Whether a list tab has rows on screen. Jobs, which belong to one
    /// pipeline, and the Dashboard and Terminal tabs never count.
    pub fn has_rows(&self, tab: Tab) -> bool {
        match tab {
            Tab::Issues => !self.issues.items().is_empty(),
            Tab::MergeRequests => !self.mrs.items().is_empty(),
            Tab::Pipelines => !self.pipeline_descent.on_screen().items().is_empty(),
            Tab::Runners => !self.runners.items().is_empty(),
            Tab::Releases => !self.releases.items().is_empty(),
            Tab::Todos => !self.todos.items().is_empty(),
            Tab::Milestones => !self.milestones.items().is_empty(),
            Tab::Branches => !self.branches.items().is_empty(),
            Tab::Environments => !self.environments.items().is_empty(),
            Tab::Projects => !self.project_items.items().is_empty(),
            Tab::Dashboard | Tab::Jobs | Tab::Terminal => false,
        }
    }

    /// Fills every list, the label and member choices and the label colors
    /// from `cache`, the offline cache of `self.scope`, and marks each tab
    /// it filled restored. Issues and MRs/PRs listed for fewer states than
    /// the State filter shows stay empty.
    pub fn restore_cache(&mut self, cache: crate::utils::cache::ProjectCache) {
        self.project_cache = cache.clone();
        let data = cache.data;
        self.restore_cached_issues(data.issues, data.issues_state_query);
        self.restore_cached_mrs(data.mrs, data.mrs_state_query);
        // `workflow` is #[serde(skip)]: cached rows arrive with it unset.
        self.mrs.update_all(crate::fetch::derive_workflow);
        self.sync_linked_references();
        self.pipeline_descent
            .on_screen_mut()
            .set_items(data.pipelines);
        self.runners.set_items(data.runners);
        self.releases.set_items(data.releases);
        self.todos.set_items(data.todos);
        self.milestones.set_items(data.milestones);
        self.pipeline_jobs.restore(data.pipeline_jobs);
        self.pipeline_jobs
            .see(StatusList::Pipelines, self.pipeline_descent.all_rows());
        self.pipeline_jobs.see(
            StatusList::MergeRequests,
            crate::domain::mr::head_pipelines(self.mrs.items()),
        );
        self.branches.set_items(data.branches);
        self.environments.set_items(data.environments);
        self.milestone_issues_cache = data.milestone_issues;
        self.rebuild_milestone_progress_cache();
        self.cached_labels = data.labels;
        if self.config.fetch_label_colors {
            self.label_colors = data
                .label_colors
                .iter()
                .filter_map(|(name, hex)| {
                    crate::config::parse_color(hex).map(|color| (name.clone(), color))
                })
                .collect();
        }
        self.cached_members = data.members;
        self.mark_cached_tabs_restored();
    }

    /// Marks every tab holding rows as restored from the offline cache:
    /// loaded, and stale until its own fetch succeeds.
    pub(crate) fn mark_cached_tabs_restored(&mut self) {
        for tab in Tab::ALL {
            if self.has_rows(tab) {
                self.tab_fetches.restore_from_cache(tab);
            }
        }
    }

    /// Whether `tab`'s table draws `col`. Renderers check every cell against
    /// one `shown_columns` instead.
    pub fn is_column_visible(&self, tab: Tab, col: &str) -> bool {
        self.shown_columns(tab).contains(col)
    }

    /// The columns `tab`'s table draws: the ones this host and scope have,
    /// enabled under their own name or the other host's name for them.
    pub fn shown_columns(&self, tab: Tab) -> crate::column_order::ShownColumns {
        let enabled = self.enabled_columns.get(&tab);
        let labels = tab
            .columns(self.kind(), self.scope.is_group())
            .into_iter()
            .filter(|col| {
                enabled.is_none_or(|set| {
                    set.iter()
                        .any(|name| crate::column_order::same_column(name, col))
                })
            })
            .collect();
        crate::column_order::ShownColumns::new(labels)
    }

    /// The tab's sort column and whether it is ascending.
    pub fn sort_for(&self, tab: Tab) -> Option<(&str, bool)> {
        let col = self.group_by_column.get(&tab)?.as_deref()?;
        Some((col, self.group_ascending.get(&tab).copied().unwrap_or(true)))
    }

    /// Moves the active tab's sort to the next (or previous) visible column,
    /// in the order the table draws them. "Unsorted" sits between the last
    /// and the first column.
    pub fn cycle_sort_column(&mut self, forward: bool) {
        if self.active_tab == Tab::Dashboard {
            self.cycle_contributors_sort(forward);
            return;
        }
        let tab = self.active_tab;
        let mut options: Vec<Option<&str>> = vec![None];
        let shown = self.shown_columns(tab);
        options.extend(
            crate::column_order::order_columns(
                shown.labels(),
                self.column_order.get(&tab).map(Vec::as_slice),
            )
            .into_iter()
            .map(Some),
        );
        if options.len() == 1 {
            return;
        }
        let current = self.group_by_column.get(&tab).cloned().flatten();
        let pos = options
            .iter()
            .position(|opt| *opt == current.as_deref())
            .unwrap_or(0);
        let len = options.len();
        let next = if forward {
            (pos + 1) % len
        } else {
            (pos + len - 1) % len
        };
        let next = options[next].map(str::to_string);
        self.group_by_column.insert(tab, next);
        self.update_filter_selection();
    }

    /// Does nothing while the tab is unsorted: the flip would be invisible
    /// and surprise the user on the next `cycle_sort_column`.
    pub fn reverse_sort_order(&mut self) {
        if self.active_tab == Tab::Dashboard {
            self.reverse_contributors_sort();
            return;
        }
        if self.sort_for(self.active_tab).is_none() {
            return;
        }
        let ascending = self.group_ascending.entry(self.active_tab).or_insert(true);
        *ascending = !*ascending;
        self.update_filter_selection();
    }

    /// The tabs `layout.tabs` shows, in its order. A configured list that
    /// filters down to nothing the host offers and the config enables shows
    /// every such tab instead, the same fallback an unset or empty list gets.
    pub fn available_tabs(&self) -> Vec<Tab> {
        let shown: Vec<Tab> = self
            .config
            .layout
            .tab_order()
            .into_iter()
            .filter(|&(tab, is_shown)| {
                is_shown && self.is_tab_offered(tab) && tab.is_enabled_in(&self.config)
            })
            .map(|(tab, _)| tab)
            .collect();
        if shown.is_empty() {
            self.enabled_tabs()
        } else {
            shown
        }
    }

    /// Whether the host has `tab` at all. Until the client is built the host
    /// is unknown, so every tab stays, and a startup tab the host lacks is
    /// left once `apply_client_ready` knows it.
    fn is_tab_offered(&self, tab: Tab) -> bool {
        self.gitlab_client.is_none() || tab.is_offered_with(self.capabilities())
    }

    /// The tabs the config turns on, shown or not, in built-in order.
    pub fn enabled_tabs(&self) -> Vec<Tab> {
        Tab::ALL
            .into_iter()
            .filter(|&tab| tab.is_enabled_in(&self.config) && self.is_tab_offered(tab))
            .collect()
    }

    pub fn get_column_filter(
        &self,
        tab: Tab,
        col: &str,
    ) -> Option<&std::collections::HashSet<String>> {
        self.column_filters.get(&tab)?.get(col)
    }

    pub fn has_column_filter(&self, tab: Tab, col: &str) -> bool {
        self.get_column_filter(tab, col)
            .is_some_and(|v| !v.is_empty())
    }

    pub fn set_column_filter(
        &mut self,
        tab: Tab,
        col: &str,
        values: std::collections::HashSet<String>,
    ) {
        self.column_filters
            .entry(tab)
            .or_default()
            .insert(col.to_string(), values);
    }

    /// The values `col` hides, including those saved under the other host's
    /// name for it, which the list tabs apply too.
    pub fn get_column_exclusion(&self, tab: Tab, col: &str) -> std::collections::HashSet<String> {
        self.column_exclusions
            .get(&tab)
            .into_iter()
            .flatten()
            .filter(|(name, _)| crate::column_order::same_column(name, col))
            .flat_map(|(_, values)| values.iter().cloned())
            .collect()
    }

    /// Replaces the values `col` hides, under either host's name for it. An
    /// empty set removes the exclusion.
    pub fn set_column_exclusion(
        &mut self,
        tab: Tab,
        col: &str,
        values: std::collections::HashSet<String>,
    ) {
        let exclusions = self.column_exclusions.entry(tab).or_default();
        exclusions.retain(|name, _| !crate::column_order::same_column(name, col));
        if !values.is_empty() {
            exclusions.insert(col.to_string(), values);
        }
        if exclusions.is_empty() {
            self.column_exclusions.remove(&tab);
        }
    }

    /// Apply the value-filter picker result. Empty selection clears the
    /// filter for `col`; any non-empty selection replaces it. `excluded`
    /// replaces the values the column hides.
    ///
    /// Extracted from the `main.rs` keypress handler so the reset-on-empty
    /// semantics are unit-testable in isolation. See issue #510: before this
    /// helper, an empty selection silently re-applied the focused value and
    /// there was no in-UI way to clear a column filter.
    pub fn apply_column_filter_picker(
        &mut self,
        tab: Tab,
        col: String,
        selected: std::collections::HashSet<String>,
        excluded: std::collections::HashSet<String>,
    ) {
        if selected.is_empty() {
            self.remove_column_filter(tab, &col);
        } else {
            self.set_column_filter(tab, &col, selected);
        }
        self.set_column_exclusion(tab, &col, excluded);
        self.update_filter_selection();
    }

    pub fn remove_column_filter(&mut self, tab: Tab, col: &str) {
        if let Some(filters) = self.column_filters.get_mut(&tab) {
            filters.remove(col);
            if filters.is_empty() {
                self.column_filters.remove(&tab);
            }
        }
        self.set_column_exclusion(tab, col, Default::default());
    }

    /// The narrowest state query whose rows contain everything `tab`'s State
    /// column filter shows. Several states, an unknown value or no filter
    /// need every state.
    pub fn state_filter_query(&self, tab: Tab) -> StateQuery {
        let Some(selected) = self.get_column_filter(tab, "State") else {
            return StateQuery::All;
        };
        let mut queries = selected
            .iter()
            .map(|value| match Self::normalize_filter_value(value) {
                "OPEN" => StateQuery::Open,
                "CLOSED" => StateQuery::Closed,
                "MERGED" => StateQuery::Merged,
                _ => StateQuery::All,
            });
        let Some(first) = queries.next() else {
            return StateQuery::All;
        };
        if queries.all(|query| query == first) {
            first
        } else {
            StateQuery::All
        }
    }

    /// Whether rows listed with `listed` contain every row `tab`'s State
    /// column filter shows.
    pub fn covers_state_filter(&self, tab: Tab, listed: StateQuery) -> bool {
        listed.includes(self.state_filter_query(tab))
    }

    /// The states to list from the server for `tab`.
    pub fn requested_state_query(&self, tab: Tab) -> StateQuery {
        let filtered = self.state_filter_query(tab);
        self.gitlab_client
            .as_ref()
            .map_or(StateQuery::All, |client| {
                client.backend.server_state_query(&self.scope, filtered)
            })
    }

    pub fn requested_state_queries(&self) -> StateQueries {
        StateQueries {
            issues: self.requested_state_query(Tab::Issues),
            mrs: self.requested_state_query(Tab::MergeRequests),
        }
    }

    /// List tabs whose server state query changed since the last call and
    /// that show or are loading rows listed for the previous query. The first
    /// call for a scope only records the queries: the scope's first fetch
    /// already used them.
    pub fn take_state_query_refetches(&mut self) -> Vec<Tab> {
        let requested = self.requested_state_queries();
        let Some(observed) = self.observed_state_queries.replace(requested) else {
            return Vec::new();
        };
        [
            (Tab::Issues, observed.issues, requested.issues),
            (Tab::MergeRequests, observed.mrs, requested.mrs),
        ]
        .into_iter()
        .filter(|(tab, before, now)| {
            before != now && (self.tab_fetches.is_loaded(*tab) || self.tab_fetches.is_loading(*tab))
        })
        .map(|(tab, ..)| tab)
        .collect()
    }

    /// Show cached issues, unless they were listed for fewer states than the
    /// State column filter shows: the tab's fetch fills it instead.
    pub fn restore_cached_issues(
        &mut self,
        issues: Vec<crate::domain::issues::Issue>,
        listed: StateQuery,
    ) {
        self.issues
            .set_items(if self.covers_state_filter(Tab::Issues, listed) {
                issues
            } else {
                Vec::new()
            });
    }

    /// Link the listed issues and MRs/PRs to each other, both ways
    /// (`fetch::sync_linked_references`).
    pub fn sync_linked_references(&mut self) {
        let Self {
            ref mut issues,
            ref mut mrs,
            ..
        } = *self;
        issues.update_all(|issues| {
            mrs.update_all(|mrs| crate::fetch::sync_linked_references(issues, mrs));
        });
    }

    /// Show cached MRs/PRs, unless they were listed for fewer states than the
    /// State column filter shows: the tab's fetch fills it instead.
    pub fn restore_cached_mrs(
        &mut self,
        mrs: Vec<crate::domain::mr::MergeRequest>,
        listed: StateQuery,
    ) {
        self.mrs
            .set_items(if self.covers_state_filter(Tab::MergeRequests, listed) {
                mrs
            } else {
                Vec::new()
            });
    }

    /// How many levels down the pipeline descent currently is.
    pub fn nav_depth(&self) -> usize {
        self.pipeline_descent.depth()
    }

    /// True while the shown tab is Pipelines with a child level on screen.
    pub fn shows_child_pipelines(&self) -> bool {
        self.shown_tab() == Tab::Pipelines && self.nav_depth() > 0
    }

    /// Why the list on screen may be out of date, for the header badge: child
    /// pipelines have their own record, every other list its tab's.
    pub fn shown_stale(&self) -> Option<StaleData> {
        if self.shows_child_pipelines() {
            return self
                .pipeline_descent
                .refresh_failed()
                .then_some(StaleData::RefreshFailed);
        }
        self.tab_fetches.stale(self.shown_tab())
    }

    /// The top-level pipelines, wherever a descent into a child level put
    /// them.
    pub fn root_pipelines(&self) -> &[crate::domain::pipelines::Pipeline] {
        self.pipeline_descent.top()
    }

    /// Drops the jobs of the pipelines neither the Pipelines tab nor the MR
    /// list shows, and copies the rest into `project_cache` for its next save.
    /// Every change of `pipeline_jobs` that outdates or brings jobs ends here.
    pub fn sync_cached_jobs(&mut self) {
        let listed: std::collections::HashSet<u64> = self
            .pipeline_descent
            .all_rows()
            .chain(crate::domain::mr::head_pipelines(self.mrs.items()))
            .map(|pipeline| pipeline.id())
            .collect();
        self.pipeline_jobs.drop_unlisted(&listed);
        self.project_cache
            .data
            .set_pipeline_jobs(&self.pipeline_jobs);
    }

    /// The descent path for the tab title, e.g. `#1002 › #2001`. Empty at the
    /// top level, where the plain tab name says everything.
    pub fn nav_breadcrumb(&self) -> String {
        self.pipeline_descent
            .parent_ids()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(" › ")
    }

    /// The pipeline path in the Jobs tab title: the opened pipeline and its
    /// parents, e.g. `#1002 › #2001`. Empty for the branch's pipeline.
    pub fn jobs_breadcrumb(&self) -> String {
        let Some(opened) = self
            .gitlab_client
            .as_ref()
            .and_then(|client| client.opened_pipeline.as_ref())
        else {
            return String::new();
        };
        opened
            .parents
            .iter()
            .chain(std::iter::once(&opened.id))
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(" › ")
    }

    /// Show one level down in the Pipelines tab, remembering the current level
    /// so `ascend` can restore it without another API call. Forgets the cached
    /// jobs of the level's children: they were not listed since the level was
    /// left, and may have been rerun with the same outcome.
    pub fn descend_into(&mut self, parent_id: u64, level: crate::domain::pipelines::ChildLevel) {
        for child in &level.children {
            self.pipeline_jobs.forget(child.id());
        }
        self.pipeline_jobs
            .see(StatusList::Pipelines, &level.children);
        // A child row without a project of its own is in its parent's.
        let project = match (
            self.pipeline_descent.on_screen().get(&parent_id),
            self.pipeline_descent.project(),
        ) {
            (Some(row), Some(parent_project)) if row.project_path.is_empty() => {
                parent_project.to_owned()
            }
            _ => self.project_path_for_pipeline(parent_id),
        };
        self.pipeline_descent.descend(parent_id, project, level);
        self.sync_cached_jobs();
    }

    /// Step back out one level. Returns `false` at the top level, where the
    /// caller keeps whatever `Esc` meant before.
    pub fn ascend(&mut self) -> bool {
        self.pipeline_descent.ascend()
    }

    pub fn new() -> Self {
        let mut app = Self::with_config(Config::load());
        if let Some(ref active_tab_str) = app.config.active_tab
            && let Some(tab) = Tab::from_str(active_tab_str)
        {
            app.active_tab = tab;
        }
        app.apply_config();
        app.dashboard.person = app.configured_dashboard_person();
        app.land_on_available_tab();
        let problems = app.load_keybindings();
        app.report_config_problems(problems);
        app
    }

    pub fn configured_dashboard_person(&self) -> crate::dashboard::DashboardPerson {
        crate::dashboard::DashboardPerson::from_config(&self.config.dashboard.person)
    }

    /// Moves to the first shown tab when the active one is hidden by
    /// `layout.tabs`, or is the Dashboard while it is not enabled.
    pub fn land_on_available_tab(&mut self) {
        let tabs = self.available_tabs();
        if !tabs.contains(&self.active_tab)
            && let Some(&first) = tabs.first()
        {
            self.switch_to_tab(first);
        }
    }

    pub fn apply_theme(&mut self) {
        self.theme = self.config.resolve_theme(self.terminal_appearance);
        self.icons = Arc::new(self.config.icons.icons());
    }

    pub fn apply_config(&mut self) {
        self.key_buffer
            .set_sequences(key_sequences(&self.config.keybindings));
        self.theme = self.config.resolve_theme(self.terminal_appearance);
        self.icons = Arc::new(self.config.icons.icons());

        for tab in Tab::ALL {
            let Some(pane) = self.config.pane(tab) else {
                continue;
            };
            if let Some(cols) = &pane.columns {
                let col_set: std::collections::HashSet<String> = cols.iter().cloned().collect();
                self.enabled_columns.insert(tab, col_set);
                // A save writes a tab without a stored order as its enabled
                // columns sorted, so a sorted list carries no order.
                if cols.is_sorted() {
                    self.column_order.remove(&tab);
                } else {
                    self.column_order.insert(tab, cols.clone());
                }
            }
            if let Some(col) = &pane.group_by_column {
                self.group_by_column.insert(tab, Some(col.clone()));
            } else {
                self.group_by_column.insert(tab, None);
            }
            self.group_ascending.insert(tab, pane.group_ascending);
        }
        self.apply_saved_column_filters();
    }

    /// Sets the column filters and exclusions `app.config` holds, beside the
    /// ones other columns have.
    fn apply_saved_column_filters(&mut self) {
        for tab in Tab::ALL {
            let Some(pane) = self.config.pane(tab) else {
                continue;
            };
            for (col, vals) in &pane.column_filters {
                let entry = self.column_filters.entry(tab).or_default();
                entry.insert(col.clone(), vals.iter().cloned().collect());
            }
            let exclusions = pane.column_exclusions.clone();
            self.apply_saved_exclusions(tab, exclusions);
        }
    }

    /// Sets the exclusions `saved` for `tab` in a config or a preset. An
    /// empty list, by which a local config clears a global exclusion, sets
    /// none. Names are kept as saved, since both hosts' names for a column
    /// can hold values.
    fn apply_saved_exclusions(
        &mut self,
        tab: Tab,
        saved: impl IntoIterator<Item = (String, Vec<String>)>,
    ) {
        for (column, values) in saved {
            if !values.is_empty() {
                self.column_exclusions
                    .entry(tab)
                    .or_default()
                    .insert(column, values.into_iter().collect());
            }
        }
    }

    pub fn set_terminal_appearance(&mut self, appearance: Option<crate::config::Appearance>) {
        self.terminal_appearance = appearance;
        self.theme = self.config.resolve_theme(appearance);
    }

    /// Opens the theme picker on the configured preset.
    pub fn open_theme_picker(&mut self) {
        let current = self.config.theme_preset.as_deref().unwrap_or("default");
        self.open_selector(Selector::theme_picker(
            crate::config::all_theme_presets(),
            current,
        ));
    }

    /// Opens the filter preset selector of the active tab.
    pub fn open_filter_presets(&mut self) {
        let tab = self.active_tab;
        if !FilterPresets::supports(tab) {
            self.show_notice("This tab has no filters to save as a preset");
            return;
        }
        let title = format!(" Filter Presets: {} ", tab.title(self.kind(), &self.icons));
        let names = self
            .config
            .filter_presets
            .for_tab(tab)
            .iter()
            .map(|preset| preset.name.as_str())
            .filter(|name| !FilterPresets::is_reserved_name(name));
        let selector = Selector::filter_presets(title, tab, names);
        self.open_selector(selector);
    }

    /// The active view of `tab`: the search text, the tab's column filters
    /// and exclusions, and its grouping.
    pub fn current_filter_preset(&self, tab: Tab, name: String) -> FilterPreset {
        type Columns = HashMap<String, HashSet<String>>;
        fn preset_columns(
            columns: Option<&Columns>,
        ) -> std::collections::BTreeMap<String, Vec<String>> {
            columns
                .into_iter()
                .flatten()
                .filter(|(_, values)| !values.is_empty())
                .map(|(column, values)| {
                    let mut values: Vec<String> = values.iter().cloned().collect();
                    values.sort();
                    (column.clone(), values)
                })
                .collect()
        }
        FilterPreset {
            name,
            search: self.search_query.clone(),
            column_filters: preset_columns(self.column_filters.get(&tab)),
            column_exclusions: preset_columns(self.column_exclusions.get(&tab)),
            group_by_column: self.group_by_column.get(&tab).cloned().flatten(),
            group_ascending: self.group_ascending.get(&tab).copied().unwrap_or(true),
        }
    }

    /// Makes the saved view of `tab` named `name` the active one, replacing
    /// the search text, every column filter and exclusion of the tab and its
    /// grouping.
    pub fn switch_to_filter_preset(&mut self, tab: Tab, name: &str) {
        let Some(preset) = self.config.filter_presets.find(tab, name).cloned() else {
            self.show_error(format!("No filter preset named \"{name}\""));
            return;
        };
        let job = self.selected_job().map(|job| job.id);
        self.search_query = preset.search;
        self.column_filters.remove(&tab);
        self.column_exclusions.remove(&tab);
        for (column, values) in preset.column_filters {
            if !values.is_empty() {
                self.set_column_filter(tab, &column, values.into_iter().collect());
            }
        }
        self.apply_saved_exclusions(tab, preset.column_exclusions);
        self.group_by_column.insert(tab, preset.group_by_column);
        self.group_ascending.insert(tab, preset.group_ascending);
        self.update_filter_selection();
        self.close_job_trace_if_highlight_moved(job);
        self.show_notice(format!("Showing filter preset \"{name}\""));
    }

    /// Saves the active view of `tab` as the preset `name`, replacing one of
    /// the same name, and writes the tab's presets to the config file.
    pub fn save_filter_preset(&mut self, tab: Tab, name: &str) {
        let name = match FilterPresets::check_name(name) {
            Ok(name) => name,
            Err(problem) => {
                self.show_error(problem);
                return;
            }
        };
        let preset = self.current_filter_preset(tab, name.to_string());
        let upsert = self.config.filter_presets.upsert(tab, preset);
        let verb = match upsert {
            Upsert::Added => "Saved",
            Upsert::Replaced => "Replaced",
        };
        self.write_filter_presets(tab, format!("{verb} filter preset \"{name}\""));
    }

    /// Deletes the preset `name` of `tab` and writes the tab's presets to the
    /// config file.
    pub fn delete_filter_preset(&mut self, tab: Tab, name: &str) {
        if !self.config.filter_presets.remove(tab, name) {
            self.show_error(format!("No filter preset named \"{name}\""));
            return;
        }
        self.write_filter_presets(tab, format!("Deleted filter preset \"{name}\""));
    }

    /// Renames the preset `from` of `tab` to `to` and writes the tab's
    /// presets to the config file. Never replaces another preset.
    pub fn rename_filter_preset(&mut self, tab: Tab, from: &str, to: &str) {
        let to = match FilterPresets::check_name(to) {
            Ok(to) => to,
            Err(problem) => {
                self.show_error(problem);
                return;
            }
        };
        if to == from {
            return;
        }
        if self.config.filter_presets.find(tab, to).is_some() {
            self.show_error(format!("A filter preset named \"{to}\" already exists"));
            return;
        }
        if !self.config.filter_presets.rename(tab, from, to) {
            self.show_error(format!("No filter preset named \"{from}\""));
            return;
        }
        self.write_filter_presets(tab, format!("Renamed filter preset \"{from}\" to \"{to}\""));
    }

    /// Writes `tab`'s presets to their config file and reports `change`
    /// with that file, or as holding for this session only.
    fn write_filter_presets(&mut self, tab: Tab, change: String) {
        match self.config.filter_presets.save(tab) {
            Ok(path) => self.show_notice(format!("{change} in {}", path.display())),
            Err(error) => self.show_error(format!("{change} for this session only: {error:#}")),
        }
    }

    /// Paints `theme` with the preset highlighted in the open theme picker,
    /// and with the configured one again once the picker closes, whichever
    /// key or click closed it. Runs before each draw.
    pub fn sync_theme_preview(&mut self) {
        let highlighted = self.selector().and_then(Selector::highlighted_theme);
        if highlighted == self.theme_preview {
            return;
        }
        self.theme = match highlighted.as_deref() {
            Some(preset) => self
                .config
                .resolve_theme_with_preset(Some(preset), self.terminal_appearance),
            None => self.config.resolve_theme(self.terminal_appearance),
        };
        self.theme_preview = highlighted;
    }

    pub fn tick(&mut self) {
        let open_request = self.open_modal_request();
        self.notices.expire(std::time::Instant::now(), open_request);
    }

    pub fn unresolved_threads_count(&self) -> usize {
        use std::collections::HashMap;
        let mut thread_resolved: HashMap<String, bool> = HashMap::new();

        for c in &self.current_comments {
            if c.system {
                continue;
            }
            if c.resolvable.unwrap_or(false)
                && let Some(ref disc_id) = c.discussion_id
            {
                let is_resolved = c.resolved.unwrap_or(false);
                let entry = thread_resolved.entry(disc_id.clone()).or_insert(true);
                if !is_resolved {
                    *entry = false;
                }
            }
        }

        thread_resolved
            .values()
            .filter(|&&resolved| !resolved)
            .count()
    }

    /// Reviewed-file marks of an MR/PR (path → fingerprint of the reviewed
    /// version), restored from the project cache.
    pub fn review_marks_for_mr(&self, project_path: &str, mr_iid: u64) -> HashMap<String, String> {
        self.project_cache
            .prefs
            .review_marks
            .get(project_path)
            .and_then(|marks| marks.get(&mr_iid))
            .cloned()
            .unwrap_or_default()
    }

    /// Reviewed-hunk marks of an MR/PR (file path → hunk keys), restored from
    /// the project cache.
    pub fn hunk_marks_for_mr(
        &self,
        project_path: &str,
        mr_iid: u64,
    ) -> HashMap<String, Vec<String>> {
        self.project_cache
            .prefs
            .hunk_marks
            .get(project_path)
            .and_then(|marks| marks.get(&mr_iid))
            .cloned()
            .unwrap_or_default()
    }

    /// Writes the reviewed-hunk marks of an MR/PR into the project cache and
    /// persists it.
    pub fn store_hunk_marks(
        &mut self,
        project_path: &str,
        mr_iid: u64,
        marks: HashMap<String, Vec<String>>,
    ) {
        let all_marks = &mut self.project_cache.prefs.hunk_marks;
        if marks.is_empty() {
            if let Some(project_marks) = all_marks.get_mut(project_path) {
                project_marks.remove(&mr_iid);
                if project_marks.is_empty() {
                    all_marks.remove(project_path);
                }
            }
        } else {
            all_marks
                .entry(project_path.to_string())
                .or_default()
                .insert(mr_iid, marks);
        }
        crate::utils::cache::save_cache(self.scope.as_str(), &self.project_cache);
    }

    /// Records the session's fold choice for `paths` of an MR/PR's diff.
    pub fn remember_fold_choice(
        &mut self,
        project_path: &str,
        mr_iid: u64,
        paths: &[String],
        is_folded: bool,
    ) {
        let overrides = self
            .diff_fold_overrides
            .entry((project_path.to_string(), mr_iid))
            .or_default();
        for path in paths {
            overrides.insert(path.clone(), is_folded);
        }
    }

    /// Folds the files of a freshly fetched diff: those `review.collapsed_files`
    /// matches, then the session's own choices on top.
    pub fn apply_diff_folds(&self, diff_view: &mut DiffView) {
        let empty = HashMap::new();
        let overrides = self
            .diff_fold_overrides
            .get(&(diff_view.project_path.clone(), diff_view.mr_iid))
            .unwrap_or(&empty);
        diff_view.fold_matching(&self.config.review.collapsed_files, overrides);
    }

    /// The session's marks for the range of a since-review diff.
    pub fn since_review_marks_for(&self, diff_view: &DiffView) -> SinceReviewMarks {
        diff_view
            .since_review
            .clone()
            .and_then(|range| {
                self.since_review_marks.get(&(
                    diff_view.project_path.clone(),
                    diff_view.mr_iid,
                    range,
                ))
            })
            .cloned()
            .unwrap_or_default()
    }

    /// Keeps the marks of a since-review diff for the session, under its range.
    pub fn store_since_review_marks(&mut self, diff_view: &DiffView) {
        let Some(range) = diff_view.since_review.clone() else {
            return;
        };
        let key = (diff_view.project_path.clone(), diff_view.mr_iid, range);
        let marks = SinceReviewMarks {
            files: diff_view.review_marks(),
            hunks: diff_view.hunk_marks(),
        };
        if marks.files.is_empty() && marks.hunks.is_empty() {
            self.since_review_marks.remove(&key);
        } else {
            self.since_review_marks.insert(key, marks);
        }
    }

    /// Writes the reviewed-file marks of an MR/PR into the project cache and
    /// persists it.
    pub fn store_review_marks(
        &mut self,
        project_path: &str,
        mr_iid: u64,
        marks: HashMap<String, String>,
    ) {
        let all_marks = &mut self.project_cache.prefs.review_marks;
        if marks.is_empty() {
            if let Some(project_marks) = all_marks.get_mut(project_path) {
                project_marks.remove(&mr_iid);
                if project_marks.is_empty() {
                    all_marks.remove(project_path);
                }
            }
        } else {
            all_marks
                .entry(project_path.to_string())
                .or_default()
                .insert(mr_iid, marks);
        }
        crate::utils::cache::save_cache(self.scope.as_str(), &self.project_cache);
    }

    /// Makes the GitHub state `diff_view` loaded the pull request's confirmed
    /// state, then lays over it what that state may predate: requests settled
    /// after `fetched_at`, then intents not settled yet.
    pub fn reload_viewed_sync(&mut self, diff_view: &mut DiffView, fetched_at: SettleCount) {
        let (Some(pull_request_id), Some(client)) = (
            diff_view.pull_request_id.clone(),
            self.gitlab_client.as_ref(),
        ) else {
            return;
        };
        let confirmed = diff_view.reviewed_files.clone();
        let entry =
            self.viewed_syncs
                .entry(pull_request_id)
                .or_insert_with(|| PullRequestViewedSync {
                    sync: ViewedSync::default(),
                    client: client.clone(),
                    scopes: HashSet::new(),
                    project_path: diff_view.project_path.clone(),
                    mr_iid: diff_view.mr_iid,
                });
        entry.scopes.insert(self.scope.clone());
        let mut corrections = entry.sync.reload(confirmed, fetched_at);
        corrections.extend(entry.sync.unsettled());
        diff_view.apply_review_corrections(&corrections);
    }

    /// Queues a reviewed-state change for a pull request's GitHub sync.
    /// Returns true when the caller must schedule a flush.
    pub fn queue_viewed_sync(
        &mut self,
        pull_request_id: &str,
        paths: &[String],
        viewed: bool,
    ) -> bool {
        self.viewed_syncs
            .get_mut(pull_request_id)
            .is_some_and(|entry| entry.sync.queue(paths, viewed))
    }

    /// Brings the reviewed marks of an MR/PR in line with what a settled
    /// viewed-sync request left on GitHub. Its open diff takes every
    /// correction, even one opened without GitHub's state. Without an open
    /// diff only the saved marks GitHub does not hold are dropped: saving a
    /// mark takes the file's fingerprint, which only a diff has. The caches
    /// of `saved_in`, the scopes the marks were saved in, drop them too when
    /// the user has switched away from them.
    pub fn apply_viewed_corrections(
        &mut self,
        saved_in: &HashSet<crate::scope::Scope>,
        project_path: &str,
        mr_iid: u64,
        corrections: &[(String, bool)],
    ) {
        for scope in saved_in.iter().filter(|scope| **scope != self.scope) {
            let mut cache = crate::utils::cache::load_cache(scope.as_str());
            if drop_unviewed_marks(
                &mut cache.prefs.review_marks,
                project_path,
                mr_iid,
                corrections,
            ) {
                crate::utils::cache::save_cache(scope.as_str(), &cache);
            }
        }
        match self
            .diff_view_mut()
            .filter(|view| view.project_path == project_path && view.mr_iid == mr_iid)
        {
            Some(diff_view) => {
                if diff_view.apply_review_corrections(corrections) == 0 {
                    return;
                }
                let marks = diff_view.review_marks();
                self.store_review_marks(project_path, mr_iid, marks);
            }
            None => {
                let review_marks = &mut self.project_cache.prefs.review_marks;
                if drop_unviewed_marks(review_marks, project_path, mr_iid, corrections) {
                    crate::utils::cache::save_cache(self.scope.as_str(), &self.project_cache);
                }
            }
        }
    }

    /// Draft review comments saved for an MR/PR, restored from the project cache.
    pub fn draft_comments_for_mr(&self, project_path: &str, mr_iid: u64) -> Vec<DraftComment> {
        self.project_cache
            .prefs
            .draft_comments
            .get(project_path)
            .and_then(|drafts| drafts.get(&mr_iid))
            .cloned()
            .unwrap_or_default()
    }

    /// Loads the saved drafts of `diff_view`'s MR/PR into `draft_comments`.
    /// Drafts whose lines left the diff go to `stale_draft_comments` instead.
    /// Returns how many were held back.
    pub fn restore_draft_comments(&mut self, diff_view: &DiffView) -> usize {
        let (anchored, stale) = self
            .draft_comments_for_mr(&diff_view.project_path, diff_view.mr_iid)
            .into_iter()
            .partition(|draft| diff_view.contains_draft_anchor(draft));
        self.draft_comments = anchored;
        self.stale_draft_comments = stale;
        self.stale_draft_comments.len()
    }

    /// Saves `draft_comments` plus the held-back `stale_draft_comments` as the
    /// drafts of an MR/PR and writes the project cache to disk, so drafts
    /// outlive the diff view and the process.
    pub fn persist_draft_comments(&mut self, project_path: &str, mr_iid: u64) {
        let drafts = &mut self.project_cache.prefs.draft_comments;
        if self.draft_comments.is_empty() && self.stale_draft_comments.is_empty() {
            if let Some(project_drafts) = drafts.get_mut(project_path) {
                project_drafts.remove(&mr_iid);
                if project_drafts.is_empty() {
                    drafts.remove(project_path);
                }
            }
        } else {
            let saved = self
                .draft_comments
                .iter()
                .chain(&self.stale_draft_comments)
                .cloned()
                .collect();
            drafts
                .entry(project_path.to_string())
                .or_default()
                .insert(mr_iid, saved);
        }
        crate::utils::cache::save_cache(self.scope.as_str(), &self.project_cache);
    }

    /// Removes the drafts a posted review carried, by value and one occurrence
    /// each, from the pending and the held-back drafts: a diff refetched while
    /// the review was posted can have moved them from one list to the other.
    pub fn drop_sent_drafts(&mut self, sent: &[DraftComment]) {
        let mut unmatched = sent.to_vec();
        for drafts in [&mut self.draft_comments, &mut self.stale_draft_comments] {
            drafts.retain(
                |draft| match unmatched.iter().position(|sent| sent == draft) {
                    Some(index) => {
                        unmatched.swap_remove(index);
                        false
                    }
                    None => true,
                },
            );
        }
    }

    pub fn all_draft_count(&self) -> usize {
        self.draft_comments.len() + self.stale_draft_comments.len()
    }

    pub fn all_drafts_phrase(&self) -> String {
        crate::domain::review::draft_comments_phrase(self.all_draft_count())
    }

    pub fn kept_drafts_notice(&self) -> String {
        format!("Kept {} for later", self.all_drafts_phrase())
    }

    pub fn unresolved_threads_count_for_path(&self, path: &str) -> usize {
        Self::unresolved_threads_count_for_path_slice(&self.current_comments, path)
    }

    pub fn unresolved_threads_count_for_path_slice(
        comments: &[crate::domain::mr::DiscussionNote],
        path: &str,
    ) -> usize {
        use std::collections::HashMap;
        let mut thread_resolved: HashMap<String, bool> = HashMap::new();

        for c in comments {
            if c.system {
                continue;
            }
            if c.resolvable.unwrap_or(false)
                && let Some(ref pos) = c.position
            {
                let matches_path = |file_path: &str| {
                    file_path == path
                        || file_path.starts_with(&format!("{path}/"))
                        || path == "root"
                        || path.is_empty()
                };
                let path_matches = pos.old_path.as_deref().is_some_and(matches_path)
                    || pos.new_path.as_deref().is_some_and(matches_path);
                if path_matches && let Some(ref disc_id) = c.discussion_id {
                    let is_resolved = c.resolved.unwrap_or(false);
                    let entry = thread_resolved.entry(disc_id.clone()).or_insert(true);
                    if !is_resolved {
                        *entry = false;
                    }
                }
            }
        }

        thread_resolved
            .values()
            .filter(|&&resolved| !resolved)
            .count()
    }

    pub fn next_tab(&mut self) {
        let tabs = self.available_tabs();
        if tabs.is_empty() {
            return;
        }
        let next_index = tabs
            .iter()
            .position(|t| *t == self.shown_tab())
            .map_or(0, |current| (current + 1) % tabs.len());
        self.switch_to_tab(tabs[next_index]);
    }

    pub fn previous_tab(&mut self) {
        let tabs = self.available_tabs();
        if tabs.is_empty() {
            return;
        }
        let current_index = tabs
            .iter()
            .position(|t| *t == self.shown_tab())
            .unwrap_or(0);
        let prev_index = if current_index == 0 {
            tabs.len() - 1
        } else {
            current_index - 1
        };
        self.switch_to_tab(tabs[prev_index]);
    }

    /// Whether the preview pane fills the workspace.
    pub fn preview_zoomed(&self) -> bool {
        self.details_zoomed && self.active_tab.can_zoom_preview()
    }

    /// Whether the next/previous-tab keys switch tabs right now.
    pub fn tab_switch_enabled(&self) -> bool {
        self.config.layout.tab_switch_in_zoom || !self.preview_zoomed()
    }

    /// The user moving to `tab` (tab keys, sidebar click): leaves select mode
    /// and the zoomed preview behind, and restores `tab`'s own preview.
    pub fn switch_to_tab(&mut self, tab: Tab) {
        self.set_active_tab(tab);
        self.clear_selections();
        self.details_zoomed = false;
        self.update_filter_selection();
    }

    /// Makes `tab` active, keeping each tab's preview visibility apart:
    /// the one being left is remembered and `tab`'s is restored. Leaving a
    /// tab ends select mode and clears the selections. Any jump, to the tab
    /// already active included, closes an open queue table.
    pub fn set_active_tab(&mut self, tab: Tab) {
        if self.dashboard.queue_table.is_some() {
            self.dashboard.leave();
        }
        if tab == self.active_tab {
            return;
        }
        if self.active_tab == Tab::Dashboard {
            self.dashboard.leave();
        }
        self.preview_visible_by_tab
            .insert(self.active_tab, self.detail_visible);
        self.detail_visible = self
            .preview_visible_by_tab
            .get(&tab)
            .copied()
            .unwrap_or(false);
        self.clear_selections();
        self.active_tab = tab;
    }

    /// `set_active_tab` for a jump from the tab being left to related data:
    /// a preview open there stays open on `tab`, while the tab being left
    /// keeps its own remembered visibility.
    pub fn set_active_tab_keeping_preview(&mut self, tab: Tab) {
        let preview_was_open = self.detail_visible;
        self.set_active_tab(tab);
        self.detail_visible |= preview_was_open;
    }

    /// `(closed, total)` issues of a milestone, `None` until any are known.
    pub fn milestone_progress(&self, iid: u64) -> Option<(usize, usize)> {
        MilestoneCells {
            progress: &self.milestone_progress_cache,
            issues: &self.milestone_issues_cache,
            selected: self.selected_milestone_iid,
        }
        .progress(iid)
    }

    pub fn selected_todo(&self) -> Option<&crate::domain::notifications::Notification> {
        self.todos.cursor_row()
    }

    /// Whether the Todos tab lists read (GitHub) or done (GitLab) items too.
    pub fn shows_read_todos(&self) -> bool {
        self.gitlab_client
            .as_ref()
            .is_some_and(|client| client.show_read_notifications)
    }

    /// Flips the Todos tab between unread-only and everything. The list
    /// follows on the next fetch, which the caller starts.
    pub fn toggle_show_read_todos(&mut self) {
        if let Some(client) = self.gitlab_client.as_mut() {
            client.show_read_notifications = !client.show_read_notifications;
        }
    }

    /// Replaces the listed todos with a fresh fetch. A notification that has
    /// not changed since its detail was fetched keeps it, a failed detail
    /// fetch is tried again, and selections of notifications that left the
    /// list are dropped.
    pub fn set_todos(
        &mut self,
        mut notifications: Vec<crate::domain::notifications::Notification>,
    ) {
        for todo in notifications.iter_mut().filter(|t| t.body.is_none()) {
            if let Some(known) = self
                .todos
                .items()
                .iter()
                .find(|k| k.id == todo.id && k.updated_at == todo.updated_at)
            {
                todo.body = known.body.clone();
                todo.author = known.author.clone();
            }
        }
        self.failed_todo_details.clear();
        self.todos.set_items(notifications);
        self.prune_todo_selection();
    }

    /// Toggles the highlighted todo in or out of the batch selection.
    pub fn toggle_todo_selection(&mut self) {
        let Some(id) = self.selected_todo().map(|todo| todo.id.clone()) else {
            return;
        };
        if !self.selected_todos.remove(&id) {
            self.selected_todos.insert(id);
        }
    }

    /// The todos a read or done key acts on: every selected one, in list
    /// order and whether the search shows it or not, else the highlighted one.
    pub fn todo_ids_to_act_on(&self) -> Vec<String> {
        if self.selected_todos.is_empty() {
            return self
                .selected_todo()
                .map(|t| t.id.clone())
                .into_iter()
                .collect();
        }
        self.todos
            .items()
            .iter()
            .filter(|t| self.selected_todos.contains(&t.id))
            .map(|t| t.id.clone())
            .collect()
    }

    /// `todo_ids_to_act_on` without the todos already read, which a read
    /// mark would leave unchanged.
    pub fn unread_todo_ids_to_act_on(&self) -> Vec<String> {
        let mut ids = self.todo_ids_to_act_on();
        ids.retain(|id| {
            self.todos
                .items()
                .iter()
                .any(|t| &t.id == id && t.is_unread())
        });
        ids
    }

    pub fn copy_selected_todo_url(&mut self) -> anyhow::Result<()> {
        let url = self
            .selected_todo()
            .map(|todo| todo.web_url.clone())
            .filter(|url| !url.is_empty())
            .ok_or_else(|| anyhow::anyhow!("URL unavailable; refresh the tab"))?;
        self.clipboard.set_text(url)?;
        Ok(())
    }

    pub fn copy_selected_todo_reference(&mut self) -> anyhow::Result<()> {
        let kind = self.kind();
        let todo = self
            .selected_todo()
            .ok_or_else(|| anyhow::anyhow!("nothing selected"))?;
        let reference = todo.reference(kind).ok_or_else(|| {
            anyhow::anyhow!(
                "{} {} have no reference",
                todo.target_type,
                kind.term("todo_plural").to_lowercase()
            )
        })?;
        self.clipboard.set_text(reference)?;
        Ok(())
    }

    /// Stores the outcome of a notification's detail fetch. A result for a
    /// path the notification no longer points at is dropped, so the next tick
    /// fetches the current one.
    pub fn apply_todo_detail(
        &mut self,
        id: &str,
        detail_api_path: &str,
        result: Result<crate::domain::notifications::NotificationDetail, String>,
    ) {
        self.fetching_todo_details.remove(id);
        let key = id.to_string();
        let points_there = self
            .todos
            .get(&key)
            .is_some_and(|t| t.detail_api_path.as_deref() == Some(detail_api_path));
        if !points_there {
            return;
        }
        match result {
            Ok(detail) => {
                self.failed_todo_details.remove(id);
                self.todos.update(&key, |todo| todo.apply_detail(detail));
            }
            Err(error) => {
                self.failed_todo_details.insert(id.to_string(), error);
            }
        }
    }

    /// Fills the open selector with the items its own request fetched, or
    /// with cached items when the fetch failed or came back empty. A reply
    /// for a selector that has since closed or been replaced is dropped.
    /// Returns whether the fetched items were stored, in which case the
    /// caller saves `project_cache`.
    pub fn apply_selector_items(
        &mut self,
        request: crate::notice::RequestTag,
        items: Result<Vec<String>, String>,
    ) -> bool {
        if self.selector().and_then(|s| s.request) != Some(request) {
            return false;
        }
        let (items, failure) = match items {
            Ok(items) => (items, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        if let Some(selector) = self.selector_mut()
            && matches!(selector.purpose, SelectorPurpose::People(_))
        {
            selector.show_people(items);
            if let Some(error) = failure {
                self.push_notice(
                    crate::notice::Notice::error(format!("Failed to load members: {error}"))
                        .from_request(request),
                );
            }
            return false;
        }
        if items.is_empty()
            && let Some(cached) = self.cached_selector_items()
        {
            let notice = crate::notice::Notice::info("Offline fallback: cached selector items.")
                .from_request(request);
            self.push_notice(match failure.as_deref() {
                Some(error) => notice.with_detail(error),
                None => notice,
            });
            if let Some(selector) = self.selector_mut() {
                selector.all_items = cached;
                selector.is_loading = false;
            }
            return false;
        }
        if let Some(error) = failure {
            self.push_notice(
                crate::notice::Notice::error(format!("Failed to load options: {error}"))
                    .from_request(request),
            );
            if let Some(selector) = self.selector_mut() {
                selector.is_loading = false;
            }
            return false;
        }
        let Some(purpose) = self.selector().map(|s| s.purpose.clone()) else {
            return false;
        };
        match &purpose {
            SelectorPurpose::Field(SelectorField::Labels) => {
                self.cached_labels = items.clone();
                self.project_cache.data.labels = items.clone();
            }
            SelectorPurpose::Field(SelectorField::Assignees | SelectorField::Reviewers) => {
                self.cached_members = items.clone();
                self.project_cache.data.members = items.clone();
            }
            _ => {}
        }
        let Some(selector) = self.selector_mut() else {
            return false;
        };
        if matches!(
            purpose,
            SelectorPurpose::Field(SelectorField::Project | SelectorField::Tag)
        ) {
            selector.all_items.extend(items);
            selector.all_items.sort();
            selector.all_items.dedup();
        } else {
            selector.all_items = items;
        }
        selector.is_loading = false;
        true
    }

    /// The open selector's options known without a fetch, if any.
    fn cached_selector_items(&self) -> Option<Vec<String>> {
        let cached: Vec<String> = match self.selector()?.purpose {
            SelectorPurpose::Field(SelectorField::Labels) => self.cached_labels.clone(),
            SelectorPurpose::Field(SelectorField::Assignees | SelectorField::Reviewers) => {
                self.cached_members.clone()
            }
            SelectorPurpose::Field(SelectorField::Milestone) => self
                .milestones
                .items()
                .iter()
                .map(|m| m.title.clone())
                .collect(),
            SelectorPurpose::Field(
                SelectorField::SourceBranch
                | SelectorField::TargetBranch
                | SelectorField::PipelineBranch
                | SelectorField::CreateFrom,
            ) => self
                .branches
                .items()
                .iter()
                .map(|b| b.name.clone())
                .collect(),
            SelectorPurpose::Field(SelectorField::Project) => {
                let mut known: Vec<String> = self
                    .issues
                    .items()
                    .iter()
                    .map(|i| &i.project_path)
                    .chain(self.mrs.items().iter().map(|m| &m.project_path))
                    .chain(
                        self.pipeline_descent
                            .on_screen()
                            .items()
                            .iter()
                            .map(|p| &p.project_path),
                    )
                    .chain(self.milestones.items().iter().map(|ms| &ms.project_path))
                    .filter(|path| !path.is_empty())
                    .cloned()
                    .collect();
                known.sort();
                known.dedup();
                known
            }
            _ => return None,
        };
        (!cached.is_empty()).then_some(cached)
    }

    /// Applies a todo mutation the server accepted to the local list. Read
    /// and done items stay listed only while the tab shows them. GitHub's
    /// done notifications leave the inbox whatever the filter.
    pub fn apply_todo_change(&mut self, change: &crate::domain::notifications::TodoChange) {
        use crate::domain::notifications::TodoChange;
        let kind = self.kind();
        let shows_read = self.shows_read_todos();
        let read_state = crate::domain::notifications::read_state(kind);
        match change {
            TodoChange::MarkedRead(ids) => self.settle_todos(ids, shows_read.then_some(read_state)),
            TodoChange::MarkedDone(ids) => {
                let stays_listed = shows_read && kind.is_gitlab();
                self.settle_todos(ids, stays_listed.then_some(read_state));
            }
            TodoChange::MarkedAllRead if shows_read => {
                let unread: Vec<String> = self
                    .todos
                    .items()
                    .iter()
                    .filter(|t| t.is_unread())
                    .map(|t| t.id.clone())
                    .collect();
                self.settle_todos(&unread, Some(read_state));
            }
            TodoChange::MarkedAllRead => self.todos.set_items(Vec::new()),
            TodoChange::Unsubscribed(_) => {}
        }
        self.prune_todo_selection();
    }

    /// Restates the todos `ids` as `state`, or drops them from the list for
    /// `None`.
    fn settle_todos(&mut self, ids: &[String], state: Option<&str>) {
        match state {
            Some(state) => {
                for id in ids {
                    self.todos.update(id, |todo| todo.state = state.to_string());
                }
            }
            None => self.todos.retain(|t| !ids.contains(&t.id)),
        }
    }

    fn prune_todo_selection(&mut self) {
        let items = self.todos.items();
        self.selected_todos
            .retain(|id| items.iter().any(|todo| &todo.id == id));
    }

    /// Recompute `milestone_progress_cache`, preferring each milestone's own issue list over `issues.items`.
    pub fn rebuild_milestone_progress_cache(&mut self) {
        let mut map: std::collections::HashMap<u64, (usize, usize)> =
            std::collections::HashMap::new();
        for (&iid, issues) in &self.milestone_issues_cache {
            if iid == 0 {
                continue;
            }
            let total = issues.len();
            let closed = issues.iter().filter(|i| i.state == "closed").count();
            map.insert(iid, (closed, total));
        }
        for issue in self.issues.items() {
            let Some(m) = issue.milestone.as_ref() else {
                continue;
            };
            if m.iid == 0 || self.milestone_issues_cache.contains_key(&m.iid) {
                continue;
            }
            let entry = map.entry(m.iid).or_insert((0, 0));
            entry.1 += 1;
            if issue.state == "closed" {
                entry.0 += 1;
            }
        }
        self.milestone_progress_cache = map;
    }

    /// Returns the issues for `iid`: prefers the per-milestone cache, then falls back
    /// to the single-buffer preview if it matches `iid`.
    pub fn milestone_issues(&self, iid: u64) -> Option<&[crate::domain::issues::Issue]> {
        self.milestone_issues_cache
            .get(&iid)
            .map(Vec::as_slice)
            .or_else(|| {
                (self.selected_milestone_iid == Some(iid))
                    .then_some(self.selected_milestone_issues.as_deref())
                    .flatten()
            })
    }

    /// Drops the fetched deployments once their environment is no longer the
    /// highlighted row of the Environments tab. Selection moves come from many
    /// places (keys, mouse, search, column filters, refetches, tab switches),
    /// so the event loop reconciles here once per frame instead.
    pub fn discard_stale_deployments(&mut self) {
        self.sync_list_views();
        let is_stale = self
            .environment_deployments
            .as_ref()
            .is_some_and(|shown| !self.is_highlighted_environment(&shown.environment));
        if is_stale {
            self.environment_deployments = None;
        }
    }

    pub fn is_highlighted_environment(&self, name: &str) -> bool {
        self.active_tab == Tab::Environments
            && self
                .environments
                .cursor_row()
                .is_some_and(|env| env.name == name)
    }

    /// Shows `deployments` in the detail pane while `environment` is still
    /// the highlighted row, focused so the keys navigate them. A refetch for
    /// the environment already shown keeps its focus and selected deployment.
    pub fn show_deployments(
        &mut self,
        environment: String,
        deployments: Vec<crate::domain::deployments::Deployment>,
    ) {
        if !self.is_highlighted_environment(&environment) {
            return;
        }
        let previous = self
            .environment_deployments
            .take()
            .filter(|shown| shown.environment == environment);
        let selected_id = previous
            .as_ref()
            .and_then(EnvironmentDeployments::selected)
            .map(|deployment| deployment.id);
        let mut table = StatefulTable::with_items(deployments);
        if !table.items.is_empty() {
            let idx = selected_id
                .and_then(|id| table.items.iter().position(|d| d.id == id))
                .unwrap_or(0);
            table.state.select(Some(idx));
        }
        let is_focused = !table.items.is_empty() && previous.is_none_or(|shown| shown.is_focused);
        self.environment_deployments = Some(EnvironmentDeployments {
            environment,
            table,
            is_focused,
        });
    }

    /// Shows the cached deployments of `environment` until its fetch lands,
    /// unless its deployments are already shown.
    pub fn show_cached_deployments(&mut self, environment: &str) {
        let is_shown = self
            .environment_deployments
            .as_ref()
            .is_some_and(|shown| shown.environment == environment);
        if is_shown {
            return;
        }
        if let Some(cached) = self.project_cache.data.deployments.get(environment) {
            self.show_deployments(environment.to_string(), cached.clone());
        }
    }

    /// The shown deployments, when the navigation keys belong to them.
    pub fn focused_deployments_mut(&mut self) -> Option<&mut EnvironmentDeployments> {
        if self.active_tab != Tab::Environments || !self.is_detail_pane_on_screen() {
            return None;
        }
        self.environment_deployments
            .as_mut()
            .filter(|shown| shown.is_focused)
    }

    /// Whether the last frame drew the detail pane. `detail_rect` covers the
    /// terminal being too small for it, `detail_visible` a `q` pressed since.
    fn is_detail_pane_on_screen(&self) -> bool {
        self.detail_visible && self.detail_rect.is_some()
    }

    pub fn selected_deployment(&self) -> Option<&crate::domain::deployments::Deployment> {
        self.environment_deployments.as_ref()?.selected()
    }

    /// Consumes the pending log request for `deployment_id` and says whether
    /// its log should open, which it does only while that deployment is still
    /// selected on the Environments tab.
    pub fn take_pending_deployment_log(&mut self, deployment_id: u64) -> bool {
        if self.pending_deployment_log != Some(deployment_id) {
            return false;
        }
        self.pending_deployment_log = None;
        self.active_tab == Tab::Environments
            && self.selected_deployment().map(|d| d.id) == Some(deployment_id)
    }

    /// Whether `key` moves focus between the environment list and the shown
    /// deployments. The event loop asks before the global configure key,
    /// which is also bound to Tab by default.
    pub fn is_deployments_focus_key(&self, key: &crate::keybinding::KeyPress) -> bool {
        self.active_tab == Tab::Environments
            && self.is_detail_pane_on_screen()
            && self
                .environment_deployments
                .as_ref()
                .is_some_and(|shown| !shown.table.items.is_empty())
            && self
                .config
                .keybindings
                .matches(crate::keymap::Action::EnvironmentsFocusDeployments, key)
    }

    /// Whether a keypress goes into a text field (a search, a filter, an
    /// inline edit) rather than to a binding.
    pub fn is_capturing_text(&self) -> bool {
        self.captures_text() || self.is_typing_search || self.job_trace_searching
    }

    fn keybinding_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.config.keybinding_timeout_ms)
    }

    /// Feeds a keypress from the terminal into `key_buffer`; what it resolves
    /// to comes out of `key_buffer.pop_ready()`.
    pub fn receive_key(&mut self, event: crossterm::event::KeyEvent) {
        let is_quit = self.config.keybindings.matches(
            crate::keymap::Action::GlobalForceQuit,
            &crate::keybinding::KeyPress::Key(event),
        );
        if is_quit || self.is_capturing_text() {
            self.key_buffer.pass_through(event);
        } else {
            let timeout = self.keybinding_timeout();
            self.key_buffer
                .push(event, std::time::Instant::now(), timeout);
        }
    }

    /// Resolves keys that waited `keybinding_timeout_ms` for a longer binding.
    pub fn expire_typed_keys(&mut self) {
        let timeout = self.keybinding_timeout();
        self.key_buffer.expire(std::time::Instant::now(), timeout);
    }

    /// Canonicalise a saved filter value to the display string that
    /// list columns' filter values produce.
    ///
    /// Older config files stored lowercase API values ("opened", "Draft", …).
    /// After the display-alignment change those no longer appear in the
    /// filter-value sets, so this mapping keeps pre-existing filters working.
    fn normalize_filter_value(v: &str) -> &str {
        match v {
            // State
            "opened" => "OPEN",
            "closed" => "CLOSED",
            "merged" => "MERGED",
            // Status
            "Draft" | "draft" => "DRAFT",
            "Ready" | "ready" => "READY",
            "Unresolved discussions" => "UNRESOLVED",
            // Approval
            "Changes requested" | "Changes Requested" => "CHG",
            "Awaiting you" | "Awaiting You" => "AWAITING",
            "Approved" | "approved" => "APPROVED",
            "Pending" | "pending" | "Review req" | "review req" => "REVIEW REQ",
            // Mergeable
            "Conflict" | "conflict" => "CONFLICT",
            "Needs rebase" | "needs rebase" => "REBASE",
            "Checking" | "checking" => "CHECKING",
            "Mergeable" | "mergeable" | "Clean" | "clean" => "CLEAN",
            // Workflow (old long labels -> abbreviated cell words)
            "Returned to you" => "Returned",
            "Review requested" => "Review req",
            "Your merge requests" => "Yours",
            "Approved by you" => "Approved",
            "Approved by others" => "By others",
            // Pipeline/Job status (raw API → display)
            "success" => "SUCCESS",
            "failed" => "FAILED",
            "running" => "RUNNING",
            "canceled" | "cancelled" => "CANCEL",
            "skipped" => "SKIP",
            "manual" => "MANUAL",
            // Todos state
            "unread" | "done" => {
                // Saved raw "unread"/"done" filters become "NEW"/"READ",
                // the words `TodoColumn::State` shows
                if v == "unread" { "NEW" } else { "READ" }
            }
            // Runners Active: bool strings saved before the YES/NO cell text
            "true" => "YES",
            "false" => "NO",
            other => other,
        }
    }

    pub fn collect_unique_column_values(&self, tab: Tab, col: &str) -> Vec<String> {
        use std::collections::BTreeSet;
        let mut values: BTreeSet<String> = BTreeSet::new();
        // Rows listed for one state cannot offer the others, so every state
        // stays selectable while the server narrows the list.
        if col == "State" && self.requested_state_query(tab) != StateQuery::All {
            let states: &[&str] = match tab {
                Tab::Issues => &["OPEN", "CLOSED"],
                Tab::MergeRequests => &["OPEN", "MERGED", "CLOSED"],
                _ => &[],
            };
            values.extend(states.iter().map(|state| state.to_string()));
        }
        if let Some(list) = self.list_navigation(tab) {
            values.extend(list.distinct_filter_values(col, self.kind()));
        }
        values.into_iter().collect()
    }

    pub fn rebuild_group_map(&mut self) {
        self.group_items.clear();
        let Some(col) = self
            .group_by_column
            .get(&self.active_tab)
            .cloned()
            .flatten()
        else {
            return;
        };
        let column_label = col.clone();
        let groups: std::collections::BTreeMap<String, Vec<usize>> = match self.active_tab {
            Tab::Releases => {
                let mut map: std::collections::BTreeMap<String, Vec<usize>> =
                    std::collections::BTreeMap::new();
                for (idx, r) in self.releases.view_rows().enumerate() {
                    let key = match col.as_str() {
                        "Date" => {
                            if r.released_at.len() >= 10 {
                                r.released_at[..10].to_string()
                            } else {
                                r.released_at.clone()
                            }
                        }
                        "Author" => r
                            .author_name
                            .clone()
                            .unwrap_or_else(|| "Unknown".to_string()),
                        "Tag" => r.tag_name.clone(),
                        "Release Name" => r.name.clone(),
                        _ => "Unknown".to_string(),
                    };
                    map.entry(key).or_default().push(idx);
                }
                map
            }
            _ => return,
        };
        for (name, indices) in &groups {
            self.group_items
                .push(GroupItem::Header(format!("{column_label}: {name}")));
            for &i in indices {
                self.group_items.push(GroupItem::Item(i));
            }
        }
        let total = self.group_items.len();
        if total > 0 {
            if let Some(sel) = self.group_list_state.selected() {
                if sel >= total {
                    self.group_list_state.select(Some(total - 1));
                }
            } else {
                self.group_list_state.select(Some(0));
            }
        } else {
            self.group_list_state.select(None);
        }
    }

    pub fn update_filter_selection(&mut self) {
        self.sync_list_views();
        self.rebuild_group_map();
    }

    /// Writes the current view to the `target` config file and updates the
    /// column filters and exclusions in `App::config` to what the config
    /// files then hold.
    pub fn save_layout(&mut self, target: SaveMenu) {
        let mut cfg = self.config.clone();
        for tab in Tab::ALL {
            let Some(pane) = cfg.pane_mut(tab) else {
                continue;
            };
            pane.columns = self.saved_columns(tab);
            pane.column_filters = self
                .column_filters
                .get(&tab)
                .map(|filters| {
                    filters
                        .iter()
                        .map(|(k, v)| (k.clone(), v.iter().cloned().collect::<Vec<_>>()))
                        .collect()
                })
                .unwrap_or_default();
            pane.column_exclusions = self
                .column_exclusions
                .get(&tab)
                .map(|exclusions| {
                    exclusions
                        .iter()
                        .map(|(k, v)| (k.clone(), v.iter().cloned().collect::<Vec<_>>()))
                        .collect()
                })
                .unwrap_or_default();
            pane.group_by_column = self.group_by_column.get(&tab).cloned().flatten();
            pane.group_ascending = self.group_ascending.get(&tab).copied().unwrap_or(true);
        }

        if let Err(e) = cfg.save_layout(target) {
            eprintln!("Failed to save layout: {e}");
            return;
        }
        // Read back instead of taken from `cfg`: a repo-local file can
        // override what a Global save wrote.
        let saved = Config::load();
        for tab in Tab::ALL {
            if let (Some(pane), Some(saved)) = (self.config.pane_mut(tab), saved.pane(tab)) {
                pane.column_filters.clone_from(&saved.column_filters);
                pane.column_exclusions.clone_from(&saved.column_exclusions);
            }
        }
    }

    /// The tab's enabled columns in display order, as `columns = [...]`
    /// stores them, each under the name it was enabled with (`MRs` on
    /// GitHub). A column this host or scope lacks keeps its stored place.
    /// Enabled names that are in no order follow, alphabetically. A tab
    /// with no stored order saves its columns sorted, the form `apply_config`
    /// reads as no order, so a save never pins the built-in order.
    fn saved_columns(&self, tab: Tab) -> Option<Vec<String>> {
        let enabled = self.enabled_columns.get(&tab)?;
        if !self.column_order.contains_key(&tab) {
            let mut names: Vec<String> = enabled.iter().cloned().collect();
            names.sort();
            return Some(names);
        }
        let same_column = crate::column_order::same_column;
        let mut saved: Vec<String> = self
            .stored_column_order(tab, &self.ordered_columns(tab))
            .iter()
            .filter_map(|label| enabled.iter().find(|name| same_column(name, label)))
            .cloned()
            .collect();
        let mut unordered: Vec<&String> = enabled
            .iter()
            .filter(|name| !saved.contains(name))
            .collect();
        unordered.sort();
        saved.extend(unordered.into_iter().cloned());
        Some(saved)
    }

    /// `display`, an order of `tab`'s current columns, as the order to store:
    /// merged with the stored order, then with every host's and scope's
    /// built-in order, so columns this host or scope lacks keep their place.
    fn stored_column_order(&self, tab: Tab, display: &[&str]) -> Vec<String> {
        let mut order = match self.column_order.get(&tab) {
            Some(stored) => crate::column_order::merge_order(display, stored),
            None => display.iter().map(|label| label.to_string()).collect(),
        };
        for kind in [BackendKind::GitLab, BackendKind::GitHub] {
            for is_group in [false, true] {
                let current: Vec<&str> = order.iter().map(String::as_str).collect();
                let built_in: Vec<String> = tab
                    .columns(kind, is_group)
                    .into_iter()
                    .map(String::from)
                    .collect();
                order = crate::column_order::merge_order(&current, &built_in);
            }
        }
        order
    }

    /// Every column of `tab` in display order, shown or not.
    pub fn ordered_columns(&self, tab: Tab) -> Vec<&'static str> {
        crate::column_order::order_columns(
            &tab.columns(self.kind(), self.scope.is_group()),
            self.column_order.get(&tab).map(Vec::as_slice),
        )
    }

    /// For a table drawing `tab`'s shown columns in built-in order, where
    /// each goes in display order (see `column_order::permute`).
    pub fn column_permutation(&self, tab: Tab) -> Vec<usize> {
        crate::column_order::display_permutation(
            self.shown_columns(tab).labels(),
            self.column_order.get(&tab).map(Vec::as_slice),
        )
    }

    /// Moves `column` one place right (`towards_end`) or left in `tab`'s
    /// display order. Returns whether it moved.
    pub fn move_column(&mut self, tab: Tab, column: &str, towards_end: bool) -> bool {
        let Some(moved) =
            crate::column_order::move_item(&self.ordered_columns(tab), column, towards_end)
        else {
            return false;
        };
        let order = self.stored_column_order(tab, &moved);
        self.column_order.insert(tab, order);
        true
    }
}

impl App {
    /// The Projects board's columns, holding the cards the table view shows,
    /// so the search and column filters narrow both views alike.
    pub fn project_columns(&self) -> Vec<crate::domain::projects::BoardColumn> {
        let shown: HashSet<&str> = self
            .project_items
            .view_rows()
            .map(|item| item.id.as_str())
            .collect();
        self.projects
            .columns(|item| shown.contains(item.id.as_str()))
    }

    /// The item under the cursor of whichever view is shown.
    pub fn selected_project_item(&self) -> Option<&crate::domain::projects::ProjectItem> {
        match self.projects.view {
            ProjectView::Board => self.projects.selected_item(&self.project_columns()),
            ProjectView::Table => self.project_items.cursor_row(),
        }
    }

    /// Flips between the board and the table, carrying the highlighted item
    /// across.
    pub fn flip_project_view(&mut self) {
        let id = self.selected_project_item().map(|item| item.id.clone());
        self.projects.view = self.projects.view.flipped();
        if let Some(id) = id {
            match self.projects.view {
                ProjectView::Board => self.projects.select_item(&id),
                ProjectView::Table => {
                    self.project_items.select(&id);
                }
            }
        }
    }

    /// Shows a fetched board, and remembers which project it is so the
    /// refreshes that follow fetch the same one.
    pub fn apply_project_board(&mut self, board: crate::domain::projects::ProjectBoard) {
        self.tab_fetches.succeed(Tab::Projects);
        let owner = crate::domain::projects::owner_of(&self.scope).to_string();
        if let Some(client) = self.gitlab_client.as_mut()
            && client.project_pick.is_none()
        {
            client.project_pick = Some(Box::new(crate::domain::projects::ProjectPick {
                owner,
                number: board.project.number,
            }));
        }
        self.project_items.set_items(board.items.clone());
        self.projects.set_board(board);
    }

    /// Fills the loading picker `p` opened with the owner's projects, or
    /// shows why it failed. A reply for a request the open picker no
    /// longer holds the tag of (closed, or replaced by a later `p`) is
    /// dropped, following the field-value selector's own request routing.
    pub fn apply_project_list(
        &mut self,
        request: crate::notice::RequestTag,
        projects: Result<Vec<crate::domain::projects::ProjectSummary>, String>,
    ) {
        if self.selector().and_then(|s| s.request) != Some(request) {
            return;
        }
        match projects {
            Err(error) => {
                self.close_selector();
                self.show_cli_error(format!("Failed to list projects: {error}"));
            }
            Ok(projects) if projects.is_empty() => {
                self.close_selector();
                let owner = crate::domain::projects::owner_of(&self.scope);
                self.show_error(format!("{owner} has no projects"));
            }
            Ok(projects) => {
                let shown = self
                    .projects
                    .board
                    .as_ref()
                    .map(|board| board.project.number);
                let rows = projects
                    .iter()
                    .map(crate::domain::projects::ProjectSummary::label)
                    .collect();
                if let Some(selector) = self.selector_mut() {
                    selector.fill_projects(rows, shown);
                }
            }
        }
    }

    /// Switches the tab to project `number`: the old board is dropped so a
    /// failed fetch is not shown over it, and the tab refetches.
    pub fn pick_project(&mut self, number: u64) {
        let owner = crate::domain::projects::owner_of(&self.scope).to_string();
        if let Some(client) = self.gitlab_client.as_mut() {
            client.project_pick = Some(Box::new(crate::domain::projects::ProjectPick {
                owner,
                number,
            }));
        }
        self.projects.clear();
        self.project_items = ListTab::default();
        self.tab_fetches.forget(Tab::Projects);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::issues::{Author, Issue};
    use crate::domain::milestones::Milestone;
    use rstest::rstest;

    /// The issues the Issues table lists, in table order.
    fn listed_issues(app: &mut App) -> Vec<&Issue> {
        app.refresh_list_view(Tab::Issues);
        app.issues.view_rows().collect()
    }

    /// The pipelines the Pipelines table lists, in table order.
    fn listed_pipelines(app: &mut App) -> Vec<&crate::domain::pipelines::Pipeline> {
        app.refresh_list_view(Tab::Pipelines);
        app.pipeline_descent.on_screen().view_rows().collect()
    }

    /// The row the Pipelines cursor is on, counted in table order.
    fn pipeline_cursor(app: &mut App) -> Option<usize> {
        app.refresh_list_view(Tab::Pipelines);
        app.pipeline_descent.on_screen().cursor_pos()
    }

    /// The MRs/PRs the MRs/PRs table lists, in table order.
    fn listed_mrs(app: &mut App) -> Vec<&crate::domain::mr::MergeRequest> {
        app.refresh_list_view(Tab::MergeRequests);
        app.mrs.view_rows().collect()
    }

    /// The numbers of the MRs/PRs of `items` a search for `query` lists,
    /// with the columns `enabled` shown.
    fn searched_mrs(
        items: &[crate::domain::mr::MergeRequest],
        query: &str,
        enabled: &std::collections::HashSet<String>,
    ) -> Vec<u64> {
        let mut app = App::default();
        app.mrs.set_items(items.to_vec());
        app.search_query = query.to_string();
        app.enabled_columns
            .insert(Tab::MergeRequests, enabled.clone());
        listed_mrs(&mut app).iter().map(|mr| mr.iid).collect()
    }

    /// The values the MRs/PRs filter of column `col` offers and matches for `mr`.
    fn mr_filter_values(mr: &crate::domain::mr::MergeRequest, col: &str) -> Vec<String> {
        use crate::ui::list_tab::ColumnDef;
        MrColumn::named_on(col, BackendKind::GitLab)
            .expect("an MRs/PRs column")
            .filter_values(mr, BackendKind::GitLab)
    }

    #[test]
    fn group_scope_lists_only_the_tabs_its_host_serves() {
        let group = crate::scope::Scope::Group("acme".to_string());
        let listable = |kind: BackendKind| -> Vec<Tab> {
            let capabilities = kind.capabilities(&group);
            Tab::ALL
                .into_iter()
                .filter(|tab| tab.is_listable_with(capabilities))
                .collect()
        };
        assert_eq!(
            listable(BackendKind::GitLab),
            [
                Tab::Dashboard,
                Tab::Issues,
                Tab::MergeRequests,
                Tab::Jobs,
                Tab::Todos,
                Tab::Milestones,
                Tab::Terminal
            ]
        );
        assert_eq!(
            listable(BackendKind::GitHub),
            [
                Tab::Dashboard,
                Tab::Issues,
                Tab::MergeRequests,
                Tab::Pipelines,
                Tab::Jobs,
                Tab::Todos,
                Tab::Projects,
                Tab::Terminal
            ]
        );
    }

    #[rstest]
    #[case::gitlab(BackendKind::GitLab)]
    #[case::github(BackendKind::GitHub)]
    fn a_repository_lists_every_tab_but_gitlab_projects_and_only_gitlab_manages_runners(
        #[case] kind: BackendKind,
    ) {
        let repo = crate::scope::Scope::Repository("acme/app".to_string());
        let capabilities = kind.capabilities(&repo);
        assert!(Tab::ALL.iter().all(|tab| {
            tab.is_listable_with(capabilities) == (*tab != Tab::Projects || kind.is_github())
        }));
        assert_eq!(
            capabilities.contains(Capabilities::MANAGE_RUNNERS),
            kind.is_gitlab()
        );
    }

    #[test]
    fn milestone_state_display_uppercases_known_states() {
        assert_eq!(milestone_state_display("active"), "ACTIVE");
        assert_eq!(milestone_state_display("closed"), "CLOSED");
        assert_eq!(milestone_state_display(""), "");
    }

    #[test]
    fn listed_milestone_finds_the_row_of_its_project_or_reports_it_missing() {
        let mut app = App {
            scope: crate::scope::Scope::Group("acme".to_string()),
            ..App::default()
        };
        let milestone = |id: u64, project: &str| Milestone {
            id,
            iid: 3,
            project_path: project.to_string(),
            ..Milestone::default()
        };
        app.milestones.set_items(vec![
            milestone(10, "acme/alpha"),
            milestone(20, "acme/beta"),
        ]);

        let found = app.listed_milestone("acme/beta", 3).expect("listed");
        assert_eq!(found.id, 20);
        let missing = app.listed_milestone("acme/beta", 4).unwrap_err();
        assert_eq!(
            missing.to_string(),
            "Milestone 4 is not listed; refresh the Milestones tab"
        );
    }

    fn runner(
        id: u64,
        description: &str,
        status: &str,
        active: bool,
    ) -> crate::domain::runners::Runner {
        crate::domain::runners::Runner {
            id,
            description: Some(description.to_string()),
            status: status.to_string(),
            active,
            ..Default::default()
        }
    }

    fn runner_ids<'a>(
        list: impl IntoIterator<Item = &'a crate::domain::runners::Runner>,
    ) -> Vec<u64> {
        list.into_iter().map(|r| r.id).collect()
    }

    #[test]
    fn runner_search_ranks_the_closer_match_first() {
        use crate::ui::list_tab::runners::RunnerColumn;
        use crate::ui::list_tab::{ListTab, ViewInputs};

        let runners = vec![
            runner(
                1,
                "dedicated orchestrator cache keeper extra runner",
                "online",
                true,
            ),
            runner(2, "docker", "online", true),
            runner(3, "shell", "online", true),
        ];
        let enabled: std::collections::HashSet<String> = Tab::Runners
            .default_columns(BackendKind::GitLab, false)
            .into_iter()
            .map(String::from)
            .collect();

        let mut list = ListTab::<RunnerColumn>::default();
        list.set_items(runners);
        list.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query: "docker",
            enabled_columns: Some(&enabled),
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: None,
        });

        assert_eq!(runner_ids(list.view_rows()), vec![2, 1]);
    }

    #[test]
    fn runner_search_matches_the_displayed_active_text() {
        use crate::ui::list_tab::runners::RunnerColumn;
        use crate::ui::list_tab::{ListTab, ViewInputs};

        let runners = vec![
            runner(1, "a", "online", true),
            runner(2, "b", "paused", false),
        ];
        let enabled: std::collections::HashSet<String> = ["Active".to_string()].into();

        let mut list1 = ListTab::<RunnerColumn>::default();
        list1.set_items(runners.clone());
        list1.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query: "YES",
            enabled_columns: Some(&enabled),
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: None,
        });
        assert_eq!(runner_ids(list1.view_rows()), vec![1]);

        let mut list2 = ListTab::<RunnerColumn>::default();
        list2.set_items(runners);
        list2.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query: "NO",
            enabled_columns: Some(&enabled),
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: None,
        });
        assert_eq!(runner_ids(list2.view_rows()), vec![2]);
    }

    #[test]
    fn runner_status_cycle_steps_online_paused_offline_then_all() {
        let mut app = App {
            active_tab: Tab::Runners,
            ..Default::default()
        };
        app.runners.set_items(vec![
            runner(1, "a", "online", true),
            runner(2, "b", "paused", false),
            runner(3, "c", "offline", true),
            runner(4, "d", "stale", true),
        ]);

        let mut views = Vec::new();
        for _ in 0..4 {
            app.cycle_runner_status_filter();
            app.sync_list_views();
            views.push(runner_ids(app.runners.view_rows()));
        }

        assert_eq!(views, vec![vec![1], vec![2], vec![3], vec![1, 2, 3, 4]]);
    }

    #[test]
    fn runner_status_cycle_restarts_from_a_multi_value_filter() {
        let mut app = App {
            active_tab: Tab::Runners,
            ..Default::default()
        };
        app.set_column_filter(
            Tab::Runners,
            "Status",
            ["OFFLINE".to_string(), "STALE".to_string()].into(),
        );

        app.cycle_runner_status_filter();

        assert_eq!(
            app.get_column_filter(Tab::Runners, "Status"),
            Some(&["ONLINE".to_string()].into())
        );
    }

    #[test]
    fn runner_status_cycle_skips_paused_where_runners_cannot_be_paused() {
        let mut app = app_on(true, crate::scope::Scope::Repository("o/r".to_string()));
        app.active_tab = Tab::Runners;

        let mut filters = Vec::new();
        for _ in 0..3 {
            app.cycle_runner_status_filter();
            filters.push(
                app.get_column_filter(Tab::Runners, "Status")
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .collect::<Vec<_>>(),
            );
        }

        assert_eq!(
            filters,
            [
                ["ONLINE".to_string()].into(),
                ["OFFLINE".to_string()].into(),
                Vec::<String>::new()
            ]
        );
    }

    #[test]
    fn runner_tags_filter_keeps_runners_carrying_any_selected_tag() {
        let mut app = App {
            active_tab: Tab::Runners,
            ..Default::default()
        };
        let tagged = |id, tags: &[&str]| crate::domain::runners::Runner {
            tags: tags.iter().map(ToString::to_string).collect(),
            ..runner(id, "r", "online", true)
        };
        app.runners.set_items(vec![
            tagged(1, &["docker", "linux"]),
            tagged(2, &["macos"]),
            tagged(3, &[]),
        ]);

        assert_eq!(
            crate::ui::list_tab::ListNavigation::distinct_filter_values(
                &app.runners,
                "Tags",
                BackendKind::GitLab
            ),
            vec![
                "docker".to_string(),
                "linux".to_string(),
                "macos".to_string()
            ]
        );
        app.set_column_filter(
            Tab::Runners,
            "Tags",
            ["linux".to_string(), "macos".to_string()].into(),
        );
        app.sync_list_views();

        assert_eq!(runner_ids(app.runners.view_rows()), vec![1, 2]);
    }

    #[test]
    fn runner_copy_keys_copy_the_highlighted_runner_url_and_id() {
        let (mut app, copied) = app_with_recording_clipboard();
        app.active_tab = Tab::Runners;
        app.runners.set_items(vec![crate::domain::runners::Runner {
            web_url: Some("https://gitlab.com/a/b/-/runners/42".to_string()),
            ..runner(42, "r", "online", true)
        }]);
        app.sync_list_views();

        app.copy_selected_runner_url().unwrap();
        assert_eq!(
            copied.borrow().as_deref(),
            Some("https://gitlab.com/a/b/-/runners/42")
        );
        app.copy_selected_runner_id().unwrap();
        assert_eq!(copied.borrow().as_deref(), Some("42"));
    }

    #[test]
    fn runner_url_copy_without_a_url_asks_for_a_refresh() {
        let (mut app, copied) = app_with_recording_clipboard();
        app.active_tab = Tab::Runners;
        app.runners.set_items(vec![runner(42, "r", "online", true)]);
        app.sync_list_views();

        let error = app.copy_selected_runner_url().unwrap_err();

        assert_eq!(
            error.to_string(),
            "Runner URL unavailable; refresh the Runners tab"
        );
        assert_eq!(*copied.borrow(), None);
    }

    #[test]
    fn runners_group_by_status_orders_by_displayed_status() {
        use crate::ui::list_tab::runners::RunnerColumn;
        use crate::ui::list_tab::{ListTab, ViewInputs};

        let runners = vec![
            runner(1, "a", "paused", false),
            runner(2, "b", "online", true),
            runner(3, "c", "offline", true),
            runner(4, "d", "online", true),
            runner(5, "e", "never_contacted", true),
        ];

        let mut list_asc = ListTab::<RunnerColumn>::default();
        list_asc.set_items(runners.clone());
        list_asc.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: Some(("Status", true)),
        });

        let mut list_desc = ListTab::<RunnerColumn>::default();
        list_desc.set_items(runners);
        list_desc.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: Some(("Status", false)),
        });

        assert_eq!(runner_ids(list_asc.view_rows()), vec![5, 3, 2, 4, 1]);
        assert_eq!(runner_ids(list_desc.view_rows()), vec![1, 2, 4, 3, 5]);
    }

    #[test]
    fn runners_group_by_id_sorts_numerically() {
        use crate::ui::list_tab::runners::RunnerColumn;
        use crate::ui::list_tab::{ListTab, ViewInputs};

        let runners = vec![
            runner(10, "a", "online", true),
            runner(9, "b", "online", true),
        ];

        let mut list = ListTab::<RunnerColumn>::default();
        list.set_items(runners);
        list.refresh(ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: Some(("ID", true)),
        });

        assert_eq!(runner_ids(list.view_rows()), vec![9, 10]);
    }

    #[test]
    fn runner_active_filter_values_match_the_yes_no_cell() {
        use crate::ui::list_tab::ColumnDef;
        use crate::ui::list_tab::runners::RunnerColumn;

        assert_eq!(
            RunnerColumn::Active
                .filter_values(&runner(1, "a", "online", true), BackendKind::GitLab),
            vec!["YES".to_string()]
        );
        assert_eq!(
            RunnerColumn::Active
                .filter_values(&runner(2, "b", "paused", false), BackendKind::GitLab),
            vec!["NO".to_string()]
        );
    }

    #[test]
    fn milestone_state_filter_offers_display_state_not_raw() {
        let m = Milestone {
            id: 0,
            iid: 7,
            title: "v1.0".to_string(),
            description: None,
            state: "active".to_string(),
            start_date: None,
            due_date: None,
            created_at: String::new(),
            project_path: String::new(),
            web_url: None,
            group_milestone: false,
        };
        let closed = Milestone {
            iid: 8,
            state: "closed".to_string(),
            ..m.clone()
        };
        let mut app = App::default();
        app.milestones.set_items(vec![m, closed]);

        let values = app.collect_unique_column_values(Tab::Milestones, "State");
        assert_eq!(values, vec!["ACTIVE".to_string(), "CLOSED".to_string()]);
    }

    #[test]
    fn release_project_is_its_own_and_falls_back_to_scope_when_unknown() {
        let scope = crate::scope::Scope::Group("group".to_string());
        let listed = crate::domain::releases::Release {
            project_path: "group/repo-a".to_string(),
            ..release_fixture("v1.0.0", "")
        };
        let cached_without_project = release_fixture("v1.0.0", "");

        assert_eq!(listed.project_or(&scope), "group/repo-a");
        assert_eq!(cached_without_project.project_or(&scope), "group");
    }

    fn release_fixture(tag: &str, notes: &str) -> crate::domain::releases::Release {
        serde_json::from_value(serde_json::json!({
            "name": tag,
            "tag_name": tag,
            "released_at": "2026-01-01T00:00:00Z",
            "description": notes,
        }))
        .unwrap()
    }

    fn branch_fixture(
        name: &str,
        is_default: bool,
        is_protected: bool,
    ) -> crate::domain::branches::Branch {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "default": is_default,
            "protected": is_protected,
            "web_url": "",
        }))
        .unwrap()
    }

    fn column_filter(
        tab: Tab,
        col: &str,
        value: &str,
    ) -> std::collections::HashMap<
        Tab,
        std::collections::HashMap<String, std::collections::HashSet<String>>,
    > {
        std::collections::HashMap::from([(
            tab,
            std::collections::HashMap::from([(
                col.to_string(),
                std::collections::HashSet::from([value.to_string()]),
            )]),
        )])
    }

    fn release_tags(app: &mut App) -> Vec<String> {
        app.sync_list_views();
        app.releases
            .view_rows()
            .map(|r| r.tag_name.clone())
            .collect()
    }

    fn branch_names(app: &mut App) -> Vec<String> {
        app.sync_list_views();
        app.branches.view_rows().map(|b| b.name.clone()).collect()
    }

    #[test]
    fn release_notes_column_searches_groups_and_filters_by_notes_text() {
        let mut app = App {
            active_tab: Tab::Releases,
            ..App::default()
        };
        app.releases.set_items(vec![
            release_fixture("v1", "Zeta rollback"),
            release_fixture("v2", "Alpha hotfix"),
        ]);
        app.enabled_columns.insert(
            Tab::Releases,
            std::collections::HashSet::from(["Release Notes".to_string()]),
        );

        app.search_query = "hotfix".to_string();
        assert_eq!(release_tags(&mut app), vec!["v2"]);

        app.search_query.clear();
        app.group_by_column
            .insert(Tab::Releases, Some("Release Notes".to_string()));
        assert_eq!(release_tags(&mut app), vec!["v2", "v1"]);

        assert_eq!(
            app.collect_unique_column_values(Tab::Releases, "Release Notes"),
            vec!["Alpha hotfix", "Zeta rollback"]
        );
        app.column_filters = column_filter(Tab::Releases, "Release Notes", "Zeta rollback");
        assert_eq!(release_tags(&mut app), vec!["v1"]);
    }

    #[test]
    fn branch_flag_filters_offer_and_match_the_cell_text() {
        let mut app = App {
            active_tab: Tab::Branches,
            ..App::default()
        };
        app.branches.set_items(vec![
            branch_fixture("main", true, true),
            branch_fixture("feature", false, false),
        ]);

        assert_eq!(
            app.collect_unique_column_values(Tab::Branches, "Default"),
            vec!["NO", "YES"]
        );
        assert_eq!(
            app.collect_unique_column_values(Tab::Branches, "Protected"),
            vec!["NO", "YES"]
        );

        app.column_filters = column_filter(Tab::Branches, "Default", "YES");
        assert_eq!(branch_names(&mut app), vec!["main"]);
        app.column_filters = column_filter(Tab::Branches, "Protected", "NO");
        assert_eq!(branch_names(&mut app), vec!["feature"]);
    }

    #[test]
    fn branch_flag_filters_saved_as_true_false_still_match() {
        let mut app = App {
            active_tab: Tab::Branches,
            ..App::default()
        };
        app.branches.set_items(vec![
            branch_fixture("main", true, true),
            branch_fixture("feature", false, false),
        ]);
        app.column_filters = column_filter(Tab::Branches, "Protected", "false");
        assert_eq!(branch_names(&mut app), vec!["feature"]);
    }

    fn value_set(values: &[&str]) -> std::collections::HashSet<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn values(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn labelled_issue(iid: u64, labels: &[&str]) -> Issue {
        serde_json::from_value(serde_json::json!({
            "iid": iid,
            "title": format!("Issue {iid}"),
            "state": "opened",
            "labels": labels,
            "updated_at": "2026-01-01T00:00:00Z",
            "author": {"username": "alice"},
        }))
        .unwrap()
    }

    #[test]
    fn exclusion_matches_a_text_column_on_the_whole_value_ignoring_case() {
        let excluded = value_set(&["Fix bug"]);

        assert!(column_filter_excludes(
            "Title",
            &values(&["fix BUG"]),
            &excluded
        ));
        assert!(!column_filter_excludes(
            "Title",
            &values(&["Fix bug in parser"]),
            &excluded
        ));
        assert!(!column_filter_excludes(
            "Title",
            &values(&["Fix"]),
            &excluded
        ));
    }

    #[test]
    fn exclusion_matches_any_value_of_a_row_and_never_an_empty_cell() {
        let excluded = value_set(&["wontfix"]);

        assert!(column_filter_excludes(
            "Labels",
            &values(&["bug", "wontfix"]),
            &excluded
        ));
        assert!(!column_filter_excludes(
            "Labels",
            &values(&["bug"]),
            &excluded
        ));
        assert!(!column_filter_excludes("Labels", &[], &excluded));
    }

    #[test]
    fn exclusion_reads_saved_raw_values_like_inclusion_does() {
        assert!(column_filter_excludes(
            "State",
            &values(&["OPEN"]),
            &value_set(&["opened"])
        ));
    }

    #[test]
    fn a_row_stays_when_it_is_included_and_not_excluded() {
        let mut app = App::default();
        app.issues.set_items(vec![
            labelled_issue(1, &["bug"]),
            labelled_issue(2, &["bug", "wontfix"]),
            labelled_issue(3, &["docs"]),
        ]);
        app.set_column_filter(Tab::Issues, "Labels", value_set(&["bug"]));
        app.set_column_exclusion(Tab::Issues, "Labels", value_set(&["wontfix"]));

        let shown: Vec<u64> = listed_issues(&mut app).iter().map(|i| i.iid).collect();

        assert_eq!(shown, vec![1]);
    }

    #[test]
    fn a_tab_with_only_exclusions_is_filtered() {
        let mut app = App::default();
        app.issues.set_items(vec![
            labelled_issue(1, &["wontfix"]),
            labelled_issue(2, &[]),
        ]);
        app.set_column_exclusion(Tab::Issues, "Labels", value_set(&["wontfix"]));

        let shown: Vec<u64> = listed_issues(&mut app).iter().map(|i| i.iid).collect();

        assert_eq!(shown, vec![2]);
    }

    #[test]
    fn a_list_view_is_rebuilt_when_its_exclusions_change() {
        let mut app = App {
            active_tab: Tab::Branches,
            ..App::default()
        };
        app.branches.set_items(vec![
            branch_fixture("main", true, true),
            branch_fixture("main-backup", false, false),
        ]);
        assert_eq!(branch_names(&mut app), vec!["main", "main-backup"]);

        app.set_column_exclusion(Tab::Branches, "Name", value_set(&["MAIN"]));
        assert_eq!(branch_names(&mut app), vec!["main-backup"]);

        app.set_column_exclusion(Tab::Branches, "Name", value_set(&[]));
        assert_eq!(branch_names(&mut app), vec!["main", "main-backup"]);
    }

    #[test]
    fn list_columns_with_their_own_matching_exclude_with_it() {
        let mut app = App {
            active_tab: Tab::Branches,
            ..App::default()
        };
        app.branches.set_items(vec![
            branch_fixture("main", true, true),
            branch_fixture("feature", false, false),
        ]);
        // "false" is how filters saved before the YES/NO cells hold it.
        app.set_column_exclusion(Tab::Branches, "Protected", value_set(&["false"]));
        assert_eq!(branch_names(&mut app), vec!["main"]);

        app.active_tab = Tab::Runners;
        app.runners.set_items(vec![
            crate::domain::runners::Runner {
                tags: values(&["docker", "gpu"]),
                ..runner(1, "a", "online", true)
            },
            crate::domain::runners::Runner {
                tags: values(&["docker-gpu"]),
                ..runner(2, "b", "online", true)
            },
        ]);
        app.set_column_exclusion(Tab::Runners, "Tags", value_set(&["gpu"]));
        app.sync_list_views();

        assert_eq!(runner_ids(app.runners.view_rows()), vec![2]);
    }

    #[test]
    fn jumping_to_an_item_drops_the_exclusions_that_could_hide_it() {
        let mut app = App::default();
        app.issues.set_items(vec![labelled_issue(1, &["wontfix"])]);
        app.set_column_exclusion(Tab::Issues, "Labels", value_set(&["wontfix"]));

        assert!(app.focus_issue(None, 1));

        assert!(app.get_column_exclusion(Tab::Issues, "Labels").is_empty());
    }

    #[test]
    fn a_scope_change_drops_the_exclusions() {
        let mut app = App::default();
        app.set_column_exclusion(Tab::Issues, "Labels", value_set(&["wontfix"]));

        app.reset_on_scope_change();

        assert!(app.column_exclusions.is_empty());
    }

    #[test]
    fn a_scope_change_restores_the_saved_filters_and_drops_the_session_ones() {
        let mut app = App::default();
        app.config.issues.column_filters = [("State".to_string(), values(&["OPEN"]))].into();
        app.config.issues.column_exclusions = [("Labels".to_string(), values(&["wontfix"]))].into();
        app.apply_config();
        app.set_column_filter(Tab::Issues, "State", value_set(&["CLOSED"]));
        app.set_column_filter(Tab::Issues, "Author", value_set(&["ada"]));
        app.set_column_exclusion(Tab::Issues, "Labels", value_set(&[]));
        app.set_column_exclusion(Tab::MergeRequests, "Author", value_set(&["bot"]));

        app.drill_into("group/project".to_string());

        assert_eq!(
            app.column_filters,
            [(
                Tab::Issues,
                [("State".to_string(), value_set(&["OPEN"]))].into()
            )]
            .into()
        );
        assert_eq!(
            app.column_exclusions,
            [(
                Tab::Issues,
                [("Labels".to_string(), value_set(&["wontfix"]))].into()
            )]
            .into()
        );
    }

    #[test]
    fn jumping_to_an_item_after_a_scope_change_drops_the_restored_filters() {
        let mut app = App::default();
        app.config.issues.column_filters = [("State".to_string(), values(&["CLOSED"]))].into();
        app.config.issues.column_exclusions = [("Labels".to_string(), values(&["wontfix"]))].into();
        app.reset_on_scope_change();
        app.issues.set_items(vec![labelled_issue(1, &["wontfix"])]);
        assert!(listed_issues(&mut app).is_empty());

        assert!(app.focus_issue(None, 1));
    }

    #[test]
    fn a_scope_change_restores_the_filters_saved_since_the_start() {
        let _config = crate::config::isolate_config();
        let mut app = App::new();
        app.set_column_filter(Tab::Issues, "State", value_set(&["OPEN"]));
        app.set_column_exclusion(Tab::Issues, "Labels", value_set(&["wontfix"]));
        app.save_layout(SaveMenu::Global);

        app.reset_on_scope_change();

        assert_eq!(
            app.get_column_filter(Tab::Issues, "State"),
            Some(&value_set(&["OPEN"]))
        );
        assert_eq!(
            app.get_column_exclusion(Tab::Issues, "Labels"),
            value_set(&["wontfix"])
        );
    }

    #[test]
    fn removing_a_column_filter_removes_its_exclusion_too() {
        let mut app = App::default();
        app.set_column_exclusion(Tab::Issues, "Labels", value_set(&["wontfix"]));

        app.remove_column_filter(Tab::Issues, "Labels");

        assert!(app.column_exclusions.is_empty());
    }

    #[test]
    fn an_exclusion_answers_to_the_other_hosts_name_for_its_column() {
        let mut app = App::default();
        app.column_exclusions.insert(
            Tab::Issues,
            [
                ("MRs".to_string(), value_set(&["#1"])),
                ("PRs".to_string(), value_set(&["#2"])),
                ("Labels".to_string(), value_set(&["wontfix"])),
            ]
            .into(),
        );
        assert_eq!(
            app.get_column_exclusion(Tab::Issues, "PRs"),
            value_set(&["#1", "#2"])
        );

        app.set_column_exclusion(Tab::Issues, "PRs", value_set(&["#1"]));
        assert_eq!(
            app.column_exclusions[&Tab::Issues],
            [
                ("PRs".to_string(), value_set(&["#1"])),
                ("Labels".to_string(), value_set(&["wontfix"])),
            ]
            .into()
        );

        app.set_column_exclusion(Tab::Issues, "MRs", value_set(&[]));
        assert_eq!(
            app.column_exclusions[&Tab::Issues],
            [("Labels".to_string(), value_set(&["wontfix"]))].into()
        );
    }

    #[test]
    fn the_status_cycle_keys_drop_a_status_exclusion() {
        let mut app = App::default();
        app.set_column_exclusion(Tab::Pipelines, "Status", value_set(&["RUNNING"]));
        app.set_column_exclusion(Tab::Runners, "Status", value_set(&["online"]));

        app.cycle_pipeline_status_filter();
        app.cycle_runner_status_filter();

        assert!(app.column_exclusions.is_empty());
    }

    #[test]
    fn saved_exclusions_come_back_and_removed_ones_leave_the_file() {
        let _config = crate::config::isolate_config();
        let mut app = App::new();
        app.set_column_exclusion(Tab::MergeRequests, "Author", value_set(&["renovate-bot"]));
        app.save_layout(SaveMenu::Global);

        let mut reloaded = App::new();
        assert_eq!(
            reloaded.get_column_exclusion(Tab::MergeRequests, "Author"),
            value_set(&["renovate-bot"])
        );

        reloaded.set_column_exclusion(Tab::MergeRequests, "Author", value_set(&[]));
        reloaded.save_layout(SaveMenu::Global);

        let written = std::fs::read_to_string(crate::config::Config::config_path()).unwrap();
        assert!(!written.contains("renovate-bot"), "{written}");
    }

    fn column_filter_picker(column: &str, items: &[&str], excluded: &[&str]) -> Selector {
        Selector {
            title: String::new(),
            all_items: values(items),
            selected_items: Default::default(),
            cursor_idx: 0,
            search_query: String::new(),
            is_filtering: false,
            is_loading: false,
            entity_iid: 0,
            entity_type: String::new(),
            purpose: SelectorPurpose::ColumnFilter {
                tab: Tab::Issues,
                column: column.to_string(),
                excluded: value_set(excluded),
            },
            multi_select: true,
            state: ratatui::widgets::ListState::default(),
            request: None,
        }
    }

    #[test]
    fn selecting_a_text_value_lifts_an_exclusion_that_differs_in_case() {
        let mut picker = column_filter_picker("Title", &["Fix bug", "fix bug"], &["Fix bug"]);
        assert!(picker.is_excluded("fix bug"));

        picker.toggle_item("fix bug".to_string());

        assert!(!picker.is_excluded("Fix bug"));
        assert_eq!(picker.selected_items, value_set(&["fix bug"]));
    }

    #[test]
    fn excluding_a_text_value_drops_a_selection_that_differs_in_case() {
        let mut picker = column_filter_picker("Title", &["Fix bug", "fix bug"], &[]);
        picker.toggle_item("Fix bug".to_string());

        picker.toggle_exclusion("fix bug".to_string());
        assert!(picker.selected_items.is_empty());
        assert!(picker.is_excluded("Fix bug"));

        picker.toggle_exclusion("Fix bug".to_string());
        assert!(!picker.is_excluded("fix bug"));
    }

    #[test]
    fn values_of_other_columns_are_excluded_with_their_case() {
        let mut picker = column_filter_picker("Labels", &["Bug", "bug"], &["Bug"]);

        assert!(!picker.is_excluded("bug"));
        picker.toggle_item("bug".to_string());

        assert!(picker.is_excluded("Bug"));
    }

    #[test]
    fn runner_tags_are_excluded_by_their_exact_name() {
        let mut picker = column_filter_picker("Tags", &["SUCCESS", "success"], &[]);
        picker.toggle_item("success".to_string());

        picker.toggle_exclusion("SUCCESS".to_string());

        assert_eq!(picker.selected_items, value_set(&["success"]));
        assert!(picker.is_excluded("SUCCESS"));
        assert!(!picker.is_excluded("success"));
    }

    #[test]
    fn a_listed_value_that_reads_like_the_create_row_stands_for_itself() {
        let title = "+ Create \"docs\"";
        let picker = column_filter_picker("Title", &[title], &[]);

        assert_eq!(picker.value_of(title), Some(title.to_string()));
    }

    #[test]
    fn a_value_replaces_an_exclusion_saved_under_its_raw_name() {
        let mut picker = column_filter_picker("State", &["OPEN", "CLOSED"], &["opened"]);
        assert!(picker.is_excluded("OPEN"));
        assert!(!picker.is_excluded("CLOSED"));

        picker.toggle_item("OPEN".to_string());

        assert!(!picker.is_excluded("opened"));
    }

    #[test]
    fn an_empty_saved_exclusion_excludes_nothing() {
        let mut app = App::default();
        app.config.issues.column_exclusions = [("Labels".to_string(), vec![])].into();

        app.apply_config();

        assert!(app.column_exclusions.is_empty());
    }

    #[test]
    fn a_filter_preset_restores_the_exclusions_it_was_saved_with() {
        let mut app = App::default();
        app.set_column_exclusion(Tab::Issues, "Labels", value_set(&["wontfix", "bug"]));
        let preset = app.current_filter_preset(Tab::Issues, "mine".to_string());
        assert_eq!(
            preset.column_exclusions,
            [("Labels".to_string(), values(&["bug", "wontfix"]))].into()
        );
        app.config.filter_presets.upsert(Tab::Issues, preset);
        app.set_column_exclusion(Tab::Issues, "Labels", value_set(&[]));
        app.set_column_exclusion(Tab::Issues, "Author", value_set(&["bot"]));

        app.switch_to_filter_preset(Tab::Issues, "mine");

        assert_eq!(
            app.column_exclusions[&Tab::Issues],
            [("Labels".to_string(), value_set(&["wontfix", "bug"]))].into()
        );
    }

    #[test]
    fn switching_to_a_filter_preset_drops_the_exclusions() {
        let mut app = App::default();
        let preset = app.current_filter_preset(Tab::Issues, "all".to_string());
        app.config.filter_presets.upsert(Tab::Issues, preset);
        app.set_column_exclusion(Tab::Issues, "Labels", value_set(&["wontfix"]));

        app.switch_to_filter_preset(Tab::Issues, "all");

        assert!(app.column_exclusions.is_empty());
    }

    #[test]
    fn excluding_a_state_still_lists_every_state() {
        let mut app = App::default();
        app.set_column_exclusion(Tab::Issues, "State", value_set(&["CLOSED"]));

        assert_eq!(app.state_filter_query(Tab::Issues), StateQuery::All);
    }

    #[test]
    fn group_by_orders_runners_by_cell_text_with_numeric_ids() {
        let mut app = App {
            active_tab: Tab::Runners,
            ..App::default()
        };
        app.runners.set_items(
            serde_json::from_value(serde_json::json!([
                {"id": 10, "description": "b", "status": "paused", "active": true},
                {"id": 9, "description": "c", "status": "online", "active": true},
                {"id": 100, "description": "a", "status": "offline", "active": true},
            ]))
            .unwrap(),
        );
        let ids = |app: &mut App| {
            app.sync_list_views();
            app.runners.view_rows().map(|r| r.id).collect::<Vec<_>>()
        };

        app.group_by_column
            .insert(Tab::Runners, Some("ID".to_string()));
        assert_eq!(ids(&mut app), vec![9, 10, 100]);

        app.group_ascending.insert(Tab::Runners, false);
        assert_eq!(ids(&mut app), vec![100, 10, 9]);

        app.group_ascending.insert(Tab::Runners, true);
        app.group_by_column
            .insert(Tab::Runners, Some("Status".to_string()));
        assert_eq!(ids(&mut app), vec![100, 9, 10]);
    }

    #[test]
    fn group_by_orders_branches_by_cell_text() {
        let mut app = App {
            active_tab: Tab::Branches,
            ..App::default()
        };
        app.branches.set_items(vec![
            branch_fixture("feature", false, true),
            branch_fixture("main", true, false),
            branch_fixture("docs", false, false),
        ]);
        app.group_by_column
            .insert(Tab::Branches, Some("Default".to_string()));
        app.group_ascending.insert(Tab::Branches, false);
        assert_eq!(branch_names(&mut app), vec!["main", "feature", "docs"]);

        app.group_ascending.insert(Tab::Branches, true);
        app.group_by_column
            .insert(Tab::Branches, Some("Name".to_string()));
        assert_eq!(branch_names(&mut app), vec!["docs", "feature", "main"]);
    }

    #[test]
    fn group_by_orders_environments_by_cell_text() {
        let mut app = App {
            active_tab: Tab::Environments,
            ..App::default()
        };
        app.environments.set_items(
            serde_json::from_value(serde_json::json!([
                {"id": 1, "name": "staging", "state": "stopped", "external_url": "https://b.example"},
                {"id": 2, "name": "production", "state": "available", "external_url": "https://a.example"},
                {"id": 3, "name": "review", "state": "available"},
            ]))
            .unwrap(),
        );
        let names = |app: &mut App| {
            app.sync_list_views();
            app.environments
                .view_rows()
                .map(|e| e.name.clone())
                .collect::<Vec<_>>()
        };

        app.group_by_column
            .insert(Tab::Environments, Some("State".to_string()));
        assert_eq!(names(&mut app), vec!["production", "review", "staging"]);

        app.group_by_column
            .insert(Tab::Environments, Some("URL".to_string()));
        assert_eq!(names(&mut app), vec!["review", "production", "staging"]);
    }

    #[test]
    fn cycle_sort_column_walks_visible_columns_and_wraps_through_unsorted() {
        let mut app = App {
            active_tab: Tab::Branches,
            ..App::default()
        };
        app.enabled_columns.insert(
            Tab::Branches,
            ["Name", "Default"].map(String::from).into_iter().collect(),
        );
        let sort = |app: &App| app.group_by_column.get(&Tab::Branches).cloned().flatten();

        app.cycle_sort_column(true);
        assert_eq!(sort(&app).as_deref(), Some("Name"));
        app.cycle_sort_column(true);
        assert_eq!(sort(&app).as_deref(), Some("Default"));
        app.cycle_sort_column(true);
        assert_eq!(sort(&app), None);
        app.cycle_sort_column(false);
        assert_eq!(sort(&app).as_deref(), Some("Default"));
    }

    #[test]
    fn cycle_sort_column_follows_the_saved_column_order() {
        let mut app = App {
            active_tab: Tab::Branches,
            ..App::default()
        };
        app.enabled_columns.insert(
            Tab::Branches,
            ["Name", "Default"].map(String::from).into_iter().collect(),
        );
        app.column_order
            .insert(Tab::Branches, vec!["Default".into(), "Name".into()]);
        let sort = |app: &App| app.group_by_column.get(&Tab::Branches).cloned().flatten();

        app.cycle_sort_column(true);
        assert_eq!(sort(&app).as_deref(), Some("Default"));
        app.cycle_sort_column(true);
        assert_eq!(sort(&app).as_deref(), Some("Name"));
        app.cycle_sort_column(true);
        assert_eq!(sort(&app), None);
    }

    #[test]
    fn reverse_sort_order_flips_the_active_tab_only() {
        let mut app = App {
            active_tab: Tab::Branches,
            ..App::default()
        };
        app.reverse_sort_order();
        assert_eq!(app.group_ascending.get(&Tab::Branches), None);

        app.group_by_column
            .insert(Tab::Branches, Some("Name".to_string()));
        app.reverse_sort_order();
        assert_eq!(app.group_ascending.get(&Tab::Branches), Some(&false));
        app.reverse_sort_order();
        assert_eq!(app.group_ascending.get(&Tab::Branches), Some(&true));
        assert_eq!(app.group_ascending.get(&Tab::Issues), None);
    }

    #[test]
    fn rebuild_milestone_progress_cache_aggregates_by_iid() {
        let mut app = App::default();
        app.issues.set_items(vec![
            issue_with_milestone(101, "closed", 7),
            issue_with_milestone(102, "opened", 7),
            issue_with_milestone(103, "closed", 7),
            issue_with_milestone(104, "opened", 7),
            issue_with_milestone(105, "closed", 7),
            issue_with_milestone(110, "opened", 8),
        ]);
        app.rebuild_milestone_progress_cache();
        assert_eq!(app.milestone_progress_cache.get(&7), Some(&(3, 5)));
        assert_eq!(app.milestone_progress_cache.get(&8), Some(&(0, 1)));
    }

    #[test]
    fn rebuild_milestone_progress_cache_prefers_milestone_issues_cache() {
        let mut app = App::default();
        app.issues.set_items(vec![
            issue_with_milestone(101, "opened", 7),
            issue_with_milestone(110, "opened", 8),
        ]);
        let cached_issues = vec![
            issue_with_milestone(101, "opened", 7),
            issue_with_milestone(102, "closed", 7),
            issue_with_milestone(103, "closed", 7),
        ];
        app.milestone_issues_cache.insert(7, cached_issues);
        app.rebuild_milestone_progress_cache();
        assert_eq!(app.milestone_progress_cache.get(&7), Some(&(2, 3)));
        assert_eq!(app.milestone_progress_cache.get(&8), Some(&(0, 1)));
    }

    #[test]
    fn rebuild_milestone_progress_cache_ignores_unset_milestones() {
        let mut app = App::default();
        app.issues.set_items(vec![
            issue_with_no_milestone("closed"),
            issue_with_milestone(7, "closed", 7),
        ]);
        app.rebuild_milestone_progress_cache();
        assert_eq!(app.milestone_progress_cache.len(), 1);
        assert_eq!(app.milestone_progress_cache.get(&7), Some(&(1, 1)));
    }

    #[test]
    fn milestone_issues_prefers_cache_then_selected_issues() {
        let mut app = App::default();
        let cached = vec![issue_with_milestone(1, "opened", 5)];
        app.milestone_issues_cache.insert(5, cached);

        let selected = vec![issue_with_milestone(2, "opened", 5)];
        app.selected_milestone_iid = Some(5);
        app.selected_milestone_issues = Some(selected);

        let issues = app.milestone_issues(5).expect("issues found");
        assert_eq!(issues[0].iid, 1);

        app.selected_milestone_iid = Some(6);
        app.selected_milestone_issues = Some(vec![issue_with_milestone(3, "opened", 6)]);
        let issues6 = app.milestone_issues(6).expect("issues found");
        assert_eq!(issues6[0].iid, 3);

        assert!(app.milestone_issues(7).is_none());
    }

    #[test]
    fn reset_on_scope_change_ends_job_trace_follow() {
        let mut app = App {
            job_trace_follow: true,
            job_trace_poll_in_flight: true,
            ..App::default()
        };

        app.reset_on_scope_change();

        assert!(!app.job_trace_follow);
        assert!(!app.job_trace_poll_in_flight);
    }

    #[tokio::test]
    async fn reset_on_scope_change_cancels_running_milestone_prefetch() {
        let mut app = App::default();
        let mut fx = crate::effect::Effects::default();
        app.milestone_prefetch = Some(fx.spawn_cancellable(std::future::pending()));
        let [crate::effect::Effect::Spawn(prefetch)] =
            <[_; 1]>::try_from(fx.into_vec()).expect("one effect")
        else {
            panic!("the prefetch is a spawned task");
        };
        let prefetch = tokio::spawn(prefetch);

        app.reset_on_scope_change();

        assert!(app.milestone_prefetch.is_none());
        tokio::time::timeout(std::time::Duration::from_secs(5), prefetch)
            .await
            .expect("the prefetch ends once cancelled")
            .expect("the prefetch task does not panic");
    }

    fn issue_with_milestone(iid: u64, state: &str, milestone_iid: u64) -> Issue {
        Issue {
            iid,
            title: format!("Issue {iid}"),
            state: state.to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: Author {
                username: "u".to_string(),
            },
            milestone: Some(crate::domain::issues::Milestone {
                title: format!("M{milestone_iid}"),
                iid: milestone_iid,
                id: 0,
                state: "active".to_string(),
            }),
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        }
    }

    fn issue_with_no_milestone(state: &str) -> Issue {
        Issue {
            iid: 999,
            title: "No milestone".to_string(),
            state: state.to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: Author {
                username: "u".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        }
    }

    #[test]
    fn parse_jump_input_handles_issue_forms() {
        assert_eq!(parse_jump_input("#123"), Some((Some(JumpKind::Issue), 123)));
        assert_eq!(
            parse_jump_input("issue 42"),
            Some((Some(JumpKind::Issue), 42))
        );
        assert_eq!(
            parse_jump_input("issues 7"),
            Some((Some(JumpKind::Issue), 7))
        );
        assert_eq!(
            parse_jump_input("  #99  "),
            Some((Some(JumpKind::Issue), 99))
        );
    }

    #[test]
    fn parse_jump_input_handles_mr_forms() {
        assert_eq!(parse_jump_input("!321"), Some((Some(JumpKind::Mr), 321)));
        assert_eq!(parse_jump_input("mr 12"), Some((Some(JumpKind::Mr), 12)));
        assert_eq!(parse_jump_input("mrs 5"), Some((Some(JumpKind::Mr), 5)));
        assert_eq!(parse_jump_input("pr 3"), Some((Some(JumpKind::Mr), 3)));
        assert_eq!(parse_jump_input("prs 8"), Some((Some(JumpKind::Mr), 8)));
    }

    #[test]
    fn parse_jump_input_handles_bare_ids() {
        assert_eq!(parse_jump_input("123"), Some((None, 123)));
        assert_eq!(parse_jump_input("0"), None);
    }

    #[test]
    fn parse_jump_input_rejects_invalid_input() {
        assert_eq!(parse_jump_input(""), None);
        assert_eq!(parse_jump_input("  "), None);
        assert_eq!(parse_jump_input("abc"), None);
        assert_eq!(parse_jump_input("#abc"), None);
        assert_eq!(parse_jump_input("!0"), None);
        assert_eq!(parse_jump_input("issue"), None);
        assert_eq!(parse_jump_input("123abc"), None);
        assert_eq!(parse_jump_input("#123abc"), None);
    }

    fn text_buffer(value: &str) -> TextBuffer {
        TextBuffer::new(value.to_string())
    }

    #[test]
    fn text_buffer_typing_multibyte_characters_keeps_the_cursor_after_them() {
        let mut input = text_buffer("");
        for c in ['é', '日', 'a'] {
            input.insert_char(c);
        }
        assert_eq!(input.value(), "é日a");
        assert_eq!(input.value_with_cursor('|'), "é日a|");
    }

    #[test]
    fn text_buffer_inserts_between_multibyte_characters_after_moving_left() {
        let mut input = text_buffer("é日");
        input.move_cursor_left();
        input.insert_char('x');
        assert_eq!(input.value(), "éx日");
        assert_eq!(input.value_with_cursor('|'), "éx|日");
    }

    #[test]
    fn text_buffer_backspace_and_delete_remove_whole_multibyte_characters() {
        let mut input = text_buffer("aé日b");
        input.move_cursor_left();
        input.move_cursor_left();
        assert_eq!(input.value_with_cursor('|'), "aé|日b");
        input.delete_char_before_cursor();
        assert_eq!(input.value_with_cursor('|'), "a|日b");
        input.delete_char_at_cursor();
        assert_eq!(input.value_with_cursor('|'), "a|b");
    }

    #[test]
    fn text_buffer_cursor_edits_stop_at_both_ends_of_multibyte_text() {
        let mut input = text_buffer("日");
        input.move_cursor_right();
        input.delete_char_at_cursor();
        assert_eq!(input.value_with_cursor('|'), "日|");
        input.move_cursor_left();
        input.move_cursor_left();
        input.delete_char_before_cursor();
        assert_eq!(input.value_with_cursor('|'), "|日");
    }

    #[test]
    fn text_buffer_set_value_moves_the_cursor_to_the_end_of_multibyte_text() {
        let mut input = text_buffer("");
        input.set_value("ñandú".to_string());
        input.delete_char_before_cursor();
        assert_eq!(input.value_with_cursor('|'), "ñand|");
    }

    #[test]
    fn selected_issue_reference_uses_the_highlighted_issue() {
        let mut app = App::default();
        app.issues.set_items(vec![
            serde_json::from_str(
                r#"{
                    "iid": 42,
                    "title": "Fix parser",
                    "state": "opened",
                    "labels": [],
                    "updated_at": "2026-08-29T11:00:00Z",
                    "author": {"username": "octocat"},
                    "web_url": "https://github.com/acme/project/issues/42"
                }"#,
            )
            .unwrap(),
        ]);
        app.refresh_list_view(Tab::Issues);

        assert_eq!(
            app.selected_issue_reference().as_deref(),
            Some("[#42: Fix parser](https://github.com/acme/project/issues/42)")
        );
    }

    #[test]
    fn copy_selected_issue_reference_preserves_existing_status() {
        struct RecordingClipboard(std::rc::Rc<std::cell::RefCell<Option<String>>>);

        impl ClipboardWriter for RecordingClipboard {
            fn set_text(&mut self, text: String) -> anyhow::Result<()> {
                *self.0.borrow_mut() = Some(text);
                Ok(())
            }
        }

        let copied = std::rc::Rc::new(std::cell::RefCell::new(None));
        let mut app = App {
            clipboard: Box::new(RecordingClipboard(copied.clone())),
            ..App::default()
        };
        app.issues.set_items(vec![
            serde_json::from_str(
                r#"{
                    "iid": 42,
                    "title": "Fix parser",
                    "state": "opened",
                    "labels": [],
                    "updated_at": "2026-08-29T11:00:00Z",
                    "author": {"username": "octocat"},
                    "web_url": "https://github.com/acme/project/issues/42"
                }"#,
            )
            .unwrap(),
        ]);
        app.refresh_list_view(Tab::Issues);
        app.show_notice("Selected all 3 items");
        let status = app.header_notice().cloned();

        app.copy_selected_issue_reference().unwrap();

        assert_eq!(
            copied.borrow().as_deref(),
            Some("[#42: Fix parser](https://github.com/acme/project/issues/42)")
        );
        assert_eq!(app.header_notice(), status.as_ref());
    }

    #[test]
    fn selected_issue_reference_is_unavailable_without_a_url() {
        let mut app = App::default();
        app.issues.set_items(vec![
            serde_json::from_str(
                r#"{
                    "iid": 42,
                    "title": "Cached issue",
                    "state": "opened",
                    "labels": [],
                    "updated_at": "2026-08-29T11:00:00Z",
                    "author": {"username": "octocat"}
                }"#,
            )
            .unwrap(),
        ]);
        app.refresh_list_view(Tab::Issues);

        assert_eq!(app.selected_issue_reference(), None);
    }

    #[test]
    fn selected_mr_reference_uses_the_highlighted_mr_and_preserves_status() {
        struct RecordingClipboard(std::rc::Rc<std::cell::RefCell<Option<String>>>);

        impl ClipboardWriter for RecordingClipboard {
            fn set_text(&mut self, text: String) -> anyhow::Result<()> {
                *self.0.borrow_mut() = Some(text);
                Ok(())
            }
        }

        let copied = std::rc::Rc::new(std::cell::RefCell::new(None));
        let mut app = App {
            clipboard: Box::new(RecordingClipboard(copied.clone())),
            ..App::default()
        };
        app.mrs.set_items(vec![
            serde_json::from_str(
                r#"{
                    "iid": 101,
                    "title": "Add feature [v2]",
                    "state": "opened",
                    "updated_at": "2026-08-29T11:00:00Z",
                    "author": {"username": "developer"},
                    "target_branch": "main",
                    "draft": false,
                    "web_url": "https://gitlab.com/acme/project/-/merge_requests/101"
                }"#,
            )
            .unwrap(),
        ]);
        app.refresh_list_view(crate::tab::Tab::MergeRequests);
        app.show_notice("Selected all 3 items");
        let status = app.header_notice().cloned();

        assert_eq!(
            app.selected_mr_reference().as_deref(),
            Some(
                r"[!101: Add feature \[v2\]](https://gitlab.com/acme/project/-/merge_requests/101)"
            )
        );

        app.copy_selected_mr_reference().unwrap();

        assert_eq!(
            copied.borrow().as_deref(),
            Some(
                r"[!101: Add feature \[v2\]](https://gitlab.com/acme/project/-/merge_requests/101)"
            )
        );
        assert_eq!(app.header_notice(), status.as_ref());
    }

    #[test]
    fn job_url_and_id_are_copied_from_the_highlighted_job() {
        struct RecordingClipboard(std::rc::Rc<std::cell::RefCell<Vec<String>>>);

        impl ClipboardWriter for RecordingClipboard {
            fn set_text(&mut self, text: String) -> anyhow::Result<()> {
                self.0.borrow_mut().push(text);
                Ok(())
            }
        }

        let copied = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut app = App {
            clipboard: Box::new(RecordingClipboard(copied.clone())),
            ..App::default()
        };
        app.active_tab = Tab::Jobs;
        app.jobs.set_items(
            serde_json::from_str(
                r#"[
                {"id": 11, "status": "success", "stage": "build", "name": "compile",
                 "web_url": "https://gitlab.com/acme/app/-/jobs/11"},
                {"id": 12, "status": "failed", "stage": "test", "name": "rspec",
                 "web_url": "https://gitlab.com/acme/app/-/jobs/12"}
            ]"#,
            )
            .unwrap(),
        );
        app.jobs.select(&12);

        app.copy_selected_job_url().unwrap();
        app.copy_selected_job_id().unwrap();

        assert_eq!(
            *copied.borrow(),
            vec!["https://gitlab.com/acme/app/-/jobs/12", "12"]
        );
    }

    #[test]
    fn job_url_copy_fails_when_the_job_has_no_url() {
        let mut app = App::default();
        app.jobs.set_items(
            serde_json::from_str(
                r#"[{"id": 11, "status": "success", "stage": "build", "name": "compile"}]"#,
            )
            .unwrap(),
        );
        app.jobs.select(&11);

        assert_eq!(
            app.copy_selected_job_url().unwrap_err().to_string(),
            "Job URL unavailable; refresh the Jobs tab"
        );
    }

    #[test]
    fn selected_mr_reference_falls_back_to_scope_when_url_missing() {
        let mut app = App {
            scope: crate::scope::Scope::Repository("owner/repo".to_string()),
            ..App::default()
        };
        app.mrs.set_items(vec![
            serde_json::from_str(
                r#"{
                    "iid": 77,
                    "title": "Fallback PR",
                    "state": "opened",
                    "updated_at": "2026-08-29T11:00:00Z",
                    "author": {"username": "octocat"},
                    "target_branch": "main",
                    "draft": false
                }"#,
            )
            .unwrap(),
        ]);
        app.refresh_list_view(crate::tab::Tab::MergeRequests);

        assert_eq!(
            app.selected_mr_reference().as_deref(),
            Some("[!77: Fallback PR](https://gitlab.com/owner/repo/-/merge_requests/77)")
        );
    }

    #[test]
    fn selected_pipeline_and_job_sha_copying() {
        struct RecordingClipboard(std::rc::Rc<std::cell::RefCell<Option<String>>>);

        impl ClipboardWriter for RecordingClipboard {
            fn set_text(&mut self, text: String) -> anyhow::Result<()> {
                *self.0.borrow_mut() = Some(text);
                Ok(())
            }
        }

        let copied = std::rc::Rc::new(std::cell::RefCell::new(None));
        let mut app = App {
            clipboard: Box::new(RecordingClipboard(copied.clone())),
            ..App::default()
        };

        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![crate::domain::pipelines::Pipeline {
                id: 555,
                status: "success".to_string(),
                r#ref: "main".to_string(),
                updated_at: "2026-08-29T11:00:00Z".to_string(),
                name: "CI".to_string(),
                display_title: "CI Run".to_string(),
                event: "push".to_string(),
                head_sha: "abc1234def5678".to_string(),
                actor_login: "ci-bot".to_string(),
                duration_seconds: Some(120),
                created_at: None,
                source: None,
                project_path: "acme/project".to_string(),
                web_url: None,
                commit: None,
            }]);
        let id = app.pipeline_descent.on_screen().items()[0].id();
        app.pipeline_descent.on_screen_mut().select(&id);

        assert_eq!(
            app.selected_pipeline_sha().as_deref(),
            Some("abc1234def5678")
        );
        app.copy_selected_pipeline_sha().unwrap();
        assert_eq!(copied.borrow().as_deref(), Some("abc1234def5678"));

        // Job SHA uses active_pipeline_id
        app.active_pipeline_id = Some(555);
        assert_eq!(app.selected_job_sha().as_deref(), Some("abc1234def5678"));
        *copied.borrow_mut() = None;
        app.copy_selected_job_sha().unwrap();
        assert_eq!(copied.borrow().as_deref(), Some("abc1234def5678"));
    }

    #[test]
    fn selected_branch_name_copying() {
        struct RecordingClipboard(std::rc::Rc<std::cell::RefCell<Option<String>>>);

        impl ClipboardWriter for RecordingClipboard {
            fn set_text(&mut self, text: String) -> anyhow::Result<()> {
                *self.0.borrow_mut() = Some(text);
                Ok(())
            }
        }

        let copied = std::rc::Rc::new(std::cell::RefCell::new(None));
        let mut app = App {
            clipboard: Box::new(RecordingClipboard(copied.clone())),
            active_tab: Tab::Branches,
            ..App::default()
        };

        app.branches
            .set_items(vec![crate::domain::branches::Branch {
                name: "feature/new-api".to_string(),
                default: false,
                protected: true,
                can_push: true,
                commit_sha: "abc1234".to_string(),
                web_url: "https://gitlab.com/acme/project/-/tree/feature/new-api".to_string(),
                ..Default::default()
            }]);
        app.sync_list_views();

        assert_eq!(
            app.selected_branch_name().as_deref(),
            Some("feature/new-api")
        );
        app.copy_selected_branch_name().unwrap();
        assert_eq!(copied.borrow().as_deref(), Some("feature/new-api"));
    }

    #[test]
    fn search_typed_on_another_tab_keeps_the_hidden_branch_selected() {
        let branch = |name: &str| crate::domain::branches::Branch {
            name: name.to_string(),
            default: false,
            protected: false,
            can_push: true,
            commit_sha: "abc1234".to_string(),
            web_url: String::new(),
            ..Default::default()
        };
        let mut app = App {
            active_tab: Tab::Branches,
            ..App::default()
        };
        app.branches
            .set_items(vec![branch("main"), branch("release/2.0"), branch("fix/b")]);
        if let Some(list) = app.list_navigation_mut(Tab::Branches) {
            list.next();
        }
        assert_eq!(app.selected_branch_name().as_deref(), Some("release/2.0"));

        app.active_tab = Tab::Issues;
        app.search_query = "fix".to_string();
        app.sync_list_views();
        app.search_query.clear();
        app.sync_list_views();
        app.active_tab = Tab::Branches;
        app.sync_list_views();

        assert_eq!(app.selected_branch_name().as_deref(), Some("release/2.0"));
    }

    #[test]
    fn bulk_selection_summary_lists_full_selection_sorted_by_iid() {
        let mut app = App::default();
        let mk_issue = |iid: u64, title: &str| crate::domain::issues::Issue {
            iid,
            title: title.to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "user1".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        };
        app.issues.set_items(vec![
            mk_issue(3, "Third"),
            mk_issue(1, "First"),
            mk_issue(2, "Second"),
        ]);
        app.selected_issues
            .extend([(String::new(), 3), (String::new(), 1), (String::new(), 2)]);

        let summary = app.bulk_selection_summary();
        assert_eq!(
            summary,
            vec![
                (1, "First".to_string()),
                (2, "Second".to_string()),
                (3, "Third".to_string()),
            ]
        );
    }

    #[test]
    fn bulk_selection_summary_includes_rows_hidden_by_filters() {
        let mut app = App::default();
        let mk_issue = |iid: u64| crate::domain::issues::Issue {
            iid,
            title: format!("Issue {iid}"),
            state: if iid == 1 { "opened" } else { "closed" }.to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "user1".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        };
        app.issues.set_items(vec![mk_issue(1), mk_issue(2)]);
        app.selected_issues
            .extend([(String::new(), 1), (String::new(), 2)]);
        // A State column filter that hides issue 2 from the table must not
        // shrink the summary — bulk submit applies to the full selection.
        app.column_filters.entry(Tab::Issues).or_default().insert(
            "State".to_string(),
            ["OPEN".to_string()].into_iter().collect(),
        );
        assert_eq!(listed_issues(&mut app).len(), 1);

        assert_eq!(
            app.bulk_selection_summary(),
            vec![(1, "Issue 1".to_string()), (2, "Issue 2".to_string())]
        );
    }

    #[test]
    fn pop_search_word_drops_trailing_word_and_whitespace() {
        let mut app = App {
            search_query: "foo bar  baz ".to_string(),
            ..App::default()
        };
        app.pop_search_word();
        assert_eq!(app.search_query, "foo bar  ");
    }

    #[test]
    fn pop_search_word_removes_unicode_word() {
        let mut app = App {
            search_query: "héllo wörld".to_string(),
            ..App::default()
        };
        app.pop_search_word();
        assert_eq!(app.search_query, "héllo ");
    }

    #[test]
    fn pop_search_word_on_only_whitespace_is_noop() {
        let mut app = App {
            search_query: "   ".to_string(),
            ..App::default()
        };
        app.pop_search_word();
        assert_eq!(app.search_query, "");
    }

    #[test]
    fn pop_search_word_on_empty_query_is_noop() {
        let mut app = App::default();
        app.pop_search_word();
        assert_eq!(app.search_query, "");
    }

    #[test]
    fn pop_search_word_handles_tab_separated_words() {
        let mut app = App {
            search_query: "one\ttwo\tthree".to_string(),
            ..App::default()
        };
        app.pop_search_word();
        assert_eq!(app.search_query, "one\ttwo\t");
    }

    #[test]
    fn clear_search_query_wipes_query_and_refreshes_filter() {
        let mut app = App {
            search_query: "anything".to_string(),
            ..App::default()
        };
        app.clear_search_query();
        assert_eq!(app.search_query, "");
    }

    #[test]
    fn clear_search_query_on_empty_is_a_noop() {
        let mut app = App::default();
        app.clear_search_query();
        assert_eq!(app.search_query, "");
    }

    #[test]
    fn select_all_filtered_picks_up_every_visible_issue() {
        let mut app = App::default();
        let mk_issue = |iid: u64| crate::domain::issues::Issue {
            iid,
            title: format!("Issue {iid}"),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "user1".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        };
        app.issues
            .set_items(vec![mk_issue(1), mk_issue(2), mk_issue(3)]);
        app.active_tab = Tab::Issues;

        let added = app.select_all_filtered();
        assert_eq!(added, 3);
        assert_eq!(app.selected_issues.len(), 3);
    }

    #[test]
    fn select_all_filtered_honours_active_search_query() {
        let mut app = App::default();
        let mk = |iid: u64, title: &str| crate::domain::issues::Issue {
            iid,
            title: title.to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "user1".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        };
        app.issues.set_items(vec![
            mk(1, "Fix parser"),
            mk(2, "Refactor cache"),
            mk(3, "Parser regression"),
        ]);
        app.active_tab = Tab::Issues;
        app.search_query = "parser".to_string();
        app.update_filter_selection();

        let added = app.select_all_filtered();
        // Only issues 1 and 3 contain "parser".
        assert_eq!(added, 2);
        assert!(app.selected_issues.contains(&(String::new(), 1)));
        assert!(app.selected_issues.contains(&(String::new(), 3)));
        assert!(!app.selected_issues.contains(&(String::new(), 2)));
    }

    #[test]
    fn select_all_filtered_deduplicates_existing_selection() {
        let mut app = App::default();
        let mk_issue = |iid: u64| crate::domain::issues::Issue {
            iid,
            title: format!("Issue {iid}"),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: String::new(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "user1".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        };
        app.issues.set_items(vec![mk_issue(1), mk_issue(2)]);
        app.active_tab = Tab::Issues;
        app.selected_issues.insert((String::new(), 1));

        let added = app.select_all_filtered();
        // Issue 1 was already selected, so only issue 2 is "new".
        assert_eq!(added, 1);
        assert_eq!(app.selected_issues.len(), 2);
    }
    #[test]
    fn select_all_filtered_works_on_mrs_tab() {
        let mut app = App::default();
        app.mrs.set_items(vec![
            serde_json::from_str(
                r#"{
                "iid": 1,
                "title": "First MR",
                "state": "opened",
                "updated_at": "2026-08-01T00:00:00Z",
                "author": {"username": "octocat"},
                "target_branch": "main",
                "draft": false
            }"#,
            )
            .unwrap(),
        ]);
        app.active_tab = Tab::MergeRequests;

        let added = app.select_all_filtered();
        assert_eq!(added, 1);
        assert_eq!(app.selected_mrs.len(), 1);
    }
    #[test]
    fn select_all_filtered_works_on_pipelines_tab() {
        let mut app = App::default();
        let pipe: crate::domain::pipelines::Pipeline = serde_json::from_str(
            r#"{
                "id": 42,
                "status": "success",
                "ref": "main",
                "updated_at": "2026-08-01T00:00:00Z"
            }"#,
        )
        .unwrap();
        app.pipeline_descent.on_screen_mut().set_items(vec![pipe]);
        app.active_tab = Tab::Pipelines;

        let added = app.select_all_filtered();
        assert_eq!(added, 1);
        assert_eq!(app.selected_pipelines.len(), 1);
        assert!(app.selected_pipelines.contains(&42));
    }

    #[test]
    fn select_all_filtered_works_on_jobs_tab() {
        let mut app = App::default();
        let job = crate::domain::pipelines::Job {
            id: 99,
            stage: "test".to_string(),
            name: "unit-tests".to_string(),
            status: "success".to_string(),
            matrix: None,
            duration_seconds: None,
            runner: None,
            ..Default::default()
        };
        app.jobs.set_items(vec![job]);
        app.active_tab = Tab::Jobs;
        app.sync_list_views();

        let added = app.select_all_filtered();
        assert_eq!(added, 1);
        assert_eq!(app.selected_jobs.len(), 1);
        assert!(app.selected_jobs.contains(&99));
    }

    #[test]
    fn select_all_filtered_is_a_noop_outside_supported_tabs() {
        let mut app = App {
            active_tab: Tab::Runners,
            ..App::default()
        };

        let added = app.select_all_filtered();
        assert_eq!(added, 0);
    }

    #[test]
    fn clear_selections_empties_every_set_and_exits_select_mode() {
        let mut app = App::default();
        app.selected_issues.insert((String::new(), 1));
        app.selected_mrs.insert((String::new(), 2));
        app.selected_pipelines.insert(42);
        app.selected_jobs.insert(7);
        app.select_mode = true;

        let cleared = app.clear_selections();
        assert!(cleared);
        assert!(app.selected_issues.is_empty());
        assert!(app.selected_mrs.is_empty());
        assert!(app.selected_pipelines.is_empty());
        assert!(app.selected_jobs.is_empty());
        assert!(!app.select_mode);
    }

    #[test]
    fn clear_selections_on_empty_returns_false() {
        let mut app = App::default();
        let cleared = app.clear_selections();
        assert!(!cleared);
        let mut app = App::default();
        let cleared = app.clear_selections();
        assert!(!cleared);
    }

    #[test]
    fn test_date_picker_navigation() {
        let mut dp = DatePicker::new(
            "Select Date".to_string(),
            "2026-07-03",
            DatePickerAction::EditNewField { field_idx: 0 },
        );

        assert_eq!(dp.year, 2026);
        assert_eq!(dp.month, 7);
        assert_eq!(dp.day, 3);
        assert_eq!(dp.value_string(), "2026-07-03");

        // Move day forward by 1
        dp.move_day(1);
        assert_eq!(dp.value_string(), "2026-07-04");

        // Move day backward by 5
        dp.move_day(-5);
        assert_eq!(dp.value_string(), "2026-06-29");

        // Move month forward by 1
        dp.move_month(1);
        assert_eq!(dp.value_string(), "2026-07-29");

        // Move month backward by 2
        dp.move_month(-2);
        assert_eq!(dp.value_string(), "2026-05-29");
    }

    fn merge_methods(
        allowed: &[crate::domain::mr::MergeMethod],
        preferred: crate::domain::mr::MergeMethod,
    ) -> crate::domain::mr::MergeMethods {
        crate::domain::mr::MergeMethods::new(allowed, Some(preferred)).unwrap()
    }

    fn method_labels(dialog: &SubmitDialog) -> Vec<String> {
        dialog
            .form
            .radio(SubmitDialog::METHODS)
            .map(|radio| radio.choices.clone())
            .unwrap_or_default()
    }

    fn press_in_form(dialog: &mut SubmitDialog, keys: &[crossterm::event::KeyCode]) {
        for &code in keys {
            dialog.form.handle_key(&crossterm::event::KeyEvent::new(
                code,
                crossterm::event::KeyModifiers::NONE,
            ));
        }
    }

    #[test]
    fn a_merge_dialog_offers_only_the_methods_the_project_allows() {
        use crate::domain::mr::MergeMethod::{Merge, Rebase};
        let mut app = App::default();
        app.merge_methods
            .insert("g/p".to_string(), merge_methods(&[Merge, Rebase], Rebase));

        let dialog =
            SubmitDialog::build_with_project(ConfirmAction::MergeMr(9), "g/p".to_string(), &app);

        assert_eq!(method_labels(&dialog), ["Merge commit", "Rebase"]);
        assert_eq!(dialog.merge_method(), Some(Rebase));
        assert_eq!(dialog.merge_blocker(), None);
        assert!(dialog.is_on_submit());
    }

    #[test]
    fn a_merge_dialog_preselects_squash_for_an_mr_whose_author_asked_for_it() {
        use crate::domain::mr::MergeMethod::{Merge, Squash};
        let mut app = App {
            scope: crate::scope::Scope::Repository("g/p".to_string()),
            ..App::default()
        };
        app.merge_methods
            .insert("g/p".to_string(), merge_methods(&[Merge, Squash], Merge));
        let mut flagged = mr_fixture(9, "opened", "alice", false, "Flagged");
        flagged.squash = true;
        app.mrs.set_items(vec![
            flagged,
            mr_fixture(10, "opened", "alice", false, "Plain"),
        ]);

        let picked = |action| {
            SubmitDialog::build_with_project(action, "g/p".to_string(), &app).merge_method()
        };

        assert_eq!(picked(ConfirmAction::MergeMr(9)), Some(Squash));
        assert_eq!(picked(ConfirmAction::MergeMr(10)), Some(Merge));
        assert_eq!(
            picked(ConfirmAction::BulkMergeMrs(vec![(String::new(), 9)])),
            Some(Merge)
        );
    }

    #[test]
    fn the_merge_dialog_sends_the_method_and_options_the_user_picked() {
        use crate::domain::mr::MergeMethod::{Merge, Rebase, Squash};
        use crossterm::event::KeyCode::{Char, Tab};
        let mut app = App::default();
        app.merge_methods.insert(
            "g/p".to_string(),
            merge_methods(&[Merge, Squash, Rebase], Squash),
        );
        let mut dialog =
            SubmitDialog::build_with_project(ConfirmAction::MergeMr(99), "g/p".to_string(), &app);
        assert_eq!(
            dialog.merge_choices(),
            Some(MergeChoices {
                method: Squash,
                delete_branch: true,
                auto_merge: false,
            })
        );

        press_in_form(
            &mut dialog,
            &[
                Tab,
                Char('h'),
                Char(' '),
                Tab,
                Char(' '),
                Char('j'),
                Char(' '),
            ],
        );

        let choices = dialog.merge_choices().expect("a method is picked");
        assert_eq!(
            choices,
            MergeChoices {
                method: Merge,
                delete_branch: false,
                auto_merge: true,
            }
        );
        assert_eq!(
            choices.options(Some("abc123"), false),
            crate::backend::MergeOptions {
                method: Merge,
                delete_branch: false,
                auto_merge: true,
                sha: Some("abc123"),
                squashes_every_merge: false,
            }
        );
    }

    #[test]
    fn merge_methods_arriving_late_keep_the_toggles_the_user_already_flipped() {
        use crate::domain::mr::MergeMethod::{Merge, Squash};
        use crossterm::event::KeyCode::Char;
        let mut app = App::default();
        let mut dialog =
            SubmitDialog::build_with_project(ConfirmAction::MergeMr(9), "g/p".to_string(), &app);
        assert_eq!(
            dialog.merge_blocker().as_deref(),
            Some("The merge methods are still loading.")
        );
        assert!(dialog.is_waiting_for_merge_methods());
        press_in_form(&mut dialog, &[Char('k'), Char('k'), Char(' ')]);
        let options = dialog.form.focus();
        app.open_submit_dialog(dialog);
        assert_eq!(app.take_merge_methods_to_fetch(), ["g/p"]);
        assert_eq!(app.take_merge_methods_to_fetch(), Vec::<String>::new());

        app.apply_merge_methods(
            "g/p".to_string(),
            Ok(merge_methods(&[Merge, Squash], Squash)),
        );

        let dialog = app.submit_dialog().unwrap();
        assert_eq!(
            dialog.merge_choices(),
            Some(MergeChoices {
                method: Squash,
                delete_branch: false,
                auto_merge: false,
            })
        );
        assert_eq!(dialog.form.focus(), options);
    }

    #[test]
    fn a_bulk_merge_offers_the_methods_every_project_shares() {
        use crate::domain::mr::MergeMethod::{Merge, Rebase, Squash};
        let mut app = App::default();
        app.merge_methods
            .insert("a/one".to_string(), merge_methods(&[Merge, Squash], Merge));
        app.merge_methods.insert(
            "b/two".to_string(),
            merge_methods(&[Squash, Rebase], Rebase),
        );
        let items = vec![("a/one".to_string(), 1), ("b/two".to_string(), 2)];

        let dialog = SubmitDialog::build(ConfirmAction::BulkMergeMrs(items), &app);

        assert_eq!(dialog.merge_projects, ["a/one", "b/two"]);
        assert_eq!(method_labels(&dialog), ["Squash"]);
        assert_eq!(dialog.merge_method(), Some(Squash));
    }

    #[test]
    fn an_unreadable_merge_setting_refuses_the_merge_and_is_not_read_again() {
        let mut app = App::default();
        app.open_submit_dialog(SubmitDialog::build_with_project(
            ConfirmAction::MergeMr(9),
            "g/p".to_string(),
            &app,
        ));
        assert_eq!(app.take_merge_methods_to_fetch(), ["g/p"]);

        app.apply_merge_methods("g/p".to_string(), Err("HTTP 404".to_string()));

        let dialog = app.submit_dialog().unwrap();
        assert_eq!(
            dialog.merge_blocker().as_deref(),
            Some("Could not read the merge methods g/p allows: HTTP 404")
        );
        assert_eq!(app.take_merge_methods_to_fetch(), Vec::<String>::new());
    }

    #[test]
    fn destructive_dialogs_open_in_the_danger_tone_on_cancel_and_reversible_ones_on_submit() {
        let app = App::default();
        let close = SubmitDialog::build(ConfirmAction::CloseIssue(7), &app);
        assert!(close.is_on_cancel());
        assert_eq!(close.form.tone(), crate::form::FormTone::Danger);
        assert_eq!(close.form.buttons()[0].label, "Close");
        assert!(close.merge_projects.is_empty());

        let merge = SubmitDialog::build(ConfirmAction::MergeMr(99), &app);
        assert!(merge.is_on_submit());
        assert_eq!(merge.form.tone(), crate::form::FormTone::Normal);

        let rebase = SubmitDialog::build(ConfirmAction::RebaseMr(12), &app);
        assert!(rebase.is_on_submit());
        assert_eq!(rebase.form.buttons()[0].label, "Rebase");
    }

    const RUST_BLOCK_COMMENT_DIFF: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1,5 @@
 fn kept() {}
+/* added opening
+   still inside the comment
+*/
+let after = 1;
";

    fn row_styles(line: &DiffLine, theme: &Theme) -> Vec<(Style, String)> {
        line.syntax_spans(theme)
            .expect("row is highlighted")
            .map(|(style, text)| (style, text.to_string()))
            .collect()
    }

    #[test]
    fn a_block_comment_in_a_hunk_colors_the_lines_it_spans() {
        let view = DiffView::new(1, "o/r".to_string(), RUST_BLOCK_COMMENT_DIFF.to_string());
        let theme = Theme::default();
        let comment = crate::syntax::TokenKind::Comment.style(&theme);
        assert_eq!(
            row_styles(diff_line(&view, "+   still inside the comment"), &theme),
            [(comment, "   still inside the comment".to_string())]
        );
        assert_eq!(
            row_styles(diff_line(&view, "+*/"), &theme),
            [(comment, "*/".to_string())]
        );
        let after = row_styles(diff_line(&view, "+let after = 1;"), &theme);
        assert_eq!(
            after[0],
            (
                crate::syntax::TokenKind::Keyword.style(&theme),
                "let".to_string()
            )
        );
    }

    #[test]
    fn a_removed_line_is_not_swallowed_by_a_comment_opened_on_the_new_side() {
        use crate::syntax::TokenKind::{Constant, Keyword, Plain};
        let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 fn kept() {}
+/* added opening
 fn also_kept() {}
-let removed = 2;
+*/
";
        let view = DiffView::new(1, "o/r".to_string(), diff.to_string());
        let theme = Theme::default();
        assert_eq!(
            row_styles(diff_line(&view, "-let removed = 2;"), &theme),
            [
                (Keyword.style(&theme), "let".to_string()),
                (Plain.style(&theme), " removed ".to_string()),
                (Keyword.style(&theme), "=".to_string()),
                (Plain.style(&theme), " ".to_string()),
                (Constant.style(&theme), "2".to_string()),
                (Plain.style(&theme), ";".to_string()),
            ]
        );
    }

    #[test]
    fn submit_review_dialog_buttons_run_submit_keep_discard_cancel_and_stop_at_the_ends() {
        let app = App::default();
        let mut dialog = SubmitDialog::build(ConfirmAction::SubmitReview(3), &app);
        let focused = |d: &SubmitDialog| {
            d.form
                .focused_button()
                .map_or(String::new(), |b| d.form.buttons()[b].label.clone())
        };
        let mut visited = vec![focused(&dialog)];
        for _ in 0..4 {
            press_in_form(&mut dialog, &[crossterm::event::KeyCode::Right]);
            visited.push(focused(&dialog));
        }
        for _ in 0..4 {
            press_in_form(&mut dialog, &[crossterm::event::KeyCode::Left]);
            visited.push(focused(&dialog));
        }
        assert_eq!(
            visited,
            [
                "Submit",
                "Keep drafts",
                "Discard",
                "Cancel",
                "Cancel",
                "Discard",
                "Keep drafts",
                "Submit",
                "Submit"
            ]
        );
    }

    #[test]
    fn an_extensionless_makefile_in_a_diff_is_highlighted() {
        let diff = "\
diff --git a/Makefile b/Makefile
--- a/Makefile
+++ b/Makefile
@@ -1 +1 @@
-# old build
+# new build
";
        let view = DiffView::new(1, "o/r".to_string(), diff.to_string());
        let theme = Theme::default();
        assert_eq!(
            row_styles(diff_line(&view, "+# new build"), &theme),
            [(
                crate::syntax::TokenKind::Comment.style(&theme),
                "# new build".to_string()
            )]
        );
    }

    #[test]
    fn an_open_diff_takes_its_colors_from_the_theme_it_is_rendered_with() {
        let view = DiffView::new(1, "o/r".to_string(), RUST_BLOCK_COMMENT_DIFF.to_string());
        let row = diff_line(&view, "+let after = 1;");
        let before = Theme::default();
        let reloaded_purple = ratatui::style::Color::Rgb(1, 2, 3);
        let reloaded = Theme {
            purple: reloaded_purple,
            ..Theme::default()
        };
        assert_ne!(before.purple, reloaded_purple);
        assert_eq!(row_styles(row, &before)[0].0.fg, Some(before.purple));
        assert_eq!(row_styles(row, &reloaded)[0].0.fg, Some(reloaded_purple));
    }

    #[test]
    fn a_diff_parsed_without_highlighting_has_no_syntax_tokens() {
        let view = DiffView::without_highlighting(
            1,
            "o/r".to_string(),
            RUST_BLOCK_COMMENT_DIFF.to_string(),
        );
        let unhighlighted: Vec<bool> = view
            .all_lines
            .iter()
            .map(|l| l.syntax_highlighted.is_none())
            .collect();
        assert_eq!(unhighlighted, vec![true; view.all_lines.len()]);
        assert_eq!(
            view.all_lines.len(),
            DiffView::new(1, "o/r".to_string(), RUST_BLOCK_COMMENT_DIFF.to_string())
                .all_lines
                .len()
        );
    }

    fn changed_words(view: &DiffView) -> Vec<(String, Vec<String>)> {
        view.all_lines
            .iter()
            .filter(|l| matches!(l.line_type, DiffLineType::Addition | DiffLineType::Deletion))
            .map(|l| {
                let words = l
                    .changed_ranges
                    .iter()
                    .map(|r| l.code()[r.clone()].to_string())
                    .collect();
                (l.content.clone(), words)
            })
            .collect()
    }

    #[test]
    fn removed_lines_pair_with_the_added_lines_after_them_word_by_word() {
        let diff = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,6 +1,6 @@
 fn main() {
-    let timeout = 30;
-    let retries = 3;
+    let timeout = 60;
+    let retries = 5;
 }
-let unpaired = 1;
 // context
+let other = 2;
";
        let view = DiffView::new(1, "o/r".to_string(), diff.to_string());
        let words = |content: &str, changed: &[&str]| {
            (
                content.to_string(),
                changed.iter().map(ToString::to_string).collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            changed_words(&view),
            [
                words("-    let timeout = 30;", &["30"]),
                words("-    let retries = 3;", &["3"]),
                words("+    let timeout = 60;", &["60"]),
                words("+    let retries = 5;", &["5"]),
                words("-let unpaired = 1;", &[]),
                words("+let other = 2;", &[]),
            ]
        );
    }

    #[test]
    fn uneven_runs_of_removed_and_added_lines_get_no_word_marks() {
        let diff = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,4 +1,3 @@
 fn main() {
-    let alpha = compute(x, y);
-    let beta = compute(x, z);
+    let beta = compute(x, w);
 }
";
        let view = DiffView::new(1, "o/r".to_string(), diff.to_string());
        let unmarked = |content: &str| (content.to_string(), Vec::<String>::new());
        assert_eq!(
            changed_words(&view),
            [
                unmarked("-    let alpha = compute(x, y);"),
                unmarked("-    let beta = compute(x, z);"),
                unmarked("+    let beta = compute(x, w);"),
            ]
        );
    }

    #[test]
    fn a_missing_newline_note_does_not_split_a_last_line_edit() {
        let diff = "\
diff --git a/VERSION b/VERSION
--- a/VERSION
+++ b/VERSION
@@ -1 +1 @@
-version = 1.2.3
\\ No newline at end of file
+version = 1.2.4
\\ No newline at end of file
";
        let view = DiffView::new(1, "o/r".to_string(), diff.to_string());
        assert_eq!(
            changed_words(&view),
            [
                ("-version = 1.2.3".to_string(), vec!["1.2.3".to_string()]),
                ("+version = 1.2.4".to_string(), vec!["1.2.4".to_string()]),
            ]
        );
    }

    #[test]
    fn a_comment_action_in_group_scope_targets_the_open_diffs_project() {
        let mut app = App {
            scope: crate::scope::Scope::Group("acme".to_string()),
            ..Default::default()
        };
        let mut listed_first = mr_fixture(5, "opened", "a", false, "alpha !5");
        listed_first.project_path = "acme/alpha".to_string();
        let mut opened = mr_fixture(5, "opened", "b", false, "beta !5");
        opened.project_path = "acme/beta".to_string();
        app.mrs.set_items(vec![listed_first, opened]);
        app.open_diff_view(DiffView::without_highlighting(
            5,
            "acme/beta".to_string(),
            String::new(),
        ));

        assert_eq!(app.project_path_for_open_mr(5), "acme/beta");
        assert_eq!(app.project_path_for_open_mr(9), "acme");
    }

    #[test]
    fn pipeline_project_prefers_the_listed_row_over_an_older_jobs_tab_project() {
        let mut app = App {
            scope: crate::scope::Scope::Group("acme".to_string()),
            ..Default::default()
        };
        let mut in_project_b = nav_pipe(7);
        in_project_b.project_path = "acme/project-b".to_string();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![nav_pipe(5), in_project_b]);
        app.active_pipeline_id = Some(5);
        app.active_pipeline_project = Some("acme/project-a".to_string());

        assert_eq!(app.project_path_for_pipeline(7), "acme/project-b");
        assert_eq!(app.project_path_for_pipeline(5), "acme/project-a");
        assert_eq!(app.project_path_for_pipeline(9), "acme");
        assert_eq!(app.pipeline_project(9), None);
        assert_eq!(app.project_path_for_jobs(), "acme/project-a");
        assert_eq!(app.jobs_project(), Some("acme/project-a"));

        app.active_pipeline_id = None;
        assert_eq!(app.jobs_project(), None);
        assert_eq!(app.project_path_for_jobs(), "acme");
    }

    #[test]
    fn cancel_pipeline_and_cancel_jobs_dialogs_default_to_cancel() {
        let app = App::default();

        let cancel_pipeline = SubmitDialog::build(ConfirmAction::CancelPipeline(7), &app);
        assert!(cancel_pipeline.is_on_cancel());
        assert!(cancel_pipeline.action.is_destructive());

        let cancel_jobs = SubmitDialog::build(
            ConfirmAction::CancelJobs {
                pipeline_id: 7,
                job_ids: vec![1, 2],
            },
            &app,
        );
        assert!(cancel_jobs.is_on_cancel());
        assert!(cancel_jobs.action.is_destructive());
    }

    fn loading_labels_selector(request: crate::notice::RequestTag) -> Selector {
        Selector {
            title: "Select Labels".to_string(),
            all_items: Vec::new(),
            selected_items: std::collections::HashSet::new(),
            cursor_idx: 0,
            search_query: String::new(),
            is_filtering: false,
            is_loading: true,
            entity_iid: 1,
            entity_type: "issue".to_string(),
            purpose: SelectorPurpose::Field(SelectorField::Labels),
            multi_select: true,
            state: ListState::default(),
            request: Some(request),
        }
    }

    #[test]
    fn selector_reply_for_a_replaced_selector_is_dropped() {
        let mut app = App::default();
        let stale = app.next_request_tag();
        let current = app.next_request_tag();
        app.open_selector(loading_labels_selector(current));

        let applied = app.apply_selector_items(stale, Ok(vec!["bug".to_string()]));

        assert!(!applied);
        let selector = app.selector().expect("selector stays open");
        assert!(selector.is_loading);
        assert!(selector.all_items.is_empty());
        assert!(app.cached_labels.is_empty());
    }

    #[test]
    fn selector_reply_after_the_selector_closed_is_dropped() {
        let mut app = App::default();
        let request = app.next_request_tag();

        let applied = app.apply_selector_items(request, Err("HTTP 502".to_string()));

        assert!(!applied);
        assert_eq!(app.toast_notice(), None);
        assert!(app.cached_labels.is_empty());
    }

    #[test]
    fn selector_reply_fills_the_selector_and_the_label_cache() {
        let mut app = App::default();
        let request = app.next_request_tag();
        app.open_selector(loading_labels_selector(request));
        let labels = vec!["bug".to_string(), "docs".to_string()];

        let applied = app.apply_selector_items(request, Ok(labels.clone()));

        assert!(applied);
        let selector = app.selector().expect("selector stays open");
        assert!(!selector.is_loading);
        assert_eq!(selector.all_items, labels);
        assert_eq!(app.cached_labels, labels);
        assert_eq!(app.project_cache.data.labels, labels);
    }

    #[test]
    fn local_tags_join_the_release_tags_the_tag_selector_opened_with() {
        let mut app = App::default();
        let request = app.next_request_tag();
        app.open_selector(Selector {
            purpose: SelectorPurpose::Field(SelectorField::Tag),
            all_items: vec!["v1.0.0".to_string(), "v1.1.0".to_string()],
            multi_select: false,
            ..loading_labels_selector(request)
        });

        let local = vec!["v0.9.0".to_string(), "v1.1.0".to_string()];
        assert!(app.apply_selector_items(request, Ok(local)));

        let selector = app.selector().expect("selector stays open");
        assert!(!selector.is_loading);
        assert_eq!(selector.all_items, ["v0.9.0", "v1.0.0", "v1.1.0"]);
    }

    #[test]
    fn failed_selector_fetch_falls_back_to_cached_labels() {
        let mut app = App {
            cached_labels: vec!["bug".to_string()],
            ..App::default()
        };
        let request = app.next_request_tag();
        app.open_selector(loading_labels_selector(request));

        let applied = app.apply_selector_items(request, Err("HTTP 502".to_string()));

        assert!(!applied);
        let selector = app.selector().expect("selector stays open");
        assert!(!selector.is_loading);
        assert_eq!(selector.all_items, ["bug"]);
        let notice = app.modal_notice().expect("notice inside the selector");
        assert_eq!(notice.level(), crate::notice::NoticeLevel::Info);
        assert_eq!(notice.text(), "Offline fallback: cached selector items.");
        assert_eq!(notice.detail(), Some("HTTP 502"));
    }

    #[test]
    fn failed_selector_fetch_without_a_cache_reports_inside_and_leaves_the_cache() {
        let mut app = App::default();
        app.project_cache.data.labels = vec!["persisted".to_string()];
        let request = app.next_request_tag();
        app.open_selector(loading_labels_selector(request));

        let applied = app.apply_selector_items(request, Err("HTTP 502".to_string()));

        assert!(!applied);
        let selector = app.selector().expect("selector stays open");
        assert!(!selector.is_loading);
        assert!(selector.all_items.is_empty());
        assert_eq!(
            app.modal_notice().map(crate::notice::Notice::text),
            Some("Failed to load options: HTTP 502")
        );
        assert_eq!(app.toast_notice(), None);
        assert!(app.cached_labels.is_empty());
        assert_eq!(app.project_cache.data.labels, ["persisted"]);
    }

    fn project_summary(number: u64, title: &str) -> crate::domain::projects::ProjectSummary {
        crate::domain::projects::ProjectSummary {
            id: format!("PVT_{number}"),
            number,
            title: title.to_string(),
            url: String::new(),
            item_count: 1,
            is_closed: false,
        }
    }

    #[test]
    fn project_list_reply_after_the_picker_closed_is_dropped() {
        let mut app = App::default();
        let request = app.next_request_tag();

        app.apply_project_list(request, Ok(vec![project_summary(7, "Roadmap")]));

        assert!(app.selector().is_none());
    }

    #[test]
    fn project_list_reply_does_not_replace_the_field_picker() {
        let mut app = App::default();
        let stale = app.next_request_tag();
        app.open_selector(Selector::project_field_picker(
            vec!["Estimate".to_string()],
            "PVTI_1".to_string(),
        ));

        app.apply_project_list(stale, Ok(vec![project_summary(7, "Roadmap")]));

        let selector = app.selector().expect("field picker stays open");
        assert_eq!(
            selector.purpose,
            SelectorPurpose::ProjectField {
                item_id: "PVTI_1".to_string()
            }
        );
    }

    #[test]
    fn project_list_reply_fills_its_loading_picker() {
        let mut app = App::default();
        let request = app.next_request_tag();
        app.open_selector(Selector::loading_project_picker(request));

        app.apply_project_list(
            request,
            Ok(vec![
                project_summary(7, "Roadmap"),
                project_summary(3, "Bugs"),
            ]),
        );

        let selector = app.selector().expect("picker stays open");
        assert!(!selector.is_loading);
        assert_eq!(
            selector.all_items,
            ["#7 Roadmap (1 items)", "#3 Bugs (1 items)"]
        );
    }

    #[test]
    fn project_list_reply_puts_the_cursor_inside_a_search_typed_while_loading() {
        let mut selector = Selector::loading_project_picker(App::default().next_request_tag());
        selector.search_query = "Roadmap".to_string();

        selector.fill_projects(
            vec!["#7 Roadmap (1 items)".into(), "#3 Bugs (1 items)".into()],
            Some(3),
        );

        assert_eq!(selector.get_filtered_items(), ["#7 Roadmap (1 items)"]);
        assert_eq!(selector.cursor_idx, 0);
    }

    #[test]
    fn project_list_reply_highlights_the_shown_project_among_the_searched_rows() {
        let mut selector = Selector::loading_project_picker(App::default().next_request_tag());
        selector.search_query = "#".to_string();

        selector.fill_projects(
            vec!["#7 Roadmap (1 items)".into(), "#3 Bugs (1 items)".into()],
            Some(3),
        );

        let filtered = selector.get_filtered_items();
        assert_eq!(filtered[selector.cursor_idx], "#3 Bugs (1 items)");
    }

    #[test]
    fn selector_move_by_clamps_to_the_filtered_items() {
        let mut selector = Selector {
            title: "Labels".to_string(),
            all_items: (0..20).map(|i| format!("label-{i}")).collect(),
            selected_items: std::collections::HashSet::new(),
            cursor_idx: 0,
            search_query: String::new(),
            is_filtering: false,
            is_loading: false,
            entity_iid: 1,
            entity_type: "issue".to_string(),
            purpose: SelectorPurpose::Field(SelectorField::Labels),
            multi_select: true,
            state: ListState::default(),
            request: None,
        };

        selector.move_by(true, 15);
        assert_eq!(
            (selector.cursor_idx, selector.state.selected()),
            (15, Some(15))
        );
        selector.move_by(true, 15);
        assert_eq!(selector.cursor_idx, 19, "stops on the last item");
        selector.move_by(false, 15);
        assert_eq!(selector.cursor_idx, 4);
        selector.move_by(false, 15);
        assert_eq!(selector.cursor_idx, 0, "stops on the first item");
    }

    #[test]
    fn test_selector_has_filter_bar() {
        assert!(!SelectorPurpose::LinkedIssues.has_filter_bar());
        assert!(
            !SelectorPurpose::CommentActions {
                comment_id: 1,
                mr_iid: 1
            }
            .has_filter_bar()
        );
        assert!(!SelectorPurpose::DraftActions { index: 0 }.has_filter_bar());
        assert!(!SelectorPurpose::RelatedMrs.has_filter_bar());
        assert!(SelectorPurpose::Field(SelectorField::Labels).has_filter_bar());
        assert!(SelectorPurpose::Field(SelectorField::Assignees).has_filter_bar());
        assert!(SelectorPurpose::Field(SelectorField::Milestone).has_filter_bar());
    }

    #[test]
    fn selector_field_label_round_trips() {
        let fields = SelectorField::FIXED
            .into_iter()
            .chain([SelectorField::WorkflowInput("version".to_string())]);
        for field in fields {
            assert_eq!(
                SelectorField::from_label(&field.label()),
                Some(field.clone()),
                "label {:?} did not round-trip",
                field.label()
            );
        }
    }

    #[test]
    fn test_selector_fuzzy_matching() {
        let selector = Selector {
            title: "Labels".to_string(),
            all_items: vec![
                "bug".to_string(),
                "feature request".to_string(),
                "documentation".to_string(),
                "critical bug".to_string(),
            ],
            selected_items: std::collections::HashSet::new(),
            cursor_idx: 0,
            search_query: "bug".to_string(),
            is_filtering: true,
            is_loading: false,
            entity_iid: 1,
            entity_type: "issue".to_string(),
            purpose: SelectorPurpose::Field(SelectorField::Labels),
            multi_select: true,
            state: ListState::default(),
            request: None,
        };

        let filtered = selector.get_filtered_items();
        // Since query is "bug", both "bug" and "critical bug" should match.
        // "bug" should be ranked higher than "critical bug" because "bug" is an exact match / matches at start.
        assert!(filtered.contains(&"bug".to_string()));
        assert!(filtered.contains(&"critical bug".to_string()));
        assert_eq!(filtered[0], "bug".to_string());
        assert_eq!(filtered[1], "critical bug".to_string());
    }

    #[test]
    fn test_mr_fuzzy_status_matching() {
        use crate::domain::mr::Author;
        use crate::domain::mr::MergeRequest;

        let author = Author {
            username: "johndoe".to_string(),
        };

        let mr_draft_meta = MergeRequest {
            iid: 1,
            title: "Some MR title".to_string(),
            state: "opened".to_string(),
            draft: true,
            squash: false,
            author: author.clone(),
            updated_at: "2026-06-02T21:00:00Z".to_string(),
            target_branch: "main".to_string(),
            source_branch: "feature".to_string(),
            sha: None,
            labels: vec![],
            assignees: vec![],
            reviewers: vec![],
            milestone: None,
            description: None,
            head_pipeline: None,
            blocking_discussions_resolved: None,
            approval: None,
            mergeability: None,
            check_status: None,
            workflow: None,
            project_path: String::new(),
            web_url: None,
            related_issues: None,
            stack: None,
            stack_entries: None,
        };

        let mr_draft_title = MergeRequest {
            iid: 2,
            title: "WIP: Another MR title".to_string(),
            state: "opened".to_string(),
            draft: false,
            squash: false,
            author: author.clone(),
            updated_at: "2026-06-02T21:00:00Z".to_string(),
            target_branch: "main".to_string(),
            source_branch: "feature2".to_string(),
            sha: None,
            labels: vec![],
            assignees: vec![],
            reviewers: vec![],
            milestone: None,
            description: None,
            head_pipeline: None,
            blocking_discussions_resolved: None,
            approval: None,
            mergeability: None,
            check_status: None,
            workflow: None,
            project_path: String::new(),
            web_url: None,
            related_issues: None,
            stack: None,
            stack_entries: None,
        };

        let mr_ready = MergeRequest {
            iid: 3,
            title: "Finished MR title".to_string(),
            state: "opened".to_string(),
            draft: false,
            squash: false,
            author: author.clone(),
            updated_at: "2026-06-02T21:00:00Z".to_string(),
            target_branch: "main".to_string(),
            source_branch: "feature3".to_string(),
            sha: None,
            labels: vec![],
            assignees: vec![],
            reviewers: vec![],
            milestone: None,
            description: None,
            head_pipeline: None,
            blocking_discussions_resolved: None,
            approval: None,
            mergeability: None,
            check_status: None,
            workflow: None,
            project_path: String::new(),
            web_url: None,
            related_issues: None,
            stack: None,
            stack_entries: None,
        };

        let items = vec![mr_draft_meta, mr_draft_title, mr_ready];
        let enabled_cols: std::collections::HashSet<String> = Tab::MergeRequests
            .columns(BackendKind::GitLab, false)
            .iter()
            .map(|s| s.to_string())
            .collect();

        // Filter by "DRAFT"
        let filtered_draft = searched_mrs(&items, "DRAFT", &enabled_cols);
        assert_eq!(filtered_draft.len(), 2);
        assert_eq!(filtered_draft[0], 1);
        assert_eq!(filtered_draft[1], 2);

        // Filter by "READY"
        let filtered_ready = searched_mrs(&items, "READY", &enabled_cols);
        assert_eq!(filtered_ready.len(), 1);
        assert_eq!(filtered_ready[0], 3);

        // Filter by state "OPEN"
        let filtered_open = searched_mrs(&items, "OPEN", &enabled_cols);
        assert_eq!(filtered_open.len(), 3);
        assert_eq!(filtered_open[0], 1);
        assert_eq!(filtered_open[1], 2);
        assert_eq!(filtered_open[2], 3);
    }

    #[test]
    fn search_matches_conflicting_mr_when_mergeable_column_enabled() {
        let mut mr = mr_fixture(1, "opened", "alice", false, "unrelated title");
        mr.mergeability = Some(crate::domain::mr_state::MergeabilityState {
            conflicts: true,
            needs_rebase: false,
            computing: false,
        });
        let items = vec![mr];

        let with_mergeable: std::collections::HashSet<String> = ["ID", "Title", "Mergeable"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let matched = searched_mrs(&items, "conflict", &with_mergeable);
        assert_eq!(
            matched.len(),
            1,
            "expected the conflicting MR to match a 'conflict' search when Mergeable is enabled"
        );

        let without_mergeable: std::collections::HashSet<String> =
            ["ID", "Title"].iter().map(|s| s.to_string()).collect();
        let unmatched = searched_mrs(&items, "conflict", &without_mergeable);
        assert!(
            unmatched.is_empty(),
            "the column gate should suppress the match when Mergeable is disabled"
        );
    }

    #[test]
    fn test_diff_view_file_navigation() {
        let diff_content = "\
diff --git a/src/app.rs b/src/app.rs
index 123456..789012 100644
--- a/src/app.rs
+++ b/src/app.rs
@@ -10,6 +10,7 @@
 some content
+new line 1
-deleted line 1
 normal line
diff --git a/src/main.rs b/src/main.rs
index abcdef..ffffff 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -20,6 +20,7 @@
 main content
+main new line 1
";
        let mut diff_view = DiffView::new(42, "owner/repo".to_string(), diff_content.to_string());

        // Check visible nodes (flattened tree)
        assert_eq!(diff_view.visible_nodes.len(), 3);

        assert_eq!(diff_view.visible_nodes[0].name, "src");
        assert!(diff_view.visible_nodes[0].is_dir);

        assert_eq!(diff_view.visible_nodes[1].name, "app.rs");
        assert!(!diff_view.visible_nodes[1].is_dir);
        assert_eq!(
            diff_view.visible_nodes[1].file_path.as_deref(),
            Some("src/app.rs")
        );
        assert_eq!(diff_view.visible_nodes[1].line_idx, Some(0));

        assert_eq!(diff_view.visible_nodes[2].name, "main.rs");
        assert!(!diff_view.visible_nodes[2].is_dir);
        assert_eq!(
            diff_view.visible_nodes[2].file_path.as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(diff_view.visible_nodes[2].line_idx, Some(9));

        // Focus defaults to files panel
        assert!(diff_view.focus_on_files);
        assert_eq!(diff_view.selected_visible_idx, 0);

        // Verify update_selected_file_from_cursor
        diff_view.cursor_idx = 4;
        diff_view.update_selected_file_from_cursor();
        assert_eq!(diff_view.selected_visible_idx, 1);

        diff_view.cursor_idx = 10;
        diff_view.update_selected_file_from_cursor();
        assert_eq!(diff_view.selected_visible_idx, 2);

        // Verify ANSI escape code stripping
        let color_diff = "\
\u{1b}[33mdiff --git a/src/app.rs b/src/app.rs\u{1b}[0m
\u{1b}[34mindex 123456..789012 100644\u{1b}[0m
\u{1b}[31m--- a/src/app.rs\u{1b}[0m
\u{1b}[32m+++ b/src/app.rs\u{1b}[0m
@@ -10,6 +10,7 @@
 some content
\u{1b}[32m+new line 1\u{1b}[0m
\u{1b}[31m-deleted line 1\u{1b}[0m
";
        let color_view = DiffView::new(42, "owner/repo".to_string(), color_diff.to_string());
        assert_eq!(color_view.visible_nodes.len(), 2); // "src" directory and "app.rs" file
        assert_eq!(
            color_view.visible_nodes[1].file_path.as_deref(),
            Some("src/app.rs")
        );
        assert_eq!(color_view.lines[6].line_type, DiffLineType::Addition);
        assert_eq!(color_view.lines[7].line_type, DiffLineType::Deletion);
    }

    const TWO_FILE_DIFF: &str = "\
diff --git a/src/app.rs b/src/app.rs
index 123456..789012 100644
--- a/src/app.rs
+++ b/src/app.rs
@@ -10,6 +10,7 @@
 some content
+new line 1
-deleted line 1
 normal line
diff --git a/src/main.rs b/src/main.rs
index abcdef..ffffff 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -20,6 +20,7 @@
 main content
+main new line 1
";

    fn note_position(path: &str, new_line: Option<u64>, old_line: Option<u64>) -> NotePosition {
        NotePosition {
            new_path: Some(path.to_string()),
            old_path: Some(path.to_string()),
            new_line,
            old_line,
            start_line: None,
            line_range: None,
        }
    }

    fn selected_tree_file(diff_view: &DiffView) -> Option<&str> {
        diff_view.visible_nodes[diff_view.selected_visible_idx]
            .file_path
            .as_deref()
    }

    fn tree_shows_file(diff_view: &DiffView, path: &str) -> bool {
        diff_view
            .visible_nodes
            .iter()
            .any(|n| n.file_path.as_deref() == Some(path))
    }

    #[test]
    fn diff_move_by_clamps_and_extends_the_selection() {
        let mut diff_view = DiffView::new(42, "owner/repo".to_string(), TWO_FILE_DIFF.to_string());
        diff_view.focus_on_files = false;
        let last = diff_view.lines.len() - 1;

        diff_view.move_by(true, 3, false);
        assert_eq!(diff_view.cursor_idx, 3);
        assert_eq!(diff_view.selection_end, None);

        diff_view.move_by(true, usize::MAX, true);
        assert_eq!(diff_view.cursor_idx, last);
        assert_eq!(diff_view.selection_end, Some(last));
        assert_eq!(selected_tree_file(&diff_view), Some("src/main.rs"));

        diff_view.move_by(false, usize::MAX, false);
        assert_eq!(diff_view.cursor_idx, 0);
    }

    #[test]
    fn diff_move_by_with_file_focus_moves_the_tree_selection() {
        let mut diff_view = DiffView::new(42, "owner/repo".to_string(), TWO_FILE_DIFF.to_string());
        diff_view.focus_on_files = true;
        let last = diff_view.visible_nodes.len() - 1;
        diff_view.cursor_idx = 2;

        diff_view.move_by(true, usize::MAX, false);
        assert_eq!(diff_view.selected_visible_idx, last);
        assert_eq!(
            diff_view.cursor_idx, 0,
            "a new file starts at its first line"
        );

        diff_view.move_by(false, usize::MAX, false);
        assert_eq!(diff_view.selected_visible_idx, 0);
    }

    #[test]
    fn jump_to_anchor_lands_on_line_or_falls_back_to_file_start() {
        let at = note_position;
        let mut diff_view = DiffView::new(42, "owner/repo".to_string(), TWO_FILE_DIFF.to_string());

        let added = at("src/main.rs", Some(21), None);
        assert!(diff_view.contains_anchor(&added));
        assert!(!diff_view.contains_anchor(&at("src/main.rs", Some(99), None)));

        assert_eq!(
            diff_view.jump_to_anchor(&added).as_deref(),
            Some("src/main.rs")
        );
        assert!(!diff_view.focus_on_files);
        assert_eq!(selected_tree_file(&diff_view), Some("src/main.rs"));
        let line = &diff_view.lines[diff_view.cursor_idx];
        assert_eq!(
            (line.file_path.as_str(), line.new_line_num),
            ("src/main.rs", Some(21))
        );

        assert_eq!(
            diff_view
                .jump_to_anchor(&at("src/app.rs", None, Some(11)))
                .as_deref(),
            Some("src/app.rs")
        );
        let line = &diff_view.lines[diff_view.cursor_idx];
        assert_eq!((line.old_line_num, line.new_line_num), (Some(11), None));

        assert!(
            diff_view
                .jump_to_anchor(&at("src/app.rs", Some(500), None))
                .is_some()
        );
        assert_eq!(diff_view.cursor_idx, 0);
        assert_eq!(diff_view.lines[0].file_path, "src/app.rs");

        assert_eq!(
            diff_view.jump_to_anchor(&at("gone.rs", Some(1), None)),
            None
        );

        diff_view.side_by_side = true;
        assert!(diff_view.jump_to_anchor(&added).is_some());
        let row = &diff_view.side_by_side_lines[diff_view.cursor_idx];
        assert_eq!(row.right.as_ref().and_then(|r| r.new_line_num), Some(21));
    }

    #[test]
    fn a_since_review_diff_anchors_notes_by_their_new_side_only() {
        let at = note_position;
        let removed = at("src/app.rs", None, Some(11));
        let added = at("src/main.rs", Some(21), None);
        let mut diff_view = DiffView::new(42, "owner/repo".to_string(), TWO_FILE_DIFF.to_string());
        assert!(diff_view.contains_anchor(&removed));

        diff_view.since_review = Some(crate::domain::review::ReviewedRange {
            reviewed_sha: "a".repeat(40),
            head_sha: "b".repeat(40),
            base_sha: "c".repeat(40),
        });

        assert!(!diff_view.contains_anchor(&removed));
        assert!(diff_view.contains_anchor(&added));
        assert_eq!(
            diff_view.jump_to_anchor(&removed).as_deref(),
            Some("src/app.rs")
        );
        assert_eq!(
            diff_view.lines[diff_view.cursor_idx].file_path,
            "src/app.rs"
        );
        assert_ne!(diff_view.lines[diff_view.cursor_idx].old_line_num, Some(11));
    }

    #[test]
    fn a_since_review_diff_keeps_only_drafts_on_lines_of_the_whole_diff() {
        let whole_diff = TWO_FILE_DIFF
            .split("diff --git a/src/main.rs")
            .next()
            .expect("first file")
            .to_string();
        let mut diff_view = DiffView::new(42, "owner/repo".to_string(), TWO_FILE_DIFF.to_string());
        diff_view.since_review = Some(crate::domain::review::ReviewedRange {
            reviewed_sha: "a".repeat(40),
            head_sha: "b".repeat(40),
            base_sha: "c".repeat(40),
        });
        diff_view.whole_diff_new_lines = Some(DiffView::new_side_lines(whole_diff));
        let draft_on = |file_path: &str, line_num| DraftComment {
            file_path: file_path.to_string(),
            line_num: Some(line_num),
            old_line_num: None,
            end_line_num: None,
            end_old_line_num: None,
            body: "Why?".to_string(),
        };

        assert!(diff_view.contains_draft_anchor(&draft_on("src/app.rs", 11)));
        assert!(!diff_view.contains_draft_anchor(&draft_on("src/main.rs", 21)));
    }

    #[test]
    fn a_since_review_range_needs_every_line_in_the_whole_diff() {
        let mut diff_view = DiffView::new(42, "owner/repo".to_string(), TWO_FILE_DIFF.to_string());
        let range = |end_line_num| DraftComment {
            file_path: "src/app.rs".to_string(),
            line_num: Some(3),
            old_line_num: None,
            end_line_num: Some(end_line_num),
            end_old_line_num: None,
            body: "Why?".to_string(),
        };
        diff_view.whole_diff_new_lines = Some(HashMap::from([(
            "src/app.rs".to_string(),
            HashSet::from([3, 4, 6, 7]),
        )]));

        assert!(diff_view.is_in_whole_diff(&range(4)));
        assert!(!diff_view.is_in_whole_diff(&range(7)));
    }

    #[test]
    fn jump_to_anchor_unfolds_a_directory_folded_by_review_marks() {
        let mut diff_view = DiffView::new(42, "owner/repo".to_string(), TWO_FILE_DIFF.to_string());
        diff_view.restore_review_state(
            &diff_view.marks_on_this_diff(&["src/app.rs", "src/main.rs"]),
            None,
            false,
        );
        assert!(
            !tree_shows_file(&diff_view, "src/main.rs"),
            "a fully reviewed directory opens folded"
        );

        assert!(
            diff_view
                .jump_to_anchor(&note_position("src/main.rs", Some(21), None))
                .is_some()
        );

        assert_eq!(selected_tree_file(&diff_view), Some("src/main.rs"));
        let line = &diff_view.lines[diff_view.cursor_idx];
        assert_eq!(
            (line.file_path.as_str(), line.new_line_num),
            ("src/main.rs", Some(21))
        );
        assert!(diff_view.reviewed_files.contains("src/main.rs"));
    }

    #[test]
    fn jump_to_anchor_reveals_a_file_hidden_by_the_reviewed_filter() {
        let mut diff_view = DiffView::new(42, "owner/repo".to_string(), TWO_FILE_DIFF.to_string());
        diff_view.restore_review_state(&diff_view.marks_on_this_diff(&["src/main.rs"]), None, true);
        assert!(!tree_shows_file(&diff_view, "src/main.rs"));

        assert!(
            diff_view
                .jump_to_anchor(&note_position("src/main.rs", Some(21), None))
                .is_some()
        );

        assert!(!diff_view.hide_reviewed);
        assert_eq!(selected_tree_file(&diff_view), Some("src/main.rs"));
        let line = &diff_view.lines[diff_view.cursor_idx];
        assert_eq!(
            (line.file_path.as_str(), line.new_line_num),
            ("src/main.rs", Some(21))
        );
        assert!(diff_view.reviewed_files.contains("src/main.rs"));
    }

    #[test]
    fn test_diff_view_glab_parsing() {
        let glab_diff = "\
--- README.md
+++ README.md
@@ -1,7 +1,30 @@
 organizational principles
--- vn-protocol
+++ vn-protocol
@@ -20,6 +20,7 @@
 some content
";
        let diff_view = DiffView::new(42, "owner/repo".to_string(), glab_diff.to_string());
        assert_eq!(diff_view.visible_nodes.len(), 2);
        assert_eq!(diff_view.visible_nodes[0].name, "README.md");
        assert_eq!(diff_view.visible_nodes[1].name, "vn-protocol");
        assert_eq!(diff_view.visible_nodes[0].line_idx, Some(0));
        assert_eq!(diff_view.visible_nodes[1].line_idx, Some(4));
    }

    #[test]
    fn test_column_toggle_checklist_defaults() {
        let app = App::default();
        assert!(!app.is_column_visible(Tab::Issues, "Assignees"));
        assert!(app.is_column_visible(Tab::Issues, "Labels"));
        assert!(!app.is_column_visible(Tab::Issues, "Milestone"));
        assert!(!app.is_column_visible(Tab::Issues, "Author"));

        assert!(!app.is_column_visible(Tab::MergeRequests, "Assignees"));
        assert!(!app.is_column_visible(Tab::MergeRequests, "Reviewers"));
        assert!(app.is_column_visible(Tab::MergeRequests, "Labels"));
        assert!(!app.is_column_visible(Tab::MergeRequests, "Milestone"));
        assert!(!app.is_column_visible(Tab::MergeRequests, "Author"));

        assert!(!app.focus_column_checklist());
        assert_eq!(app.configure().map(|c| c.focused_row), None);
    }

    #[test]
    fn test_side_by_side_alignment() {
        let lines = vec![
            DiffLine {
                content: "@@ -1,2 +1,3 @@".to_string(),
                line_type: DiffLineType::HunkHeader,
                file_path: "foo.txt".to_string(),
                old_line_num: None,
                new_line_num: None,
                syntax_highlighted: None,
                changed_ranges: Vec::new(),
                fuzzy_indices: None,
            },
            DiffLine {
                content: "-deleted line".to_string(),
                line_type: DiffLineType::Deletion,
                file_path: "foo.txt".to_string(),
                old_line_num: Some(1),
                new_line_num: None,
                syntax_highlighted: None,
                changed_ranges: Vec::new(),
                fuzzy_indices: None,
            },
            DiffLine {
                content: "+added line 1".to_string(),
                line_type: DiffLineType::Addition,
                file_path: "foo.txt".to_string(),
                old_line_num: None,
                new_line_num: Some(1),
                syntax_highlighted: None,
                changed_ranges: Vec::new(),
                fuzzy_indices: None,
            },
            DiffLine {
                content: "+added line 2".to_string(),
                line_type: DiffLineType::Addition,
                file_path: "foo.txt".to_string(),
                old_line_num: None,
                new_line_num: Some(2),
                syntax_highlighted: None,
                changed_ranges: Vec::new(),
                fuzzy_indices: None,
            },
            DiffLine {
                content: " normal line".to_string(),
                line_type: DiffLineType::Normal,
                file_path: "foo.txt".to_string(),
                old_line_num: Some(2),
                new_line_num: Some(3),
                syntax_highlighted: None,
                changed_ranges: Vec::new(),
                fuzzy_indices: None,
            },
        ];

        let side_by_side = build_side_by_side_lines(&lines);

        assert_eq!(side_by_side.len(), 4);

        assert_eq!(side_by_side[0].line_type, DiffLineType::HunkHeader);
        assert!(side_by_side[0].left.is_some());
        assert!(side_by_side[0].right.is_some());

        assert_eq!(side_by_side[1].line_type, DiffLineType::Normal);
        assert_eq!(
            side_by_side[1].left.as_ref().unwrap().content,
            "-deleted line"
        );
        assert_eq!(
            side_by_side[1].right.as_ref().unwrap().content,
            "+added line 1"
        );

        assert_eq!(side_by_side[2].line_type, DiffLineType::Normal);
        assert!(side_by_side[2].left.is_none());
        assert_eq!(
            side_by_side[2].right.as_ref().unwrap().content,
            "+added line 2"
        );

        assert_eq!(side_by_side[3].line_type, DiffLineType::Normal);
        assert_eq!(
            side_by_side[3].left.as_ref().unwrap().content,
            " normal line"
        );
        assert_eq!(
            side_by_side[3].right.as_ref().unwrap().content,
            " normal line"
        );
    }

    const CURSOR_POSITION_DIFF: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,4 +10,4 @@
 context ten
-removed eleven
+added eleven
 context twelve
diff --git a/src/gone.rs b/src/gone.rs
deleted file mode 100644
--- a/src/gone.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-gone one
-gone two
";

    fn diff_row(view: &DiffView, content: &str) -> usize {
        view.lines
            .iter()
            .position(|line| line.content == content)
            .unwrap_or_else(|| panic!("no diff row {content:?}"))
    }

    #[test]
    fn cursor_file_position_uses_the_new_side_line_under_the_cursor() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = false;

        view.cursor_idx = diff_row(&view, "+added eleven");
        assert_eq!(
            view.cursor_file_position(),
            Some(("src/lib.rs".to_string(), Some(11)))
        );
        view.cursor_idx = diff_row(&view, " context twelve");
        assert_eq!(
            view.cursor_file_position(),
            Some(("src/lib.rs".to_string(), Some(12)))
        );
    }

    /// A removed line no longer exists in the checkout; the editor should
    /// land where it was, i.e. on the next line that survived.
    #[test]
    fn cursor_file_position_maps_a_removed_line_to_where_it_was() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = false;

        view.cursor_idx = diff_row(&view, "-removed eleven");
        assert_eq!(
            view.cursor_file_position(),
            Some(("src/lib.rs".to_string(), Some(11)))
        );
    }

    #[test]
    fn cursor_file_position_has_no_line_in_a_deleted_file() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = false;

        view.cursor_idx = diff_row(&view, "-gone two");
        assert_eq!(
            view.cursor_file_position(),
            Some(("src/gone.rs".to_string(), None)),
            "must not borrow a line number from src/lib.rs"
        );
    }

    #[test]
    fn cursor_file_position_follows_the_new_side_in_side_by_side_mode() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = false;
        view.side_by_side = true;
        view.update_active_lines();

        view.cursor_idx = view
            .side_by_side_lines
            .iter()
            .position(|row| {
                row.left
                    .as_ref()
                    .is_some_and(|line| line.content == "-removed eleven")
            })
            .unwrap();
        assert_eq!(
            view.cursor_file_position(),
            Some(("src/lib.rs".to_string(), Some(11)))
        );
    }

    #[test]
    fn switching_the_diff_layout_keeps_the_cursor_on_its_line_and_drops_the_selection() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = false;
        view.cursor_idx = diff_row(&view, "+added eleven");
        view.selection_start = Some(0);
        view.selection_end = Some(view.cursor_idx);

        view.set_side_by_side(true);
        let row = &view.side_by_side_lines[view.cursor_idx];
        assert_eq!(
            row.right.as_ref().map(|line| line.content.as_str()),
            Some("+added eleven")
        );
        assert_eq!((view.selection_start, view.selection_end), (None, None));

        view.set_side_by_side(false);
        assert_eq!(view.cursor_idx, diff_row(&view, "+added eleven"));

        view.cursor_idx = diff_row(&view, "-removed eleven");
        view.set_side_by_side(true);
        view.set_side_by_side(false);
        assert_eq!(view.cursor_idx, diff_row(&view, "-removed eleven"));
    }

    #[test]
    fn leaving_side_by_side_ignores_the_remembered_line_once_the_cursor_moved_off_it() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = false;
        view.cursor_idx = diff_row(&view, "-removed eleven");

        view.set_side_by_side(true);
        view.cursor_idx = side_by_side_row(&view, " context twelve");
        view.set_side_by_side(false);
        assert_eq!(view.cursor_idx, diff_row(&view, " context twelve"));
    }

    const REPEATED_MARKER_DIFF: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,2 @@
-old one
+new one
 two
@@ -20,2 +20,2 @@
-old twenty
+new twenty
 twenty-one
diff --git a/src/gone.rs b/src/gone.rs
deleted file mode 100644
--- a/src/gone.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-gone one
-gone two
diff --git a/src/also_gone.rs b/src/also_gone.rs
deleted file mode 100644
--- a/src/also_gone.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-also gone one
-also gone two
";

    #[test]
    fn leaving_side_by_side_on_a_later_hunk_header_stays_on_it() {
        let mut view = DiffView::new(1, "o/r".to_string(), REPEATED_MARKER_DIFF.to_string());
        view.focus_on_files = false;
        view.set_side_by_side(true);

        view.cursor_idx = view.hunks[1];
        view.set_side_by_side(false);
        assert_eq!(view.cursor_idx, diff_row(&view, "@@ -20,2 +20,2 @@"));
    }

    #[test]
    fn switching_the_diff_layout_on_a_marker_repeated_in_an_earlier_file_keeps_its_file() {
        let mut view = DiffView::new(1, "o/r".to_string(), REPEATED_MARKER_DIFF.to_string());
        view.focus_on_files = false;

        for marker in [
            "deleted file mode 100644",
            "+++ /dev/null",
            "@@ -1,2 +0,0 @@",
        ] {
            let last_line = view
                .lines
                .iter()
                .rposition(|line| line.content == marker)
                .unwrap();
            let last_row = view
                .side_by_side_lines
                .iter()
                .rposition(|row| row.left.as_ref().is_some_and(|line| line.content == marker))
                .unwrap();

            view.cursor_idx = last_line;
            view.set_side_by_side(true);
            assert_eq!(view.cursor_idx, last_row, "{marker:?} to side-by-side");
            view.set_side_by_side(false);
            assert_eq!(view.cursor_idx, last_line, "{marker:?} back to unified");
        }
    }

    fn side_by_side_row(view: &DiffView, content: &str) -> usize {
        view.side_by_side_lines
            .iter()
            .position(|row| {
                [&row.left, &row.right]
                    .into_iter()
                    .flatten()
                    .any(|line| line.content == content)
            })
            .unwrap_or_else(|| panic!("no side-by-side row {content:?}"))
    }

    #[test]
    fn search_in_side_by_side_lands_on_the_matching_row() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = false;
        view.set_side_by_side(true);

        view.search("context twelve");
        let twelve = side_by_side_row(&view, " context twelve");
        assert_eq!(
            (view.cursor_idx, view.search_matches.clone()),
            (twelve, vec![twelve])
        );

        view.search("gone two");
        assert_eq!(view.cursor_idx, side_by_side_row(&view, "-gone two"));
    }

    #[test]
    fn search_in_side_by_side_matches_a_paired_row_once_and_marks_both_sides() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = false;
        view.set_side_by_side(true);

        view.search("eleven");
        let eleven = side_by_side_row(&view, "-removed eleven");
        assert_eq!(view.search_matches, vec![eleven]);
        let row = &view.side_by_side_lines[eleven];
        assert_eq!(
            (
                row.left.as_ref().map(|l| l.fuzzy_indices.is_some()),
                row.right.as_ref().map(|l| l.fuzzy_indices.is_some())
            ),
            (Some(true), Some(true))
        );
    }

    #[test]
    fn search_made_in_unified_follows_a_switch_to_side_by_side() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = false;
        view.search("context twelve");

        view.set_side_by_side(true);
        let twelve = side_by_side_row(&view, " context twelve");
        assert_eq!(
            (view.cursor_idx, view.search_matches.clone()),
            (twelve, vec![twelve])
        );
    }

    #[test]
    fn switching_the_diff_layout_keeps_the_search_position_on_the_cursor_match() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = false;
        view.search("context");
        view.search_next();
        let unified_match = view.cursor_idx;

        view.set_side_by_side(true);
        assert_eq!(view.search_matches[view.search_cursor], view.cursor_idx);

        view.set_side_by_side(false);
        assert_eq!(
            (view.cursor_idx, view.search_matches[view.search_cursor]),
            (unified_match, unified_match)
        );
    }

    #[test]
    fn cursor_file_position_on_a_tree_row_opens_the_file_at_its_first_line() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = true;
        view.selected_visible_idx = view
            .visible_nodes
            .iter()
            .position(|node| node.file_path.as_deref() == Some("src/lib.rs"))
            .unwrap();

        assert_eq!(
            view.cursor_file_position(),
            Some(("src/lib.rs".to_string(), Some(10)))
        );
    }

    #[test]
    fn cursor_file_position_on_a_directory_row_uses_the_diff_cursor() {
        let mut view = DiffView::new(1, "o/r".to_string(), CURSOR_POSITION_DIFF.to_string());
        view.focus_on_files = true;
        view.selected_visible_idx = view
            .visible_nodes
            .iter()
            .position(|node| node.is_dir)
            .unwrap();
        view.cursor_idx = diff_row(&view, " context twelve");

        assert_eq!(
            view.cursor_file_position(),
            Some(("src/lib.rs".to_string(), Some(12)))
        );
    }

    #[test]
    fn test_get_comment_range() {
        let diff_content = "\
diff --git a/foo.txt b/foo.txt
index 123456..789012 100644
--- a/foo.txt
+++ b/foo.txt
@@ -1,3 +1,3 @@
 normal line 1
-deleted line 1
-deleted line 2
+added line 1
+added line 2
 normal line 2
";
        let mut diff_view = DiffView::new(42, "owner/repo".to_string(), diff_content.to_string());
        diff_view.side_by_side = true;
        diff_view.update_active_lines();

        // Let's test selection spanning rows 6 to 7
        diff_view.selection_start = Some(6);
        diff_view.selection_end = Some(7);

        let range = diff_view.get_comment_range().unwrap();
        assert_eq!(range.file_path, "foo.txt");
        assert_eq!(range.line_num, Some(2)); // added line 1 is new line 2
        assert_eq!(range.end_line_num, Some(3)); // added line 2 is new line 3
        assert_eq!(range.old_line_num, None);
        assert_eq!(range.end_old_line_num, None);
        assert_eq!(range.lines.len(), 2);
        assert_eq!(range.lines[0].content, "+added line 1");
        assert_eq!(range.lines[1].content, "+added line 2");

        let diff_content_2 = "\
diff --git a/foo.txt b/foo.txt
--- a/foo.txt
+++ b/foo.txt
@@ -1,4 +1,2 @@
-deleted line 1
-deleted line 2
-deleted line 3
+added line 1
";
        let mut diff_view_2 =
            DiffView::new(42, "owner/repo".to_string(), diff_content_2.to_string());
        diff_view_2.side_by_side = true;
        diff_view_2.update_active_lines();

        // Selecting rows 5 to 6 (which are purely deletions)
        diff_view_2.selection_start = Some(5);
        diff_view_2.selection_end = Some(6);
        let range_2 = diff_view_2.get_comment_range().unwrap();
        assert_eq!(range_2.line_num, None);
        assert_eq!(range_2.end_line_num, None);
        assert_eq!(range_2.old_line_num, Some(2)); // deleted line 2
        assert_eq!(range_2.end_old_line_num, Some(3)); // deleted line 3
        assert_eq!(range_2.lines.len(), 2);
        assert_eq!(range_2.lines[0].content, "-deleted line 2");
        assert_eq!(range_2.lines[1].content, "-deleted line 3");
    }

    /// Builds a `SideBySideLine` carrying `file_path` + line numbers on
    /// both sides, mirroring what `DiffView` produces for an `+added` line.
    fn side_for(
        file_path: &str,
        new_line_num: Option<u32>,
        old_line_num: Option<u32>,
    ) -> SideBySideLine {
        SideBySideLine {
            left: Some(DiffLine {
                line_type: DiffLineType::Normal,
                content: String::new(),
                old_line_num,
                new_line_num,
                file_path: file_path.to_string(),
                syntax_highlighted: None,
                changed_ranges: Vec::new(),
                fuzzy_indices: None,
            }),
            right: Some(DiffLine {
                line_type: DiffLineType::Normal,
                content: String::new(),
                old_line_num,
                new_line_num,
                file_path: file_path.to_string(),
                syntax_highlighted: None,
                changed_ranges: Vec::new(),
                fuzzy_indices: None,
            }),
            line_type: DiffLineType::Normal,
        }
    }

    #[test]
    fn comment_range_skips_rows_without_a_line_number() {
        let mut view = DiffView::new(
            1,
            "g/p".to_string(),
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\n".to_string(),
        );
        view.cursor_idx = 0;
        assert!(view.get_comment_range().is_none(), "file header row");
        view.cursor_idx = view.lines.iter().position(|l| l.content == "+y").unwrap();
        assert_eq!(view.get_comment_range().unwrap().line_num, Some(1));
    }

    #[test]
    fn draft_matches_side_yes_when_path_and_new_line_align() {
        let draft = DraftComment {
            file_path: "src/lib.rs".to_string(),
            line_num: Some(42),
            old_line_num: None,
            end_line_num: None,
            end_old_line_num: None,
            body: "Looks good.".to_string(),
        };
        let line = side_for("src/lib.rs", Some(42), None);
        assert!(draft.matches_side(&line));
    }

    #[test]
    fn draft_matches_side_no_on_different_file() {
        let draft = DraftComment {
            file_path: "src/lib.rs".to_string(),
            line_num: Some(42),
            old_line_num: None,
            end_line_num: None,
            end_old_line_num: None,
            body: "Looks good.".to_string(),
        };
        let line = side_for("src/other.rs", Some(42), None);
        assert!(!draft.matches_side(&line));
    }

    #[test]
    fn draft_matches_side_no_on_different_line() {
        let draft = DraftComment {
            file_path: "src/lib.rs".to_string(),
            line_num: Some(42),
            old_line_num: None,
            end_line_num: None,
            end_old_line_num: None,
            body: "Looks good.".to_string(),
        };
        let line = side_for("src/lib.rs", Some(43), None);
        assert!(!draft.matches_side(&line));
    }

    #[test]
    fn draft_matches_side_yes_on_old_line_only() {
        // Deletions have `new_line_num = None`; the draft anchored to the
        // old-side line number must still match so `a` works on lines that
        // only exist on the left of side-by-side (#483).
        let draft = DraftComment {
            file_path: "src/lib.rs".to_string(),
            line_num: None,
            old_line_num: Some(7),
            end_line_num: None,
            end_old_line_num: None,
            body: "Why was this removed?".to_string(),
        };
        let line = side_for("src/lib.rs", None, Some(7));
        assert!(draft.matches_side(&line));
    }

    #[test]
    fn test_unresolved_threads_count() {
        use crate::domain::mr::{Author, DiscussionNote, NotePosition};

        let author = Author {
            username: "tester".to_string(),
        };

        let mut app = App::default();

        // 1. Thread 1: unresolved
        let note1 = DiscussionNote {
            id: Some(1),
            body: "note 1".to_string(),
            author: author.clone(),
            created_at: "now".to_string(),
            system: false,
            position: Some(NotePosition {
                old_path: Some("src/main.rs".to_string()),
                new_path: Some("src/main.rs".to_string()),
                old_line: None,
                new_line: Some(10),
                start_line: None,
                line_range: None,
            }),
            discussion_id: Some("thread_1".to_string()),
            resolved: Some(false),
            resolvable: Some(true),
            kind: Default::default(),
        };

        // 2. Thread 2: resolved
        let note2 = DiscussionNote {
            id: Some(2),
            body: "note 2".to_string(),
            author: author.clone(),
            created_at: "now".to_string(),
            system: false,
            position: Some(NotePosition {
                old_path: Some("src/main.rs".to_string()),
                new_path: Some("src/main.rs".to_string()),
                old_line: None,
                new_line: Some(20),
                start_line: None,
                line_range: None,
            }),
            discussion_id: Some("thread_2".to_string()),
            resolved: Some(true),
            resolvable: Some(true),
            kind: Default::default(),
        };

        // 3. Thread 3: unresolved because one reply is unresolved
        let note3_1 = DiscussionNote {
            id: Some(3),
            body: "note 3.1".to_string(),
            author: author.clone(),
            created_at: "now".to_string(),
            system: false,
            position: Some(NotePosition {
                old_path: Some("src/lib.rs".to_string()),
                new_path: Some("src/lib.rs".to_string()),
                old_line: None,
                new_line: Some(5),
                start_line: None,
                line_range: None,
            }),
            discussion_id: Some("thread_3".to_string()),
            resolved: Some(true),
            resolvable: Some(true),
            kind: Default::default(),
        };
        let note3_2 = DiscussionNote {
            id: Some(4),
            body: "note 3.2".to_string(),
            author: author.clone(),
            created_at: "now".to_string(),
            system: false,
            position: Some(NotePosition {
                old_path: Some("src/lib.rs".to_string()),
                new_path: Some("src/lib.rs".to_string()),
                old_line: None,
                new_line: Some(5),
                start_line: None,
                line_range: None,
            }),
            discussion_id: Some("thread_3".to_string()),
            resolved: Some(false),
            resolvable: Some(true),
            kind: Default::default(),
        };

        // System comment (should be ignored)
        let note_system = DiscussionNote {
            id: Some(5),
            body: "system note".to_string(),
            author: author.clone(),
            created_at: "now".to_string(),
            system: true,
            position: None,
            discussion_id: Some("thread_system".to_string()),
            resolved: Some(false),
            resolvable: Some(true),
            kind: Default::default(),
        };

        app.current_comments = vec![note1, note2, note3_1, note3_2, note_system];

        // Total unresolved threads should be 2 (thread_1 and thread_3)
        assert_eq!(app.unresolved_threads_count(), 2);

        // Path filtering
        // src/main.rs has thread_1 (unresolved) and thread_2 (resolved) -> 1 unresolved
        assert_eq!(app.unresolved_threads_count_for_path("src/main.rs"), 1);

        // src/lib.rs has thread_3 (unresolved) -> 1 unresolved
        assert_eq!(app.unresolved_threads_count_for_path("src/lib.rs"), 1);

        // src directory should capture both src/main.rs and src/lib.rs -> 2 unresolved
        assert_eq!(app.unresolved_threads_count_for_path("src"), 2);

        // unrelated path
        assert_eq!(app.unresolved_threads_count_for_path("other.txt"), 0);
    }

    #[test]
    fn test_save_layout_and_active_tab_and_group_sorting() {
        let _config = crate::config::isolate_config();
        let config_path = Config::config_path();

        let mut app = App::new();
        app.active_tab = Tab::MergeRequests;
        app.group_by_column
            .insert(Tab::Issues, Some("Author".to_string()));
        app.group_ascending.insert(Tab::Issues, false);
        app.group_by_column
            .insert(Tab::MergeRequests, Some("State".to_string()));
        app.group_ascending.insert(Tab::MergeRequests, true);
        app.config.theme_preset = Some("tokyo-night".to_string());
        app.config.page_size = 250;

        // Save layout
        app.save_layout(SaveMenu::Global);
        let contents = std::fs::read_to_string(&config_path).unwrap();
        println!("Saved config contents:\n{contents}");

        // Load new App and verify
        let app2 = App::new();
        assert_eq!(app2.active_tab, Tab::Issues); // active_tab should not be saved/restored
        assert_eq!(app2.config.theme_preset, Some("tokyo-night".to_string()));
        assert_eq!(app2.config.page_size, 250);
        assert_eq!(
            app2.group_by_column.get(&Tab::Issues).cloned().flatten(),
            Some("Author".to_string())
        );
        assert_eq!(app2.group_ascending.get(&Tab::Issues).copied(), Some(false));
        assert_eq!(
            app2.group_by_column
                .get(&Tab::MergeRequests)
                .cloned()
                .flatten(),
            Some("State".to_string())
        );
        assert_eq!(
            app2.group_ascending.get(&Tab::MergeRequests).copied(),
            Some(true)
        );
    }

    #[test]
    fn test_active_tab_to_str_from_str() {
        assert_eq!(Tab::Issues.to_str(), "issues");
        assert_eq!(Tab::from_str("issues"), Some(Tab::Issues));
        assert_eq!(Tab::from_str("mrs"), Some(Tab::MergeRequests));
        assert_eq!(Tab::from_str("mergerequests"), Some(Tab::MergeRequests));
        assert_eq!(Tab::from_str("invalid_tab"), None);
    }

    #[test]
    fn test_default_tab_from_str_supports_case_insensitive_aliases() {
        // Case-insensitive lookup
        assert_eq!(Tab::from_str("ISSUES"), Some(Tab::Issues));
        assert_eq!(Tab::from_str("Pipelines"), Some(Tab::Pipelines));

        // PR / Pull-Request aliases all resolve to MergeRequests.
        for alias in ["pr", "PR", "Pr", "prs", "pullrequests", "pull_requests"] {
            assert_eq!(
                Tab::from_str(alias),
                Some(Tab::MergeRequests),
                "alias {alias:?} must resolve to MergeRequests"
            );
        }

        // GitHub-flavoured aliases.
        assert_eq!(Tab::from_str("actions"), Some(Tab::Pipelines));
        assert_eq!(Tab::from_str("notifications"), Some(Tab::Todos));
    }

    #[test]
    fn test_default_tab_from_str_round_trips() {
        for tab in Tab::ALL {
            assert_eq!(Tab::from_str(tab.to_str()), Some(tab));
        }
    }

    #[test]
    fn test_app_new_honours_active_tab_config() {
        let _config = crate::config::isolate_config();
        let config_path = Config::config_path();
        std::fs::write(
            &config_path,
            r#"active_tab = "milestones"
"#,
        )
        .unwrap();

        let app = App::new();
        assert_eq!(app.active_tab, Tab::Milestones);
    }

    #[test]
    fn test_app_new_falls_back_to_issues_for_unknown_active_tab() {
        let _config = crate::config::isolate_config();
        let config_path = Config::config_path();
        std::fs::write(
            &config_path,
            r#"active_tab = "this-is-not-a-tab"
"#,
        )
        .unwrap();

        let app = App::new();
        assert_eq!(app.active_tab, Tab::Issues);
    }

    const REMAPPED_PAGE_KEYS: &str = r#"
[keybindings.global]
scroll_page_down = "Ctrl+f"
scroll_page_up = "Ctrl+b"
"#;

    #[test]
    fn app_default_ignores_the_config_file() {
        let _home = crate::config::isolate_home();
        std::fs::write(Config::config_path(), REMAPPED_PAGE_KEYS).unwrap();

        let app = App::default();

        let keys = &app.config.keybindings;
        assert_eq!(
            keys.bindings(crate::keymap::Action::GlobalScrollPageDown),
            ["PageDown"]
        );
        assert_eq!(
            keys.bindings(crate::keymap::Action::GlobalScrollPageUp),
            ["PageUp"]
        );
    }

    #[test]
    fn app_new_reads_the_config_file() {
        let _config = crate::config::isolate_config();
        std::fs::write(Config::config_path(), REMAPPED_PAGE_KEYS).unwrap();

        let app = App::new();

        let keys = &app.config.keybindings;
        assert_eq!(
            keys.bindings(crate::keymap::Action::GlobalScrollPageDown),
            ["Ctrl+f"]
        );
        assert_eq!(
            keys.bindings(crate::keymap::Action::GlobalScrollPageUp),
            ["Ctrl+b"]
        );
    }

    #[test]
    fn test_app_inline_page_size_defaults() {
        let app = App::default();
        assert!(app.configure().is_none());
        assert_eq!(app.page_size_input, "");
    }

    #[test]
    fn test_save_layout_preserves_custom_settings() {
        let _config = crate::config::isolate_config();
        let config_path = Config::config_path();

        // Write an initial config with custom keybindings
        let initial_toml = r#"
[keybindings.global]
quit = "ctrl+c"
help = "h"
"#;
        std::fs::write(&config_path, initial_toml).unwrap();

        // Load App (which loads this config)
        let mut app = App::new();
        assert_eq!(
            app.config
                .keybindings
                .bindings(crate::keymap::Action::GlobalQuit),
            ["ctrl+c"]
        );
        assert_eq!(
            app.config
                .keybindings
                .bindings(crate::keymap::Action::GlobalHelp),
            ["h"]
        );

        // Change layout/page size and save
        app.config.page_size = 456;
        app.save_layout(SaveMenu::Global);

        // Verify the saved file has both the new page_size and the old keybindings!
        let contents = std::fs::read_to_string(&config_path).unwrap();
        println!("Saved config contents:\n{contents}");

        let val: toml::Value = toml::from_str(&contents).unwrap();
        let table = val.as_table().unwrap();

        // Assert layout changes are saved
        assert_eq!(
            table.get("page_size").and_then(|v| v.as_integer()),
            Some(456)
        );

        // Assert custom keybindings are preserved!
        let kb = table
            .get("keybindings")
            .and_then(|v| v.get("global"))
            .unwrap();
        assert_eq!(kb.get("quit").and_then(|v| v.as_str()), Some("ctrl+c"));
        assert_eq!(kb.get("help").and_then(|v| v.as_str()), Some("h"));
    }

    #[test]
    fn test_diff_view_rename_detection() {
        let diff = "\
diff --git a/src/old_name.rs b/src/new_name.rs
similarity index 85%
rename from src/old_name.rs
rename to src/new_name.rs
--- a/src/old_name.rs
+++ b/src/new_name.rs
@@ -10,6 +10,7 @@
  some content
+new line 1
";
        let view = DiffView::new(42, "owner/repo".to_string(), diff.to_string());
        let files: Vec<&str> = view
            .visible_nodes
            .iter()
            .filter(|n| !n.is_dir)
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!(files, vec!["new_name.rs"]);

        let file_node = view
            .visible_nodes
            .iter()
            .find(|n| n.name == "new_name.rs")
            .unwrap();
        assert_eq!(file_node.old_file_path.as_deref(), Some("src/old_name.rs"));
        assert!(!file_node.is_new_file);
        assert!(!file_node.is_deleted_file);
    }

    fn changed_files(view: &DiffView) -> Vec<(String, u32, u32)> {
        let mut files: Vec<(String, u32, u32)> = view
            .visible_nodes
            .iter()
            .filter_map(|n| Some((n.file_path.clone()?, n.additions, n.deletions)))
            .collect();
        files.sort();
        files
    }

    fn diff_line<'a>(view: &'a DiffView, content: &str) -> &'a DiffLine {
        view.all_lines
            .iter()
            .find(|l| l.content == content)
            .unwrap_or_else(|| panic!("no diff line {content:?}"))
    }

    #[test]
    fn diff_paths_with_spaces_or_quoting_stay_one_file() {
        let diff = "\
diff --git a/docs/file with spaces.md b/docs/file with spaces.md
new file mode 100644
index 0000000..1111111
--- /dev/null
+++ b/docs/file with spaces.md\t
@@ -0,0 +1 @@
+spaces
diff --git \"a/docs/caf\\303\\251 \\\"x\\\".md\" \"b/docs/caf\\303\\251 \\\"x\\\".md\"
new file mode 100644
--- /dev/null
+++ \"b/docs/caf\\303\\251 \\\"x\\\".md\"
@@ -0,0 +1 @@
+accent
";
        let view = DiffView::new(1, "o/r".to_string(), diff.to_string());
        assert_eq!(
            changed_files(&view),
            [
                ("docs/café \"x\".md".to_string(), 1, 0),
                ("docs/file with spaces.md".to_string(), 1, 0),
            ]
        );
    }

    #[test]
    fn changed_lines_that_look_like_file_headers_stay_in_their_hunk() {
        let diff = "\
diff --git a/q.sql b/q.sql
index 1111111..2222222 100644
--- a/q.sql
+++ b/q.sql
@@ -1,3 +1,3 @@
 SELECT 1;
--- drop me later
+++ added note
 SELECT 2;
";
        let view = DiffView::new(1, "o/r".to_string(), diff.to_string());
        assert_eq!(changed_files(&view), [("q.sql".to_string(), 1, 1)]);
        let removed = diff_line(&view, "--- drop me later");
        assert_eq!(
            (
                &removed.line_type,
                removed.old_line_num,
                removed.file_path.as_str()
            ),
            (&DiffLineType::Deletion, Some(2), "q.sql")
        );
        let added = diff_line(&view, "+++ added note");
        assert_eq!(
            (
                &added.line_type,
                added.new_line_num,
                added.file_path.as_str()
            ),
            (&DiffLineType::Addition, Some(2), "q.sql")
        );
        assert_eq!(diff_line(&view, " SELECT 2;").new_line_num, Some(3));
    }

    #[test]
    fn no_newline_marker_is_not_a_line_of_the_file() {
        let diff = "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1 +1 @@
-old
\\ No newline at end of file
+new
";
        let view = DiffView::new(1, "o/r".to_string(), diff.to_string());
        let marker = diff_line(&view, "\\ No newline at end of file");
        assert_eq!(
            (&marker.line_type, marker.old_line_num, marker.new_line_num),
            (&DiffLineType::Meta, None, None)
        );
        assert_eq!(diff_line(&view, "+new").new_line_num, Some(1));
        assert_eq!(changed_files(&view), [("n.txt".to_string(), 1, 1)]);
    }

    #[test]
    fn test_diff_view_new_file_mode() {
        let diff = "\
diff --git a/src/new_module.rs b/src/new_module.rs
new file mode 100644
index 0000000..e69de29
--- /dev/null
+++ b/src/new_module.rs
@@ -0,0 +1,3 @@
+// New file
+fn main() {}
+
";
        let view = DiffView::new(42, "owner/repo".to_string(), diff.to_string());
        let file_node = view
            .visible_nodes
            .iter()
            .find(|n| n.name == "new_module.rs")
            .unwrap();
        assert!(file_node.is_new_file);
        assert!(!file_node.is_deleted_file);
        assert_eq!(file_node.old_file_path, None);
    }

    #[test]
    fn test_diff_view_deleted_file_mode() {
        let diff = "\
diff --git a/src/old_module.rs b/src/old_module.rs
deleted file mode 100644
index e69de29..0000000
--- /dev/null
+++ b/src/old_module.rs
@@ -1,3 +0,0 @@
-// Old file
-fn main() {}
-
";
        let view = DiffView::new(42, "owner/repo".to_string(), diff.to_string());
        let file_node = view
            .visible_nodes
            .iter()
            .find(|n| n.name == "old_module.rs")
            .unwrap();
        assert!(file_node.is_deleted_file);
        assert!(!file_node.is_new_file);
    }

    #[test]
    fn test_diff_view_binary_file_meta() {
        let diff = "\
diff --git a/bin/app b/bin/app
index abcdef..ffffff 100644
Binary files a/bin/app and b/bin/app differ
";
        let view = DiffView::new(42, "owner/repo".to_string(), diff.to_string());
        let meta_line = view
            .all_lines
            .iter()
            .find(|l| l.content.contains("Binary files"));
        assert!(meta_line.is_some());
        assert_eq!(meta_line.unwrap().line_type, DiffLineType::Meta);
    }

    #[test]
    fn test_diff_view_metadata_lines_are_meta() {
        let diff = "\
diff --git a/file.rs b/file.rs
index abcdef..ffffff 100644
old mode 100644
new mode 100755
--- a/file.rs
+++ b/file.rs
@@ -1,3 +1,4 @@
  line1
+line2
";
        let view = DiffView::new(42, "owner/repo".to_string(), diff.to_string());
        let old_mode = view
            .all_lines
            .iter()
            .find(|l| l.content.starts_with("old mode "));
        assert_eq!(old_mode.unwrap().line_type, DiffLineType::Meta);
        let new_mode = view
            .all_lines
            .iter()
            .find(|l| l.content.starts_with("new mode "));
        assert_eq!(new_mode.unwrap().line_type, DiffLineType::Meta);
    }

    /// A one-hunk diff starting at `start_line`, so the line numbers it
    /// produces have a chosen number of digits.
    fn diff_starting_at(start_line: u32) -> String {
        format!(
            "diff --git a/spec.yml b/spec.yml\n--- a/spec.yml\n+++ b/spec.yml\n@@ -{start_line},3 +{start_line},4 @@\n context\n+added\n-removed\n"
        )
    }

    #[test]
    fn test_line_number_width_floors_at_the_narrow_gutter() {
        // Anything that fits the old fixed field keeps the old look.
        let view = DiffView::new(42, "owner/repo".to_string(), diff_starting_at(1));
        assert_eq!(view.line_number_width, MIN_LINE_NUMBER_WIDTH);
        let view = DiffView::new(42, "owner/repo".to_string(), diff_starting_at(9997));
        assert_eq!(view.line_number_width, MIN_LINE_NUMBER_WIDTH);
    }

    #[test]
    fn test_line_number_width_grows_for_a_wider_number() {
        // The bug: `{:>4}` is a minimum, so a five-digit number took a fifth
        // cell and shifted that row's separator and content one column right.
        let view = DiffView::new(42, "owner/repo".to_string(), diff_starting_at(10_848));
        assert_eq!(view.line_number_width, 5);

        let view = DiffView::new(42, "owner/repo".to_string(), diff_starting_at(100_000));
        assert_eq!(view.line_number_width, 6);
    }

    #[test]
    fn test_line_number_width_is_taken_from_the_widest_line_in_the_diff() {
        // A diff whose first hunk is narrow and whose last is not must use the
        // wider gutter throughout, or the two hunks disagree on the column.
        let diff = format!("{}{}", diff_starting_at(12), {
            let mut second = diff_starting_at(15_610);
            second.push('\n');
            second
        });
        let view = DiffView::new(42, "owner/repo".to_string(), diff);
        assert_eq!(view.line_number_width, 5);
    }

    #[test]
    fn test_line_number_width_handles_a_diff_with_no_numbers() {
        // Meta-only output (a rename with no hunks) has no line numbers at all.
        let view = DiffView::new(
            42,
            "owner/repo".to_string(),
            "diff --git a/a.txt b/b.txt\nsimilarity index 100%\nrename from a.txt\nrename to b.txt\n"
                .to_string(),
        );
        assert_eq!(view.line_number_width, MIN_LINE_NUMBER_WIDTH);
    }

    /// A diff of a tab-indented file, as `gofmt` would produce it.
    fn tab_indented_diff() -> String {
        [
            "diff --git a/handler.go b/handler.go",
            "index 1111111..2222222 100644",
            "--- a/handler.go",
            "+++ b/handler.go",
            "@@ -1,6 +1,7 @@",
            " func handle() error {",
            " \tif err := check(); err != nil {",
            "+\t\treturn fmt.Errorf(\"check: %w\", err)",
            "-\t\treturn err",
            " \t}",
            " }",
        ]
        .join("\n")
    }

    #[test]
    fn test_diff_view_expands_tabs_so_indentation_survives() {
        let view = DiffView::new(42, "owner/repo".to_string(), tab_indented_diff());

        let content: Vec<&str> = view
            .all_lines
            .iter()
            .map(|l| l.content.as_str())
            .filter(|c| c.contains("return") || c.contains("if err"))
            .collect();

        assert_eq!(
            content,
            vec![
                " \u{20}\u{20}\u{20}\u{20}if err := check(); err != nil {",
                "+        return fmt.Errorf(\"check: %w\", err)",
                "-        return err",
            ],
            "tabs must reach the rendered content as spaces, or the file displays flush-left"
        );
        assert!(
            !view.all_lines.iter().any(|l| l.content.contains('\t')),
            "no tab may survive into a rendered line"
        );
    }

    #[test]
    fn test_diff_view_keeps_the_marker_out_of_the_tab_stops() {
        let view = DiffView::new(42, "owner/repo".to_string(), tab_indented_diff());
        let added = view
            .all_lines
            .iter()
            .find(|l| l.line_type == DiffLineType::Addition)
            .expect("an addition");

        // One marker, then a full tab stop per tab — not three spaces because
        // the marker ate a column.
        assert!(added.content.starts_with('+'));
        assert_eq!(
            added.content[1..].len() - added.content[1..].trim_start().len(),
            8,
            "two tabs of source indent must survive as two full stops"
        );
    }

    #[test]
    fn test_diff_view_expands_tabs_in_the_highlighted_spans_too() {
        // A highlighted line renders from its spans, not from `content`, so a
        // tab surviving there would leave syntax-highlighted code sitting at a
        // different indent from everything else.
        let view = DiffView::new(42, "owner/repo".to_string(), tab_indented_diff());
        let mut highlighted_lines = 0;
        for line in &view.all_lines {
            if let Some(spans) = line.syntax_spans(&Theme::default()) {
                highlighted_lines += 1;
                let text: String = spans.map(|(_, t)| t).collect();
                assert_eq!(text, line.code(), "tokens must cover the whole line");
            }
        }
        assert!(
            highlighted_lines > 0,
            "fixture produced no highlighted lines, so this proves nothing"
        );
    }

    #[test]
    fn diff_view_highlights_each_hunk_line_without_its_marker() {
        let view = DiffView::new(42, "owner/repo".to_string(), tab_indented_diff());
        let theme = Theme::default();
        let highlighted: Vec<(String, String)> = view
            .all_lines
            .iter()
            .filter_map(|line| {
                let spans = line.syntax_spans(&theme)?;
                let text = spans.map(|(_, t)| t).collect();
                Some((line.content[1..].to_string(), text))
            })
            .collect();

        assert_eq!(highlighted.len(), 6);
        for (code, text) in highlighted {
            assert_eq!(text, code);
        }
    }

    #[test]
    fn test_diff_view_file_tree_scroll_offset_default() {
        let diff = "\
diff --git a/foo.txt b/foo.txt
index 123456..789012 100644
--- a/foo.txt
+++ b/foo.txt
@@ -1,1 +1,1 @@
- old
+ new
";
        let view = DiffView::new(42, "owner/repo".to_string(), diff.to_string());
        assert_eq!(view.file_tree_scroll_offset, 0);
    }

    fn review_fixture() -> DiffView {
        let diff = "\
diff --git a/src/app.rs b/src/app.rs
index 123456..789012 100644
--- a/src/app.rs
+++ b/src/app.rs
@@ -1,1 +1,1 @@
- old
+ new
diff --git a/src/main.rs b/src/main.rs
index 123456..789012 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,1 +1,1 @@
- old
+ new
diff --git a/README.md b/README.md
index 123456..789012 100644
--- a/README.md
+++ b/README.md
@@ -1,1 +1,1 @@
- old
+ new
";
        DiffView::new(42, "owner/repo".to_string(), diff.to_string())
    }

    #[test]
    fn test_toggle_reviewed_marks_selected_file() {
        let mut view = review_fixture();
        // Tree (directories sort first): src/, src/app.rs, src/main.rs, README.md
        assert_eq!(view.visible_nodes.len(), 4);
        assert_eq!(view.review_progress(), (0, 3));

        view.selected_visible_idx = 3; // README.md
        assert_eq!(view.toggle_reviewed(), Some((1, true)));
        assert!(view.reviewed_files.contains("README.md"));
        assert_eq!(view.review_progress(), (1, 3));
        assert!(view.visible_nodes[3].is_reviewed);
        // Still listed — only the filter hides files.
        assert_eq!(view.visible_nodes.len(), 4);

        assert_eq!(view.toggle_reviewed(), Some((1, false)));
        assert!(view.reviewed_files.is_empty());
        assert!(!view.visible_nodes[3].is_reviewed);
    }

    #[test]
    fn test_toggle_reviewed_on_directory_marks_every_file_below() {
        let mut view = review_fixture();
        view.selected_visible_idx = 0; // src/
        assert!(view.visible_nodes[0].is_dir);

        assert_eq!(view.toggle_reviewed(), Some((2, true)));
        assert_eq!(view.review_progress(), (2, 3));
        // The directory reads as reviewed once all of its files are.
        assert!(view.visible_nodes[0].is_reviewed);

        // Completing it also folds it, so reopen it to reach a single file.
        view.root_node.toggle_expanded("root/src", "");
        view.rebuild_visible_nodes();

        // Unmarking one file leaves the directory pending again.
        view.selected_visible_idx = 1; // src/app.rs
        assert_eq!(view.toggle_reviewed(), Some((1, false)));
        assert!(!view.visible_nodes[0].is_reviewed);
        assert_eq!(view.review_progress(), (1, 3));
    }

    #[test]
    fn test_hide_reviewed_filters_files_and_empty_directories() {
        let mut view = review_fixture();
        view.selected_visible_idx = 0; // src/
        view.toggle_reviewed();

        assert!(view.toggle_hide_reviewed());
        // Both src files are reviewed, so the directory drops out too.
        let names: Vec<&str> = view.visible_nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["README.md"]);

        // Unfiltering brings the completed directory back — folded, since all of
        // its files are reviewed.
        assert!(!view.toggle_hide_reviewed());
        let names: Vec<&str> = view.visible_nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["src", "README.md"]);
    }

    #[test]
    fn test_hide_reviewed_keeps_directory_with_pending_files_when_collapsed() {
        let mut view = review_fixture();
        view.reviewed_files.insert("src/app.rs".to_string());
        view.collapse_all();
        view.hide_reviewed = true;
        view.rebuild_visible_nodes();

        // src/ still holds an unreviewed file, so it must stay visible even
        // though collapsing means none of its children are flattened.
        let names: Vec<&str> = view.visible_nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["src", "README.md"]);
    }

    #[test]
    fn test_completing_a_directory_folds_it() {
        let mut view = review_fixture();
        // Tree: src/, src/app.rs, src/main.rs, README.md
        view.selected_visible_idx = 1; // src/app.rs
        view.toggle_reviewed();
        // One file left pending — the directory stays open.
        assert!(view.visible_nodes[0].is_expanded);
        assert_eq!(view.visible_nodes.len(), 4);

        view.selected_visible_idx = 2; // src/main.rs
        view.toggle_reviewed();

        // src/ is complete: folded, and its files no longer clutter the tree.
        let names: Vec<&str> = view.visible_nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["src", "README.md"]);
        assert!(!view.visible_nodes[0].is_expanded);
        assert!(view.visible_nodes[0].is_reviewed);
        // The cursor follows the fold onto the directory that just completed.
        assert_eq!(view.selected_visible_idx, 0);
    }

    #[test]
    fn test_folding_cascades_through_nested_directories() {
        let diff = "\
diff --git a/a/b/c/deep.rs b/a/b/c/deep.rs
index 123456..789012 100644
--- a/a/b/c/deep.rs
+++ b/a/b/c/deep.rs
@@ -1,1 +1,1 @@
- old
+ new
diff --git a/README.md b/README.md
index 123456..789012 100644
--- a/README.md
+++ b/README.md
@@ -1,1 +1,1 @@
- old
+ new
";
        let mut view = DiffView::new(42, "owner/repo".to_string(), diff.to_string());
        assert_eq!(view.visible_nodes.len(), 5); // a, b, c, deep.rs, README.md

        view.selected_visible_idx = 3; // a/b/c/deep.rs
        view.toggle_reviewed();

        // Every ancestor is complete, so the whole branch folds into `a`.
        let names: Vec<&str> = view.visible_nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["a", "README.md"]);
        assert!(!view.visible_nodes[0].is_expanded);
    }

    #[test]
    fn test_unmarking_a_folded_directory_reopens_it() {
        let mut view = review_fixture();
        view.selected_visible_idx = 0; // src/
        view.toggle_reviewed();
        assert!(!view.visible_nodes[0].is_expanded);

        // Pressing `m` again on the folded directory unmarks it and reopens it,
        // so the files that need another pass are visible again.
        view.toggle_reviewed();
        let names: Vec<&str> = view.visible_nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["src", "app.rs", "main.rs", "README.md"]);
        assert!(view.visible_nodes[0].is_expanded);
    }

    #[test]
    fn test_reopened_reviewed_directory_stays_open_on_unrelated_marks() {
        let mut view = review_fixture();
        view.selected_visible_idx = 0; // src/
        view.toggle_reviewed();
        assert!(!view.visible_nodes[0].is_expanded);

        // The user reopens the completed directory by hand to look again.
        view.root_node.toggle_expanded("root/src", "");
        view.rebuild_visible_nodes();
        assert!(view.visible_nodes[0].is_expanded);

        // Marking an unrelated file must not re-fold it: only a change in the
        // directory's own review state moves it.
        view.selected_visible_idx = 3; // README.md
        view.toggle_reviewed();
        assert!(view.visible_nodes[0].is_expanded);
    }

    #[test]
    fn test_restore_review_state_opens_completed_directories_folded() {
        let mut view = review_fixture();
        view.restore_review_state(
            &view.marks_on_this_diff(&["src/app.rs", "src/main.rs"]),
            None,
            false,
        );

        let names: Vec<&str> = view.visible_nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["src", "README.md"]);
        assert!(!view.visible_nodes[0].is_expanded);
    }

    #[test]
    fn test_restore_review_state_drops_paths_no_longer_in_the_diff() {
        let mut view = review_fixture();
        view.restore_review_state(
            &view.marks_on_this_diff(&["src/app.rs", "deleted/elsewhere.rs"]),
            None,
            false,
        );

        assert_eq!(
            view.reviewed_files,
            ["src/app.rs".to_string()].into_iter().collect()
        );
        assert_eq!(view.review_progress(), (1, 3));
    }

    /// `review_fixture` after a push that changed README.md only.
    fn review_fixture_after_push() -> DiffView {
        let diff = review_fixture().raw_diff.replace(
            "+++ b/README.md\n@@ -1,1 +1,1 @@\n- old\n+ new",
            "+++ b/README.md\n@@ -1,1 +1,1 @@\n- old\n+ newer",
        );
        assert!(diff.contains("+ newer"));
        DiffView::new(42, "owner/repo".to_string(), diff)
    }

    fn select_file(view: &mut DiffView, path: &str) {
        view.selected_visible_idx = view
            .visible_nodes
            .iter()
            .position(|n| n.file_path.as_deref() == Some(path))
            .expect("file in tree");
    }

    fn app_with_github_client() -> App {
        App {
            gitlab_client: Some(crate::domain::client::GitlabClient {
                is_github: true,
                backend: crate::backend::create_backend(true),
                tx: None,
                page_size: 30,
                api_per_page: 30,
                show_read_notifications: false,
                opened_pipeline: None,
                project_pick: None,
            }),
            ..App::default()
        }
    }

    #[test]
    fn marks_reset_only_on_files_whose_diff_changed() {
        let mut reviewed = review_fixture();
        reviewed.restore_review_state(
            &reviewed.marks_on_this_diff(&["src/app.rs", "README.md"]),
            None,
            false,
        );
        let saved = reviewed.review_marks();

        let mut view = review_fixture_after_push();
        view.restore_review_state(&saved, None, false);

        assert_eq!(
            view.reviewed_files,
            HashSet::from(["src/app.rs".to_string()])
        );
        assert_eq!(
            view.changed_since_review,
            HashSet::from(["README.md".to_string()])
        );
        assert_eq!(view.review_progress(), (1, 3));
    }

    #[test]
    fn a_changed_mark_survives_refetches_until_the_file_is_toggled() {
        let mut reviewed = review_fixture();
        reviewed.restore_review_state(&reviewed.marks_on_this_diff(&["README.md"]), None, false);
        let saved = reviewed.review_marks();

        let mut view = review_fixture_after_push();
        view.restore_review_state(&saved, None, false);
        let resaved = view.review_marks();
        let mut refetched = review_fixture_after_push();
        refetched.restore_review_state(&resaved, None, false);
        assert!(refetched.changed_since_review.contains("README.md"));
        assert!(!refetched.reviewed_files.contains("README.md"));

        // Re-reviewing the new version records its fingerprint and clears the flag.
        select_file(&mut refetched, "README.md");
        assert_eq!(refetched.toggle_reviewed(), Some((1, true)));
        assert!(refetched.changed_since_review.is_empty());
        let mut reopened = review_fixture_after_push();
        reopened.restore_review_state(&refetched.review_marks(), None, false);
        assert!(reopened.reviewed_files.contains("README.md"));
        assert!(reopened.changed_since_review.is_empty());
    }

    #[test]
    fn fingerprints_see_tab_and_line_ending_changes_the_display_hides() {
        let diff = |added: &str| {
            DiffView::new(
                42,
                "owner/repo".to_string(),
                format!("--- a/Makefile\n+++ b/Makefile\n@@ -1,1 +1,1 @@\n-old\n{added}\n"),
            )
        };
        let fingerprint = |view: &DiffView| view.file_fingerprints["Makefile"].clone();
        let tab = diff("+\tbuild");
        let spaces = diff("+    build");
        assert_eq!(tab.all_lines[4].content, spaces.all_lines[4].content);
        assert_ne!(fingerprint(&tab), fingerprint(&spaces));

        let crlf = diff("+build\r");
        let lf = diff("+build");
        assert_eq!(crlf.all_lines[4].content, "+build");
        assert_ne!(fingerprint(&crlf), fingerprint(&lf));
    }

    #[test]
    fn server_viewed_state_replaces_local_marks() {
        let mut view = review_fixture();
        let local = view.marks_on_this_diff(&["src/main.rs"]);
        let server = PrViewedFiles {
            pull_request_id: "PR_1".to_string(),
            files: HashMap::from([
                ("src/app.rs".to_string(), FileViewedState::Viewed),
                ("src/main.rs".to_string(), FileViewedState::Unviewed),
                ("README.md".to_string(), FileViewedState::Dismissed),
                ("not/in/diff.rs".to_string(), FileViewedState::Viewed),
            ]),
        };
        view.restore_review_state(&local, Some(server), true);

        assert_eq!(
            view.reviewed_files,
            HashSet::from(["src/app.rs".to_string()])
        );
        assert_eq!(
            view.changed_since_review,
            HashSet::from(["README.md".to_string()])
        );
        // A dismissed file is unreviewed, so the reviewed filter keeps it.
        assert!(tree_shows_file(&view, "README.md"));
        assert!(!tree_shows_file(&view, "src/app.rs"));
        assert_eq!(view.pull_request_id.as_deref(), Some("PR_1"));
    }

    #[test]
    fn unsent_sync_intents_survive_closing_and_reopening_the_diff() {
        let server = || PrViewedFiles {
            pull_request_id: "PR_1".to_string(),
            files: HashMap::new(),
        };
        let mut app = app_with_github_client();
        let mut before = review_fixture();
        before.restore_review_state(&HashMap::new(), Some(server()), false);
        app.reload_viewed_sync(&mut before, SettleCount::default());
        select_file(&mut before, "README.md");
        before.toggle_reviewed();
        assert!(app.queue_viewed_sync("PR_1", &["README.md".to_string()], true));
        drop(before);

        // Reopened before the flush: the server does not have the mark yet.
        let mut after = review_fixture();
        after.restore_review_state(&HashMap::new(), Some(server()), false);
        app.reload_viewed_sync(&mut after, SettleCount::default());

        assert!(after.reviewed_files.contains("README.md"));
        let entry = app.viewed_syncs.get_mut("PR_1").unwrap();
        assert_eq!(
            entry.sync.take_changes(),
            vec![("README.md".to_string(), true)]
        );
    }

    #[test]
    fn a_mark_carried_over_a_refetch_takes_a_dismissed_file_out_of_the_changed_set() {
        let server = || PrViewedFiles {
            pull_request_id: "PR_1".to_string(),
            files: HashMap::from([("README.md".to_string(), FileViewedState::Dismissed)]),
        };
        let mut app = app_with_github_client();
        let mut before = review_fixture();
        before.restore_review_state(&HashMap::new(), Some(server()), false);
        app.reload_viewed_sync(&mut before, SettleCount::default());
        select_file(&mut before, "README.md");
        before.toggle_reviewed();
        app.queue_viewed_sync("PR_1", &["README.md".to_string()], true);

        // A mutation refetches the diff before the flush.
        let mut after = review_fixture();
        after.restore_review_state(&HashMap::new(), Some(server()), false);
        app.reload_viewed_sync(&mut after, SettleCount::default());

        assert_eq!(
            after.reviewed_files,
            HashSet::from(["README.md".to_string()])
        );
        assert!(after.changed_since_review.is_empty());

        let mut reverted = review_fixture();
        reverted.restore_review_state(&HashMap::new(), Some(server()), false);
        reverted.apply_review_corrections(&[("README.md".to_string(), false)]);
        assert_eq!(
            reverted.changed_since_review,
            HashSet::from(["README.md".to_string()]),
            "an unreviewed correction keeps the server's flag"
        );
    }

    #[test]
    fn test_marking_with_filter_on_advances_to_the_next_file() {
        let mut view = review_fixture();
        view.hide_reviewed = true;
        view.selected_visible_idx = 1; // src/app.rs
        view.toggle_reviewed();

        // app.rs vanished; the cursor keeps its slot, so the next pending file
        // slides underneath it instead of jumping back to the top.
        assert_eq!(view.selected_visible_idx, 1);
        assert_eq!(view.visible_nodes[1].name, "main.rs");
    }

    fn mr_fixture(
        iid: u64,
        state: &str,
        author: &str,
        draft: bool,
        title: &str,
    ) -> crate::domain::mr::MergeRequest {
        crate::domain::mr::MergeRequest {
            iid,
            title: title.to_string(),
            state: state.to_string(),
            labels: vec![],
            updated_at: "2026-07-29T00:00:00Z".to_string(),
            author: crate::domain::mr::Author {
                username: author.to_string(),
            },
            milestone: None,
            assignees: vec![],
            reviewers: vec![],
            target_branch: "main".to_string(),
            source_branch: "feature".to_string(),
            sha: None,
            draft,
            squash: false,
            description: None,
            head_pipeline: None,
            blocking_discussions_resolved: None,
            approval: None,
            mergeability: None,
            check_status: None,
            workflow: None,
            project_path: String::new(),
            web_url: None,
            related_issues: None,
            stack: None,
            stack_entries: None,
        }
    }

    fn mr_enabled_cols(
        cols: &[&str],
    ) -> std::collections::HashMap<Tab, std::collections::HashSet<String>> {
        let mut m = std::collections::HashMap::new();
        m.insert(
            Tab::MergeRequests,
            cols.iter().map(|c| c.to_string()).collect(),
        );
        m
    }

    /// iids in the order the MRs/PRs table lists them when grouped by `col`.
    fn sorted_iids(
        items: &[crate::domain::mr::MergeRequest],
        col: &str,
        ascending: bool,
    ) -> Vec<u64> {
        let mut app = App::default();
        app.mrs.set_items(items.to_vec());
        app.enabled_columns = mr_enabled_cols(&["ID", "State", "Author", "Status", "Title"]);
        app.group_by_column
            .insert(Tab::MergeRequests, Some(col.to_string()));
        app.group_ascending.insert(Tab::MergeRequests, ascending);
        listed_mrs(&mut app).iter().map(|m| m.iid).collect()
    }

    #[test]
    fn sorting_by_author_is_alphabetical() {
        let items = vec![
            mr_fixture(1, "opened", "zoe", false, "z"),
            mr_fixture(2, "opened", "alice", false, "a"),
            mr_fixture(3, "opened", "mallory", false, "m"),
        ];
        assert_eq!(sorted_iids(&items, "Author", true), vec![2, 3, 1]);
    }

    #[test]
    fn sorting_respects_descending_flag() {
        let items = vec![
            mr_fixture(1, "opened", "zoe", false, "z"),
            mr_fixture(2, "opened", "alice", false, "a"),
        ];
        assert_eq!(sorted_iids(&items, "Author", false), vec![1, 2]);
    }

    #[test]
    fn sorting_by_id_is_numeric_not_lexicographic() {
        // The comparator parses both sides as u64 when possible, so 9 < 10.
        let items = vec![
            mr_fixture(10, "opened", "a", false, "ten"),
            mr_fixture(9, "opened", "b", false, "nine"),
            mr_fixture(100, "opened", "c", false, "hundred"),
        ];
        assert_eq!(sorted_iids(&items, "ID", true), vec![9, 10, 100]);
    }

    #[test]
    fn sorting_by_status_uses_draft_ready_words() {
        let items = vec![
            mr_fixture(1, "opened", "a", false, "ready one"),
            mr_fixture(2, "opened", "b", true, "draft one"),
        ];
        // "Draft" < "Ready" alphabetically.
        assert_eq!(sorted_iids(&items, "Status", true), vec![2, 1]);
    }

    #[test]
    fn sorting_by_title_is_alphabetical() {
        let items = vec![
            mr_fixture(1, "opened", "a", false, "beta"),
            mr_fixture(2, "opened", "b", false, "alpha"),
        ];
        assert_eq!(sorted_iids(&items, "Title", true), vec![2, 1]);
    }

    #[test]
    fn sorting_by_state_groups_by_state_string() {
        let items = vec![
            mr_fixture(1, "opened", "a", false, "x"),
            mr_fixture(2, "closed", "b", false, "y"),
            mr_fixture(3, "merged", "c", false, "z"),
        ];
        // closed < merged < opened alphabetically.
        assert_eq!(sorted_iids(&items, "State", true), vec![2, 3, 1]);
    }

    #[test]
    fn sorting_by_unknown_column_is_stable_noop() {
        // Unrecognised columns fall through to empty strings, so all compare equal
        // and the original order is preserved.
        let items = vec![
            mr_fixture(3, "opened", "a", false, "x"),
            mr_fixture(1, "opened", "b", false, "y"),
            mr_fixture(2, "opened", "c", false, "z"),
        ];
        assert_eq!(sorted_iids(&items, "NoSuchColumn", true), vec![3, 1, 2]);
    }

    #[test]
    fn mr_columns_include_both_state_columns_on_both_hosts() {
        for kind in [BackendKind::GitLab, BackendKind::GitHub] {
            let cols = Tab::MergeRequests.columns(kind, false);
            assert!(cols.contains(&"Approval"), "missing Approval for {kind:?}");
            assert!(
                cols.contains(&"Mergeable"),
                "missing Mergeable for {kind:?}"
            );
        }
    }

    #[test]
    fn mr_default_columns_show_both_state_columns() {
        // Default-on, else the feature hides behind Tab -> configure.
        let cols = Tab::MergeRequests.default_columns(BackendKind::GitLab, false);
        assert!(cols.contains(&"Approval"));
        assert!(cols.contains(&"Mergeable"));
    }

    #[test]
    fn mr_default_columns_keep_pre_existing_defaults() {
        // Adding columns must not remove any.
        let cols = Tab::MergeRequests.default_columns(BackendKind::GitLab, false);
        for expected in ["ID", "State", "Status", "Title", "Labels"] {
            assert!(cols.contains(&expected), "lost default column {expected}");
        }
    }

    #[test]
    fn jobs_default_columns_leave_out_stage_on_github() {
        assert_eq!(
            Tab::Jobs.default_columns(BackendKind::GitLab, false),
            ["ID", "Stage", "Status", "Name", "Matrix"]
        );
        assert_eq!(
            Tab::Jobs.default_columns(BackendKind::GitHub, false),
            ["ID", "Status", "Name", "Matrix"]
        );
    }

    #[test]
    fn sorting_by_mergeable_puts_conflicts_first() {
        use crate::domain::mr_state::MergeabilityState;
        let mut conflicted = mr_fixture(1, "opened", "a", false, "conflicted");
        conflicted.mergeability = Some(MergeabilityState {
            conflicts: true,
            needs_rebase: false,
            computing: false,
        });
        let mut clean = mr_fixture(2, "opened", "b", false, "clean");
        clean.mergeability = Some(MergeabilityState {
            conflicts: false,
            needs_rebase: false,
            computing: false,
        });
        let unknown = mr_fixture(3, "opened", "c", false, "unknown");
        let items = vec![clean, unknown, conflicted];
        // conflict(0) < clean(3) < unknown(4)
        assert_eq!(sorted_iids(&items, "Mergeable", true), vec![1, 2, 3]);
    }

    // ── MR filter picker options (collect_unique_column_values) ──
    //
    // The MRs/PRs view (matching) and collect_unique_column_values (picker
    // options) both read MrColumn::filter_values, so every value that matches
    // an active filter can be selected from the picker.

    #[test]
    fn collect_unique_column_values_status_includes_unresolved_discussions_flag() {
        let mut draft_unresolved = mr_fixture(1, "opened", "a", true, "draft with unresolved");
        draft_unresolved.blocking_discussions_resolved = Some(false);
        let mut app = App::default();
        app.mrs.set_items(vec![draft_unresolved]);

        let values = app.collect_unique_column_values(Tab::MergeRequests, "Status");

        assert!(values.contains(&"DRAFT".to_string()));
        assert!(values.contains(&"UNRESOLVED".to_string()));
    }

    #[test]
    fn collect_unique_column_values_approval_offers_tone_label() {
        use crate::domain::mr_state::ApprovalState;
        let mut approved = mr_fixture(1, "opened", "a", false, "approved");
        approved.approval = Some(ApprovalState {
            approved: true,
            approvals_left: Some(0),
            approvals_required: Some(1),
            approved_by: vec!["chandler.anderson".to_string()],
            changes_requested: false,
            you_approved: true,
            awaiting_you: false,
            ..Default::default()
        });
        let mut app = App::default();
        app.mrs.set_items(vec![approved]);

        let values = app.collect_unique_column_values(Tab::MergeRequests, "Approval");

        assert!(values.contains(&"APPROVED".to_string()));
    }

    #[test]
    fn collect_unique_column_values_mergeable_offers_conflict_label() {
        use crate::domain::mr_state::MergeabilityState;
        let mut conflicted = mr_fixture(1, "opened", "a", false, "conflicted");
        conflicted.mergeability = Some(MergeabilityState {
            conflicts: true,
            needs_rebase: false,
            computing: false,
        });
        let mut app = App::default();
        app.mrs.set_items(vec![conflicted]);

        let values = app.collect_unique_column_values(Tab::MergeRequests, "Mergeable");

        assert!(values.contains(&"CONFLICT".to_string()));
    }

    #[test]
    fn collect_unique_column_values_agrees_with_mr_filter_values() {
        // The invariant that broke: every value the matching side (mr_filter_values)
        // would accept for an MR must also be offered by the picker side
        // (collect_unique_column_values), or a user can never select it.
        let mut draft_unresolved = mr_fixture(1, "opened", "a", true, "draft with unresolved");
        draft_unresolved.blocking_discussions_resolved = Some(false);
        // Give Workflow a real (non-`None`) value too, or its expected set
        // from `mr_filter_values` would be trivially empty and the parity
        // check below would pass without checking anything.
        draft_unresolved.workflow = Some(crate::domain::mr_state::WorkflowStatus::ReturnedToYou);
        let mut app = App::default();
        app.mrs.set_items(vec![draft_unresolved]);

        for col in ["Status", "Approval", "Mergeable", "Workflow"] {
            let offered = app.collect_unique_column_values(Tab::MergeRequests, col);
            let expected = mr_filter_values(&app.mrs.items()[0], col);
            for v in expected {
                assert!(
                    offered.contains(&v),
                    "column {col}: {v} matches via mr_filter_values but is not offered by collect_unique_column_values"
                );
            }
        }
    }

    #[test]
    fn column_filtering_works_for_pipelines_todos_and_issues() {
        let mut app = App::default();

        // 1. Pipelines
        let p_success = crate::domain::pipelines::Pipeline {
            id: 1,
            status: "success".to_string(),
            r#ref: "main".to_string(),
            updated_at: "".to_string(),
            name: "".to_string(),
            display_title: "".to_string(),
            event: "".to_string(),
            head_sha: "".to_string(),
            actor_login: "".to_string(),
            duration_seconds: None,
            created_at: None,
            source: None,
            project_path: String::new(),
            web_url: None,
            commit: None,
        };
        let p_failed = crate::domain::pipelines::Pipeline {
            id: 2,
            status: "failed".to_string(),
            r#ref: "main".to_string(),
            updated_at: "".to_string(),
            name: "".to_string(),
            display_title: "".to_string(),
            event: "".to_string(),
            head_sha: "".to_string(),
            actor_login: "".to_string(),
            duration_seconds: None,
            created_at: None,
            source: None,
            project_path: String::new(),
            web_url: None,
            commit: None,
        };
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![p_success, p_failed]);

        // Filter Pipelines by new display value "SUCCESS"
        app.column_filters
            .entry(Tab::Pipelines)
            .or_default()
            .insert(
                "Status".to_string(),
                ["SUCCESS".to_string()].into_iter().collect(),
            );
        let res = listed_pipelines(&mut app);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].id, 1);

        // Filter Pipelines by legacy value "success"
        app.column_filters
            .entry(Tab::Pipelines)
            .or_default()
            .insert(
                "Status".to_string(),
                ["success".to_string()].into_iter().collect(),
            );
        let res_legacy = listed_pipelines(&mut app);
        assert_eq!(res_legacy.len(), 1);
        assert_eq!(res_legacy[0].id, 1);

        // 2. Todos
        let t_unread = crate::domain::notifications::Notification {
            id: "101".to_string(),
            state: "unread".to_string(),
            project_path: "org/repo".to_string(),
            target_type: "Issue".to_string(),
            target_iid: 1,
            title: "Task 1".to_string(),
            updated_at: "".to_string(),
            ..Default::default()
        };
        let t_done = crate::domain::notifications::Notification {
            id: "102".to_string(),
            state: "done".to_string(),
            project_path: "org/repo".to_string(),
            target_type: "Issue".to_string(),
            target_iid: 2,
            title: "Task 2".to_string(),
            updated_at: "".to_string(),
            ..Default::default()
        };
        app.todos.set_items(vec![t_unread, t_done]);

        // 3. Issues
        let i_open = crate::domain::issues::Issue {
            iid: 1,
            title: "Issue 1".to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: "".to_string(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "user1".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        };
        let i_closed = crate::domain::issues::Issue {
            iid: 2,
            title: "Issue 2".to_string(),
            state: "closed".to_string(),
            labels: vec![],
            updated_at: "".to_string(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "user2".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: String::new(),
            project_path: String::new(),
            related_mrs: None,
        };
        app.issues.set_items(vec![i_open, i_closed]);

        // Filter Issues by new display value "OPEN"
        app.column_filters.entry(Tab::Issues).or_default().insert(
            "State".to_string(),
            ["OPEN".to_string()].into_iter().collect(),
        );
        let res_issues = listed_issues(&mut app);
        assert_eq!(res_issues.len(), 1);
        assert_eq!(res_issues[0].iid, 1);

        // Filter Issues by legacy value "opened"
        app.column_filters.entry(Tab::Issues).or_default().insert(
            "State".to_string(),
            ["opened".to_string()].into_iter().collect(),
        );
        let res_issues_legacy = listed_issues(&mut app);
        assert_eq!(res_issues_legacy.len(), 1);
        assert_eq!(res_issues_legacy[0].iid, 1);
    }

    #[test]
    fn workflow_column_is_offered_but_not_default() {
        for kind in [BackendKind::GitLab, BackendKind::GitHub] {
            assert!(
                Tab::MergeRequests
                    .columns(kind, false)
                    .contains(&"Workflow"),
                "Workflow must be offered for {kind:?}"
            );
        }
        // Default-off: eight default columns collapse Title at 80 cols.
        assert!(
            !Tab::MergeRequests
                .default_columns(BackendKind::GitLab, false)
                .contains(&"Workflow")
        );
    }

    #[test]
    fn workflow_sorts_in_cascade_order_not_alphabetically() {
        use crate::domain::mr_state::WorkflowStatus;
        let mut returned = mr_fixture(1, "opened", "a", false, "returned");
        returned.workflow = Some(WorkflowStatus::ReturnedToYou);
        let mut yours = mr_fixture(2, "opened", "b", false, "yours");
        yours.workflow = Some(WorkflowStatus::YourMergeRequest);
        let mut approved = mr_fixture(3, "opened", "c", false, "approved");
        approved.workflow = Some(WorkflowStatus::ApprovedByYou);
        // Alphabetically "Approved…" < "Returned…" < "Your…"; by cascade the
        // order is Returned(0), Yours(2), Approved(3).
        let items = vec![approved, yours, returned];
        assert_eq!(sorted_iids(&items, "Workflow", true), vec![1, 2, 3]);
    }

    #[test]
    fn workflow_filter_offers_the_gitlab_label() {
        use crate::domain::mr_state::WorkflowStatus;
        let mut mr = mr_fixture(1, "opened", "a", false, "x");
        mr.workflow = Some(WorkflowStatus::ReturnedToYou);
        assert_eq!(
            mr_filter_values(&mr, "Workflow"),
            vec!["Returned".to_string()]
        );
    }

    #[test]
    fn workflow_search_matches_the_label() {
        use crate::domain::mr_state::WorkflowStatus;
        let mut mr = mr_fixture(1, "opened", "a", false, "unrelated title");
        mr.workflow = Some(WorkflowStatus::ReturnedToYou);
        let items = vec![mr];
        let with = mr_enabled_cols(&["ID", "Title", "Workflow"]);
        let cols_with: std::collections::HashSet<String> =
            with.get(&Tab::MergeRequests).unwrap().clone();
        assert_eq!(
            searched_mrs(&items, "returned", &cols_with).len(),
            1,
            "search must match the Workflow label when the column is enabled"
        );
        let without = mr_enabled_cols(&["ID", "Title"]);
        let cols_without: std::collections::HashSet<String> =
            without.get(&Tab::MergeRequests).unwrap().clone();
        assert_eq!(
            searched_mrs(&items, "returned", &cols_without).len(),
            0,
            "the column gate must still apply"
        );
    }

    #[test]
    fn pipeline_metadata_columns_filter_and_offer_values() {
        let mut app = App::default();
        app.pipeline_descent.on_screen_mut().set_items(vec![
            crate::domain::pipelines::Pipeline {
                id: 1,
                status: "success".to_string(),
                r#ref: "main".to_string(),
                updated_at: String::new(),
                name: "CI".to_string(),
                display_title: "Build".to_string(),
                event: "push".to_string(),
                head_sha: "abc123".to_string(),
                actor_login: "alice".to_string(),
                duration_seconds: Some(125),
                created_at: Some("2026-01-01T00:00:00Z".to_string()),
                source: Some("push".to_string()),
                project_path: String::new(),
                web_url: None,
                commit: None,
            },
            crate::domain::pipelines::Pipeline {
                id: 2,
                status: "failed".to_string(),
                r#ref: "main".to_string(),
                updated_at: String::new(),
                name: "Deploy".to_string(),
                display_title: "Release".to_string(),
                event: "schedule".to_string(),
                head_sha: "def456".to_string(),
                actor_login: "bob".to_string(),
                duration_seconds: Some(65),
                created_at: Some("2026-01-02T00:00:00Z".to_string()),
                source: Some("schedule".to_string()),
                project_path: String::new(),
                web_url: None,
                commit: None,
            },
        ]);
        app.column_filters
            .entry(Tab::Pipelines)
            .or_default()
            .insert(
                "Actor".to_string(),
                ["alice".to_string()].into_iter().collect(),
            );

        let filtered = listed_pipelines(&mut app);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, 1);
        assert!(
            app.collect_unique_column_values(Tab::Pipelines, "Duration")
                .contains(&"2m 5s".to_string())
        );
        assert!(
            app.collect_unique_column_values(Tab::Pipelines, "Source")
                .contains(&"schedule".to_string())
        );
    }

    #[test]
    fn show_error_sets_toast_and_marks_running_command() {
        let mut app = App::default();
        app.terminal_commands
            .push(log_entry("glab mr list", "Running"));

        app.show_error("boom".to_string());

        assert_eq!(
            app.toast_notice().map(crate::notice::Notice::text),
            Some("boom")
        );
        assert_eq!(terminal_statuses(&app), ["Failed: boom"]);
    }

    #[test]
    fn show_error_prefers_cli_command_over_older_running() {
        let mut app = App::default();
        app.terminal_commands
            .push(log_entry("deferred task", "Running"));
        app.terminal_commands
            .push(log_entry("gh pr list", "Running"));

        app.show_error("boom".to_string());

        assert_eq!(terminal_statuses(&app), ["Running", "Failed: boom"]);
    }

    #[test]
    fn show_error_falls_back_to_most_recent_running_when_no_cli() {
        let mut app = App::default();
        app.terminal_commands
            .push(log_entry("deferred task", "Running"));

        app.show_error("boom".to_string());

        assert_eq!(terminal_statuses(&app), ["Failed: boom"]);
    }

    #[test]
    fn show_error_leaves_completed_commands_untouched() {
        let mut app = App::default();
        app.terminal_commands
            .push(log_entry("glab mr list", "Success"));

        app.show_error("boom".to_string());

        assert_eq!(terminal_statuses(&app), ["Success"]);
    }

    fn terminal_statuses(app: &App) -> Vec<&str> {
        app.terminal_commands
            .iter()
            .map(|cmd| cmd.status.as_str())
            .collect()
    }

    fn log_entry(command: &str, status: &str) -> TerminalCommand {
        TerminalCommand {
            timestamp: String::new(),
            command: command.to_string(),
            status: status.to_string(),
            ..Default::default()
        }
    }

    fn app_with_recording_clipboard() -> (App, std::rc::Rc<std::cell::RefCell<Option<String>>>) {
        struct RecordingClipboard(std::rc::Rc<std::cell::RefCell<Option<String>>>);

        impl ClipboardWriter for RecordingClipboard {
            fn set_text(&mut self, text: String) -> anyhow::Result<()> {
                *self.0.borrow_mut() = Some(text);
                Ok(())
            }
        }

        let copied = std::rc::Rc::new(std::cell::RefCell::new(None));
        let app = App {
            clipboard: Box::new(RecordingClipboard(copied.clone())),
            ..Default::default()
        };
        (app, copied)
    }

    #[test]
    fn search_query_filters_terminal_log_by_command_and_status() {
        let mut app = App::default();
        app.terminal_commands
            .push(log_entry("Fetch issues: glab issue list", "Success"));
        app.terminal_commands
            .push(log_entry("Fetch PRs: gh pr list", "Failed: HTTP 502"));
        app.terminal_commands
            .push(log_entry("Fetch MRs: glab mr list", "Running"));

        app.search_query = "glab".to_string();
        let commands: Vec<&str> = app
            .filtered_terminal_commands()
            .iter()
            .map(|cmd| cmd.command.as_str())
            .collect();
        assert_eq!(
            commands,
            ["Fetch issues: glab issue list", "Fetch MRs: glab mr list"]
        );

        app.search_query = "502".to_string();
        let commands: Vec<&str> = app
            .filtered_terminal_commands()
            .iter()
            .map(|cmd| cmd.command.as_str())
            .collect();
        assert_eq!(commands, ["Fetch PRs: gh pr list"]);
    }

    #[test]
    fn copy_terminal_command_copies_the_newest_command_line() {
        let (mut app, copied) = app_with_recording_clipboard();
        app.terminal_commands
            .push(log_entry("Fetch issues: glab issue list -R a/b", "Success"));
        app.terminal_commands
            .push(log_entry("Fetch MRs: glab mr list -R a/b", "Success"));

        app.copy_terminal_command().unwrap();

        assert_eq!(copied.borrow().as_deref(), Some("glab mr list -R a/b"));
    }

    #[test]
    fn copy_terminal_command_follows_scroll_within_the_filtered_log() {
        let (mut app, copied) = app_with_recording_clipboard();
        app.terminal_commands
            .push(log_entry("Fetch issues: glab issue list", "Success"));
        app.terminal_commands
            .push(log_entry("Fetch PRs: gh pr list", "Success"));
        app.terminal_commands
            .push(log_entry("Fetch MRs: glab mr list", "Success"));
        app.search_query = "glab".to_string();
        app.terminal_scroll = 1;

        app.copy_terminal_command().unwrap();

        assert_eq!(copied.borrow().as_deref(), Some("glab issue list"));
    }

    #[test]
    fn copy_terminal_command_on_an_empty_log_is_an_error() {
        let (mut app, copied) = app_with_recording_clipboard();

        assert!(app.copy_terminal_command().is_err());
        assert_eq!(*copied.borrow(), None);
    }

    fn executed_entry(command: &str, status: &str, stdout: &str, stderr: &str) -> TerminalCommand {
        let line = command.split_once(": ").map_or(command, |(_, line)| line);
        TerminalCommand {
            execution: crate::command_log::Execution {
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
                invocation: Some(Invocation::new(
                    crate::command_log::Program::Glab,
                    &line.split(' ').skip(1).collect::<Vec<_>>(),
                )),
                ..Default::default()
            },
            ..log_entry(command, status)
        }
    }

    #[test]
    fn status_filter_cycles_through_errors_and_successes_and_combines_with_search() {
        let mut app = App::default();
        app.terminal_commands
            .push(log_entry("Fetch issues: glab issue list", "Success"));
        app.terminal_commands
            .push(log_entry("Fetch PRs: gh pr list", "Failed: HTTP 502"));
        app.terminal_commands
            .push(log_entry("Fetch MRs: glab mr list", "Running"));
        app.terminal_commands
            .push(log_entry("Fetch runs: glab ci list", "Failed: HTTP 401"));
        app.terminal_scroll = 2;
        let listed = |app: &App| -> Vec<String> {
            app.filtered_terminal_commands()
                .iter()
                .map(|cmd| cmd.command.clone())
                .collect()
        };

        app.cycle_terminal_status_filter();
        assert_eq!(app.terminal_status_filter, StatusFilter::Failed);
        assert_eq!(app.terminal_scroll, 0);
        assert_eq!(
            listed(&app),
            ["Fetch PRs: gh pr list", "Fetch runs: glab ci list"]
        );

        app.search_query = "glab".to_string();
        assert_eq!(listed(&app), ["Fetch runs: glab ci list"]);

        app.search_query.clear();
        app.cycle_terminal_status_filter();
        assert_eq!(app.terminal_status_filter, StatusFilter::Succeeded);
        assert_eq!(listed(&app), ["Fetch issues: glab issue list"]);

        app.cycle_terminal_status_filter();
        assert_eq!(app.terminal_status_filter, StatusFilter::All);
        assert_eq!(listed(&app).len(), 4);
    }

    #[test]
    fn copy_terminal_output_copies_stdout_then_stderr_of_the_highlighted_entry() {
        let (mut app, copied) = app_with_recording_clipboard();
        app.terminal_commands.push(executed_entry(
            "FETCH: glab issue list",
            "Failed: exit 1",
            "[]",
            "warning: deprecated flag",
        ));

        app.copy_terminal_output().unwrap();

        assert_eq!(
            copied.borrow().as_deref(),
            Some("[]\nwarning: deprecated flag")
        );
    }

    #[test]
    fn copy_terminal_output_falls_back_to_the_failure_reason() {
        let (mut app, copied) = app_with_recording_clipboard();
        app.terminal_commands
            .push(log_entry("Creating branch: x", "Failed: branch exists"));
        app.terminal_commands
            .push(log_entry("Creating branch: y", "Success"));

        assert!(app.copy_terminal_output().is_err());
        assert_eq!(*copied.borrow(), None);

        app.terminal_scroll = 1;
        app.copy_terminal_output().unwrap();
        assert_eq!(copied.borrow().as_deref(), Some("branch exists"));
    }

    #[test]
    fn actions_follow_the_inspected_entry_while_newer_entries_arrive() {
        let (mut app, copied) = app_with_recording_clipboard();
        app.terminal_commands
            .push(executed_entry("FETCH: glab mr list", "Success", "", ""));
        app.open_terminal_inspector().unwrap();
        app.terminal_commands
            .push(executed_entry("FETCH: glab issue list", "Success", "", ""));

        app.copy_terminal_command().unwrap();
        assert_eq!(copied.borrow().as_deref(), Some("glab mr list"));

        app.terminal_inspector = None;
        app.copy_terminal_command().unwrap();
        assert_eq!(copied.borrow().as_deref(), Some("glab issue list"));
    }

    #[test]
    fn rerun_asks_for_confirmation_with_the_recorded_invocation() {
        let mut app = App::default();
        app.terminal_commands.push(executed_entry(
            "DELETE BRANCH: glab api -X DELETE projects/1/repository/branches/x",
            "Success",
            "",
            "",
        ));

        app.confirm_terminal_rerun().unwrap();

        let dialog = app.submit_dialog().cloned().expect("confirmation is open");
        let crate::app::ConfirmAction::RerunCommand(invocation) = &dialog.action else {
            panic!("expected a rerun confirmation, got {:?}", dialog.action);
        };
        assert_eq!(
            invocation.command_line(),
            "glab api -X DELETE projects/1/repository/branches/x"
        );
        assert_eq!(
            dialog.body(),
            "Run again: glab api -X DELETE projects/1/repository/branches/x"
        );
    }

    #[test]
    fn rerun_of_an_entry_without_a_recorded_call_is_refused() {
        let mut app = App::default();
        app.start_command("Creating branch: x from main".to_string());

        assert!(app.confirm_terminal_rerun().is_err());
        assert!(app.submit_dialog().is_none());
    }

    #[test]
    fn backend_log_stamps_the_running_action_and_keeps_its_call_on_its_own_row() {
        let mut app = App::default();
        app.start_command("Creating branch: x from main".to_string());
        let logged = executed_entry("CREATE BRANCH: glab api -X POST b", "Success", "{}", "");

        app.log_cli_command(logged.clone());

        let entries: Vec<&TerminalCommand> = app.terminal_commands.iter().collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].command, "Creating branch: x from main");
        assert_eq!(entries[0].status, "Success");
        assert_eq!(entries[0].execution.invocation, None);
        assert_eq!(entries[0].execution.stdout, "");
        assert_eq!(entries[1].command, logged.command);
        assert_eq!(entries[1].execution, logged.execution);
    }

    #[test]
    fn backend_log_never_settles_a_running_rerun() {
        let mut app = App::default();
        let invocation = Invocation::new(crate::command_log::Program::Gh, &["pr", "list"]);
        let rerun_row = app.start_rerun(&invocation);

        app.log_cli_command(executed_entry("FETCH: glab mr list", "Success", "", ""));

        assert_eq!(app.terminal_commands.len(), 2);
        assert_eq!(
            app.terminal_commands
                .get(rerun_row)
                .map(|cmd| cmd.status.as_str()),
            Some("Running")
        );
    }

    #[test]
    fn backend_log_never_settles_a_running_review_submission() {
        let mut app = App::default();
        let row = app.start_command(format!("{REVIEW_SUBMIT_LOG_PREFIX}MR #7"));

        app.log_cli_command(executed_entry(
            "FETCHING MR DIFF REFS: glab mr view 7 --output json -R acme/widget",
            "Success",
            "{}",
            "",
        ));

        assert_eq!(
            app.terminal_commands
                .get(row)
                .map(|cmd| cmd.status.as_str()),
            Some("Running")
        );
        assert_eq!(app.latest_running_cli_command(), None);
    }

    #[test]
    fn finished_rerun_settles_its_row_and_toasts_a_failure() {
        let mut app = App::default();
        let invocation = Invocation::new(crate::command_log::Program::Gh, &["pr", "list"]);
        let row = app.start_rerun(&invocation);
        let execution = crate::command_log::Execution {
            exit_code: Some(1),
            stderr: "HTTP 401".to_string(),
            invocation: Some(invocation),
            ..Default::default()
        };

        app.finish_rerun(row, "Failed: HTTP 401".to_string(), execution.clone());

        let entry = app.terminal_commands.get(row).expect("row is still logged");
        assert_eq!(entry.command, "Rerun: gh pr list");
        assert_eq!(entry.status, "Failed: HTTP 401");
        assert_eq!(entry.execution, execution);
        assert_eq!(
            app.toast_notice().map(crate::notice::Notice::text),
            Some("Re-run failed: HTTP 401")
        );
    }

    #[test]
    fn clearing_the_terminal_log_stops_a_running_row_from_being_settled() {
        let mut app = App::default();
        let row = app.start_command("Custom command: sleep 5".to_string());
        app.terminal_scroll = 3;

        app.clear_terminal_log();
        app.settle_command(row, &Ok(()), None);

        assert!(app.terminal_commands.is_empty());
        assert_eq!(app.terminal_scroll, 0);
    }

    #[test]
    fn pipeline_ref_is_searchable_and_filterable_by_its_displayed_text() {
        // GitLab MR pipelines carry `refs/merge-requests/<iid>/head`, but the
        // Ref cell shows "MR !<iid>". Searching or filtering by what the row
        // actually says used to match nothing, so a pipeline sitting visibly in
        // the table looked missing.
        let mut app = App::default();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![crate::domain::pipelines::Pipeline {
                id: 22598077,
                status: "running".to_string(),
                r#ref: "refs/merge-requests/2208/head".to_string(),
                updated_at: String::new(),
                name: String::new(),
                display_title: String::new(),
                event: "merge_request_event".to_string(),
                head_sha: "abc123".to_string(),
                actor_login: "alice".to_string(),
                duration_seconds: None,
                created_at: None,
                source: Some("merge_request_event".to_string()),
                project_path: String::new(),
                web_url: None,
                commit: None,
            }]);
        app.enabled_columns
            .insert(Tab::Pipelines, ["Ref".to_string()].into_iter().collect());

        for query in ["MR !2208", "2208", "merge-requests"] {
            app.search_query = query.to_string();
            assert_eq!(
                listed_pipelines(&mut app).len(),
                1,
                "search for {query:?} must find the MR pipeline"
            );
        }
        app.search_query.clear();

        // The picker offers the displayed text …
        let offered = app.collect_unique_column_values(Tab::Pipelines, "Ref");
        assert_eq!(offered, vec!["MR !2208".to_string()]);

        // … and filtering by it keeps the row.
        app.column_filters
            .entry(Tab::Pipelines)
            .or_default()
            .insert(
                "Ref".to_string(),
                ["MR !2208".to_string()].into_iter().collect(),
            );
        assert_eq!(listed_pipelines(&mut app).len(), 1);

        // A filter saved before the cell switched to `format_ref` still works.
        app.column_filters
            .entry(Tab::Pipelines)
            .or_default()
            .insert(
                "Ref".to_string(),
                ["refs/merge-requests/2208/head".to_string()]
                    .into_iter()
                    .collect(),
            );
        assert_eq!(listed_pipelines(&mut app).len(), 1);
    }

    #[test]
    fn project_column_only_available_in_group_mode() {
        let kind = BackendKind::GitLab;
        // Repository scope (is_group = false)
        assert!(!Tab::Issues.columns(kind, false).contains(&"Project"));
        assert!(!Tab::MergeRequests.columns(kind, false).contains(&"Project"));
        assert!(!Tab::Pipelines.columns(kind, false).contains(&"Project"));

        assert!(
            !Tab::Issues
                .default_columns(kind, false)
                .contains(&"Project")
        );
        assert!(
            !Tab::MergeRequests
                .default_columns(kind, false)
                .contains(&"Project")
        );
        assert!(
            !Tab::Pipelines
                .default_columns(kind, false)
                .contains(&"Project")
        );

        let mut app = App {
            scope: crate::scope::Scope::Repository("group/repo".to_string()),
            ..App::default()
        };
        assert!(!app.is_column_visible(Tab::Issues, "Project"));
        assert!(!app.is_column_visible(Tab::MergeRequests, "Project"));

        // Group scope (is_group = true)
        assert!(Tab::Issues.columns(kind, true).contains(&"Project"));
        assert!(Tab::MergeRequests.columns(kind, true).contains(&"Project"));
        assert!(Tab::Pipelines.columns(kind, true).contains(&"Project"));

        assert!(Tab::Issues.default_columns(kind, true).contains(&"Project"));
        assert!(
            Tab::MergeRequests
                .default_columns(kind, true)
                .contains(&"Project")
        );
        assert!(
            Tab::Pipelines
                .default_columns(kind, true)
                .contains(&"Project")
        );

        app.scope = crate::scope::Scope::Group("group".to_string());
        app.reset_on_scope_change();
        assert!(app.is_column_visible(Tab::Issues, "Project"));
        assert!(app.is_column_visible(Tab::MergeRequests, "Project"));
    }

    #[test]
    fn project_column_value_filtering_works() {
        let mut app = App {
            scope: crate::scope::Scope::Group("group".to_string()),
            ..App::default()
        };
        app.reset_on_scope_change();

        let mut issue1 = mr_fixture(1, "opened", "a", false, "Issue 1");
        issue1.project_path = "group/repo-a".to_string();

        let mut issue2 = mr_fixture(2, "opened", "b", false, "Issue 2");
        issue2.project_path = "group/repo-b".to_string();

        app.mrs.set_items(vec![issue1, issue2]);

        // Unique values collected for Project column
        let values = app.collect_unique_column_values(Tab::MergeRequests, "Project");
        assert_eq!(
            values,
            vec!["group/repo-a".to_string(), "group/repo-b".to_string()]
        );

        // Filter by repo-a
        app.set_column_filter(
            Tab::MergeRequests,
            "Project",
            ["group/repo-a".to_string()].into_iter().collect(),
        );
        let filtered = listed_mrs(&mut app);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].project_path, "group/repo-a");
    }

    #[test]
    fn bulk_merge_items_name_their_project_in_group_scope() {
        let mut app = App {
            scope: crate::scope::Scope::Group("acme".to_string()),
            ..App::default()
        };
        let mut in_a = mr_fixture(12, "opened", "a", false, "Fix A");
        in_a.project_path = "acme/a".to_string();
        let mut in_b = mr_fixture(12, "opened", "b", false, "Fix B");
        in_b.project_path = "acme/b".to_string();
        app.mrs.set_items(vec![in_a, in_b]);
        let items = vec![
            ("acme/a".to_string(), 12),
            ("acme/b".to_string(), 12),
            ("acme/c".to_string(), 7),
        ];

        let dialog = SubmitDialog::build(ConfirmAction::BulkMergeMrs(items), &app);
        let labels: Vec<&str> = dialog
            .form
            .groups()
            .iter()
            .find_map(|group| match &group.kind {
                GroupKind::ItemList(list) => Some(&list.entries),
                _ => None,
            })
            .map(|entries| entries.iter().map(|e| e.label.as_str()).collect())
            .unwrap_or_default();
        assert_eq!(labels, ["acme/a!12: Fix A", "acme/b!12: Fix B", "acme/c!7"]);
    }

    #[test]
    fn project_column_issue_value_filtering_works() {
        let mut app = App {
            scope: crate::scope::Scope::Group("group".to_string()),
            ..App::default()
        };
        app.reset_on_scope_change();

        let issue1 = crate::domain::issues::Issue {
            iid: 1,
            title: "Issue 1".to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: "now".to_string(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "a".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: "".to_string(),
            project_path: "group/repo-a".to_string(),
            related_mrs: None,
        };

        let issue2 = crate::domain::issues::Issue {
            iid: 2,
            title: "Issue 2".to_string(),
            state: "opened".to_string(),
            labels: vec![],
            updated_at: "now".to_string(),
            created_at: None,
            closed_at: None,
            author: crate::domain::issues::Author {
                username: "b".to_string(),
            },
            milestone: None,
            assignees: vec![],
            description: None,
            due_date: None,
            web_url: "".to_string(),
            project_path: "group/repo-b".to_string(),
            related_mrs: None,
        };

        app.issues.set_items(vec![issue1, issue2]);

        let values = app.collect_unique_column_values(Tab::Issues, "Project");
        assert_eq!(
            values,
            vec!["group/repo-a".to_string(), "group/repo-b".to_string()]
        );

        app.set_column_filter(
            Tab::Issues,
            "Project",
            ["group/repo-a".to_string()].into_iter().collect(),
        );
        let filtered = listed_issues(&mut app);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].project_path, "group/repo-a");
    }

    // ── Value-filter reset (#510) ────────────────────────────────────────
    //
    // Reproduces the bug where opening a column's value picker, unchecking
    // every value, and pressing Enter silently re-applied the focused value
    // instead of clearing the filter — leaving the user no in-UI way to
    // reset a filter once it was applied. These tests drive the same
    // `apply_column_filter_picker` helper that `src/main.rs` calls on the
    // picker's Enter key, so a regression in either layer fails the test.

    #[test]
    fn picker_empty_selection_clears_existing_filter() {
        let mut app = App {
            scope: crate::scope::Scope::Group("group".to_string()),
            ..App::default()
        };
        app.reset_on_scope_change();

        let mut issue1 = mr_fixture(1, "opened", "a", false, "Issue 1");
        issue1.project_path = "group/repo-a".to_string();
        let mut issue2 = mr_fixture(2, "opened", "b", false, "Issue 2");
        issue2.project_path = "group/repo-b".to_string();
        app.mrs.set_items(vec![issue1, issue2]);

        // Seed an active filter (the picker would re-open with this as
        // `selected_items`).
        app.set_column_filter(
            Tab::MergeRequests,
            "Project",
            ["group/repo-a".to_string()].into_iter().collect(),
        );
        assert_eq!(listed_mrs(&mut app).len(), 1);
        assert!(app.has_column_filter(Tab::MergeRequests, "Project"));

        // Drive the same code path the picker Enter key triggers in
        // `src/main.rs` (now factored through `apply_column_filter_picker`).
        app.apply_column_filter_picker(
            Tab::MergeRequests,
            "Project".to_string(),
            std::collections::HashSet::new(),
            Default::default(),
        );

        assert!(
            !app.has_column_filter(Tab::MergeRequests, "Project"),
            "filter for Project column should be cleared after picker reset"
        );
        let filtered = listed_mrs(&mut app);
        assert_eq!(
            filtered.len(),
            2,
            "clearing the filter must restore every row"
        );
        let projects: std::collections::BTreeSet<&str> =
            filtered.iter().map(|m| m.project_path.as_str()).collect();
        assert!(projects.contains("group/repo-a"));
        assert!(projects.contains("group/repo-b"));
    }

    #[test]
    fn picker_non_empty_selection_preserves_set_behavior() {
        let mut app = App {
            scope: crate::scope::Scope::Group("group".to_string()),
            ..App::default()
        };
        app.reset_on_scope_change();

        let mut issue1 = mr_fixture(1, "opened", "a", false, "Issue 1");
        issue1.project_path = "group/repo-a".to_string();
        let mut issue2 = mr_fixture(2, "opened", "b", false, "Issue 2");
        issue2.project_path = "group/repo-b".to_string();
        app.mrs.set_items(vec![issue1, issue2]);

        // Reopen the picker for `Project`, keep `repo-a` selected, confirm.
        let mut selected = std::collections::HashSet::new();
        selected.insert("group/repo-a".to_string());
        app.apply_column_filter_picker(
            Tab::MergeRequests,
            "Project".to_string(),
            selected,
            Default::default(),
        );

        assert!(app.has_column_filter(Tab::MergeRequests, "Project"));
        let filtered = listed_mrs(&mut app);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].project_path, "group/repo-a");
    }

    #[test]
    fn reset_drops_state_for_github_style_pipeline_status() {
        let mut app = App::default();

        let p_success = crate::domain::pipelines::Pipeline {
            id: 1,
            status: "success".to_string(),
            r#ref: "main".to_string(),
            updated_at: "".to_string(),
            name: "".to_string(),
            display_title: "".to_string(),
            event: "".to_string(),
            head_sha: "".to_string(),
            actor_login: "".to_string(),
            duration_seconds: None,
            created_at: None,
            source: None,
            project_path: "owner/repo".to_string(),
            web_url: Some(String::new()),
            commit: None,
        };
        let p_failed = crate::domain::pipelines::Pipeline {
            id: 2,
            status: "failed".to_string(),
            ..p_success.clone()
        };
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![p_success, p_failed]);

        // Seed a Status = SUCCESS filter via the picker helper, narrowing
        // the table to the success row.
        let mut selected = std::collections::HashSet::new();
        selected.insert("SUCCESS".to_string());
        app.apply_column_filter_picker(
            Tab::Pipelines,
            "Status".to_string(),
            selected,
            Default::default(),
        );
        assert_eq!(listed_pipelines(&mut app).len(), 1);

        // Empty-selection reset — `ListTab` skips a column filter with an
        // empty set, so removing the entry (not inserting an empty set)
        // is what restores every row.
        app.apply_column_filter_picker(
            Tab::Pipelines,
            "Status".to_string(),
            std::collections::HashSet::new(),
            Default::default(),
        );

        assert!(!app.has_column_filter(Tab::Pipelines, "Status"));
        assert_eq!(
            listed_pipelines(&mut app).len(),
            2,
            "removing the filter must restore every row"
        );
    }

    fn pipeline_with_status(id: u64, status: &str) -> crate::domain::pipelines::Pipeline {
        serde_json::from_value(serde_json::json!({
            "id": id, "status": status, "ref": "main", "updated_at": "",
            "web_url": format!("https://gitlab.example.com/acme/app/-/pipelines/{id}")
        }))
        .expect("pipeline json")
    }

    fn visible_pipeline_ids(app: &mut App) -> Vec<u64> {
        listed_pipelines(app).iter().map(|p| p.id).collect()
    }

    #[test]
    fn status_filter_cycles_running_failed_success_then_all() {
        let mut app = App::default();
        app.pipeline_descent.on_screen_mut().set_items(vec![
            pipeline_with_status(1, "running"),
            pipeline_with_status(2, "failed"),
            pipeline_with_status(3, "success"),
            pipeline_with_status(4, "canceled"),
        ]);

        let mut steps = Vec::new();
        for _ in 0..4 {
            let shown = app.cycle_pipeline_status_filter();
            steps.push((shown, visible_pipeline_ids(&mut app)));
        }

        assert_eq!(
            steps,
            vec![
                (Some("RUNNING"), vec![1]),
                (Some("FAILED"), vec![2]),
                (Some("SUCCESS"), vec![3]),
                (None, vec![1, 2, 3, 4]),
            ]
        );
    }

    #[test]
    fn status_filter_cycle_restarts_from_a_picker_filter_it_does_not_step_through() {
        let mut app = App::default();
        app.pipeline_descent.on_screen_mut().set_items(vec![
            pipeline_with_status(1, "running"),
            pipeline_with_status(2, "canceled"),
        ]);
        app.set_column_filter(
            Tab::Pipelines,
            "Status",
            std::collections::HashSet::from(["CANCEL".to_string()]),
        );

        assert_eq!(app.cycle_pipeline_status_filter(), Some("RUNNING"));
        assert_eq!(visible_pipeline_ids(&mut app), vec![1]);
    }

    #[test]
    fn pipeline_url_and_id_are_copied_from_the_highlighted_row() {
        struct RecordingClipboard(std::rc::Rc<std::cell::RefCell<Vec<String>>>);
        impl ClipboardWriter for RecordingClipboard {
            fn set_text(&mut self, text: String) -> anyhow::Result<()> {
                self.0.borrow_mut().push(text);
                Ok(())
            }
        }
        let copied = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut app = App {
            clipboard: Box::new(RecordingClipboard(copied.clone())),
            ..App::default()
        };
        app.pipeline_descent.on_screen_mut().set_items(vec![
            pipeline_with_status(41, "success"),
            {
                let mut no_url = pipeline_with_status(42, "failed");
                no_url.web_url = None;
                no_url
            },
        ]);
        let id = app.pipeline_descent.on_screen().items()[0].id();
        app.pipeline_descent.on_screen_mut().select(&id);

        app.copy_selected_pipeline_url().unwrap();
        app.copy_selected_pipeline_id().unwrap();
        let id = app.pipeline_descent.on_screen().items()[1].id();
        app.pipeline_descent.on_screen_mut().select(&id);
        let missing_url = app.copy_selected_pipeline_url().unwrap_err();

        assert_eq!(
            *copied.borrow(),
            vec![
                "https://gitlab.example.com/acme/app/-/pipelines/41".to_string(),
                "#41".to_string(),
            ]
        );
        assert_eq!(
            missing_url.to_string(),
            "Pipeline URL unavailable; refresh the Pipelines tab"
        );
    }

    #[test]
    fn visual_select_mode_range_and_shrink() {
        let mut app = App {
            active_tab: Tab::Issues,
            ..App::default()
        };
        app.issues.set_items(
            (1..=20)
                .map(|i| crate::domain::issues::Issue {
                    iid: i,
                    title: format!("Issue {i}"),
                    state: "opened".to_string(),
                    labels: vec![],
                    updated_at: "now".to_string(),
                    created_at: None,
                    closed_at: None,
                    author: crate::domain::issues::Author {
                        username: "alice".to_string(),
                    },
                    milestone: None,
                    assignees: vec![],
                    description: None,
                    due_date: None,
                    web_url: "".to_string(),
                    project_path: "owner/repo".to_string(),
                    related_mrs: None,
                })
                .collect(),
        );
        app.refresh_list_view(Tab::Issues);

        // Enter select mode anchored at index 0
        app.toggle_select_mode();
        assert!(app.select_mode);
        assert_eq!(app.issues.visual_range(), Some(0..=0));
        assert_eq!(app.selected_issues.len(), 1);
        assert!(app.selected_issues.contains(&("owner/repo".to_string(), 1)));

        // Scroll down 10 lines (to index 10)
        for _ in 0..10 {
            app.issues.next();
            app.update_visual_selection();
        }
        assert_eq!(app.issues.cursor_pos(), Some(10));
        // Items 0..=10 (11 total) are selected
        assert_eq!(app.selected_issues.len(), 11);
        for i in 1..=11 {
            assert!(app.selected_issues.contains(&("owner/repo".to_string(), i)));
        }

        // Scroll back 3 lines (to index 7)
        for _ in 0..3 {
            app.issues.previous();
            app.update_visual_selection();
        }
        assert_eq!(app.issues.cursor_pos(), Some(7));
        // Only items 0..=7 (8 total) remain selected
        assert_eq!(app.selected_issues.len(), 8);
        for i in 1..=8 {
            assert!(app.selected_issues.contains(&("owner/repo".to_string(), i)));
        }
        assert!(!app.selected_issues.contains(&("owner/repo".to_string(), 9)));
        assert!(
            !app.selected_issues
                .contains(&("owner/repo".to_string(), 10))
        );
        assert!(
            !app.selected_issues
                .contains(&("owner/repo".to_string(), 11))
        );

        // Exit select mode
        app.toggle_select_mode();
        assert!(!app.select_mode);
    }

    #[test]
    fn visual_selection_keeps_its_anchor_row_when_the_sort_reverses() {
        let mut app = App {
            active_tab: Tab::MergeRequests,
            ..App::default()
        };
        let mr = |iid: u64, title: &str| -> crate::domain::mr::MergeRequest {
            serde_json::from_value(serde_json::json!({
                "iid": iid, "title": title, "state": "opened", "updated_at": "",
                "author": { "username": "u" }, "target_branch": "main", "draft": false,
                "project_path": "owner/repo"
            }))
            .expect("merge request fixture")
        };
        app.mrs.set_items(vec![mr(1, "A"), mr(2, "B"), mr(3, "C")]);
        app.group_by_column
            .insert(Tab::MergeRequests, Some("Title".to_string()));
        app.group_ascending.insert(Tab::MergeRequests, true);
        app.refresh_list_view(Tab::MergeRequests);
        app.toggle_select_mode();

        app.group_ascending.insert(Tab::MergeRequests, false);
        app.refresh_list_view(Tab::MergeRequests);
        app.mrs.previous();
        app.update_visual_selection();

        let selected: HashSet<u64> = app.selected_mrs.iter().map(|(_, iid)| *iid).collect();
        assert_eq!(selected, HashSet::from([1, 2]));
    }

    #[test]
    fn visual_selection_keeps_its_anchor_row_through_a_search_that_matches_nothing() {
        let mut app = App {
            active_tab: Tab::MergeRequests,
            ..App::default()
        };
        let mr = |iid: u64, title: &str| -> crate::domain::mr::MergeRequest {
            serde_json::from_value(serde_json::json!({
                "iid": iid, "title": title, "state": "opened", "updated_at": "",
                "author": { "username": "u" }, "target_branch": "main", "draft": false,
                "project_path": "owner/repo"
            }))
            .expect("merge request fixture")
        };
        app.mrs.set_items(vec![mr(1, "A"), mr(2, "B")]);
        app.refresh_list_view(Tab::MergeRequests);
        app.toggle_select_mode();

        app.search_query = "zzz".to_string();
        app.refresh_list_view(Tab::MergeRequests);
        app.search_query.clear();
        app.refresh_list_view(Tab::MergeRequests);
        app.mrs.next();
        app.update_visual_selection();

        let selected: HashSet<u64> = app.selected_mrs.iter().map(|(_, iid)| *iid).collect();
        assert_eq!(selected, HashSet::from([1, 2]));
    }

    #[test]
    fn visual_selection_starts_at_the_cursor_when_a_filter_hides_its_anchor_row() {
        let mut app = App {
            active_tab: Tab::MergeRequests,
            ..App::default()
        };
        let mr = |iid: u64, title: &str| -> crate::domain::mr::MergeRequest {
            serde_json::from_value(serde_json::json!({
                "iid": iid, "title": title, "state": "opened", "updated_at": "",
                "author": { "username": "u" }, "target_branch": "main", "draft": false,
                "project_path": "owner/repo"
            }))
            .expect("merge request fixture")
        };
        app.mrs
            .set_items(vec![mr(1, "A"), mr(2, "B"), mr(3, "C"), mr(4, "D")]);
        app.group_by_column
            .insert(Tab::MergeRequests, Some("Title".to_string()));
        app.group_ascending.insert(Tab::MergeRequests, true);
        app.refresh_list_view(Tab::MergeRequests);
        app.toggle_select_mode();
        app.mrs.next();
        app.mrs.next();
        app.update_visual_selection();

        app.column_filters
            .entry(Tab::MergeRequests)
            .or_default()
            .insert(
                "Title".to_string(),
                HashSet::from(["B".to_string(), "C".to_string(), "D".to_string()]),
            );
        app.refresh_list_view(Tab::MergeRequests);
        app.mrs.next();
        app.update_visual_selection();

        let selected: HashSet<u64> = app.selected_mrs.iter().map(|(_, iid)| *iid).collect();
        assert_eq!(selected, HashSet::from([3, 4]));
    }

    #[test]
    fn visual_select_mode_pipelines_and_jobs() {
        let mut app = App {
            active_tab: Tab::Pipelines,
            ..App::default()
        };
        app.pipeline_descent.on_screen_mut().set_items(
            (100..110)
                .map(|id| crate::domain::pipelines::Pipeline {
                    id,
                    status: "success".to_string(),
                    r#ref: "main".to_string(),
                    updated_at: "now".to_string(),
                    name: "CI".to_string(),
                    display_title: "build".to_string(),
                    event: "push".to_string(),
                    head_sha: "123".to_string(),
                    actor_login: "user".to_string(),
                    duration_seconds: None,
                    created_at: None,
                    source: None,
                    project_path: "owner/repo".to_string(),
                    web_url: None,
                    commit: None,
                })
                .collect(),
        );
        let id = app.pipeline_descent.on_screen().items()[2].id();
        app.pipeline_descent.on_screen_mut().select(&id);
        app.sync_list_views();

        // Start visual select mode on Pipelines tab at index 2
        app.toggle_select_mode();
        assert!(app.select_mode);
        assert_eq!(
            app.pipeline_descent.on_screen_mut().visual_range(),
            Some(2..=2)
        );
        assert_eq!(app.selected_pipelines.len(), 1);
        assert!(app.selected_pipelines.contains(&102));

        // Scroll down 3 lines to index 5
        for _ in 0..3 {
            app.pipeline_descent.on_screen_mut().next();
            app.update_visual_selection();
        }
        assert_eq!(app.pipeline_descent.on_screen().cursor_pos(), Some(5));
        assert_eq!(app.selected_pipelines.len(), 4); // indices 2, 3, 4, 5
        assert!(app.selected_pipelines.contains(&102));
        assert!(app.selected_pipelines.contains(&103));
        assert!(app.selected_pipelines.contains(&104));
        assert!(app.selected_pipelines.contains(&105));

        // Scroll up 1 line to index 4
        app.pipeline_descent.on_screen_mut().previous();
        app.update_visual_selection();
        assert_eq!(app.pipeline_descent.on_screen().cursor_pos(), Some(4));
        assert_eq!(app.selected_pipelines.len(), 3); // indices 2, 3, 4
        assert!(!app.selected_pipelines.contains(&105));
    }

    fn typed(c: char) -> crossterm::event::KeyEvent {
        let modifiers = if c.is_uppercase() {
            crossterm::event::KeyModifiers::SHIFT
        } else {
            crossterm::event::KeyModifiers::NONE
        };
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char(c), modifiers)
    }

    fn resolved(app: &mut App) -> Vec<crate::keybinding::KeyPress> {
        std::iter::from_fn(|| app.key_buffer.pop_ready()).collect()
    }

    #[test]
    fn sequence_bound_in_any_table_resolves_after_apply_config() {
        let mut app = App::default();
        app.config
            .keybindings
            .set(crate::keymap::Action::GlobalNextTab, &["zz"]);
        app.config
            .keybindings
            .set(crate::keymap::Action::TerminalClearLog, &["cc"]);
        app.apply_config();

        app.receive_key(typed('z'));
        assert_eq!(resolved(&mut app), vec![]);
        app.receive_key(typed('z'));
        app.receive_key(typed('c'));
        app.receive_key(typed('c'));

        assert_eq!(
            resolved(&mut app),
            vec![
                crate::keybinding::KeyPress::Sequence("zz".to_string()),
                crate::keybinding::KeyPress::Sequence("cc".to_string()),
            ]
        );
    }

    #[test]
    fn key_typed_into_a_text_field_never_waits_for_a_sequence() {
        let mut app = App::default();
        app.config
            .keybindings
            .set(crate::keymap::Action::GlobalNextTab, &["zz"]);
        app.apply_config();
        app.is_typing_search = true;

        app.receive_key(typed('z'));

        assert_eq!(
            resolved(&mut app),
            vec![crate::keybinding::KeyPress::Key(typed('z'))]
        );
    }

    #[test]
    fn function_key_binding_does_not_hold_back_its_letter() {
        let mut app = App::default();
        app.config
            .keybindings
            .set(crate::keymap::Action::GlobalScrollTop, &["F1"]);
        app.apply_config();

        app.receive_key(typed('F'));

        assert_eq!(
            resolved(&mut app),
            vec![crate::keybinding::KeyPress::Key(typed('F'))]
        );
    }

    #[test]
    fn ctrl_c_quits_while_a_sequence_is_waiting() {
        let mut app = App::default();
        app.config
            .keybindings
            .set(crate::keymap::Action::GlobalScrollTop, &["gg"]);
        app.apply_config();
        let ctrl_c = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('c'),
            crossterm::event::KeyModifiers::CONTROL,
        );

        app.receive_key(typed('g'));
        app.receive_key(ctrl_c);

        assert_eq!(
            resolved(&mut app),
            vec![crate::keybinding::KeyPress::Key(ctrl_c)]
        );
    }

    #[test]
    fn remapped_force_quit_quits_while_a_sequence_is_waiting() {
        let mut app = App::default();
        app.config
            .keybindings
            .set(crate::keymap::Action::GlobalScrollTop, &["gg"]);
        app.config
            .keybindings
            .set(crate::keymap::Action::GlobalForceQuit, &["Ctrl+q"]);
        app.apply_config();
        let ctrl_q = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('q'),
            crossterm::event::KeyModifiers::CONTROL,
        );

        app.receive_key(typed('g'));
        app.receive_key(ctrl_q);

        assert_eq!(
            resolved(&mut app),
            vec![crate::keybinding::KeyPress::Key(ctrl_q)]
        );
    }

    #[test]
    fn an_unknown_keybinding_entry_is_logged_and_keeps_the_rest_of_the_config() {
        let mut app = App {
            config: toml::from_str(
                "theme_preset = \"nord\"\n[keybindings]\nquit = \"x\"\n[keybindings.issues]\nfoo = 3\n",
            )
            .expect("config with stray keybinding entries parses"),
            ..App::default()
        };

        let problems = app.load_keybindings();
        app.report_config_problems(problems);

        assert_eq!(app.config.theme_preset.as_deref(), Some("nord"));
        let logged: Vec<(&str, &str)> = app
            .terminal_commands
            .iter()
            .map(|entry| (entry.command.as_str(), entry.status.as_str()))
            .collect();
        assert_eq!(
            logged,
            [
                (
                    "Keybinding: keybindings.issues.foo",
                    "Failed: not an action glab-tui knows, ignored"
                ),
                (
                    "Keybinding: keybindings.quit",
                    "Failed: not a keybinding table glab-tui knows, ignored"
                ),
            ]
        );
    }

    #[test]
    fn keybinding_and_tab_name_problems_share_one_toast() {
        let mut app = App {
            config: toml::from_str("[keybindings]\nquit = \"x\"\n")
                .expect("config with a stray keybinding entry parses"),
            ..App::default()
        };
        app.config.layout.problems = vec![ConfigProblem {
            binding: "tabs: \"pipeline\"".to_string(),
            problem: "no tab has this name, so it was left out".to_string(),
        }];

        let problems = app.load_keybindings();
        app.report_config_problems(problems);

        let logged: Vec<&str> = app
            .terminal_commands
            .iter()
            .map(|entry| entry.command.as_str())
            .collect();
        assert_eq!(
            logged,
            ["Keybinding: keybindings.quit", "Layout: tabs: \"pipeline\""]
        );
        assert_eq!(
            app.toast_notice().map(|notice| notice.text()),
            Some("2 config problem(s); see the Terminal tab")
        );
    }

    #[test]
    fn apply_config_keeps_color_overrides_on_top_of_a_picked_preset() {
        let mut app = App::default();
        app.config.theme = toml::from_str(r##"bg = "#123456""##).unwrap();
        app.config.theme_preset = Some("nord".to_string());

        app.apply_config();

        let nord = Theme::preset("nord").unwrap();
        assert_eq!(app.theme.bg, ratatui::style::Color::Rgb(0x12, 0x34, 0x56));
        assert_eq!(app.theme.border, nord.border);
        assert_ne!(nord.bg, app.theme.bg);
    }

    fn app_with_theme_picker_open_on(preset: &str) -> App {
        let mut app = App::default();
        app.config.theme_preset = Some(preset.to_string());
        app.apply_config();
        app.open_theme_picker();
        app
    }

    fn highlight_theme(app: &mut App, preset: &str) {
        let selector = app.selector_mut().expect("theme picker is open");
        selector.cursor_idx = selector
            .get_filtered_items()
            .iter()
            .position(|item| item == preset)
            .expect("preset is listed");
    }

    #[test]
    fn theme_picker_previews_the_highlighted_preset_until_it_closes() {
        let mut app = app_with_theme_picker_open_on("nord");
        let nord = Theme::preset("nord").unwrap();

        assert_eq!(
            app.selector().and_then(Selector::highlighted_theme),
            Some("nord".to_string())
        );

        highlight_theme(&mut app, "dracula");
        app.sync_theme_preview();
        assert_eq!(app.theme, Theme::preset("dracula").unwrap());
        assert_eq!(app.config.theme_preset.as_deref(), Some("nord"));

        app.close_selector();
        app.sync_theme_preview();
        assert_eq!(app.theme, nord);
        assert_eq!(app.theme_preview, None);
    }

    #[test]
    fn theme_picker_previews_auto_with_the_reported_appearance() {
        let mut app = app_with_theme_picker_open_on("nord");
        app.config.theme_light = "solarized-light".to_string();
        app.terminal_appearance = Some(crate::config::Appearance::Light);

        highlight_theme(&mut app, crate::config::AUTO_THEME_PRESET);
        app.sync_theme_preview();

        assert_eq!(app.theme, Theme::preset("solarized-light").unwrap());
    }

    #[test]
    fn theme_picker_search_row_keeps_the_configured_theme() {
        let mut app = app_with_theme_picker_open_on("nord");
        highlight_theme(&mut app, "dracula");
        app.sync_theme_preview();

        let selector = app.selector_mut().unwrap();
        selector.search_query = "no-such-theme".to_string();
        selector.cursor_idx = 0;
        app.sync_theme_preview();

        assert_eq!(app.theme, Theme::preset("nord").unwrap());
    }

    #[test]
    fn tab_list_orders_the_tab_keys_and_skips_hidden_tabs() {
        let mut app = App::default();
        app.config.layout = toml::from_str(r#"tabs = ["mrs", "issues", "todos"]"#).unwrap();
        app.active_tab = Tab::MergeRequests;

        assert_eq!(
            app.available_tabs(),
            vec![Tab::MergeRequests, Tab::Issues, Tab::Todos]
        );
        app.next_tab();
        assert_eq!(app.active_tab, Tab::Issues);
        app.next_tab();
        assert_eq!(app.active_tab, Tab::Todos);
        app.next_tab();
        assert_eq!(app.active_tab, Tab::MergeRequests);
        app.previous_tab();
        assert_eq!(app.active_tab, Tab::Todos);
    }

    #[test]
    fn a_hidden_active_tab_moves_to_the_first_shown_tab() {
        let mut app = App::default();
        app.config.layout.tabs = Some(vec![Tab::Pipelines, Tab::Todos]);

        app.land_on_available_tab();

        assert_eq!(app.active_tab, Tab::Pipelines);
    }

    #[test]
    fn switching_tabs_and_back_restores_each_tabs_preview() {
        let mut app = App {
            active_tab: Tab::Issues,
            detail_visible: true,
            ..App::default()
        };

        app.next_tab();
        assert!(!app.detail_visible, "MRs never opened its preview");
        app.previous_tab();
        assert!(app.detail_visible, "Issues keeps its open preview");

        app.detail_visible = false;
        app.next_tab();
        app.detail_visible = true;
        app.previous_tab();
        assert!(!app.detail_visible);
        app.next_tab();
        assert!(app.detail_visible);
    }

    #[test]
    fn next_tab_from_a_hidden_tab_lands_on_the_first_shown_tab() {
        let mut app = App::default();
        app.config.layout.tabs = Some(vec![Tab::MergeRequests, Tab::Issues, Tab::Todos]);
        app.set_active_tab(Tab::Jobs);

        app.next_tab();
        assert_eq!(app.active_tab, Tab::MergeRequests);
    }

    #[test]
    fn reordered_columns_save_and_reload_in_the_same_order() {
        let mut app = App::default();
        app.enabled_columns.insert(
            Tab::Issues,
            ["ID", "State", "Title"]
                .map(String::from)
                .into_iter()
                .collect(),
        );
        assert!(app.move_column(Tab::Issues, "Title", false));
        assert!(app.move_column(Tab::Issues, "Title", false));

        let saved = app.saved_columns(Tab::Issues).unwrap();
        assert_eq!(saved, ["Title", "ID", "State"].map(String::from));

        let mut reloaded = App::default();
        reloaded.config.issues.columns = Some(saved);
        reloaded.apply_config();
        assert_eq!(
            reloaded.saved_columns(Tab::Issues).unwrap(),
            ["Title", "ID", "State"].map(String::from)
        );
        assert_eq!(
            &reloaded.ordered_columns(Tab::Issues)[..3],
            ["Title", "ID", "State"]
        );
        assert_eq!(reloaded.column_permutation(Tab::Issues), vec![2, 0, 1]);
    }

    #[test]
    fn a_sorted_column_list_saved_by_an_older_version_keeps_the_built_in_order() {
        let mut app = App::default();
        app.config.issues.columns = Some(["Author", "ID", "Title"].map(String::from).to_vec());
        app.apply_config();

        assert_eq!(app.column_permutation(Tab::Issues), vec![0, 1, 2]);
        assert_eq!(
            app.saved_columns(Tab::Issues).unwrap(),
            ["Author", "ID", "Title"].map(String::from)
        );
    }

    #[test]
    fn saving_a_tab_never_reordered_keeps_the_built_in_order_after_a_reload() {
        let mut app = App::default();
        app.enabled_columns.insert(
            Tab::Issues,
            ["ID", "Title", "Labels"]
                .map(String::from)
                .into_iter()
                .collect(),
        );

        let mut reloaded = App::default();
        reloaded.config.issues.columns = app.saved_columns(Tab::Issues);
        reloaded.apply_config();

        assert!(!reloaded.column_order.contains_key(&Tab::Issues));
    }

    #[test]
    fn saving_keeps_the_place_of_a_column_this_scope_lacks() {
        let mut app = App::default();
        app.config.issues.columns = Some(
            ["Project", "Title", "ID", "State"]
                .map(String::from)
                .to_vec(),
        );
        app.apply_config();
        assert!(app.move_column(Tab::Issues, "State", false));

        assert_eq!(
            app.saved_columns(Tab::Issues).unwrap(),
            ["Project", "Title", "State", "ID"].map(String::from)
        );
    }

    #[test]
    fn saving_on_github_keeps_a_gitlab_column_name_in_its_place() {
        let mut app = App {
            gitlab_client: Some(crate::domain::client::GitlabClient {
                is_github: true,
                backend: crate::backend::create_backend(true),
                tx: None,
                page_size: 30,
                api_per_page: 30,
                show_read_notifications: false,
                opened_pipeline: None,
                project_pick: None,
            }),
            ..App::default()
        };
        app.config.issues.columns = Some(["Title", "MRs", "ID"].map(String::from).to_vec());
        app.apply_config();

        assert!(app.is_column_visible(Tab::Issues, "PRs"));
        assert_eq!(
            app.saved_columns(Tab::Issues).unwrap(),
            ["Title", "MRs", "ID"].map(String::from)
        );
    }

    #[test]
    fn saving_on_github_keeps_gitlab_only_columns_next_to_their_built_in_neighbours() {
        let mut app = App {
            gitlab_client: Some(crate::domain::client::GitlabClient {
                is_github: true,
                backend: crate::backend::create_backend(true),
                tx: None,
                page_size: 30,
                api_per_page: 30,
                show_read_notifications: false,
                opened_pipeline: None,
                project_pick: None,
            }),
            ..App::default()
        };
        app.enabled_columns
            .get_mut(&Tab::Pipelines)
            .unwrap()
            .insert("Project".to_string());
        assert!(app.move_column(Tab::Pipelines, "Ref", false));
        assert!(app.move_column(Tab::Jobs, "Matrix", false));

        assert_eq!(
            app.saved_columns(Tab::Pipelines).unwrap(),
            [
                "Project", "ID", "Status", "Stages", "Source", "Created", "Ref", "Duration"
            ]
            .map(String::from)
        );
        assert_eq!(
            app.saved_columns(Tab::Jobs).unwrap(),
            ["ID", "Stage", "Status", "Matrix", "Name"].map(String::from)
        );
    }

    #[test]
    fn saving_on_gitlab_keeps_the_github_stack_column_next_to_its_built_in_neighbours() {
        let mut app = App::default();
        app.config.mrs.columns = Some(
            ["Title", "ID", "Pipeline", "Author"]
                .map(String::from)
                .to_vec(),
        );
        app.apply_config();
        app.enabled_columns
            .get_mut(&Tab::MergeRequests)
            .unwrap()
            .insert("Stack".to_string());

        assert_eq!(
            app.saved_columns(Tab::MergeRequests).unwrap(),
            ["Title", "ID", "Pipeline", "Stack", "Author"].map(String::from)
        );
    }

    fn nav_pipe(id: u64) -> crate::domain::pipelines::Pipeline {
        crate::domain::pipelines::Pipeline {
            id,
            status: "success".to_string(),
            r#ref: "main".to_string(),
            updated_at: String::new(),
            name: String::new(),
            display_title: String::new(),
            event: String::new(),
            head_sha: String::new(),
            actor_login: String::new(),
            duration_seconds: None,
            created_at: None,
            source: None,
            project_path: String::new(),
            web_url: None,
            commit: None,
        }
    }

    #[test]
    fn test_descend_then_ascend_restores_list_cursor_and_pending() {
        let mut app = App::default();
        app.pipeline_descent.on_screen_mut().set_items(vec![
            nav_pipe(1001),
            nav_pipe(1002),
            nav_pipe(1003),
        ]);
        let id = app.pipeline_descent.on_screen().items()[1].id();
        app.pipeline_descent.on_screen_mut().select(&id);

        app.descend_into(
            1002,
            crate::domain::pipelines::ChildLevel {
                children: vec![nav_pipe(2001)],
                pending: vec![crate::domain::pipelines::PendingTrigger {
                    bridge_id: 92,
                    name: "trigger:deploy".to_string(),
                    status: "manual".to_string(),
                }],
            },
        );

        assert_eq!(
            app.pipeline_descent
                .on_screen()
                .items()
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            vec![2001],
            "the tab now lists the level below"
        );
        assert_eq!(pipeline_cursor(&mut app), Some(0));
        assert_eq!(app.pipeline_descent.pending().len(), 1);
        assert_eq!(app.nav_depth(), 1);

        assert!(app.ascend(), "one level down, so ascending succeeds");

        assert_eq!(
            app.pipeline_descent
                .on_screen()
                .items()
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            vec![1001, 1002, 1003],
            "the outer list comes back without refetching"
        );
        assert_eq!(
            pipeline_cursor(&mut app),
            Some(1),
            "the cursor returns to the row we descended from"
        );
        assert!(
            app.pipeline_descent.pending().is_empty(),
            "the inner level's pending triggers do not outlive it"
        );
        assert_eq!(app.nav_depth(), 0);

        assert!(
            !app.ascend(),
            "at the top level there is nothing to ascend to"
        );
    }

    #[test]
    fn a_scope_switch_ends_the_descent() {
        let mut app = App::default();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![nav_pipe(1001), nav_pipe(1002)]);
        app.pipeline_descent.on_screen_mut().select(&1002);
        app.descend_into(
            1002,
            crate::domain::pipelines::ChildLevel {
                children: vec![nav_pipe(2001)],
                pending: Vec::new(),
            },
        );

        app.reset_on_scope_change();

        assert_eq!(app.nav_depth(), 0);
        assert_eq!(app.nav_breadcrumb(), "");
        assert!(app.pipeline_descent.pending().is_empty());
    }

    #[test]
    fn a_level_below_a_child_is_listed_in_the_childs_project() {
        let mut app = App {
            scope: crate::scope::Scope::Group("group".to_string()),
            ..App::default()
        };
        let mut parent = nav_pipe(1002);
        parent.project_path = "group/app".to_string();
        app.pipeline_descent.on_screen_mut().set_items(vec![parent]);
        app.pipeline_descent.on_screen_mut().select(&1002);
        let level = |id| crate::domain::pipelines::ChildLevel {
            children: vec![nav_pipe(id)],
            pending: Vec::new(),
        };
        app.descend_into(1002, level(2001));
        app.pipeline_descent.on_screen_mut().select(&2001);

        app.descend_into(2001, level(3001));

        assert_eq!(app.pipeline_descent.project(), Some("group/app"));
    }

    #[test]
    fn test_set_top_updates_the_outermost_frame_not_the_visible_list() {
        let mut app = App::default();
        app.pipeline_descent
            .on_screen_mut()
            .set_items(vec![nav_pipe(1001), nav_pipe(1002)]);
        let id = app.pipeline_descent.on_screen().items()[1].id();
        app.pipeline_descent.on_screen_mut().select(&id);
        app.descend_into(
            1002,
            crate::domain::pipelines::ChildLevel {
                children: vec![nav_pipe(2001)],
                pending: Vec::new(),
            },
        );

        app.pipeline_descent
            .set_top(vec![nav_pipe(1001), nav_pipe(1002), nav_pipe(1003)]);

        assert_eq!(
            app.pipeline_descent
                .on_screen()
                .items()
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            vec![2001],
            "the child level stays on screen"
        );

        app.ascend();
        assert_eq!(
            app.pipeline_descent
                .on_screen()
                .items()
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            vec![1001, 1002, 1003],
            "ascending shows the refreshed top-level list"
        );
        assert_eq!(
            pipeline_cursor(&mut app),
            Some(1),
            "the cursor still points at the pipeline we descended from"
        );
    }

    #[test]
    fn test_nav_breadcrumb_names_the_descent_path() {
        let mut app = App::default();
        assert_eq!(app.nav_breadcrumb(), "", "no breadcrumb at the top level");

        let level = |id| crate::domain::pipelines::ChildLevel {
            children: vec![nav_pipe(id)],
            pending: Vec::new(),
        };

        app.descend_into(1002, level(2001));
        assert_eq!(app.nav_breadcrumb(), "#1002");

        app.descend_into(2001, level(3001));
        assert_eq!(
            app.nav_breadcrumb(),
            "#1002 › #2001",
            "each level down appends the pipeline it was entered through"
        );

        app.ascend();
        assert_eq!(app.nav_breadcrumb(), "#1002");
    }

    #[test]
    fn stack_column_available_on_github_repo_mode() {
        assert!(
            Tab::MergeRequests
                .columns(BackendKind::GitHub, false)
                .contains(&"Stack")
        );
        assert!(
            !Tab::MergeRequests
                .columns(BackendKind::GitLab, false)
                .contains(&"Stack")
        );
        assert!(
            !Tab::MergeRequests
                .columns(BackendKind::GitHub, true)
                .contains(&"Stack")
        );
    }

    #[test]
    fn stack_filter_sort_and_grouping() {
        let mut app = github_repo_app();
        let mut pr1 = mr_fixture(101, "opened", "user1", false, "Base PR");
        pr1.stack = Some(crate::domain::mr::StackInfo {
            number: 7,
            size: 3,
            position: 1,
        });

        let mut pr2 = mr_fixture(102, "opened", "user1", false, "Middle PR");
        pr2.stack = Some(crate::domain::mr::StackInfo {
            number: 7,
            size: 3,
            position: 2,
        });

        let pr3 = mr_fixture(103, "opened", "user2", false, "Unstacked PR");

        app.mrs.set_items(vec![pr1, pr2, pr3]);

        let values = app.collect_unique_column_values(Tab::MergeRequests, "Stack");
        assert!(values.contains(&"#7".to_string()));
        assert!(values.contains(&"#7 1/3".to_string()));
        assert!(values.contains(&"#7 2/3".to_string()));
        assert!(values.contains(&"—".to_string()));

        app.set_column_filter(
            Tab::MergeRequests,
            "Stack",
            ["#7 1/3".to_string()].into_iter().collect(),
        );
        let filtered = listed_mrs(&mut app);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].iid, 101);
    }

    fn stack_info(size: usize, position: usize) -> crate::domain::mr::StackInfo {
        crate::domain::mr::StackInfo {
            number: 7,
            size,
            position,
        }
    }

    fn full_stack(position: usize) -> crate::domain::mr::PrStack {
        crate::domain::mr::PrStack {
            info: stack_info(2, position),
            entries: vec![crate::domain::mr::StackEntry {
                position,
                number: 11,
                title: "Stack top".to_string(),
                state: "open".to_string(),
                is_draft: false,
            }],
        }
    }

    fn app_listing_prs(iids: &[u64]) -> App {
        let mut app = App {
            scope: crate::scope::Scope::Repository("owner/repo".to_string()),
            ..App::default()
        };
        app.mrs.set_items(
            iids.iter()
                .map(|&iid| mr_fixture(iid, "opened", "user1", false, "PR"))
                .collect(),
        );
        app
    }

    #[test]
    fn refreshed_pr_list_gets_back_the_stack_fetched_earlier_in_the_session() {
        let mut app = app_listing_prs(&[11, 12]);
        app.record_pr_stack("owner/repo", 11, Some(full_stack(2)));
        app.record_pr_stack("owner/repo", 12, None);

        app.mrs.set_items(vec![
            mr_fixture(11, "opened", "user1", false, "PR"),
            mr_fixture(12, "opened", "user1", false, "PR"),
        ]);
        app.apply_pr_stacks();

        assert_eq!(app.mrs.items()[0].stack, Some(stack_info(2, 2)));
        assert_eq!(
            app.mrs.items()[0].stack_entries,
            Some(full_stack(2).entries)
        );
        assert_eq!(app.mrs.items()[1].stack, None);
        assert_eq!(app.mrs.items()[1].stack_entries, None);
    }

    #[test]
    fn stack_summaries_keep_fetched_entries_while_the_position_is_unchanged() {
        let mut app = app_listing_prs(&[11]);
        app.record_pr_stack("owner/repo", 11, Some(full_stack(2)));

        app.record_pr_stack_summaries(
            "owner/repo",
            &[11],
            [(11, stack_info(2, 2))].into_iter().collect(),
        );

        assert_eq!(
            app.pr_stack("owner/repo", 11),
            Some(&crate::domain::mr::StackLookup::Full(full_stack(2)))
        );
        assert_eq!(
            app.mrs.items()[0].stack_entries,
            Some(full_stack(2).entries)
        );
    }

    #[test]
    fn stack_summaries_drop_fetched_entries_once_the_position_moves() {
        let mut app = app_listing_prs(&[11]);
        app.record_pr_stack("owner/repo", 11, Some(full_stack(2)));

        app.record_pr_stack_summaries(
            "owner/repo",
            &[11],
            [(11, stack_info(3, 2))].into_iter().collect(),
        );

        assert_eq!(
            app.pr_stack("owner/repo", 11),
            Some(&crate::domain::mr::StackLookup::Summary(stack_info(3, 2)))
        );
        assert_eq!(app.mrs.items()[0].stack, Some(stack_info(3, 2)));
        assert_eq!(app.mrs.items()[0].stack_entries, None);
    }

    #[test]
    fn stack_summaries_mark_queried_prs_missing_from_the_batch_as_not_stacked() {
        let mut app = app_listing_prs(&[11, 12]);
        app.record_pr_stack("owner/repo", 12, Some(full_stack(1)));

        app.record_pr_stack_summaries(
            "owner/repo",
            &[11, 12],
            [(11, stack_info(2, 2))].into_iter().collect(),
        );

        assert_eq!(
            app.pr_stack("owner/repo", 12),
            Some(&crate::domain::mr::StackLookup::NotStacked)
        );
        assert_eq!(app.mrs.items()[1].stack, None);
        assert_eq!(app.mrs.items()[1].stack_entries, None);
    }

    #[test]
    fn stack_knowledge_of_one_repository_leaves_another_repositorys_prs_alone() {
        let mut app = app_listing_prs(&[11]);
        app.mrs
            .update_all(|prs| prs[0].stack = Some(stack_info(2, 2)));

        app.record_pr_stack("other/repo", 11, None);

        assert_eq!(app.mrs.items()[0].stack, Some(stack_info(2, 2)));
    }

    #[test]
    fn test_is_column_visible_linked_column_aliases() {
        let mut app = App::default();
        let mut issues_set = std::collections::HashSet::new();
        issues_set.insert("Related MRs".to_string());
        app.enabled_columns.insert(Tab::Issues, issues_set);

        assert!(app.is_column_visible(Tab::Issues, "PRs"));
        assert!(app.is_column_visible(Tab::Issues, "MRs"));
        assert!(app.is_column_visible(Tab::Issues, "Related PRs"));
        assert!(app.is_column_visible(Tab::Issues, "Related MRs"));
        assert!(!app.is_column_visible(Tab::Issues, "State"));

        let mut mr_set = std::collections::HashSet::new();
        mr_set.insert("Linked Issues".to_string());
        app.enabled_columns.insert(Tab::MergeRequests, mr_set);

        assert!(app.is_column_visible(Tab::MergeRequests, "Closes"));
        assert!(app.is_column_visible(Tab::MergeRequests, "Linked Issues"));
        assert!(!app.is_column_visible(Tab::MergeRequests, "State"));
    }

    #[test]
    fn test_linked_issues_mrs_filter_and_grouping() {
        use crate::domain::issues::{Author as IssueAuthor, Issue, RelatedMrRef, RelatedMrsState};
        use crate::domain::mr::{
            Author as MrAuthor, MergeRequest, RelatedIssueRef, RelatedIssuesState,
        };

        let mut app = App::default();
        let issue_with_pr = Issue {
            iid: 1,
            title: "Issue 1".into(),
            state: "opened".into(),
            labels: vec![],
            updated_at: "2026-01-01T00:00:00Z".into(),
            created_at: None,
            closed_at: None,
            author: IssueAuthor {
                username: "alice".into(),
            },
            project_path: "repo".into(),
            web_url: String::new(),
            description: None,
            milestone: None,
            assignees: vec![],
            due_date: None,
            related_mrs: Some(RelatedMrsState::Items(vec![RelatedMrRef {
                iid: 101,
                title: "PR 101".into(),
                state: "opened".into(),
                project_path: None,
            }])),
        };
        let issue_without_pr = Issue {
            iid: 2,
            title: "Issue 2".into(),
            state: "opened".into(),
            labels: vec![],
            updated_at: "2026-01-01T00:00:00Z".into(),
            created_at: None,
            closed_at: None,
            author: IssueAuthor {
                username: "bob".into(),
            },
            project_path: "repo".into(),
            web_url: String::new(),
            description: None,
            milestone: None,
            assignees: vec![],
            due_date: None,
            related_mrs: None,
        };

        use crate::ui::list_tab::ColumnDef;
        let values_with_pr = IssueColumn::Prs.filter_values(&issue_with_pr, BackendKind::GitHub);
        assert!(values_with_pr.contains(&"Has PR".to_string()));
        assert!(values_with_pr.contains(&"#101".to_string()));

        let values_without_pr =
            IssueColumn::Prs.filter_values(&issue_without_pr, BackendKind::GitHub);
        assert!(values_without_pr.contains(&"No PR".to_string()));

        let mr_with_issues = MergeRequest {
            iid: 101,
            title: "MR 101".into(),
            state: "opened".into(),
            labels: vec![],
            updated_at: "2026-01-01T00:00:00Z".into(),
            author: MrAuthor {
                username: "charlie".into(),
            },
            milestone: None,
            assignees: vec![],
            reviewers: vec![],
            target_branch: "main".into(),
            source_branch: "feat".into(),
            sha: None,
            draft: false,
            squash: false,
            description: None,
            head_pipeline: None,
            blocking_discussions_resolved: None,
            approval: None,
            mergeability: None,
            check_status: None,
            workflow: None,
            project_path: "repo".into(),
            web_url: None,
            related_issues: Some(RelatedIssuesState::Items(vec![RelatedIssueRef {
                iid: 1,
                title: "Issue 1".into(),
                state: "opened".into(),
                project_path: None,
            }])),
            stack: None,
            stack_entries: None,
        };
        let mr_without_issues = MergeRequest {
            iid: 102,
            title: "MR 102".into(),
            state: "opened".into(),
            labels: vec![],
            updated_at: "2026-01-01T00:00:00Z".into(),
            author: MrAuthor {
                username: "dave".into(),
            },
            milestone: None,
            assignees: vec![],
            reviewers: vec![],
            target_branch: "main".into(),
            source_branch: "feat2".into(),
            sha: None,
            draft: false,
            squash: false,
            description: None,
            head_pipeline: None,
            blocking_discussions_resolved: None,
            approval: None,
            mergeability: None,
            check_status: None,
            workflow: None,
            project_path: "repo".into(),
            web_url: None,
            related_issues: None,
            stack: None,
            stack_entries: None,
        };

        let mr_values_with = mr_filter_values(&mr_with_issues, "Closes");
        assert!(mr_values_with.contains(&"Closes Issues".to_string()));
        assert!(mr_values_with.contains(&"#1".to_string()));

        let mr_values_without = mr_filter_values(&mr_without_issues, "Closes");
        assert!(mr_values_without.contains(&"No Issues".to_string()));

        // Test sorting
        app.issues.set_items(vec![issue_without_pr, issue_with_pr]);
        app.active_tab = Tab::Issues;
        app.group_by_column
            .insert(Tab::Issues, Some("PRs".to_string()));
        app.group_ascending.insert(Tab::Issues, false);
        let sorted: Vec<u64> = listed_issues(&mut app).iter().map(|i| i.iid).collect();
        assert_eq!(sorted, [1, 2]);

        app.mrs.set_items(vec![mr_without_issues, mr_with_issues]);
        app.active_tab = Tab::MergeRequests;
        app.group_by_column
            .insert(Tab::MergeRequests, Some("Closes".to_string()));
        app.group_ascending.insert(Tab::MergeRequests, false);
        let sorted: Vec<u64> = listed_mrs(&mut app).iter().map(|mr| mr.iid).collect();
        assert_eq!(sorted, [101, 102]);
    }

    /// An app on the Todos tab holding todo `1` (unread), `2` (unread) and
    /// `3` (already read), with the highlight on todo `2`.
    fn app_with_todos(kind: BackendKind, shows_read: bool) -> App {
        let mut app = App {
            gitlab_client: Some(crate::domain::client::GitlabClient {
                is_github: kind.is_github(),
                backend: crate::backend::create_backend(kind.is_github()),
                tx: None,
                page_size: 30,
                api_per_page: 30,
                show_read_notifications: shows_read,
                opened_pipeline: None,
                project_pick: None,
            }),
            active_tab: Tab::Todos,
            ..Default::default()
        };
        let read_state = crate::domain::notifications::read_state(kind);
        app.todos.set_items(serde_json::from_value(serde_json::json!([
            {"id": "1", "project_path": "acme/api", "title": "One", "target_type": "Issue",
             "target_iid": 1, "state": "pending", "updated_at": ""},
            {"id": "2", "project_path": "acme/api", "title": "Two", "target_type": "MergeRequest",
             "target_iid": 2, "state": "pending", "updated_at": ""},
            {"id": "3", "project_path": "acme/api", "title": "Three", "target_type": "Issue",
             "target_iid": 3, "state": read_state, "updated_at": ""},
        ]))
        .unwrap());
        app.todos.select(&"2".to_string());
        app
    }

    fn highlighted_todo(app: &App) -> Option<&str> {
        app.todos.cursor_row().map(|t| t.id.as_str())
    }

    fn todo_states(app: &App) -> Vec<(&str, &str)> {
        app.todos
            .items()
            .iter()
            .map(|t| (t.id.as_str(), t.state.as_str()))
            .collect()
    }

    #[test]
    fn marking_a_todo_read_drops_it_while_only_unread_todos_are_shown() {
        use crate::domain::notifications::TodoChange;
        let mut app = app_with_todos(BackendKind::GitHub, false);
        app.todos.select(&"3".to_string());

        app.apply_todo_change(&TodoChange::MarkedRead(vec!["1".to_string()]));
        app.sync_list_views();

        assert_eq!(todo_states(&app), vec![("2", "pending"), ("3", "read")]);
        assert_eq!(highlighted_todo(&app), Some("3"));
        assert_eq!(app.todos.cursor_pos(), Some(1));
    }

    #[test]
    fn marking_a_todo_read_keeps_it_as_read_while_read_todos_are_shown() {
        use crate::domain::notifications::TodoChange;
        let mut github = app_with_todos(BackendKind::GitHub, true);
        github.apply_todo_change(&TodoChange::MarkedRead(vec!["1".to_string()]));
        assert_eq!(
            todo_states(&github),
            vec![("1", "read"), ("2", "pending"), ("3", "read")]
        );

        let mut gitlab = app_with_todos(BackendKind::GitLab, true);
        gitlab.apply_todo_change(&TodoChange::MarkedRead(vec!["1".to_string()]));
        assert_eq!(
            todo_states(&gitlab),
            vec![("1", "done"), ("2", "pending"), ("3", "done")]
        );
    }

    fn app_on(is_github: bool, scope: crate::scope::Scope) -> App {
        App {
            scope,
            gitlab_client: Some(crate::domain::client::GitlabClient {
                is_github,
                backend: crate::backend::create_backend(is_github),
                tx: None,
                page_size: 100,
                api_per_page: 100,
                show_read_notifications: false,
                opened_pipeline: None,
                project_pick: None,
            }),
            ..Default::default()
        }
    }

    fn github_repo_app() -> App {
        app_on(true, crate::scope::Scope::Repository("o/r".to_string()))
    }

    fn filter_state(app: &mut App, tab: Tab, values: &[&str]) {
        app.set_column_filter(tab, "State", values.iter().map(|v| v.to_string()).collect());
    }

    #[test]
    fn state_filter_query_is_the_single_selected_state_and_all_otherwise() {
        let cases: &[(&[&str], StateQuery)] = &[
            (&["OPEN"], StateQuery::Open),
            (&["opened"], StateQuery::Open),
            (&["OPEN", "opened"], StateQuery::Open),
            (&["CLOSED"], StateQuery::Closed),
            (&["merged"], StateQuery::Merged),
            (&["OPEN", "MERGED"], StateQuery::All),
            (&["OPEN", "CLOSED", "MERGED"], StateQuery::All),
            (&["LOCKED"], StateQuery::All),
            (&[], StateQuery::All),
        ];
        for (values, expected) in cases {
            let mut app = App::default();
            filter_state(&mut app, Tab::MergeRequests, values);
            assert_eq!(
                app.state_filter_query(Tab::MergeRequests),
                *expected,
                "{values:?}"
            );
        }
        assert_eq!(
            App::default().state_filter_query(Tab::MergeRequests),
            StateQuery::All
        );
    }

    #[test]
    fn a_done_github_notification_leaves_the_list_even_while_read_ones_are_shown() {
        use crate::domain::notifications::TodoChange;
        let mut github = app_with_todos(BackendKind::GitHub, true);
        github.apply_todo_change(&TodoChange::MarkedDone(vec!["2".to_string()]));
        assert_eq!(todo_states(&github), vec![("1", "pending"), ("3", "read")]);

        let mut gitlab = app_with_todos(BackendKind::GitLab, true);
        gitlab.apply_todo_change(&TodoChange::MarkedDone(vec!["2".to_string()]));
        assert_eq!(
            todo_states(&gitlab),
            vec![("1", "pending"), ("2", "done"), ("3", "done")]
        );
    }

    #[test]
    fn only_a_github_repository_asks_the_server_for_the_filtered_state() {
        let backends = [
            (
                true,
                crate::scope::Scope::Repository("o/r".to_string()),
                StateQuery::Merged,
            ),
            (
                true,
                crate::scope::Scope::Group("o".to_string()),
                StateQuery::All,
            ),
            (
                false,
                crate::scope::Scope::Repository("g/r".to_string()),
                StateQuery::All,
            ),
            (
                false,
                crate::scope::Scope::Group("g".to_string()),
                StateQuery::All,
            ),
        ];
        for (is_github, scope, expected) in backends {
            let mut app = app_on(is_github, scope.clone());
            filter_state(&mut app, Tab::MergeRequests, &["MERGED"]);
            assert_eq!(
                app.requested_state_query(Tab::MergeRequests),
                expected,
                "github={is_github} scope={scope}"
            );
        }
    }

    #[test]
    fn changing_the_state_filter_refetches_a_loaded_tab_once() {
        let mut app = github_repo_app();
        app.tab_fetches.restore_from_cache(Tab::Issues);
        app.tab_fetches.restore_from_cache(Tab::MergeRequests);
        filter_state(&mut app, Tab::Issues, &["OPEN"]);
        assert_eq!(app.take_state_query_refetches(), Vec::<Tab>::new());

        filter_state(&mut app, Tab::Issues, &["CLOSED"]);
        assert_eq!(app.take_state_query_refetches(), vec![Tab::Issues]);
        assert_eq!(app.take_state_query_refetches(), Vec::<Tab>::new());

        app.remove_column_filter(Tab::Issues, "State");
        filter_state(&mut app, Tab::MergeRequests, &["MERGED"]);
        assert_eq!(
            app.take_state_query_refetches(),
            vec![Tab::Issues, Tab::MergeRequests]
        );
    }

    #[test]
    fn marking_all_read_clears_an_unread_only_list_and_restates_a_full_one() {
        use crate::domain::notifications::TodoChange;
        let mut unread_only = app_with_todos(BackendKind::GitLab, false);
        unread_only.apply_todo_change(&TodoChange::MarkedAllRead);
        assert_eq!(todo_states(&unread_only), vec![]);
        unread_only.sync_list_views();
        assert_eq!(highlighted_todo(&unread_only), None);

        let mut full = app_with_todos(BackendKind::GitHub, true);
        full.apply_todo_change(&TodoChange::MarkedAllRead);
        assert_eq!(
            todo_states(&full),
            vec![("1", "read"), ("2", "read"), ("3", "read")]
        );
    }

    #[test]
    fn unsubscribing_leaves_the_todo_listed_and_unread() {
        use crate::domain::notifications::TodoChange;
        let mut app = app_with_todos(BackendKind::GitLab, false);
        app.apply_todo_change(&TodoChange::Unsubscribed("1".to_string()));
        assert_eq!(
            todo_states(&app),
            vec![("1", "pending"), ("2", "pending"), ("3", "done")]
        );
        assert_eq!(highlighted_todo(&app), Some("2"));
    }

    #[test]
    fn a_batch_acts_on_every_selected_todo_even_those_the_search_hides() {
        let mut app = app_with_todos(BackendKind::GitLab, true);
        app.enabled_columns
            .insert(Tab::Todos, ["Title".to_string()].into_iter().collect());
        app.search_query = "Two".to_string();
        app.sync_list_views();
        assert_eq!(app.todo_ids_to_act_on(), vec!["2".to_string()]);

        app.selected_todos = ["3".to_string(), "1".to_string()].into_iter().collect();
        assert_eq!(
            app.todo_ids_to_act_on(),
            vec!["1".to_string(), "3".to_string()]
        );
    }

    #[test]
    fn a_read_batch_skips_the_selected_todos_already_read() {
        let mut app = app_with_todos(BackendKind::GitHub, true);
        app.selected_todos = ["3".to_string(), "1".to_string()].into_iter().collect();
        assert_eq!(app.unread_todo_ids_to_act_on(), vec!["1".to_string()]);

        app.selected_todos = ["3".to_string()].into_iter().collect();
        assert!(app.unread_todo_ids_to_act_on().is_empty());
    }

    #[test]
    fn todo_type_search_filter_and_picker_use_the_label_the_cell_shows() {
        let mut app = app_with_todos(BackendKind::GitHub, true);
        app.enabled_columns
            .insert(Tab::Todos, ["Type".to_string()].into_iter().collect());
        let listed = |app: &mut App| -> Vec<String> {
            app.sync_list_views();
            app.todos.view_rows().map(|t| t.id.clone()).collect()
        };

        app.search_query = "pr".to_string();
        assert_eq!(listed(&mut app), vec!["2".to_string()]);
        app.search_query.clear();

        app.set_column_filter(Tab::Todos, "Type", ["PR".to_string()].into_iter().collect());
        assert_eq!(listed(&mut app), vec!["2".to_string()]);
        app.set_column_filter(
            Tab::Todos,
            "Type",
            ["MergeRequest".to_string()].into_iter().collect(),
        );
        assert_eq!(listed(&mut app), vec!["2".to_string()]);
        app.remove_column_filter(Tab::Todos, "Type");

        assert_eq!(
            app.collect_unique_column_values(Tab::Todos, "Type"),
            vec!["Issue".to_string(), "PR".to_string()]
        );
    }

    #[test]
    fn copying_a_reference_needs_a_target_with_a_view() {
        let (mut app, copied) = app_with_recording_clipboard();
        app.active_tab = Tab::Todos;
        app.todos.set_items(serde_json::from_value(serde_json::json!([
            {"id": "1", "project_path": "acme/api", "title": "CI", "target_type": "CheckSuite",
             "target_iid": 0, "state": "unread", "updated_at": ""},
            {"id": "2", "project_path": "acme/api", "title": "Fix parser", "target_type": "Issue",
             "target_iid": 7, "state": "unread", "updated_at": ""},
        ]))
        .unwrap());
        app.todos.select(&"1".to_string());
        assert!(app.copy_selected_todo_reference().is_err());
        assert_eq!(*copied.borrow(), None);

        app.todos.select(&"2".to_string());
        app.copy_selected_todo_reference().unwrap();
        assert_eq!(copied.borrow().as_deref(), Some("#7"));
    }

    #[test]
    fn space_toggles_the_highlighted_todo_in_and_out_of_the_selection() {
        let mut app = app_with_todos(BackendKind::GitLab, false);
        app.toggle_todo_selection();
        assert_eq!(app.selected_todos, ["2".to_string()].into_iter().collect());
        app.toggle_todo_selection();
        assert!(app.selected_todos.is_empty());
    }

    #[test]
    fn visual_select_covers_the_todos_between_the_anchor_and_the_cursor() {
        let mut app = app_with_todos(BackendKind::GitLab, true);
        app.todos.select(&"1".to_string());
        app.sync_list_views();
        app.toggle_select_mode();
        app.todos.select(&"3".to_string());
        app.sync_list_views();
        app.update_visual_selection();
        assert_eq!(
            app.selected_todos,
            ["1", "2", "3"].map(String::from).into_iter().collect()
        );

        app.todos.select(&"2".to_string());
        app.sync_list_views();
        app.update_visual_selection();
        assert_eq!(
            app.selected_todos,
            ["1", "2"].map(String::from).into_iter().collect()
        );
    }

    #[test]
    fn marking_a_batch_done_drops_every_marked_todo_and_its_selection() {
        use crate::domain::notifications::TodoChange;
        let mut app = app_with_todos(BackendKind::GitHub, false);
        app.selected_todos = ["1", "2"].map(String::from).into_iter().collect();

        app.apply_todo_change(&TodoChange::MarkedDone(vec![
            "1".to_string(),
            "2".to_string(),
        ]));

        app.sync_list_views();
        assert_eq!(todo_states(&app), vec![("3", "read")]);
        assert!(app.selected_todos.is_empty());
        assert_eq!(highlighted_todo(&app), Some("3"));
    }

    #[test]
    fn a_refetch_keeps_a_fetched_body_until_the_notification_changes() {
        use crate::domain::notifications::NotificationDetail;
        let mut app = app_with_todos(BackendKind::GitHub, true);
        app.todos.update(&"1".to_string(), |t| {
            t.detail_api_path = Some("repos/acme/api/issues/1".to_string());
        });
        let listed = app.todos.items().to_vec();
        app.fetching_todo_details.insert("1".to_string());

        app.apply_todo_detail(
            "1",
            "repos/acme/api/issues/1",
            Ok(NotificationDetail {
                author: "alice".to_string(),
                body: "Please look".to_string(),
            }),
        );
        assert!(app.fetching_todo_details.is_empty());

        app.set_todos(listed.clone());
        assert_eq!(app.todos.items()[0].body.as_deref(), Some("Please look"));
        assert_eq!(app.todos.items()[0].author, "alice");

        let mut updated = listed;
        updated[0].updated_at = "2026-07-07T00:00:00Z".to_string();
        app.set_todos(updated);
        assert_eq!(app.todos.items()[0].body, None);
    }

    #[test]
    fn a_detail_fetched_for_a_path_the_notification_left_is_dropped() {
        use crate::domain::notifications::NotificationDetail;
        let mut app = app_with_todos(BackendKind::GitHub, true);
        app.todos.update(&"1".to_string(), |t| {
            t.detail_api_path = Some("repos/acme/api/issues/comments/2".to_string());
        });

        app.fetching_todo_details.insert("1".to_string());
        app.apply_todo_detail(
            "1",
            "repos/acme/api/issues/comments/1",
            Ok(NotificationDetail {
                author: "alice".to_string(),
                body: "Older comment".to_string(),
            }),
        );
        app.apply_todo_detail(
            "1",
            "repos/acme/api/issues/comments/1",
            Err("HTTP 502".to_string()),
        );

        assert!(app.fetching_todo_details.is_empty());
        assert_eq!(app.todos.items()[0].body, None);
        assert_eq!(app.todos.items()[0].author, "");
        assert!(!app.failed_todo_details.contains_key("1"));
    }

    #[test]
    fn toggling_show_read_flips_the_filter_the_todos_fetch_uses() {
        let mut app = app_with_todos(BackendKind::GitLab, false);
        app.toggle_show_read_todos();
        assert!(app.shows_read_todos());
        assert!(app.gitlab_client.as_ref().unwrap().show_read_notifications);
        app.toggle_show_read_todos();
        assert!(!app.shows_read_todos());
    }

    #[test]
    fn focusing_an_issue_in_a_project_skips_the_same_number_in_another_project() {
        let mut app = App {
            scope: crate::scope::Scope::Group("acme".to_string()),
            ..Default::default()
        };
        let mut web = issue_with_milestone(5, "opened", 1);
        web.project_path = "acme/web".to_string();
        let mut api = issue_with_milestone(5, "opened", 1);
        api.project_path = "acme/api".to_string();
        app.issues.set_items(vec![web, api]);

        assert!(app.focus_issue(Some("acme/api"), 5));
        assert_eq!(app.active_tab, Tab::Issues);
        let selected = app.issues.cursor_row().unwrap();
        assert_eq!(selected.project_path, "acme/api");

        assert!(!app.focus_issue(Some("acme/docs"), 5));
    }

    #[test]
    fn focusing_an_issue_from_an_open_preview_keeps_the_preview_open() {
        let mut app = App {
            active_tab: Tab::Todos,
            detail_visible: true,
            ..Default::default()
        };
        app.issues
            .set_items(vec![issue_with_milestone(5, "opened", 1)]);

        assert!(app.focus_issue(None, 5));
        assert!(app.detail_visible);

        app.detail_visible = false;
        app.switch_to_tab(Tab::Todos);
        assert!(app.detail_visible, "Todos keeps its own open preview");
    }

    #[test]
    fn focusing_an_mr_from_a_closed_preview_leaves_the_preview_closed() {
        let mut app = App {
            active_tab: Tab::Todos,
            ..Default::default()
        };

        assert!(!app.focus_mr(None, 9));
        assert_eq!(app.active_tab, Tab::MergeRequests);
        assert!(!app.detail_visible);
    }

    #[test]
    fn rows_without_a_project_belong_to_the_repository_in_scope() {
        let app = App {
            scope: crate::scope::Scope::Repository("acme/api".to_string()),
            ..Default::default()
        };
        assert!(app.is_listed_in("", Some("ACME/api")));
        assert!(!app.is_listed_in("", Some("acme/web")));
        assert!(app.is_listed_in("acme/web", Some("acme/web")));
    }

    fn app_showing_deployments_for(environment: &str) -> App {
        let mut app = App {
            active_tab: Tab::Environments,
            ..Default::default()
        };
        app.search_query.clear();
        app.column_filters.clear();
        app.enabled_columns
            .insert(Tab::Environments, HashSet::from(["Name".to_string()]));
        app.environments.set_items(
            serde_json::from_str(
                r#"[
                {"id": 1, "name": "production", "state": "available"},
                {"id": 2, "name": "staging", "state": "available"}
            ]"#,
            )
            .expect("environment fixture parses"),
        );
        app.sync_list_views();
        let deployments = serde_json::from_str(
            r#"[{
                "id": 10, "iid": 1, "ref_name": "main", "tag": false, "sha": "abc123",
                "status": "success",
                "created_at": "2026-10-01T00:00:00Z", "updated_at": "2026-10-01T00:00:00Z"
            }]"#,
        )
        .expect("deployment fixture parses");
        app.environment_deployments = Some(EnvironmentDeployments {
            environment: environment.to_string(),
            table: StatefulTable::with_items(deployments),
            is_focused: false,
        });
        app
    }

    fn shown_deployments_environment(app: &App) -> Option<&str> {
        app.environment_deployments
            .as_ref()
            .map(|shown| shown.environment.as_str())
    }

    #[test]
    fn deployments_stay_while_their_environment_is_selected() {
        let mut app = app_showing_deployments_for("production");
        app.discard_stale_deployments();
        assert_eq!(shown_deployments_environment(&app), Some("production"));
    }

    #[test]
    fn deployments_are_discarded_when_another_environment_is_selected() {
        let mut app = app_showing_deployments_for("production");
        app.list_navigation_mut(Tab::Environments)
            .expect("environments is a list tab")
            .next();
        app.discard_stale_deployments();
        assert_eq!(shown_deployments_environment(&app), None);
    }

    #[test]
    fn deployments_are_discarded_when_a_search_puts_another_environment_under_the_cursor() {
        let mut app = app_showing_deployments_for("production");
        app.search_query = "staging".to_string();
        app.discard_stale_deployments();
        assert_eq!(
            app.environments.cursor_row().map(|env| env.name.as_str()),
            Some("staging")
        );
        assert_eq!(shown_deployments_environment(&app), None);
    }

    #[test]
    fn deployments_are_discarded_when_leaving_the_environments_tab() {
        let mut app = app_showing_deployments_for("production");
        app.active_tab = Tab::Issues;
        app.discard_stale_deployments();
        app.active_tab = Tab::Environments;
        app.discard_stale_deployments();
        assert_eq!(shown_deployments_environment(&app), None);
    }

    fn deployments(ids: &[u64]) -> Vec<crate::domain::deployments::Deployment> {
        ids.iter()
            .map(|id| {
                serde_json::from_value(serde_json::json!({
                    "id": id, "iid": id, "ref_name": "main", "tag": false, "sha": "abc123",
                    "status": "success",
                    "created_at": "2026-10-01T00:00:00Z", "updated_at": "2026-10-01T00:00:00Z"
                }))
                .expect("deployment fixture parses")
            })
            .collect()
    }

    #[test]
    fn fetched_deployments_open_focused_on_the_newest() {
        let mut app = app_showing_deployments_for("production");
        app.environment_deployments = None;

        app.show_deployments("production".to_string(), deployments(&[3, 2, 1]));

        let shown = app
            .environment_deployments
            .as_ref()
            .expect("deployments shown");
        assert!(shown.is_focused);
        assert_eq!(app.selected_deployment().map(|d| d.id), Some(3));
    }

    #[test]
    fn refetched_deployments_keep_the_selected_deployment_and_the_focus() {
        let mut app = app_showing_deployments_for("production");
        app.environment_deployments = None;
        app.show_deployments("production".to_string(), deployments(&[2, 1]));
        let shown = app
            .environment_deployments
            .as_mut()
            .expect("deployments shown");
        shown.table.next_item();
        shown.is_focused = false;

        app.show_deployments("production".to_string(), deployments(&[3, 2, 1]));

        let shown = app
            .environment_deployments
            .as_ref()
            .expect("deployments shown");
        assert!(!shown.is_focused);
        assert_eq!(app.selected_deployment().map(|d| d.id), Some(1));
    }

    #[test]
    fn deployments_fetched_for_an_environment_no_longer_highlighted_are_dropped() {
        let mut app = app_showing_deployments_for("production");

        app.show_deployments("staging".to_string(), deployments(&[1]));

        assert_eq!(shown_deployments_environment(&app), Some("production"));
    }

    /// Production's deployments 11 (selected) and 10.
    fn app_selecting_deployment_11() -> App {
        let mut app = app_showing_deployments_for("production");
        app.environment_deployments = None;
        app.show_deployments("production".to_string(), deployments(&[11, 10]));
        app
    }

    #[test]
    fn requested_deployment_log_opens_once() {
        let mut app = app_selecting_deployment_11();
        app.pending_deployment_log = Some(11);

        assert!(app.take_pending_deployment_log(11));
        assert!(!app.take_pending_deployment_log(11));
    }

    #[test]
    fn deployment_log_for_a_deployment_no_longer_selected_stays_closed() {
        let mut app = app_selecting_deployment_11();
        app.pending_deployment_log = Some(10);

        assert!(!app.take_pending_deployment_log(10));
        assert_eq!(app.pending_deployment_log, None);
    }

    #[test]
    fn deployment_log_landing_on_another_tab_stays_closed() {
        let mut app = app_selecting_deployment_11();
        app.pending_deployment_log = Some(11);
        app.active_tab = Tab::Issues;

        assert!(!app.take_pending_deployment_log(11));
    }

    #[test]
    fn rollback_dialog_strips_escape_sequences_from_third_party_names() {
        let deployment: crate::domain::deployments::Deployment =
            serde_json::from_value(serde_json::json!({
                "id": 10, "iid": 1, "ref_name": "main\u{1b}[2J", "tag": false,
                "sha": "abc123", "status": "success",
                "created_at": "2026-10-01T00:00:00Z", "updated_at": "2026-10-01T00:00:00Z",
                "deployable": { "id": 500, "name": "deploy\u{1b}]8;;https://evil.example\u{7}" }
            }))
            .expect("deployment fixture parses");

        let dialog = SubmitDialog::build(
            ConfirmAction::RollbackDeployment {
                environment: "prod\u{1b}[31m".to_string(),
                deployment: Box::new(deployment),
            },
            &App::default(),
        );

        assert_eq!(dialog.form.title, "Roll Back 'prod' to abc123");
        assert_eq!(
            dialog.body(),
            "Re-deploy abc123 (main) from deployment #1 to 'prod'? This re-runs its job 'deploy'."
        );
    }

    #[test]
    fn copying_the_environment_url_strips_escape_sequences() {
        let (mut app, copied) = app_with_recording_clipboard();
        app.active_tab = Tab::Environments;
        app.environments.set_items(
            serde_json::from_value(serde_json::json!([{
                "id": 1, "name": "production", "state": "available",
                "external_url": "\u{1b}]8;;https://evil.example\u{7}https://prod.example\u{1b}]8;;\u{7}"
            }]))
            .expect("environment fixture parses"),
        );
        app.sync_list_views();

        app.copy_selected_environment_url()
            .expect("the URL is copied");

        assert_eq!(copied.borrow().as_deref(), Some("https://prod.example"));
    }

    #[test]
    fn copying_the_url_of_an_environment_without_one_is_an_error() {
        let (mut app, copied) = app_with_recording_clipboard();
        app.active_tab = Tab::Environments;
        app.environments.set_items(
            serde_json::from_value(serde_json::json!([
                {"id": 1, "name": "production", "state": "available"}
            ]))
            .expect("environment fixture parses"),
        );
        app.sync_list_views();

        let error = app.copy_selected_environment_url().unwrap_err();

        assert_eq!(error.to_string(), "environment has no external URL");
        assert_eq!(*copied.borrow(), None);
    }

    #[test]
    fn a_state_filter_change_refetches_a_tab_still_loading_but_not_an_unvisited_one() {
        let mut app = github_repo_app();
        app.tab_fetches.start(Tab::MergeRequests);
        app.take_state_query_refetches();

        filter_state(&mut app, Tab::Issues, &["OPEN"]);
        filter_state(&mut app, Tab::MergeRequests, &["OPEN"]);
        assert_eq!(app.take_state_query_refetches(), vec![Tab::MergeRequests]);
    }

    #[test]
    fn cached_rows_mark_their_tab_loaded_and_stale() {
        let mut app = App::default();
        app.issues
            .set_items(vec![issue_with_no_milestone("opened")]);

        app.mark_cached_tabs_restored();

        assert!(app.tab_fetches.is_loaded(Tab::Issues));
        assert_eq!(
            app.tab_fetches.stale(Tab::Issues),
            Some(StaleData::FromCache)
        );
        assert!(!app.tab_fetches.is_loaded(Tab::Branches));
        assert_eq!(app.tab_fetches.stale(Tab::Branches), None);
    }

    #[test]
    fn changing_the_state_filter_on_gitlab_never_refetches() {
        let mut app = app_on(false, crate::scope::Scope::Repository("g/r".to_string()));
        app.tab_fetches.restore_from_cache(Tab::MergeRequests);
        app.take_state_query_refetches();

        filter_state(&mut app, Tab::MergeRequests, &["MERGED"]);
        assert_eq!(app.take_state_query_refetches(), Vec::<Tab>::new());
    }

    #[test]
    fn a_scope_change_lets_its_first_fetch_use_the_current_filter_without_a_refetch() {
        let mut app = github_repo_app();
        app.tab_fetches.restore_from_cache(Tab::MergeRequests);
        app.take_state_query_refetches();

        app.reset_on_scope_change();
        app.tab_fetches.restore_from_cache(Tab::MergeRequests);
        filter_state(&mut app, Tab::MergeRequests, &["OPEN"]);
        assert_eq!(app.take_state_query_refetches(), Vec::<Tab>::new());
    }

    #[test]
    fn cached_rows_listed_for_fewer_states_than_the_filter_shows_are_not_restored() {
        let open = || vec![mr_fixture(1, "opened", "a", false, "open")];
        let cases = [
            (StateQuery::Open, None, false),
            (StateQuery::Open, Some("MERGED"), false),
            (StateQuery::Open, Some("OPEN"), true),
            (StateQuery::All, Some("OPEN"), true),
            (StateQuery::All, None, true),
        ];
        for (listed, filter, restored) in cases {
            let mut app = App::default();
            if let Some(value) = filter {
                filter_state(&mut app, Tab::MergeRequests, &[value]);
            }
            app.restore_cached_mrs(open(), listed);
            assert_eq!(
                app.mrs.items().len(),
                usize::from(restored),
                "listed={listed:?} filter={filter:?}"
            );
        }

        let mut app = App::default();
        app.restore_cached_issues(vec![issue_with_no_milestone("opened")], StateQuery::Open);
        assert!(app.issues.items().is_empty());
    }

    #[test]
    fn state_picker_offers_every_state_while_the_server_lists_one() {
        let mut app = github_repo_app();
        app.mrs
            .set_items(vec![mr_fixture(1, "opened", "a", false, "open")]);
        app.issues
            .set_items(vec![issue_with_no_milestone("opened")]);
        assert_eq!(
            app.collect_unique_column_values(Tab::MergeRequests, "State"),
            vec!["OPEN".to_string()]
        );

        filter_state(&mut app, Tab::MergeRequests, &["OPEN"]);
        filter_state(&mut app, Tab::Issues, &["OPEN"]);
        assert_eq!(
            app.collect_unique_column_values(Tab::MergeRequests, "State"),
            vec![
                "CLOSED".to_string(),
                "MERGED".to_string(),
                "OPEN".to_string()
            ]
        );
        assert_eq!(
            app.collect_unique_column_values(Tab::Issues, "State"),
            vec!["CLOSED".to_string(), "OPEN".to_string()]
        );
    }

    fn lib_diff(first_hunk: &str, second_hunk: &str) -> DiffView {
        let diff = format!(
            "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n\
             {first_hunk}{second_hunk}"
        );
        let mut view = DiffView::new(7, "owner/repo".to_string(), diff);
        view.focus_on_files = false;
        view
    }

    const FIRST_HUNK: &str = "@@ -1,2 +1,2 @@\n fn a() {}\n-fn b() {}\n+fn b2() {}\n";
    const FIRST_HUNK_GROWN: &str =
        "@@ -1,2 +1,3 @@\n fn a() {}\n-fn b() {}\n+fn b2() {}\n+fn b3() {}\n";
    const SECOND_HUNK: &str = "@@ -10,2 +10,2 @@\n fn c() {}\n-fn d() {}\n+fn d2() {}\n";
    const SECOND_HUNK_SHIFTED: &str = "@@ -10,2 +11,2 @@\n fn c() {}\n-fn d() {}\n+fn d2() {}\n";
    const SECOND_HUNK_EDITED: &str = "@@ -10,2 +11,2 @@\n fn c() {}\n-fn d() {}\n+fn d3() {}\n";

    fn put_cursor_on(view: &mut DiffView, content: &str) {
        view.cursor_idx = view
            .lines
            .iter()
            .position(|line| line.content == content)
            .expect("line in the diff");
    }

    fn reviewed_hunk_headers(view: &DiffView) -> Vec<String> {
        view.lines
            .iter()
            .filter(|line| view.is_hunk_header_reviewed(line))
            .map(|line| line.content.clone())
            .collect()
    }

    #[test]
    fn marking_a_hunk_marks_only_the_hunk_under_the_cursor() {
        let mut view = lib_diff(FIRST_HUNK, SECOND_HUNK);
        put_cursor_on(&mut view, "+fn d2() {}");

        let toggle = view.toggle_hunk_reviewed();

        assert_eq!(
            toggle,
            Some(HunkReviewToggle {
                file_path: "src/lib.rs".to_string(),
                is_reviewed: true,
                reviewed_in_file: 1,
                hunks_in_file: 2,
            })
        );
        assert_eq!(reviewed_hunk_headers(&view), ["@@ -10,2 +10,2 @@"]);

        let toggle = view.toggle_hunk_reviewed().expect("cursor in a hunk");
        assert!(!toggle.is_reviewed);
        assert!(reviewed_hunk_headers(&view).is_empty());
        assert!(view.hunk_marks().is_empty());
    }

    #[test]
    fn a_file_header_row_is_in_no_hunk() {
        let mut view = lib_diff(FIRST_HUNK, SECOND_HUNK);
        put_cursor_on(&mut view, "+++ b/src/lib.rs");

        assert_eq!(view.toggle_hunk_reviewed(), None);
    }

    #[test]
    fn a_hunk_mark_survives_a_push_that_only_moves_the_hunk() {
        let mut reviewed = lib_diff(FIRST_HUNK, SECOND_HUNK);
        put_cursor_on(&mut reviewed, "+fn d2() {}");
        reviewed.toggle_hunk_reviewed();
        let saved = reviewed.hunk_marks();

        let mut moved = lib_diff(FIRST_HUNK_GROWN, SECOND_HUNK_SHIFTED);
        moved.restore_hunk_marks(&saved);

        assert_eq!(reviewed_hunk_headers(&moved), ["@@ -10,2 +11,2 @@"]);
    }

    #[test]
    fn a_hunk_mark_is_dropped_once_the_hunk_changes() {
        let mut reviewed = lib_diff(FIRST_HUNK, SECOND_HUNK);
        put_cursor_on(&mut reviewed, "+fn d2() {}");
        reviewed.toggle_hunk_reviewed();
        let saved = reviewed.hunk_marks();

        let mut edited = lib_diff(FIRST_HUNK_GROWN, SECOND_HUNK_EDITED);
        edited.restore_hunk_marks(&saved);

        assert!(reviewed_hunk_headers(&edited).is_empty());
        assert!(edited.hunk_marks().is_empty());
    }

    #[test]
    fn identical_hunks_of_one_file_are_marked_apart() {
        let twin = "@@ -1,1 +1,1 @@\n-x\n+y\n";
        let other_twin = "@@ -20,1 +20,1 @@\n-x\n+y\n";
        let mut view = lib_diff(twin, other_twin);
        view.cursor_idx = view
            .lines
            .iter()
            .rposition(|line| line.content == "+y")
            .expect("second twin");

        view.toggle_hunk_reviewed();

        assert_eq!(reviewed_hunk_headers(&view), ["@@ -20,1 +20,1 @@"]);
    }

    #[test]
    fn editing_a_marked_twin_leaves_the_other_twin_unmarked() {
        let twin = "@@ -1,1 +1,1 @@\n-x\n+y\n";
        let other_twin = "@@ -20,1 +20,1 @@\n-x\n+y\n";
        let mut reviewed = lib_diff(twin, other_twin);
        put_cursor_on(&mut reviewed, "+y");
        reviewed.toggle_hunk_reviewed();
        let saved = reviewed.hunk_marks();

        let edited_twin = "@@ -1,1 +1,1 @@\n-x\n+z\n";
        let other_twin_shifted = "@@ -20,1 +21,1 @@\n-x\n+y\n";
        let mut pushed = lib_diff(edited_twin, other_twin_shifted);
        pushed.restore_hunk_marks(&saved);

        assert!(reviewed_hunk_headers(&pushed).is_empty());
    }

    #[test]
    fn replacing_a_marked_twin_does_not_move_its_mark_to_another_twin() {
        let twin = "@@ -1,1 +1,1 @@\n-x\n+y\n";
        let other_twin = "@@ -20,1 +20,1 @@\n-x\n+y\n";
        let mut reviewed = lib_diff(twin, other_twin);
        put_cursor_on(&mut reviewed, "+y");
        reviewed.toggle_hunk_reviewed();
        let saved = reviewed.hunk_marks();

        let edited_twin = "@@ -1,1 +1,1 @@\n-x\n+z\n";
        let added_twin = "@@ -30,1 +30,1 @@\n-x\n+y\n";
        let mut pushed = lib_diff(edited_twin, &format!("{other_twin}{added_twin}"));
        pushed.restore_hunk_marks(&saved);

        assert!(reviewed_hunk_headers(&pushed).is_empty());
    }

    #[test]
    fn a_base_shift_does_not_move_a_twin_mark_onto_the_other_twin() {
        let twin = "@@ -20,1 +20,1 @@\n-x\n+y\n";
        let other_twin = "@@ -40,1 +40,1 @@\n-x\n+y\n";
        let mut reviewed = lib_diff(twin, other_twin);
        reviewed.cursor_idx = reviewed
            .lines
            .iter()
            .rposition(|line| line.content == "+y")
            .expect("second twin");
        reviewed.toggle_hunk_reviewed();
        let saved = reviewed.hunk_marks();

        let twin_rebased = "@@ -40,1 +40,1 @@\n-x\n+y\n";
        let other_twin_rebased = "@@ -60,1 +60,1 @@\n-x\n+y\n";
        let mut rebased = lib_diff(twin_rebased, other_twin_rebased);
        rebased.restore_hunk_marks(&saved);

        assert!(reviewed_hunk_headers(&rebased).is_empty());
    }

    #[test]
    fn a_twin_mark_survives_a_push_that_leaves_the_old_side_alone() {
        let twin = "@@ -20,1 +20,1 @@\n-x\n+y\n";
        let other_twin = "@@ -40,1 +40,1 @@\n-x\n+y\n";
        let mut reviewed = lib_diff(twin, other_twin);
        reviewed.cursor_idx = reviewed
            .lines
            .iter()
            .rposition(|line| line.content == "+y")
            .expect("second twin");
        reviewed.toggle_hunk_reviewed();
        let saved = reviewed.hunk_marks();

        let other_twin_moved = "@@ -40,1 +45,1 @@\n-x\n+y\n";
        let mut pushed = lib_diff(twin, other_twin_moved);
        pushed.restore_hunk_marks(&saved);

        assert_eq!(reviewed_hunk_headers(&pushed), ["@@ -40,1 +45,1 @@"]);
    }

    fn lockfile_diff() -> DiffView {
        let diff = "\
diff --git a/Cargo.lock b/Cargo.lock
--- a/Cargo.lock
+++ b/Cargo.lock
@@ -1,2 +1,2 @@
 [[package]]
-version = \"1\"
+version = \"2\"
diff --git a/src/main.rs b/src/main.rs
--- a/src/main.rs
+++ b/src/main.rs
@@ -1 +1 @@
-old
+new
";
        DiffView::new(3, "owner/repo".to_string(), diff.to_string())
    }

    fn select_tree_file(view: &mut DiffView, path: &str) {
        view.selected_visible_idx = view
            .visible_nodes
            .iter()
            .position(|node| node.file_path.as_deref() == Some(path))
            .expect("file in the tree");
        view.update_active_lines();
    }

    fn shown_rows(view: &DiffView) -> Vec<&str> {
        view.lines
            .iter()
            .map(|line| line.content.as_str())
            .collect()
    }

    #[test]
    fn the_default_config_folds_a_lockfile_into_one_row() {
        let app = App::default();
        let mut view = lockfile_diff();

        app.apply_diff_folds(&mut view);
        select_tree_file(&mut view, "Cargo.lock");

        assert_eq!(
            shown_rows(&view),
            [
                "diff --git a/Cargo.lock b/Cargo.lock",
                "--- a/Cargo.lock",
                "+++ b/Cargo.lock",
                "2 changed line(s) folded",
            ]
        );
        select_tree_file(&mut view, "src/main.rs");
        assert_eq!(shown_rows(&view).len(), 6, "other files stay unfolded");
    }

    #[test]
    fn toggling_a_folded_file_shows_its_hunks_again() {
        let mut view = lockfile_diff();
        view.fold_matching(&["*.lock".to_string()], &HashMap::new());
        select_tree_file(&mut view, "Cargo.lock");

        assert_eq!(
            view.toggle_fold(),
            Some((vec!["Cargo.lock".to_string()], false))
        );

        assert_eq!(
            shown_rows(&view),
            [
                "diff --git a/Cargo.lock b/Cargo.lock",
                "--- a/Cargo.lock",
                "+++ b/Cargo.lock",
                "@@ -1,2 +1,2 @@",
                " [[package]]",
                "-version = \"1\"",
                "+version = \"2\"",
            ]
        );
    }

    #[test]
    fn folding_a_file_drops_the_line_selection() {
        let mut view = lockfile_diff();
        select_tree_file(&mut view, "Cargo.lock");
        view.selection_start = Some(4);
        view.selection_end = Some(6);

        view.toggle_fold();

        assert_eq!((view.selection_start, view.selection_end), (None, None));
    }

    #[test]
    fn a_session_fold_choice_wins_over_the_configured_globs() {
        let mut view = lockfile_diff();
        let overrides = HashMap::from([
            ("Cargo.lock".to_string(), false),
            ("src/main.rs".to_string(), true),
        ]);

        view.fold_matching(&["*.lock".to_string()], &overrides);

        assert_eq!(
            view.folded_files,
            HashSet::from(["src/main.rs".to_string()])
        );
    }

    #[test]
    fn jumping_to_a_comment_in_a_folded_file_unfolds_it() {
        let mut view = lockfile_diff();
        view.fold_matching(&["*.lock".to_string()], &HashMap::new());

        let position = NotePosition {
            new_path: Some("Cargo.lock".to_string()),
            old_path: Some("Cargo.lock".to_string()),
            new_line: Some(2),
            old_line: None,
            start_line: None,
            line_range: None,
        };
        assert_eq!(
            view.jump_to_anchor(&position).as_deref(),
            Some("Cargo.lock")
        );

        assert!(view.folded_files.is_empty());
        assert_eq!(view.lines[view.cursor_idx].content, "+version = \"2\"");
    }
}

#[cfg(test)]
mod project_tab_tests {
    use super::*;
    use crate::domain::projects::{FieldInput, ProjectBoard};

    const PROJECT: &str = r#"{"id":"PVT_1","number":1,"title":"P","items":{"totalCount":2}}"#;
    const FIELDS: &str = r#"{"fields":[
        {"id":"F_status","name":"Status","type":"ProjectV2SingleSelectField","options":[{"id":"o_todo","name":"Todo"},{"id":"o_done","name":"Done"}]},
        {"id":"F_priority","name":"Priority","type":"ProjectV2SingleSelectField","options":[{"id":"p_high","name":"High"},{"id":"p_low","name":"Low"}]},
        {"id":"F_due","name":"Due","type":"ProjectV2Field"},
        {"id":"F_points","name":"Points","type":"ProjectV2Field"}
    ]}"#;
    const ITEMS: &str = r#"{"items":[
        {"id":"I1","content":{"type":"Issue","number":1,"title":"one"},"status":"Done","priority":"High","due":"2026-12-24"}
    ]}"#;

    fn board() -> ProjectBoard {
        ProjectBoard::parse(PROJECT, FIELDS, ITEMS).unwrap()
    }

    fn dialog_for(field_name: &str, current: Option<&str>) -> SubmitDialog {
        let board = board();
        let field = board.fields.iter().find(|f| f.name == field_name).unwrap();
        let editor = board.editor(field).unwrap();
        let mut edit = board.field_edit(&board.items[0], field, editor);
        if let Some(current) = current {
            edit.current = current.to_string();
        }
        SubmitDialog::build(
            ConfirmAction::EditProjectField(Box::new(edit)),
            &App::default(),
        )
    }

    fn github_client() -> crate::domain::client::GitlabClient {
        crate::domain::client::GitlabClient {
            is_github: true,
            backend: crate::backend::create_backend(true),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
            project_pick: None,
        }
    }

    #[test]
    fn a_typed_value_that_is_not_a_date_blocks_submit_with_its_reason() {
        let dialog = dialog_for("Due", Some("soon"));
        assert_eq!(
            dialog.submit_blocker().as_deref(),
            Some("soon is not a date, use YYYY-MM-DD")
        );
    }

    #[test]
    fn a_typed_date_submits_as_the_item_edit_by_id() {
        let dialog = dialog_for("Due", None);
        assert_eq!(dialog.submit_blocker(), None);
        let edit = dialog.project_item_edit().unwrap().unwrap();
        assert_eq!(edit.input, FieldInput::Date("2026-12-24".to_string()));
        assert_eq!(edit.field_id, "F_due");
        assert_eq!(edit.item_id, "I1");
        assert_eq!(edit.project_id, "PVT_1");
    }

    fn press(dialog: &mut SubmitDialog, keys: &[crossterm::event::KeyCode]) {
        for &code in keys {
            dialog.form.handle_key(&crossterm::event::KeyEvent::new(
                code,
                crossterm::event::KeyModifiers::NONE,
            ));
        }
    }

    #[test]
    fn a_field_no_item_holds_opens_on_its_type_and_sends_the_picked_one() {
        use crossterm::event::KeyCode;
        let mut dialog = dialog_for("Points", None);
        let type_radio = dialog.form.path_of(SubmitDialog::PROJECT_TYPE).unwrap();
        assert_eq!(dialog.form.focus(), crate::form::Focus::Group(type_radio));
        assert_eq!(
            dialog
                .form
                .radio(SubmitDialog::PROJECT_TYPE)
                .unwrap()
                .choices,
            ["Text", "Number", "Date"]
        );

        press(
            &mut dialog,
            &[
                KeyCode::Char('j'),
                KeyCode::Char(' '),
                KeyCode::Tab,
                KeyCode::Char('8'),
            ],
        );

        let edit = dialog.project_item_edit().unwrap().unwrap();
        assert_eq!(edit.input, FieldInput::Number(8.0));
        assert_eq!(edit.field_id, "F_points");
    }

    #[test]
    fn a_field_holding_only_dates_takes_text_once_text_is_picked() {
        use crossterm::event::KeyCode;
        let mut dialog = dialog_for("Due", Some("soon"));
        assert_eq!(
            dialog.submit_blocker().as_deref(),
            Some("soon is not a date, use YYYY-MM-DD")
        );

        press(
            &mut dialog,
            &[KeyCode::BackTab, KeyCode::Char('j'), KeyCode::Char(' ')],
        );

        assert_eq!(dialog.submit_blocker(), None);
        let edit = dialog.project_item_edit().unwrap().unwrap();
        assert_eq!(edit.input, FieldInput::Text("soon".to_string()));
    }

    #[test]
    fn the_status_dialog_preselects_the_current_option_and_is_a_move() {
        let dialog = dialog_for("Status", None);
        assert_eq!(dialog.form.title, "Move #1 one");
        let edit = dialog.project_item_edit().unwrap().unwrap();
        assert_eq!(edit.input, FieldInput::Choice("o_done".to_string()));
    }

    #[test]
    fn a_non_move_choice_dialog_offers_a_clear_entry_before_its_options() {
        let dialog = dialog_for("Priority", None);
        assert_eq!(dialog.form.title, "Set Priority of #1 one");
        let radio = dialog.form.radio(SubmitDialog::PROJECT_VALUE).unwrap();
        assert_eq!(radio.choices, ["Clear", "High", "Low"]);
        assert_eq!(radio.selected, 1);
        let edit = dialog.project_item_edit().unwrap().unwrap();
        assert_eq!(edit.input, FieldInput::Choice("p_high".to_string()));
    }

    #[test]
    fn other_dialogs_have_no_project_edit() {
        let dialog = SubmitDialog::build(ConfirmAction::MarkAllTodosRead, &App::default());
        assert!(dialog.project_item_edit().is_none());
    }

    #[test]
    fn only_a_host_with_boards_offers_the_projects_tab() {
        assert!(Tab::Projects.is_offered_with(Capabilities::LIST_PROJECTS));
        assert!(!Tab::Projects.is_offered_with(Capabilities::all() - Capabilities::LIST_PROJECTS));
        assert!(Tab::Issues.is_offered_with(Capabilities::empty()));
    }

    #[test]
    fn github_lists_projects_in_a_repository_and_an_organization_and_gitlab_never() {
        let repository = crate::scope::Scope::Repository("o/r".into());
        let organization = crate::scope::Scope::Group("o".into());
        for scope in [&repository, &organization] {
            assert!(
                BackendKind::GitHub
                    .capabilities(scope)
                    .contains(Capabilities::LIST_PROJECTS)
            );
            assert!(
                !BackendKind::GitLab
                    .capabilities(scope)
                    .contains(Capabilities::LIST_PROJECTS)
            );
        }
    }

    #[test]
    fn the_tab_stays_in_the_list_until_the_host_is_known_and_leaves_with_gitlab() {
        let mut app = App::default();
        assert!(app.available_tabs().contains(&Tab::Projects));
        app.active_tab = Tab::Projects;

        let mut gitlab = github_client();
        gitlab.is_github = false;
        gitlab.backend = crate::backend::create_backend(false);
        app.gitlab_client = Some(gitlab);
        app.land_on_available_tab();

        assert!(!app.available_tabs().contains(&Tab::Projects));
        assert_ne!(app.active_tab, Tab::Projects);
    }

    #[test]
    fn the_first_board_fetched_is_remembered_as_the_picked_project() {
        let mut app = App {
            scope: crate::scope::Scope::Repository("owner/repo".into()),
            gitlab_client: Some(github_client()),
            ..App::default()
        };

        app.apply_project_board(board());

        let pick = app.gitlab_client.unwrap().project_pick.unwrap();
        assert_eq!((pick.owner.as_str(), pick.number), ("owner", 1));
        assert_eq!(app.project_items.items().len(), 1);
    }

    /// An app showing `board()` on the Projects tab, its table view built.
    fn app_showing_board() -> App {
        let mut app = App {
            active_tab: Tab::Projects,
            ..App::default()
        };
        app.apply_project_board(board());
        app.sync_list_views();
        app
    }

    fn board_card_ids(app: &App) -> Vec<String> {
        let items = &app.projects.board.as_ref().unwrap().items;
        app.project_columns()
            .iter()
            .flat_map(|column| column.items.iter().map(|&index| items[index].id.clone()))
            .collect()
    }

    #[test]
    fn flipping_the_view_carries_the_highlighted_card_to_the_table() {
        let mut app = app_showing_board();
        assert_eq!(
            app.selected_project_item().map(|item| item.id.as_str()),
            Some("I1")
        );

        app.flip_project_view();

        assert_eq!(app.projects.view, ProjectView::Table);
        app.sync_list_views();
        assert_eq!(
            app.selected_project_item().map(|item| item.id.as_str()),
            Some("I1")
        );
    }

    #[test]
    fn column_filters_narrow_the_board_like_the_table() {
        let mut app = app_showing_board();
        app.column_filters.insert(
            Tab::Projects,
            HashMap::from([("Status".to_string(), HashSet::from(["Todo".to_string()]))]),
        );
        app.sync_list_views();

        assert_eq!(board_card_ids(&app), Vec::<String>::new());
    }

    #[test]
    fn a_search_spanning_two_columns_hides_the_card_from_the_board_like_the_table() {
        let mut app = app_showing_board();
        app.search_query = "oneDone".to_string();
        app.sync_list_views();

        assert_eq!(app.project_items.view_rows().count(), 0);
        assert_eq!(board_card_ids(&app), Vec::<String>::new());
    }

    #[test]
    fn a_search_the_table_matches_keeps_the_card_on_the_board() {
        let mut app = app_showing_board();
        app.search_query = "one".to_string();
        app.sync_list_views();

        assert_eq!(board_card_ids(&app), vec!["I1".to_string()]);
    }
}
