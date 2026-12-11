//! GitHub Projects (v2) boards, read through `gh project`.
//!
//! One project is four reads: `project list` (the picker, and the default
//! project when none was picked), `project view` (id, title, item count),
//! `project field-list` and `project item-list`. [`ProjectBoard::parse`]
//! joins the last three. An item's JSON keys each field value by the field's
//! name with its first letter lowered (`Story Points` is `story Points`,
//! a name starting outside ASCII becomes one U+FFFD per byte of that first
//! character: see `item_key`), so values are re-keyed by field id, which is
//! also what `project item-edit` takes.
//!
//! * The board's columns are the options of the `Status` field in their own
//!   order, preceded by `No Status` while an item has none
//!   ([`ProjectBoard::columns`]). A project without a `Status` field is one
//!   column.
//! * `gh` reports a text, number or date field as the same `ProjectV2Field`
//!   (`field-list` leaves out the field's data type), so
//!   [`ProjectBoard::editor`] reads the type from the values the items hold:
//!   numbers, else text. When the values cannot tell (no item has set the
//!   field, or every value is `YYYY-MM-DD`, which a text field may hold
//!   too), the dialog asks for the type ([`FieldEditor::value_types`]). An
//!   iteration field is editable only while an item holds one of its
//!   iterations, because `field-list` does not
//!   list them. The built-in fields (`Title`, `Assignees`, `Labels`, ...)
//!   have no `item-edit` flag and are never offered.
//! * Edits go out by node id ([`ProjectItemEdit::cli_args`]), never by name,
//!   so a renamed option or a field named like a flag cannot change the call.
//! * `gh` words a token without the `project` scopes as `your authentication
//!   token is missing required scopes [...]`; [`missing_scope_message`]
//!   turns that into the toast text.

use std::collections::HashMap;

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;

use crate::domain::client::GitlabClient;
use crate::scope::Scope;

pub const STATUS_FIELD: &str = "Status";
pub const NO_STATUS_COLUMN: &str = "No Status";
pub const UNGROUPED_COLUMN: &str = "Items";

const PRIORITY_FIELD: &str = "Priority";
const ASSIGNEES_FIELD: &str = "Assignees";
const ESTIMATE_FIELDS: [&str; 2] = ["Estimate", "Story Points"];
const READ_ONLY_FIELDS: [&str; 12] = [
    "Title",
    "Assignees",
    "Labels",
    "Linked pull requests",
    "Milestone",
    "Repository",
    "Reviewers",
    "Parent issue",
    "Sub-issues progress",
    "Tracks",
    "Tracked by",
    "Type",
];
/// The most projects the picker lists.
const PROJECT_LIST_LIMIT: usize = 100;
/// Items fetched per unit of `page_size`, as the other GitHub lists do.
const ITEMS_PER_PAGE_BUDGET: usize = 10;
const SUBLINE_SEPARATOR: &str = " \u{b7} ";
const MISSING_SCOPE_MARKER: &str = "missing required scopes";

/// Who owns the projects of `scope`: the repository's owner, or the
/// organization itself.
pub fn owner_of(scope: &Scope) -> &str {
    let path = scope.as_str();
    path.split_once('/').map_or(path, |(owner, _)| owner)
}

/// The project the tab shows: its owner and number, as `gh project` takes
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectPick {
    pub owner: String,
    pub number: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSummary {
    pub id: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub item_count: u64,
    pub is_closed: bool,
}

impl ProjectSummary {
    /// The picker's row. It starts with `#<number>`, which the pick is read
    /// back from.
    pub fn label(&self) -> String {
        let closed = if self.is_closed { ", closed" } else { "" };
        format!(
            "#{} {} ({} items{closed})",
            self.number, self.title, self.item_count
        )
    }
}

/// The project number a picker row from [`ProjectSummary::label`] names.
pub fn number_of_label(label: &str) -> Option<u64> {
    label
        .strip_prefix('#')?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[derive(Deserialize)]
struct RawProject {
    id: String,
    number: u64,
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    closed: bool,
    #[serde(default)]
    items: RawCount,
}

#[derive(Deserialize, Default)]
struct RawCount {
    #[serde(default, rename = "totalCount")]
    total_count: u64,
}

impl From<RawProject> for ProjectSummary {
    fn from(raw: RawProject) -> Self {
        Self {
            id: raw.id,
            number: raw.number,
            title: raw.title,
            url: raw.url,
            item_count: raw.items.total_count,
            is_closed: raw.closed,
        }
    }
}

/// `gh project list --format json`.
pub fn parse_project_list(raw: &str) -> Result<Vec<ProjectSummary>> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default)]
        projects: Vec<RawProject>,
    }
    let reply: Reply = serde_json::from_str(raw).context("reading the project list")?;
    Ok(reply.projects.into_iter().map(Into::into).collect())
}

