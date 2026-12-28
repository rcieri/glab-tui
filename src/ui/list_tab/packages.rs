//! The Packages tab's rows and the versions that open under them.
//!
//! `PackageList` wraps the tab's `ListTab` with which packages are open and
//! which show every version. An open package draws its newest versions as
//! lines under its row, a generic version one line per file, and a last line
//! that opens the rest and counts the versions the host did not list. The
//! cursor walks those lines like rows: the `ListTab` cursor stays on the
//! package and `ChildCursor` counts the line under it, so everything that
//! moves the highlight through `ListNavigation` (keys, wheel, clicks)
//! reaches version lines too.
//! `selected_line` says what the cursor is on, which every Packages key reads.

use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Cell;

use super::{
    CellContext, ColumnDef, Expansion, ListNavigation, ListTab, Row, SortKey, TableContext,
    ViewInputs,
};
use crate::backend::BackendKind;
use crate::domain::packages::{
    FilesStatus, Package, PackageFile, PackageKey, PackageVersion, UnloadedVersions,
};
use crate::effect::CancelHandle;
use crate::ui::helpers::render_fuzzy_cell;
use crate::utils::format::{format_size, sanitize_untrusted, time_ago};

/// Versions an open package shows before its "more versions" line.
const COLLAPSED_VERSION_LIMIT: usize = 3;
/// Versions whose files are listed at once: each version takes a call.
const FILES_REQUEST_LIMIT: usize = 20;
const INDENT: &str = "  ";

impl Row for Package {
    type Key = PackageKey;

    fn key(&self) -> PackageKey {
        Package::key(self)
    }

    fn has_key(&self, key: &PackageKey) -> bool {
        Package::has_key(self, key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageColumn {
    Name,
    Type,
    Latest,
    Versions,
    Size,
    Updated,
}

impl ColumnDef for PackageColumn {
    type Row = Package;
    type Extra<'a> = ();

    const ALL: &'static [Self] = &[
        Self::Name,
        Self::Type,
        Self::Latest,
        Self::Versions,
        Self::Size,
        Self::Updated,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Type => "Type",
            Self::Latest => "Latest",
            Self::Versions => "Versions",
            Self::Size => "Size",
            Self::Updated => "Updated",
        }
    }

    fn is_default(self) -> bool {
        true
    }

    fn only_on(self) -> Option<BackendKind> {
        match self {
            Self::Size => Some(BackendKind::GitLab),
            Self::Name | Self::Type | Self::Latest | Self::Versions | Self::Updated => None,
        }
    }

    fn width(self, _table_width: u16) -> Constraint {
        match self {
            Self::Name => Constraint::Fill(1),
            Self::Type => Constraint::Length(10),
            Self::Latest => Constraint::Length(14),
            Self::Versions => Constraint::Length(8),
            Self::Size => Constraint::Length(9),
            Self::Updated => Constraint::Length(14),
        }
    }

    fn text(self, row: &Package, _kind: BackendKind) -> Cow<'_, str> {
        match self {
            Self::Name => Cow::Borrowed(&row.name),
            Self::Type => Cow::Borrowed(row.kind.label()),
            Self::Latest => Cow::Borrowed(row.latest_version().map_or("", |v| v.name.as_str())),
            Self::Versions => Cow::Owned(row.version_count_label()),
            Self::Size => match row.total_size_bytes() {
                0 => Cow::Borrowed(""),
                bytes => Cow::Owned(format_size(bytes)),
            },
            Self::Updated => Cow::Owned(time_ago(&row.updated_at)),
        }
    }

    fn sort_key(self, row: &Package, kind: BackendKind) -> SortKey {
        match self {
            Self::Versions => SortKey::Number(row.version_count as u64),
            Self::Size => SortKey::Number(row.total_size_bytes()),
            Self::Updated => SortKey::Text(row.updated_at.clone()),
            Self::Name | Self::Type | Self::Latest => {
                SortKey::Text(self.text(row, kind).into_owned())
            }
        }
    }

    fn searchable(self) -> bool {
        matches!(self, Self::Name | Self::Type | Self::Latest)
    }

    fn shows_age(self) -> bool {
        matches!(self, Self::Updated)
    }

    fn cell(self, row: &Package, ctx: &CellContext) -> Cell<'static> {
        let theme = ctx.theme;
        let text = self.text(row, ctx.kind);
        let (shown, style) = match self {
            Self::Name => {
                let marker = match ctx.is_expanded {
                    Some(true) => &ctx.icons.folder_expanded,
                    Some(false) => &ctx.icons.folder_collapsed,
                    None => "",
                };
                (
                    Cow::Owned(format!("{marker} {text}")),
                    ctx.row_style
                        .fg(theme.text_normal)
                        .add_modifier(Modifier::BOLD),
                )
            }
            Self::Type => (text, ctx.row_style.fg(theme.blue)),
            Self::Latest => (text, ctx.row_style.fg(theme.green)),
            Self::Versions | Self::Size | Self::Updated => {
                (text, ctx.row_style.fg(theme.text_muted))
            }
        };
        render_fuzzy_cell(
            &shown,
            ctx.query,
            ctx.is_highlighted,
            false,
            style,
            Alignment::Left,
            ctx.theme,
        )
    }
}