/// `gh project view --format json`.
pub fn parse_project(raw: &str) -> Result<ProjectSummary> {
    let project: RawProject = serde_json::from_str(raw).context("reading the project")?;
    Ok(project.into())
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FieldOption {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    SingleSelect,
    Iteration,
    /// Text, number or date: `gh` does not tell them apart.
    Plain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectField {
    pub id: String,
    pub name: String,
    pub kind: FieldKind,
    pub options: Vec<FieldOption>,
}

impl ProjectField {
    fn is_named(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }
}

/// `gh project field-list --format json`.
pub fn parse_fields(raw: &str) -> Result<Vec<ProjectField>> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default)]
        fields: Vec<RawField>,
    }
    #[derive(Deserialize)]
    struct RawField {
        id: String,
        name: String,
        #[serde(rename = "type")]
        type_name: String,
        #[serde(default)]
        options: Vec<FieldOption>,
    }
    let reply: Reply = serde_json::from_str(raw).context("reading the project fields")?;
    Ok(reply
        .fields
        .into_iter()
        .map(|field| ProjectField {
            kind: match field.type_name.as_str() {
                "ProjectV2SingleSelectField" => FieldKind::SingleSelect,
                "ProjectV2IterationField" => FieldKind::Iteration,
                _ => FieldKind::Plain,
            },
            id: field.id,
            name: field.name,
            options: field.options,
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    Text(String),
    Number(f64),
    List(Vec<String>),
    Iteration(FieldOption),
}

impl FieldValue {
    fn from_json(value: &Value) -> Option<Self> {
        match value {
            Value::String(text) if !text.is_empty() => Some(Self::Text(text.clone())),
            Value::Number(number) => number.as_f64().map(Self::Number),
            Value::Array(entries) => {
                let names: Vec<String> = entries
                    .iter()
                    .filter_map(|entry| entry.as_str().map(str::to_string))
                    .collect();
                (!names.is_empty()).then_some(Self::List(names))
            }
            Value::Object(object) => {
                let title = object.get("title")?.as_str()?.to_string();
                Some(match object.get("iterationId").and_then(Value::as_str) {
                    Some(id) => Self::Iteration(FieldOption {
                        id: id.to_string(),
                        name: title,
                    }),
                    None => Self::Text(title),
                })
            }
            _ => None,
        }
    }

    pub fn display(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Number(number) => format_number(*number),
            Self::List(names) => names.join(", "),
            Self::Iteration(iteration) => iteration.name.clone(),
        }
    }
}

fn format_number(number: f64) -> String {
    if number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{number:.0}")
    } else {
        number.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Issue,
    PullRequest,
    Draft,
    Other,
}

impl ItemKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Issue => "Issue",
            Self::PullRequest => "PR",
            Self::Draft => "Draft",
            Self::Other => "Item",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectItem {
    pub id: String,
    pub kind: ItemKind,
    pub number: Option<u64>,
    pub title: String,
    pub body: String,
    pub repository: String,
    pub url: String,
    pub status: Option<String>,
    pub priority: Option<String>,
    pub assignees: Vec<String>,
    pub estimate: Option<String>,
    values: HashMap<String, FieldValue>,
}

impl ProjectItem {
    /// `#402`, or `draft` for an item that is no issue or pull request.
    pub fn reference(&self) -> String {
        match self.number {
            Some(number) => format!("#{number}"),
            None => "draft".to_string(),
        }
    }

    pub fn value_of(&self, field: &ProjectField) -> Option<&FieldValue> {
        self.values.get(&field.id)
    }

    /// The card's muted line: priority, the first assignee and the estimate,
    /// whichever the item has. `None` when it has none.
    pub fn subline(&self) -> Option<String> {
        let assignee = self.assignees.first().map(|login| {
            let others = self.assignees.len() - 1;
            if others == 0 {
                format!("@{login}")
            } else {
                format!("@{login} +{others}")
            }
        });
        let parts: Vec<String> = [self.priority.clone(), assignee, self.estimate.clone()]
            .into_iter()
            .flatten()
            .collect();
        (!parts.is_empty()).then(|| parts.join(SUBLINE_SEPARATOR))
    }

    fn parse(value: &Value, fields: &[ProjectField]) -> Option<Self> {
        let id = value.get("id")?.as_str()?.to_string();
        let content = value.get("content").filter(|content| content.is_object());
        let text_of = |source: Option<&Value>, key: &str| {
            source
                .and_then(|object| object.get(key))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let kind = match content.and_then(|c| c.get("type")).and_then(Value::as_str) {
            Some("Issue") => ItemKind::Issue,
            Some("PullRequest") => ItemKind::PullRequest,
            Some("DraftIssue") => ItemKind::Draft,
            _ => ItemKind::Other,
        };
        let mut title = text_of(content, "title");
        if title.is_empty() {
            title = text_of(Some(value), "title");
        }
        let values: HashMap<String, FieldValue> = fields
            .iter()
            .filter_map(|field| {
                let json = value.get(item_key(&field.name))?;
                Some((field.id.clone(), FieldValue::from_json(json)?))
            })
            .collect();
        let named = |name: &str| {
            let field = fields.iter().find(|field| field.is_named(name))?;
            values.get(&field.id)
        };
        let status = named(STATUS_FIELD).map(FieldValue::display);
        let priority = named(PRIORITY_FIELD).map(FieldValue::display);
        let assignees = match named(ASSIGNEES_FIELD) {
            Some(FieldValue::List(logins)) => logins.clone(),
            _ => Vec::new(),
        };
        let estimate = ESTIMATE_FIELDS
            .iter()
            .find_map(|name| named(name))
            .map(|estimate| match estimate {
                FieldValue::Number(_) => format!("{} pts", estimate.display()),
                other => other.display(),
            });
        Some(Self {
            id,
            kind,
            number: content
                .and_then(|c| c.get("number"))
                .and_then(Value::as_u64),
            body: text_of(content, "body"),
            repository: text_of(content, "repository"),
            url: text_of(content, "url"),
            title,
            status,
            priority,
            assignees,
            estimate,
            values,
        })
    }
}

/// The key `gh project item-list` gives `name`'s values. `camelCase` in gh's
/// `queries.go` lowercases the first byte, not the first Unicode character:
/// for a name starting outside ASCII, Go's lowercasing and its JSON encoder
/// each replace one invalid byte with U+FFFD, so the emitted key has one
/// U+FFFD per byte of the original first character, not a lowercased one.
fn item_key(name: &str) -> String {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut key = String::with_capacity(name.len());
    if first.is_ascii() {
        key.push(first.to_ascii_lowercase());
    } else {
        key.extend(std::iter::repeat_n(
            char::REPLACEMENT_CHARACTER,
            first.len_utf8(),
        ));
    }
    key.push_str(chars.as_str());
    key
}

/// One board column: a `Status` option and the indices (into
/// [`ProjectBoard::items`]) of the items in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardColumn {
    pub name: String,
    pub option_id: Option<String>,
    pub items: Vec<usize>,
}

impl BoardColumn {
    /// Whether the column holds finished work, which the board marks with a
    /// check.
    pub fn is_done(&self) -> bool {
        ["done", "closed", "completed"]
            .iter()
            .any(|name| self.name.eq_ignore_ascii_case(name))
    }
}

/// How a field's value is entered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldEditor {
    Choice(Vec<FieldOption>),
    Iteration(Vec<FieldOption>),
    Text,
    Number,
    Date,
    /// No item holds a value, so the type is picked in the dialog.
    UnknownType,
    /// Every value is a date, which a text field may hold too.
    DateOrText,
}