/// One line under an open package.
#[derive(Debug, Clone, Copy)]
enum ChildLine<'a> {
    Version {
        version: &'a PackageVersion,
        file: Option<&'a PackageFile>,
    },
    /// Versions left out until every version is shown, and versions the host
    /// did not list, which no key brings up.
    MoreVersions {
        hidden: usize,
        unloaded: UnloadedVersions,
    },
}

fn child_lines(package: &Package, shows_every_version: bool) -> Vec<ChildLine<'_>> {
    let shown = if shows_every_version {
        package.versions.len()
    } else {
        package.versions.len().min(COLLAPSED_VERSION_LIMIT)
    };
    let mut lines = Vec::new();
    for version in &package.versions[..shown] {
        if version.files.is_empty() {
            lines.push(ChildLine::Version {
                version,
                file: None,
            });
        }
        for file in &version.files {
            lines.push(ChildLine::Version {
                version,
                file: Some(file),
            });
        }
    }
    let hidden = package.versions.len() - shown;
    let unloaded = package.unloaded_versions();
    if hidden > 0 || unloaded != UnloadedVersions::Counted(0) {
        lines.push(ChildLine::MoreVersions { hidden, unloaded });
    }
    lines
}

fn more_versions_text(hidden: usize, unloaded: UnloadedVersions, more_icon: &str) -> String {
    use UnloadedVersions::{Counted, Uncounted};
    match (hidden, unloaded) {
        (0, Counted(unloaded)) => format!("{INDENT}{unloaded} versions not loaded"),
        (0, Uncounted) => format!("{INDENT}older versions may not be loaded"),
        (hidden, Counted(0)) => format!("{INDENT}{more_icon} {hidden} more versions"),
        (hidden, Counted(unloaded)) => {
            format!("{INDENT}{more_icon} {hidden} more versions, {unloaded} not loaded")
        }
        (hidden, Uncounted) => {
            format!("{INDENT}{more_icon} {hidden} more versions, older ones may not be loaded")
        }
    }
}

/// What a line under an open package shows, which stays the same while the
/// lines above it come and go as files are listed and versions refreshed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChildKey {
    Version {
        id: Option<u64>,
        name: String,
        file: Option<u64>,
    },
    MoreVersions,
}

impl ChildKey {
    fn of(line: &ChildLine<'_>) -> Self {
        match line {
            ChildLine::Version { version, file } => Self::Version {
                id: version.id,
                name: version.name.clone(),
                file: file.map(|file| file.id),
            },
            ChildLine::MoreVersions { .. } => Self::MoreVersions,
        }
    }

    fn is_of_version(&self, line: &ChildLine<'_>) -> bool {
        match (self, line) {
            (Self::Version { id, name, .. }, ChildLine::Version { version, .. }) => {
                *id == version.id && *name == version.name
            }
            _ => false,
        }
    }
}

/// What the cursor is on.
#[derive(Debug, Clone, Copy)]
pub enum SelectedLine<'a> {
    Package(&'a Package),
    Version {
        package: &'a Package,
        version: &'a PackageVersion,
        file: Option<&'a PackageFile>,
    },
    MoreVersions(&'a Package),
}

impl<'a> SelectedLine<'a> {
    pub fn package(&self) -> &'a Package {
        match *self {
            Self::Package(package)
            | Self::Version { package, .. }
            | Self::MoreVersions(package) => package,
        }
    }

    /// The version the line is of, `None` on the package's own line.
    pub fn version(&self) -> Option<&'a PackageVersion> {
        match *self {
            Self::Version { version, .. } => Some(version),
            Self::Package(_) | Self::MoreVersions(_) => None,
        }
    }
}

/// The line under the cursor package that the cursor sits on.
#[derive(Debug, Clone)]
struct ChildCursor {
    package: PackageKey,
    /// `None` on the package's own line.
    child: Option<ChildKey>,
    /// Where `child` was drawn, the line the cursor keeps once it is gone.
    line: usize,
}

#[derive(Default)]
pub struct PackageList {
    pub rows: ListTab<PackageColumn>,
    expanded: HashSet<PackageKey>,
    shows_every_version: HashSet<PackageKey>,
    cursor: Option<ChildCursor>,
    /// GitLab package ids whose files are being listed for the current
    /// package list.
    files_in_flight: HashSet<u64>,
    /// The tasks listing `files_in_flight`, stopped when dropped. One pass
    /// starts a task per open package.
    files_listings: Vec<CancelHandle>,
    /// Counts the package lists set so far. A listing requested under an
    /// earlier one can predate files the current list holds, so its reply is
    /// dropped and the version listed again.
    files_generation: u64,
}

/// The files of these versions of one generic package still have to be
/// listed.
#[derive(Debug, PartialEq, Eq)]
pub struct FilesRequest {
    pub package: PackageKey,
    /// GitLab's package id of each version.
    pub package_ids: Vec<u64>,
    /// The package list the request was taken under, which `apply_files`
    /// checks the reply against.
    pub generation: u64,
}

impl PackageList {
    pub fn set_items(&mut self, mut packages: Vec<Package>) {
        for package in &mut packages {
            if let Some(previous) = self.rows.get(&package.key()) {
                package.inherit_files(previous);
            }
        }
        let listed = |key: &PackageKey| packages.iter().any(|package| package.has_key(key));
        self.expanded.retain(listed);
        self.shows_every_version.retain(listed);
        self.files_generation += 1;
        self.stop_files_listings();
        self.rows.set_items(packages);
    }

    /// Keeps the task of a `FilesRequest` running until its listings settle
    /// or the package list it was taken under is replaced.
    pub fn track_files_listing(&mut self, listing: CancelHandle) {
        self.files_listings.push(listing);
    }

    fn stop_files_listings(&mut self) {
        self.files_listings.clear();
        self.files_in_flight.clear();
    }

    fn is_expanded(&self, package: &Package) -> bool {
        self.expanded.iter().any(|key| package.has_key(key))
    }

    fn shows_every_version(&self, package: &Package) -> bool {
        self.shows_every_version
            .iter()
            .any(|key| package.has_key(key))
    }

    fn drawn_child_lines<'a>(&self, package: &'a Package) -> Vec<ChildLine<'a>> {
        if self.is_expanded(package) {
            child_lines(package, self.shows_every_version(package))
        } else {
            Vec::new()
        }
    }

    fn child_count(&self, package: &Package) -> usize {
        self.drawn_child_lines(package).len()
    }

    fn cursor_child_count(&self) -> usize {
        self.rows
            .cursor_row()
            .map_or(0, |package| self.child_count(package))
    }

    /// The cursor's line under its package, 0 for the package itself: the
    /// line of what the cursor was put on, else the first line of its
    /// version (a version gaining or losing files), else the line it was on.
    fn cursor_line(&self) -> usize {
        let Some(package) = self.rows.cursor_row() else {
            return 0;
        };
        let Some(cursor) = &self.cursor else {
            return 0;
        };
        let Some(child) = cursor
            .child
            .as_ref()
            .filter(|_| package.has_key(&cursor.package))
        else {
            return 0;
        };
        let children = self.drawn_child_lines(package);
        let position = children
            .iter()
            .position(|line| ChildKey::of(line) == *child)
            .or_else(|| children.iter().position(|line| child.is_of_version(line)));
        match position {
            Some(index) => index + 1,
            None => cursor.line.min(children.len()),
        }
    }

    fn place_cursor(&mut self, line: usize) {
        self.cursor = self.rows.cursor_row().map(|package| ChildCursor {
            package: package.key(),
            child: line
                .checked_sub(1)
                .and_then(|index| self.drawn_child_lines(package).get(index).map(ChildKey::of)),
            line,
        });
    }

    /// Rebuilds the view. A rebuild that moves the cursor off its package
    /// (a search or filter hiding it) lands on the new package's own row, so
    /// coming back to the first package does not pick up its old line.
    pub fn refresh(&mut self, inputs: ViewInputs) {
        self.rows.refresh(inputs);
        let left_its_package = self.cursor.as_ref().is_some_and(|cursor| {
            !self
                .rows
                .cursor_row()
                .is_some_and(|package| package.has_key(&cursor.package))
        });
        if left_its_package {
            self.place_cursor(0);
        }
    }

    pub fn selected_line(&self) -> Option<SelectedLine<'_>> {
        let package = self.rows.cursor_row()?;
        let line = self.cursor_line();
        if line == 0 {
            return Some(SelectedLine::Package(package));
        }
        let children = child_lines(package, self.shows_every_version(package));
        Some(match children.get(line - 1)? {
            ChildLine::Version { version, file } => SelectedLine::Version {
                package,
                version,
                file: *file,
            },
            ChildLine::MoreVersions { .. } => SelectedLine::MoreVersions(package),
        })
    }

    /// Opens the cursor package, or closes it when it is open. Closing
    /// returns the cursor to the package's own line. Opening asks again for
    /// the files whose listing failed.
    pub fn toggle_expanded(&mut self) {
        let Some(package) = self.rows.cursor_row() else {
            return;
        };
        let key = package.key();
        if !self.expanded.remove(&key) {
            self.retry_failed_listings(&key);
            self.expanded.insert(key);
            return;
        }
        self.place_cursor(0);
    }

    fn retry_failed_listings(&mut self, key: &PackageKey) {
        let has_failed = self.rows.get(key).is_some_and(|package| {
            package
                .versions
                .iter()
                .any(|version| version.files_status == FilesStatus::Failed)
        });
        if !has_failed {
            return;
        }
        self.rows.update(key, |package| {
            for version in &mut package.versions {
                if version.files_status == FilesStatus::Failed {
                    version.files_status = FilesStatus::Unlisted;
                }
            }
        });
    }

    /// Shows every version of the cursor package under it.
    pub fn show_every_version(&mut self) {
        if let Some(package) = self.rows.cursor_row() {
            let key = package.key();
            self.shows_every_version.insert(key);
        }
    }

    pub fn is_open(&self, key: &PackageKey) -> bool {
        self.expanded.contains(key)
    }

    /// The versions of `package` drawn under its row, which the files of a
    /// generic package are listed for.
    pub fn drawn_versions<'a>(&self, package: &'a Package) -> Vec<&'a PackageVersion> {
        if !self.is_expanded(package) {
            return Vec::new();
        }
        let shown = if self.shows_every_version(package) {
            package.versions.len()
        } else {
            package.versions.len().min(COLLAPSED_VERSION_LIMIT)
        };
        package.versions[..shown].iter().collect()
    }

    /// The versions drawn under open generic packages whose files are not
    /// listed yet, as many as keep the listings in flight, these included, at
    /// `FILES_REQUEST_LIMIT`. They count as being listed until `apply_files`
    /// settles them. A failed listing is left out.
    pub fn take_files_requests(&mut self) -> Vec<FilesRequest> {
        let mut budget = FILES_REQUEST_LIMIT.saturating_sub(self.files_in_flight.len());
        let mut requests = Vec::new();
        for package in self.rows.items() {
            if !package.is_generic() || !self.is_expanded(package) || budget == 0 {
                continue;
            }
            let package_ids: Vec<u64> = self
                .drawn_versions(package)
                .into_iter()
                .filter(|version| version.files_status == FilesStatus::Unlisted)
                .filter_map(|version| version.id)
                .filter(|id| !self.files_in_flight.contains(id))
                .take(budget)
                .collect();
            budget -= package_ids.len();
            if !package_ids.is_empty() {
                requests.push(FilesRequest {
                    package: package.key(),
                    package_ids,
                    generation: self.files_generation,
                });
            }
        }
        for request in &requests {
            self.files_in_flight.extend(&request.package_ids);
        }
        requests
    }

    /// Whether files are still being listed for some version.
    pub fn is_listing_files(&self) -> bool {
        !self.files_in_flight.is_empty()
    }

    /// Forgets which packages are open and where the cursor sat under them,
    /// and stops the listings still running. A package of another repository
    /// can share a key with one of this repository, whose open state and
    /// cursor line do not carry over.
    pub fn reset_for_scope(&mut self) {
        self.rows.reset_cursor();
        self.expanded.clear();
        self.shows_every_version.clear();
        self.cursor = None;
        self.stop_files_listings();
    }

    /// Records the files listed for versions of `package`, by GitLab package
    /// id, and the listings that failed. Every listed id is settled, also one
    /// whose version or package left the list while it was being listed. A
    /// reply to a request taken under an earlier package list is dropped:
    /// `set_items` already asked for those versions again.
    pub fn apply_files(
        &mut self,
        package: &PackageKey,
        generation: u64,
        listed: Vec<(u64, Result<Vec<PackageFile>, String>)>,
    ) {
        if generation != self.files_generation {
            return;
        }
        for (id, _) in &listed {
            self.files_in_flight.remove(id);
        }
        if self.files_in_flight.is_empty() {
            self.files_listings.clear();
        }
        self.rows.update(package, |package| {
            for (id, outcome) in listed {
                let Some(version) = package.versions.iter_mut().find(|v| v.id == Some(id)) else {
                    continue;
                };
                match outcome {
                    Ok(files) => {
                        version.files = files;
                        version.files_status = FilesStatus::Listed;
                    }
                    Err(_) => version.files_status = FilesStatus::Failed,
                }
            }
        });
    }

    pub fn render(&mut self, f: &mut Frame, area: Rect, table: TableContext<'_, Package>) {
        let selected_line = self.cursor_line();
        let Self {
            rows,
            expanded,
            shows_every_version,
            ..
        } = self;
        let is_expanded = |package: &Package| expanded.iter().any(|key| package.has_key(key));
        let shows_every =
            |package: &Package| shows_every_version.iter().any(|key| package.has_key(key));
        let line_count = |package: &Package| child_lines(package, shows_every(package)).len();
        let lines = |package: &Package,
                     on_screen: Range<usize>,
                     columns: &[PackageColumn],
                     ctx: &CellContext| {
            child_lines(package, shows_every(package))[on_screen]
                .iter()
                .map(|line| child_cells(*line, columns, ctx))
                .collect()
        };
        rows.render_expanded(
            f,
            area,
            table,
            &Expansion {
                is_expanded: &is_expanded,
                line_count: &line_count,
                lines: &lines,
                selected_line,
            },
        );
    }

    /// The package line and child line drawn `row` lines below the first
    /// visible one.
    fn locate_drawn_line(&self, row: usize) -> Option<(usize, usize)> {
        let target = self.rows.scroll_offset() + row;
        let mut first_drawn_line = 0;
        for (position, package) in self.rows.view_rows().enumerate() {
            let drawn = 1 + self.child_count(package);
            if target < first_drawn_line + drawn {
                return Some((position, target - first_drawn_line));
            }
            first_drawn_line += drawn;
        }
        None
    }
}