/// A type a text, number or date field can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    Text,
    Number,
    Date,
}

impl ValueType {
    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Number => "Number",
            Self::Date => "Date",
        }
    }

    fn editor(self) -> FieldEditor {
        match self {
            Self::Text => FieldEditor::Text,
            Self::Number => FieldEditor::Number,
            Self::Date => FieldEditor::Date,
        }
    }
}

impl FieldEditor {
    /// The options a radio offers, for the editors that pick one.
    pub fn options(&self) -> Option<&[FieldOption]> {
        match self {
            Self::Choice(options) | Self::Iteration(options) => Some(options),
            Self::Text | Self::Number | Self::Date | Self::UnknownType | Self::DateOrText => None,
        }
    }

    /// The types the dialog offers for a field whose values do not tell its
    /// type, the likeliest first. Empty for every other editor.
    pub fn value_types(&self) -> &'static [ValueType] {
        match self {
            Self::UnknownType => &[ValueType::Text, ValueType::Number, ValueType::Date],
            Self::DateOrText => &[ValueType::Date, ValueType::Text],
            Self::Choice(_) | Self::Iteration(_) | Self::Text | Self::Number | Self::Date => &[],
        }
    }

    /// What typing `input` sets. Empty input clears the field.
    pub fn parse_input(&self, input: &str) -> Result<FieldInput, String> {
        let input = input.trim();
        if input.is_empty() {
            return Ok(FieldInput::Clear);
        }
        match self {
            Self::Text => Ok(FieldInput::Text(input.to_string())),
            Self::Number => input
                .parse::<f64>()
                .ok()
                .filter(|number| number.is_finite())
                .map(FieldInput::Number)
                .ok_or_else(|| format!("{input} is not a number")),
            Self::Date => chrono::NaiveDate::parse_from_str(input, DATE_FORMAT)
                .map(|date| FieldInput::Date(date.format(DATE_FORMAT).to_string()))
                .map_err(|_| format!("{input} is not a date, use YYYY-MM-DD")),
            Self::Choice(_) | Self::Iteration(_) | Self::UnknownType | Self::DateOrText => {
                Err("pick one of the options".to_string())
            }
        }
    }
}

const DATE_FORMAT: &str = "%Y-%m-%d";

/// A value for `gh project item-edit`.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldInput {
    Choice(String),
    Iteration(String),
    Text(String),
    Number(f64),
    Date(String),
    Clear,
}

/// One `gh project item-edit` call, addressed by node ids.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectItemEdit {
    pub project_id: String,
    pub item_id: String,
    pub field_id: String,
    pub input: FieldInput,
}