fn child_cells(
    line: ChildLine<'_>,
    columns: &[PackageColumn],
    ctx: &CellContext,
) -> Vec<Cell<'static>> {
    let theme = ctx.theme;
    let muted = Style::default().fg(theme.text_muted);
    let normal = Style::default().fg(theme.text_normal);
    columns
        .iter()
        .map(|column| match (column, line) {
            (PackageColumn::Name, ChildLine::Version { version, file }) => {
                let mut spans = vec![
                    Span::raw(INDENT),
                    Span::styled(sanitize_untrusted(&version.name).into_owned(), muted),
                ];
                if let Some(file) = file {
                    spans.push(Span::styled(
                        format!("  {}", sanitize_untrusted(&file.name)),
                        normal,
                    ));
                }
                Cell::from(Line::from(spans))
            }
            (PackageColumn::Name, ChildLine::MoreVersions { hidden, unloaded }) => {
                Cell::from(Span::styled(
                    more_versions_text(hidden, unloaded, &ctx.icons.sort_desc),
                    muted,
                ))
            }
            (PackageColumn::Size, ChildLine::Version { version, file }) => {
                let bytes = file.map_or_else(|| version.size_bytes(), |file| file.size_bytes);
                match bytes {
                    0 => Cell::from(""),
                    bytes => Cell::from(Span::styled(format_size(bytes), muted)),
                }
            }
            (PackageColumn::Updated, ChildLine::Version { version, .. })
                if !version.created_at.is_empty() =>
            {
                Cell::from(Span::styled(version_age(version), muted))
            }
            _ => Cell::from(""),
        })
        .collect()
}

/// How long ago `version` was published. `time_ago` hands back a date it
/// cannot read as it came, and that text is the host's.
fn version_age(version: &PackageVersion) -> String {
    sanitize_untrusted(&time_ago(&version.created_at)).into_owned()
}

impl ListNavigation for PackageList {
    fn next(&mut self) {
        let line = self.cursor_line();
        if line < self.cursor_child_count() {
            self.place_cursor(line + 1);
            return;
        }
        self.rows.next();
        self.place_cursor(0);
    }

    fn previous(&mut self) {
        let line = self.cursor_line();
        if line > 0 {
            self.place_cursor(line - 1);
            return;
        }
        self.rows.previous();
        self.place_cursor(self.cursor_child_count());
    }

    fn first(&mut self) {
        self.rows.first();
        self.place_cursor(0);
    }

    fn last(&mut self) {
        self.rows.last();
        self.place_cursor(self.cursor_child_count());
    }

    fn select_visible_row(&mut self, row: usize) {
        if let Some((position, line)) = self.locate_drawn_line(row) {
            self.rows.select_position(position);
            self.place_cursor(line);
        }
    }

    fn step(&mut self, down: bool) {
        let line = self.cursor_line();
        if down && line < self.cursor_child_count() {
            self.place_cursor(line + 1);
        } else if !down && line > 0 {
            self.place_cursor(line - 1);
        } else {
            let before = self.rows.cursor_pos();
            self.rows.step(down);
            if self.rows.cursor_pos() != before {
                let landing = if down { 0 } else { self.cursor_child_count() };
                self.place_cursor(landing);
            }
        }
    }

    fn move_by(&mut self, down: bool, rows: usize) {
        for _ in 0..rows {
            self.step(down);
        }
    }

    fn has_cursor_row(&self) -> bool {
        self.rows.has_cursor_row()
    }

    fn distinct_filter_values(&self, column: &str, kind: BackendKind) -> Vec<String> {
        ListNavigation::distinct_filter_values(&self.rows, column, kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::packages::{PackageKind, PackageSource};

    fn version(name: &str, files: &[(&str, u64)]) -> PackageVersion {
        PackageVersion {
            id: Some(1),
            name: name.to_string(),
            created_at: "2026-11-01T10:00:00Z".to_string(),
            files: files
                .iter()
                .enumerate()
                .map(|(id, (file, size))| PackageFile {
                    id: id as u64,
                    name: (*file).to_string(),
                    size_bytes: *size,
                })
                .collect(),
            files_status: if files.is_empty() {
                FilesStatus::Unlisted
            } else {
                FilesStatus::Listed
            },
        }
    }

    fn package(name: &str, versions: Vec<PackageVersion>) -> Package {
        Package {
            kind: PackageKind::Generic,
            name: name.to_string(),
            source: PackageSource::GitLabRegistry,
            version_count: versions.len(),
            may_have_older_versions: false,
            versions,
            updated_at: "2026-11-01T10:00:00Z".to_string(),
            location: None,
            web_url: None,
        }
    }

    fn sorted_by_name(query: &str) -> ViewInputs<'_> {
        ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query,
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: Some(("Name", true)),
        }
    }

    fn list(packages: Vec<Package>) -> PackageList {
        let mut list = PackageList::default();
        list.set_items(packages);
        list.refresh(sorted_by_name(""));
        list
    }

    fn describe(list: &PackageList) -> String {
        match list.selected_line() {
            None => "none".to_string(),
            Some(SelectedLine::Package(package)) => format!("package {}", package.name),
            Some(SelectedLine::Version { version, file, .. }) => {
                format!(
                    "version {} {}",
                    version.name,
                    file.map_or("", |file| file.name.as_str())
                )
            }
            Some(SelectedLine::MoreVersions(package)) => format!("more {}", package.name),
        }
    }