impl ProjectItemEdit {
    pub fn cli_args(&self) -> Vec<String> {
        let mut args: Vec<String> = [
            "project",
            "item-edit",
            "--id",
            &self.item_id,
            "--project-id",
            &self.project_id,
            "--field-id",
            &self.field_id,
        ]
        .map(str::to_string)
        .to_vec();
        let (flag, value) = match &self.input {
            FieldInput::Choice(id) => ("--single-select-option-id", Some(id.clone())),
            FieldInput::Iteration(id) => ("--iteration-id", Some(id.clone())),
            FieldInput::Text(text) => ("--text", Some(text.clone())),
            FieldInput::Number(number) => ("--number", Some(format_number(*number))),
            FieldInput::Date(date) => ("--date", Some(date.clone())),
            FieldInput::Clear => ("--clear", None),
        };
        args.push(flag.to_string());
        args.extend(value);
        args
    }
}

/// What the field dialog is editing: one field of one item, and how its new
/// value is entered.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectFieldEdit {
    pub project_id: String,
    pub item_id: String,
    /// `#402 Rate limiter`.
    pub item_label: String,
    pub field: ProjectField,
    pub editor: FieldEditor,
    /// The item's value now, empty when it has none.
    pub current: String,
    /// The field is the board's `Status`, so the dialog reads as a move.
    pub is_move: bool,
}

impl ProjectFieldEdit {
    /// The call that sets what the dialog holds: option `choice` for an
    /// editor that picks one, else `typed`, read as the type at `choice` of
    /// [`FieldEditor::value_types`] for a field whose values do not tell it.
    pub fn edit_with(&self, choice: usize, typed: &str) -> Result<ProjectItemEdit, String> {
        let input = match &self.editor {
            FieldEditor::Choice(options) => {
                self.choice_input(options, choice, FieldInput::Choice)?
            }
            FieldEditor::Iteration(options) => {
                self.choice_input(options, choice, FieldInput::Iteration)?
            }
            FieldEditor::Text | FieldEditor::Number | FieldEditor::Date => {
                self.editor.parse_input(typed)?
            }
            FieldEditor::UnknownType | FieldEditor::DateOrText => self
                .editor
                .value_types()
                .get(choice)
                .ok_or_else(|| "pick its type".to_string())?
                .editor()
                .parse_input(typed)?,
        };
        Ok(ProjectItemEdit {
            project_id: self.project_id.clone(),
            item_id: self.item_id.clone(),
            field_id: self.field.id.clone(),
            input,
        })
    }

    /// `choice` against a radio's options: index 0 clears the field unless
    /// the dialog is the `Status` move, which offers no Clear entry because
    /// every card belongs to some column.
    fn choice_input(
        &self,
        options: &[FieldOption],
        choice: usize,
        make: impl Fn(String) -> FieldInput,
    ) -> Result<FieldInput, String> {
        let option = if self.is_move {
            options.get(choice)
        } else if choice == 0 {
            return Ok(FieldInput::Clear);
        } else {
            options.get(choice - 1)
        };
        option
            .map(|option| make(option.id.clone()))
            .ok_or_else(|| "pick one of the options".to_string())
    }
}

/// A project with its fields and items, as one board.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectBoard {
    pub project: ProjectSummary,
    pub fields: Vec<ProjectField>,
    pub items: Vec<ProjectItem>,
}