    fn two_packages() -> PackageList {
        list(vec![
            package(
                "alpha",
                vec![
                    version("1.3", &[("a.tgz", 10), ("b.tgz", 20)]),
                    version("1.2", &[]),
                    version("1.1", &[]),
                    version("1.0", &[]),
                ],
            ),
            package("beta", vec![version("2.0", &[])]),
        ])
    }

    #[test]
    fn walking_down_an_open_package_visits_its_versions_files_and_more_line_then_the_next_package()
    {
        let mut list = two_packages();
        list.toggle_expanded();
        let mut visited = vec![describe(&list)];

        for _ in 0..7 {
            list.next();
            visited.push(describe(&list));
        }

        assert_eq!(
            visited,
            vec![
                "package alpha",
                "version 1.3 a.tgz",
                "version 1.3 b.tgz",
                "version 1.2 ",
                "version 1.1 ",
                "more alpha",
                "package beta",
                "package alpha",
            ]
        );
    }

    #[test]
    fn walking_up_from_the_next_package_lands_on_the_last_line_of_an_open_package() {
        let mut list = two_packages();
        list.toggle_expanded();
        for _ in 0..6 {
            list.next();
        }
        assert_eq!(describe(&list), "package beta");

        list.previous();

        assert_eq!(describe(&list), "more alpha");
    }

    #[test]
    fn stepping_does_not_wrap_past_either_end() {
        let mut list = two_packages();

        list.step(false);
        assert_eq!(describe(&list), "package alpha");
        list.step(true);
        list.step(true);
        assert_eq!(describe(&list), "package beta");
    }

    #[test]
    fn showing_every_version_replaces_the_more_line_with_the_hidden_versions() {
        let mut list = two_packages();
        list.toggle_expanded();
        for _ in 0..5 {
            list.next();
        }
        assert_eq!(describe(&list), "more alpha");

        list.show_every_version();

        assert_eq!(describe(&list), "version 1.0 ");
        list.next();
        assert_eq!(describe(&list), "package beta");
    }

    #[rstest::rstest]
    #[case::counted(|package: &mut Package| package.version_count = 6)]
    #[case::uncounted(|package: &mut Package| package.may_have_older_versions = true)]
    fn versions_the_host_did_not_list_keep_the_more_line_once_every_version_shows(
        #[case] leave_versions_unlisted: fn(&mut Package),
    ) {
        let mut alpha = two_packages().rows.items()[0].clone();
        leave_versions_unlisted(&mut alpha);
        let mut list = list(vec![alpha]);
        list.toggle_expanded();
        for _ in 0..5 {
            list.next();
        }
        assert_eq!(describe(&list), "more alpha");

        list.show_every_version();

        assert_eq!(describe(&list), "more alpha");
        list.previous();
        assert_eq!(describe(&list), "version 1.0 ");
    }

    #[test]
    fn more_line_counts_hidden_and_unlisted_versions_apart() {
        use UnloadedVersions::{Counted, Uncounted};
        assert_eq!(
            more_versions_text(2, Counted(0), "v"),
            "  v 2 more versions"
        );
        assert_eq!(
            more_versions_text(2, Counted(3), "v"),
            "  v 2 more versions, 3 not loaded"
        );
        assert_eq!(
            more_versions_text(0, Counted(3), "v"),
            "  3 versions not loaded"
        );
        assert_eq!(
            more_versions_text(2, Uncounted, "v"),
            "  v 2 more versions, older ones may not be loaded"
        );
        assert_eq!(
            more_versions_text(0, Uncounted, "v"),
            "  older versions may not be loaded"
        );
    }

    #[test]
    fn closing_an_open_package_returns_the_cursor_to_its_row() {
        let mut list = two_packages();
        list.toggle_expanded();
        list.next();
        assert_eq!(describe(&list), "version 1.3 a.tgz");

        list.toggle_expanded();

        assert_eq!(describe(&list), "package alpha");
        list.next();
        assert_eq!(describe(&list), "package beta");
    }

    #[test]
    fn a_click_on_a_drawn_line_selects_that_version_line() {
        let mut list = two_packages();
        list.toggle_expanded();

        list.select_visible_row(2);
        assert_eq!(describe(&list), "version 1.3 b.tgz");
        list.select_visible_row(5);
        assert_eq!(describe(&list), "more alpha");
        list.select_visible_row(6);
        assert_eq!(describe(&list), "package beta");
    }

    #[test]
    fn a_click_after_scrolling_an_open_package_selects_the_file_drawn_there() {
        let names: Vec<String> = (0..100).map(|n| format!("file-{n}.tgz")).collect();
        let files: Vec<(&str, u64)> = names.iter().map(|name| (name.as_str(), 1)).collect();
        let mut list = list(vec![package("alpha", vec![version("1.0", &files)])]);
        list.toggle_expanded();
        list.last();
        let ctx = crate::ui::render_ctx::RenderCtx::for_tests();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 11)).expect("terminal");
        terminal
            .draw(|f| {
                list.render(
                    f,
                    f.area(),
                    TableContext {
                        kind: BackendKind::GitLab,
                        block: ratatui::widgets::Block::default(),
                        header_style: Style::default(),
                        highlight_style: Style::default(),
                        theme: &ctx.theme,
                        icons: ctx.icons,
                        query: "",
                        is_checked: None,
                        show_cursor: true,
                        extra: (),
                    },
                );
            })
            .expect("draw");
        let third_row: String = (0..100)
            .map(|x| terminal.backend().buffer()[(x, 3)].symbol())
            .collect();
        assert!(third_row.contains("file-92.tgz"), "{third_row}");

        list.select_visible_row(2);

        assert_eq!(describe(&list), "version 1.0 file-92.tgz");
    }

    #[test]
    fn files_listed_above_the_cursor_leave_it_on_its_version() {
        let newer = PackageVersion {
            id: Some(13),
            ..version("1.3", &[])
        };
        let older = PackageVersion {
            id: Some(12),
            ..version("1.2", &[])
        };
        let mut list = list(vec![package("alpha", vec![newer, older])]);
        list.toggle_expanded();
        list.next();
        list.next();
        assert_eq!(describe(&list), "version 1.2 ");
        let key = (PackageKind::Generic, "alpha".to_string());

        list.apply_files(
            &key,
            1,
            vec![(13, Ok(version("1.3", &[("a.tgz", 1), ("b.tgz", 1)]).files))],
        );
        assert_eq!(describe(&list), "version 1.2 ");

        list.apply_files(
            &key,
            1,
            vec![(12, Ok(version("1.2", &[("c.tgz", 1)]).files))],
        );
        assert_eq!(describe(&list), "version 1.2 c.tgz");
    }

    #[test]
    fn open_packages_stay_open_across_a_refresh_and_drop_out_with_their_package() {
        let mut list = two_packages();
        list.toggle_expanded();

        list.set_items(vec![package("alpha", vec![version("1.3", &[])])]);
        assert!(list.is_open(&(PackageKind::Generic, "alpha".to_string())));

        list.set_items(vec![package("beta", vec![version("2.0", &[])])]);
        assert!(!list.is_open(&(PackageKind::Generic, "alpha".to_string())));
    }

    #[test]
    fn a_scope_reset_closes_packages_so_a_same_named_one_elsewhere_opens_on_its_row() {
        let versions = |newer: u64, older: u64, prefix: &str| {
            vec![
                PackageVersion {
                    id: Some(newer),
                    ..version(&format!("{prefix}.1"), &[])
                },
                PackageVersion {
                    id: Some(older),
                    ..version(&format!("{prefix}.0"), &[])
                },
            ]
        };
        let mut list = list(vec![package("tool", versions(7, 6, "1"))]);
        list.toggle_expanded();
        list.next();
        list.next();
        assert_eq!(describe(&list), "version 1.0 ");

        list.reset_for_scope();
        list.set_items(vec![package("tool", versions(17, 16, "2"))]);
        list.refresh(sorted_by_name(""));

        assert_eq!(describe(&list), "package tool");
        assert!(!list.is_open(&(PackageKind::Generic, "tool".to_string())));
    }

    #[test]
    fn a_search_that_moves_the_cursor_away_and_back_lands_on_the_package_row() {
        let mut list = two_packages();
        list.toggle_expanded();
        list.next();
        assert_eq!(describe(&list), "version 1.3 a.tgz");

        list.refresh(sorted_by_name("beta"));
        assert_eq!(describe(&list), "package beta");
        list.refresh(sorted_by_name("alpha"));

        assert_eq!(describe(&list), "package alpha");
    }

    #[test]
    fn a_refresh_that_keeps_the_package_keeps_the_cursor_on_its_version() {
        let mut list = two_packages();
        list.toggle_expanded();
        list.next();

        list.refresh(sorted_by_name("a"));

        assert_eq!(describe(&list), "version 1.3 a.tgz");
    }

    #[test]
    fn a_listing_requested_before_a_refresh_is_dropped_and_asked_for_again() {
        let listed = PackageVersion {
            id: Some(7),
            ..version("1.1", &[])
        };
        let deleted = PackageVersion {
            id: Some(8),
            ..version("1.0", &[])
        };
        let mut list = list(vec![package("alpha", vec![listed.clone(), deleted])]);
        let key = (PackageKind::Generic, "alpha".to_string());
        let requested = |list: &mut PackageList| -> Vec<(Vec<u64>, u64)> {
            list.take_files_requests()
                .into_iter()
                .map(|request| (request.package_ids, request.generation))
                .collect()
        };
        list.toggle_expanded();
        assert_eq!(requested(&mut list), [(vec![7, 8], 1)]);

        list.set_items(vec![package("alpha", vec![listed])]);
        assert_eq!(requested(&mut list), [(vec![7], 2)]);
        list.apply_files(&key, 1, vec![(7, Ok(version("1.1", &[("a", 1)]).files))]);
        list.apply_files(&key, 1, vec![(8, Ok(Vec::new()))]);

        assert!(list.is_listing_files());
        let alpha = list.rows.get(&key).expect("alpha is listed");
        assert_eq!(alpha.versions[0].files_status, FilesStatus::Unlisted);

        list.apply_files(
            &key,
            2,
            vec![(7, Ok(version("1.1", &[("a", 1), ("b", 1)]).files))],
        );

        assert!(!list.is_listing_files());
        let alpha = list.rows.get(&key).expect("alpha is listed");
        assert_eq!(alpha.versions[0].files.len(), 2);
        assert_eq!(alpha.versions[0].files_status, FilesStatus::Listed);
    }

    #[rstest::rstest]
    #[case::refresh(|list: &mut PackageList| list.set_items(Vec::new()))]
    #[case::scope_reset(PackageList::reset_for_scope)]
    #[tokio::test]
    async fn every_running_files_listing_stops_once_its_package_list_is_replaced(
        #[case] replace_list: fn(&mut PackageList),
    ) {
        use crate::effect::{Effect, Effects};
        let mut list = two_packages();
        let mut fx = Effects::default();
        for _ in 0..2 {
            list.track_files_listing(fx.spawn_cancellable(std::future::pending()));
        }
        let listings: Vec<_> = fx
            .into_vec()
            .into_iter()
            .map(|effect| match effect {
                Effect::Spawn(task) => tokio::spawn(task),
                other => panic!("a listing is a spawned task, got {other:?}"),
            })
            .collect();
        tokio::task::yield_now().await;
        assert!(listings.iter().all(|listing| !listing.is_finished()));

        replace_list(&mut list);

        for listing in listings {
            tokio::time::timeout(std::time::Duration::from_secs(5), listing)
                .await
                .expect("the listing ends once its package list is replaced")
                .expect("the listing task does not panic");
        }
    }

    #[test]
    fn a_failed_listing_is_asked_for_again_only_on_reopening_or_a_refresh() {
        let failing = PackageVersion {
            id: Some(7),
            ..version("1.0", &[])
        };
        let mut list = list(vec![package("alpha", vec![failing.clone()])]);
        let key = (PackageKind::Generic, "alpha".to_string());
        let requested = |list: &mut PackageList| -> Vec<Vec<u64>> {
            list.take_files_requests()
                .into_iter()
                .map(|request| request.package_ids)
                .collect()
        };
        list.toggle_expanded();
        assert_eq!(requested(&mut list), [vec![7]]);

        list.apply_files(&key, 1, vec![(7, Err("boom".to_string()))]);

        assert!(!list.is_listing_files());
        assert_eq!(requested(&mut list), Vec::<Vec<u64>>::new());
        list.toggle_expanded();
        list.toggle_expanded();
        assert_eq!(requested(&mut list), [vec![7]]);

        list.apply_files(&key, 1, vec![(7, Err("boom".to_string()))]);
        list.set_items(vec![package("alpha", vec![failing])]);
        assert_eq!(requested(&mut list), [vec![7]]);
    }

    #[test]
    fn size_column_totals_the_files_listed_and_is_blank_before_they_load() {
        let with_files = package("alpha", vec![version("1.3", &[("a", 1024), ("b", 1024)])]);
        let without = package("beta", vec![version("1.0", &[])]);

        assert_eq!(
            PackageColumn::Size.text(&with_files, BackendKind::GitLab),
            "2 KB"
        );
        assert_eq!(PackageColumn::Size.text(&without, BackendKind::GitLab), "");
    }

    #[test]
    fn a_version_date_that_does_not_parse_is_shown_without_its_escape_sequences() {
        let version = PackageVersion {
            created_at: "\u{1b}[31myesterday\u{1b}[0m".to_string(),
            ..version("1.0", &[])
        };

        assert_eq!(version_age(&version), "yesterday");
    }

    #[test]
    fn listings_in_flight_count_against_the_limit_of_a_later_pass() {
        let numbered = |ids: std::ops::RangeInclusive<u64>| -> Vec<PackageVersion> {
            ids.map(|id| PackageVersion {
                id: Some(id),
                ..version(&format!("1.{id}"), &[])
            })
            .collect()
        };
        let mut list = list(vec![
            package("alpha", numbered(1..=21)),
            package("beta", numbered(100..=100)),
        ]);
        let alpha = (PackageKind::Generic, "alpha".to_string());
        let requested = |list: &mut PackageList| -> Vec<Vec<u64>> {
            list.take_files_requests()
                .into_iter()
                .map(|request| request.package_ids)
                .collect()
        };
        list.toggle_expanded();
        list.show_every_version();
        assert_eq!(requested(&mut list), [(1..=20).collect::<Vec<_>>()]);

        list.last();
        list.toggle_expanded();
        assert_eq!(requested(&mut list), Vec::<Vec<u64>>::new());

        for id in 1..=20 {
            list.apply_files(&alpha, 1, vec![(id, Ok(Vec::new()))]);
        }
        assert_eq!(requested(&mut list), [vec![21], vec![100]]);
    }

    #[test]
    fn size_column_is_left_out_on_github() {
        assert!(PackageColumn::Size.is_available_on(BackendKind::GitLab));
        assert!(!PackageColumn::Size.is_available_on(BackendKind::GitHub));
    }
}