impl ProjectBoard {
    /// Joins the three replies: `project view`, `project field-list` and
    /// `project item-list`, each with `--format json`.
    pub fn parse(project: &str, fields: &str, items: &str) -> Result<Self> {
        let project = parse_project(project)?;
        let fields = parse_fields(fields)?;
        let reply: Value = serde_json::from_str(items).context("reading the project items")?;
        let items = reply
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| ProjectItem::parse(item, &fields))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            project,
            fields,
            items,
        })
    }

    pub fn status_field(&self) -> Option<&ProjectField> {
        self.fields
            .iter()
            .find(|field| field.is_named(STATUS_FIELD) && field.kind == FieldKind::SingleSelect)
    }

    /// The board's columns holding the items `keep` accepts. Every `Status`
    /// option has one, even empty.
    pub fn columns(&self, keep: impl Fn(&ProjectItem) -> bool) -> Vec<BoardColumn> {
        let kept: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| keep(item))
            .map(|(index, _)| index)
            .collect();
        let Some(status) = self.status_field() else {
            return vec![BoardColumn {
                name: UNGROUPED_COLUMN.to_string(),
                option_id: None,
                items: kept,
            }];
        };
        let is_listed = |item: &ProjectItem| {
            item.status
                .as_ref()
                .is_some_and(|name| status.options.iter().any(|option| &option.name == name))
        };
        let unlisted: Vec<usize> = kept
            .iter()
            .copied()
            .filter(|&index| !is_listed(&self.items[index]))
            .collect();
        let mut columns = Vec::new();
        if !unlisted.is_empty() {
            columns.push(BoardColumn {
                name: NO_STATUS_COLUMN.to_string(),
                option_id: None,
                items: unlisted,
            });
        }
        columns.extend(status.options.iter().map(|option| {
            BoardColumn {
                name: option.name.clone(),
                option_id: Some(option.id.clone()),
                items: kept
                    .iter()
                    .copied()
                    .filter(|&index| self.items[index].status.as_ref() == Some(&option.name))
                    .collect(),
            }
        }));
        columns
    }

    /// How `field` is edited, `None` for a field `gh project item-edit`
    /// cannot set.
    pub fn editor(&self, field: &ProjectField) -> Option<FieldEditor> {
        match field.kind {
            FieldKind::SingleSelect => {
                (!field.options.is_empty()).then(|| FieldEditor::Choice(field.options.clone()))
            }
            FieldKind::Iteration => {
                let mut iterations: Vec<FieldOption> = Vec::new();
                for item in &self.items {
                    if let Some(FieldValue::Iteration(iteration)) = item.value_of(field)
                        && !iterations.contains(iteration)
                    {
                        iterations.push(iteration.clone());
                    }
                }
                (!iterations.is_empty()).then_some(FieldEditor::Iteration(iterations))
            }
            FieldKind::Plain => {
                if READ_ONLY_FIELDS.iter().any(|name| field.is_named(name)) {
                    return None;
                }
                let values: Vec<&FieldValue> = self
                    .items
                    .iter()
                    .filter_map(|item| item.value_of(field))
                    .collect();
                Some(plain_editor(&values))
            }
        }
    }

    /// The fields `f` offers: every editable one but `Status`, which `m`
    /// sets.
    pub fn editable_fields(&self) -> Vec<(&ProjectField, FieldEditor)> {
        let status = self.status_field();
        self.fields
            .iter()
            .filter(|field| Some(*field) != status)
            .filter_map(|field| Some((field, self.editor(field)?)))
            .collect()
    }

    /// The dialog for editing `field` of `item`.
    pub fn field_edit(
        &self,
        item: &ProjectItem,
        field: &ProjectField,
        editor: FieldEditor,
    ) -> ProjectFieldEdit {
        ProjectFieldEdit {
            project_id: self.project.id.clone(),
            item_id: item.id.clone(),
            item_label: format!("{} {}", item.reference(), item.title),
            current: self.current_text(item, field),
            is_move: self.status_field() == Some(field),
            field: field.clone(),
            editor,
        }
    }

    pub fn item(&self, id: &str) -> Option<&ProjectItem> {
        self.items.iter().find(|item| item.id == id)
    }

    /// `item`'s value of `field` as the line input starts out.
    pub fn current_text(&self, item: &ProjectItem, field: &ProjectField) -> String {
        item.value_of(field)
            .map(FieldValue::display)
            .unwrap_or_default()
    }
}

fn plain_editor(values: &[&FieldValue]) -> FieldEditor {
    let is_date = |value: &&FieldValue| {
        matches!(value, FieldValue::Text(text)
            if chrono::NaiveDate::parse_from_str(text, DATE_FORMAT).is_ok())
    };
    if values.is_empty() {
        FieldEditor::UnknownType
    } else if values
        .iter()
        .all(|value| matches!(value, FieldValue::Number(_)))
    {
        FieldEditor::Number
    } else if values.iter().all(is_date) {
        FieldEditor::DateOrText
    } else {
        FieldEditor::Text
    }
}

/// A token without the `project` scopes. Its text is the whole toast.
#[derive(Debug)]
pub struct MissingScope(pub String);

impl std::fmt::Display for MissingScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MissingScope {}

pub async fn list_projects(client: &GitlabClient, scope: &Scope) -> Result<Vec<ProjectSummary>> {
    client
        .backend
        .list_projects(owner_of(scope), PROJECT_LIST_LIMIT)
        .await
}

/// The picked project's board, or the first open project of the owner's
/// when none was picked yet.
pub async fn fetch_board(client: &GitlabClient, scope: &Scope) -> Result<ProjectBoard> {
    let pick = match &client.project_pick {
        Some(pick) => (**pick).clone(),
        None => {
            let owner = owner_of(scope);
            let projects = list_projects(client, scope).await?;
            let first = projects
                .iter()
                .find(|project| !project.is_closed)
                .with_context(|| format!("{owner} has no open projects"))?;
            ProjectPick {
                owner: owner.to_string(),
                number: first.number,
            }
        }
    };
    client
        .backend
        .get_project_board(&pick, client.page_size * ITEMS_PER_PAGE_BUDGET)
        .await
}

pub async fn edit_item(client: &GitlabClient, edit: &ProjectItemEdit) -> Result<()> {
    client.backend.edit_project_item(edit).await
}

/// The toast for `gh`'s missing-scope failure, `None` for any other error.
/// `error` is the text `gh` printed, which names the scopes in brackets.
pub fn missing_scope_message(error: &str) -> Option<String> {
    let after = error.split_once(MISSING_SCOPE_MARKER)?.1;
    let scopes = after
        .trim_start()
        .strip_prefix('[')?
        .split_once(']')?
        .0
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(",");
    if scopes.is_empty() {
        return None;
    }
    Some(format!(
        "The GitHub token lacks the project scope ({scopes}). Run: gh auth refresh -s project"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = r#"{"id":"PVT_7","number":7,"title":"Roadmap Q4","url":"https://github.com/orgs/acme/projects/7","closed":false,"items":{"totalCount":4},"fields":{"totalCount":6},"owner":{"type":"Organization","login":"acme"}}"#;

    const FIELDS: &str = r#"{"fields":[
        {"id":"F_title","name":"Title","type":"ProjectV2Field"},
        {"id":"F_assignees","name":"Assignees","type":"ProjectV2Field"},
        {"id":"F_status","name":"Status","type":"ProjectV2SingleSelectField","options":[{"id":"o_todo","name":"Todo"},{"id":"o_doing","name":"In progress"},{"id":"o_done","name":"Done"}]},
        {"id":"F_priority","name":"Priority","type":"ProjectV2SingleSelectField","options":[{"id":"p0","name":"P0"},{"id":"p1","name":"P1"}]},
        {"id":"F_estimate","name":"Estimate","type":"ProjectV2Field"},
        {"id":"F_notes","name":"Notes","type":"ProjectV2Field"},
        {"id":"F_due","name":"Due","type":"ProjectV2Field"},
        {"id":"F_sprint","name":"Sprint","type":"ProjectV2IterationField"}
    ],"totalCount":8}"#;

    const ITEMS: &str = r#"{"items":[
        {"id":"PVTI_1","content":{"type":"Issue","number":402,"title":"Rate limiter","body":"b","repository":"acme/app","url":"https://github.com/acme/app/issues/402"},"title":"Rate limiter","status":"Todo","priority":"P1","assignees":["ana"],"notes":"hello","due":"2026-12-24"},
        {"id":"PVTI_2","content":{"type":"PullRequest","number":381,"title":"v0.10.0 features","body":"","repository":"acme/app","url":"https://github.com/acme/app/pull/381"},"title":"v0.10.0 features","status":"In progress","priority":"P0","assignees":["rc","ana"],"estimate":3,"sprint":{"title":"Sprint 4","startDate":"2026-12-01","duration":14,"iterationId":"it4"},"due":"2026-12-31"},
        {"id":"PVTI_3","content":{"type":"DraftIssue","title":"Idea","body":"draft"},"title":"Idea"},
        {"id":"PVTI_4","content":{"type":"Issue","number":350,"title":"Theme loader","body":"","repository":"acme/app","url":"https://github.com/acme/app/issues/350"},"title":"Theme loader","status":"Done","assignees":["sam"],"estimate":2.5}
    ],"totalCount":4}"#;

    fn board() -> ProjectBoard {
        ProjectBoard::parse(PROJECT, FIELDS, ITEMS).unwrap()
    }

    #[test]
    fn project_list_reads_number_title_and_item_count() {
        let raw = format!(r#"{{"projects":[{PROJECT}],"totalCount":1}}"#);
        let projects = parse_project_list(&raw).unwrap();
        assert_eq!(
            projects,
            vec![ProjectSummary {
                id: "PVT_7".into(),
                number: 7,
                title: "Roadmap Q4".into(),
                url: "https://github.com/orgs/acme/projects/7".into(),
                item_count: 4,
                is_closed: false,
            }]
        );
    }

    #[test]
    fn picker_label_round_trips_to_the_project_number() {
        let project = board().project;
        assert_eq!(project.label(), "#7 Roadmap Q4 (4 items)");
        assert_eq!(number_of_label(&project.label()), Some(7));
        assert_eq!(number_of_label("Roadmap"), None);
    }

    #[test]
    fn owner_is_the_repository_owner_or_the_organization() {
        assert_eq!(owner_of(&Scope::Repository("acme/app".into())), "acme");
        assert_eq!(owner_of(&Scope::Group("acme".into())), "acme");
    }

    #[test]
    fn columns_follow_the_status_options_with_no_status_first() {
        let board = board();
        let columns = board.columns(|_| true);
        let shape: Vec<(&str, Vec<usize>)> = columns
            .iter()
            .map(|column| (column.name.as_str(), column.items.clone()))
            .collect();
        assert_eq!(
            shape,
            vec![
                ("No Status", vec![2]),
                ("Todo", vec![0]),
                ("In progress", vec![1]),
                ("Done", vec![3]),
            ]
        );
        assert_eq!(columns[1].option_id.as_deref(), Some("o_todo"));
        assert_eq!(columns[0].option_id, None);
    }

    #[test]
    fn columns_keep_empty_status_options_and_drop_unused_no_status() {
        let board = board();
        let columns = board.columns(|item| item.number == Some(402));
        let shape: Vec<(&str, usize)> = columns
            .iter()
            .map(|column| (column.name.as_str(), column.items.len()))
            .collect();
        assert_eq!(shape, vec![("Todo", 1), ("In progress", 0), ("Done", 0)]);
    }

    #[test]
    fn a_project_without_status_is_one_column() {
        let fields = r#"{"fields":[{"id":"F_title","name":"Title","type":"ProjectV2Field"}]}"#;
        let board = ProjectBoard::parse(PROJECT, fields, ITEMS).unwrap();
        let columns = board.columns(|_| true);
        assert_eq!(columns.len(), 1);
        assert_eq!(columns[0].name, "Items");
        assert_eq!(columns[0].items, vec![0, 1, 2, 3]);
    }

    #[test]
    fn cards_show_priority_assignee_and_estimate() {
        let board = board();
        let sublines: Vec<Option<String>> = board.items.iter().map(ProjectItem::subline).collect();
        assert_eq!(
            sublines,
            vec![
                Some("P1 \u{b7} @ana".to_string()),
                Some("P0 \u{b7} @rc +1 \u{b7} 3 pts".to_string()),
                None,
                Some("@sam \u{b7} 2.5 pts".to_string()),
            ]
        );
    }

    #[test]
    fn items_read_their_kind_number_and_title_from_the_content() {
        let board = board();
        let item = &board.items[1];
        assert_eq!(item.kind, ItemKind::PullRequest);
        assert_eq!(item.reference(), "#381");
        assert_eq!(item.title, "v0.10.0 features");
        assert_eq!(item.repository, "acme/app");
        assert_eq!(item.url, "https://github.com/acme/app/pull/381");
        let draft = &board.items[2];
        assert_eq!(draft.kind, ItemKind::Draft);
        assert_eq!(draft.reference(), "draft");
        assert_eq!(draft.url, "");
    }

    #[test]
    fn field_values_are_keyed_by_the_field_name_with_a_lowered_first_letter() {
        let fields = r#"{"fields":[{"id":"F_sp","name":"Story Points","type":"ProjectV2Field"}]}"#;
        let items = r#"{"items":[{"id":"PVTI_1","content":null,"title":"x","story Points":5}]}"#;
        let board = ProjectBoard::parse(PROJECT, fields, items).unwrap();
        let field = &board.fields[0];
        assert_eq!(
            board.items[0].value_of(field),
            Some(&FieldValue::Number(5.0))
        );
        assert_eq!(board.items[0].estimate.as_deref(), Some("5 pts"));
        assert_eq!(board.items[0].title, "x");
    }

    #[test]
    fn a_field_name_starting_outside_ascii_is_keyed_by_gh_s_mangled_bytes() {
        let fields =
            r#"{"fields":[{"id":"F_ech","name":"\u00c9ch\u00e9ance","type":"ProjectV2Field"}]}"#;
        let items = r#"{"items":[{"id":"PVTI_1","content":null,"title":"x","\ufffd\ufffdch\u00e9ance":"2026-01-02"}]}"#;
        let board = ProjectBoard::parse(PROJECT, fields, items).unwrap();
        let field = &board.fields[0];
        assert_eq!(
            board.items[0].value_of(field),
            Some(&FieldValue::Text("2026-01-02".to_string()))
        );
    }

    #[test]
    fn editors_follow_the_field_type_and_the_values_held() {
        let board = board();
        let editor_of = |name: &str| {
            let field = board.fields.iter().find(|f| f.name == name).unwrap();
            board.editor(field)
        };
        assert_eq!(editor_of("Estimate"), Some(FieldEditor::Number));
        assert_eq!(editor_of("Due"), Some(FieldEditor::DateOrText));
        assert_eq!(editor_of("Notes"), Some(FieldEditor::Text));
        assert_eq!(editor_of("Title"), None);
        assert_eq!(editor_of("Assignees"), None);
        assert_eq!(
            editor_of("Priority"),
            Some(FieldEditor::Choice(vec![
                FieldOption {
                    id: "p0".into(),
                    name: "P0".into()
                },
                FieldOption {
                    id: "p1".into(),
                    name: "P1".into()
                },
            ]))
        );
        assert_eq!(
            editor_of("Sprint"),
            Some(FieldEditor::Iteration(vec![FieldOption {
                id: "it4".into(),
                name: "Sprint 4".into()
            }]))
        );
    }

    #[test]
    fn a_field_no_item_holds_asks_for_any_type() {
        assert_eq!(plain_editor(&[]), FieldEditor::UnknownType);
        assert_eq!(
            FieldEditor::UnknownType.value_types(),
            [ValueType::Text, ValueType::Number, ValueType::Date]
        );
    }

    #[test]
    fn a_value_typed_into_an_untyped_field_is_read_as_the_picked_type() {
        let board = board();
        let due = board.fields.iter().find(|f| f.name == "Due").unwrap();
        let mut edit = board.field_edit(&board.items[0], due, FieldEditor::UnknownType);
        assert_eq!(
            edit.edit_with(1, "8").unwrap().input,
            FieldInput::Number(8.0)
        );
        assert_eq!(
            edit.edit_with(0, "8").unwrap().input,
            FieldInput::Text("8".to_string())
        );
        edit.editor = FieldEditor::DateOrText;
        assert_eq!(
            edit.edit_with(0, "hello"),
            Err("hello is not a date, use YYYY-MM-DD".to_string())
        );
        assert_eq!(
            edit.edit_with(1, "hello").unwrap().input,
            FieldInput::Text("hello".to_string())
        );
    }

    #[test]
    fn editable_fields_leave_out_status_and_the_built_in_fields() {
        let board = board();
        let names: Vec<&str> = board
            .editable_fields()
            .iter()
            .map(|(field, _)| field.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["Priority", "Estimate", "Notes", "Due", "Sprint"]
        );
    }

    #[test]
    fn typed_values_are_checked_against_the_field_type() {
        assert_eq!(
            FieldEditor::Number.parse_input(" 2.5 "),
            Ok(FieldInput::Number(2.5))
        );
        assert_eq!(
            FieldEditor::Number.parse_input("abc"),
            Err("abc is not a number".to_string())
        );
        assert_eq!(
            FieldEditor::Date.parse_input("2026-12-24"),
            Ok(FieldInput::Date("2026-12-24".to_string()))
        );
        assert_eq!(
            FieldEditor::Date.parse_input("24/12/2026"),
            Err("24/12/2026 is not a date, use YYYY-MM-DD".to_string())
        );
        assert_eq!(
            FieldEditor::Text.parse_input("hello world"),
            Ok(FieldInput::Text("hello world".to_string()))
        );
        assert_eq!(FieldEditor::Text.parse_input("  "), Ok(FieldInput::Clear));
    }

    #[test]
    fn edits_address_the_item_field_and_project_by_id() {
        let edit = |input| ProjectItemEdit {
            project_id: "PVT_7".into(),
            item_id: "PVTI_1".into(),
            field_id: "F_x".into(),
            input,
        };
        let tail = |input| edit(input).cli_args()[8..].to_vec();
        assert_eq!(
            edit(FieldInput::Clear).cli_args(),
            [
                "project",
                "item-edit",
                "--id",
                "PVTI_1",
                "--project-id",
                "PVT_7",
                "--field-id",
                "F_x",
                "--clear"
            ]
        );
        assert_eq!(
            tail(FieldInput::Choice("o_done".into())),
            ["--single-select-option-id", "o_done"]
        );
        assert_eq!(
            tail(FieldInput::Iteration("it4".into())),
            ["--iteration-id", "it4"]
        );
        assert_eq!(tail(FieldInput::Text("a b".into())), ["--text", "a b"]);
        assert_eq!(tail(FieldInput::Number(3.0)), ["--number", "3"]);
        assert_eq!(tail(FieldInput::Number(2.5)), ["--number", "2.5"]);
        assert_eq!(
            tail(FieldInput::Date("2026-12-24".into())),
            ["--date", "2026-12-24"]
        );
    }

    #[test]
    fn the_status_dialog_is_a_move_and_names_the_item() {
        let board = board();
        let status = board.status_field().unwrap();
        let editor = board.editor(status).unwrap();
        let edit = board.field_edit(&board.items[0], status, editor);
        assert!(edit.is_move);
        assert_eq!(edit.item_label, "#402 Rate limiter");
        assert_eq!(edit.current, "Todo");
        let call = edit.edit_with(2, "").unwrap();
        assert_eq!(
            call.cli_args()[8..],
            ["--single-select-option-id", "o_done"]
        );
    }

    #[test]
    fn a_non_move_choice_field_can_be_cleared_and_shifts_its_option_index() {
        let board = board();
        let priority = board.fields.iter().find(|f| f.name == "Priority").unwrap();
        let editor = board.editor(priority).unwrap();
        let edit = board.field_edit(&board.items[0], priority, editor);
        assert!(!edit.is_move);
        assert_eq!(edit.current, "P1");
        assert_eq!(edit.edit_with(0, "").unwrap().input, FieldInput::Clear);
        assert_eq!(
            edit.edit_with(1, "").unwrap().input,
            FieldInput::Choice("p0".to_string())
        );
        assert_eq!(
            edit.edit_with(2, "").unwrap().input,
            FieldInput::Choice("p1".to_string())
        );
    }

    #[test]
    fn a_typed_dialog_reads_its_text_and_ignores_the_choice() {
        let board = board();
        let estimate = board.fields.iter().find(|f| f.name == "Estimate").unwrap();
        let editor = board.editor(estimate).unwrap();
        let edit = board.field_edit(&board.items[1], estimate, editor);
        assert!(!edit.is_move);
        assert_eq!(edit.current, "3");
        assert_eq!(
            edit.edit_with(0, "8").unwrap().input,
            FieldInput::Number(8.0)
        );
        assert_eq!(edit.edit_with(0, "").unwrap().input, FieldInput::Clear);
        assert_eq!(edit.edit_with(0, "x"), Err("x is not a number".to_string()));
    }

    #[test]
    fn done_columns_are_recognised_by_name() {
        let column = |name: &str| BoardColumn {
            name: name.to_string(),
            option_id: None,
            items: Vec::new(),
        };
        assert!(column("Done").is_done());
        assert!(column("completed").is_done());
        assert!(!column("In progress").is_done());
    }

    #[test]
    fn missing_scope_error_becomes_a_refresh_hint() {
        let error = "gh command failed: error: your authentication token is missing required scopes [read:project]\nTo request it, run:  gh auth refresh -s read:project";
        assert_eq!(
            missing_scope_message(error).as_deref(),
            Some(
                "The GitHub token lacks the project scope (read:project). Run: gh auth refresh -s project"
            )
        );
        assert_eq!(missing_scope_message("gh command failed: HTTP 502"), None);
    }
}
