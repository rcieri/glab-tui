pub(crate) mod filter_presets;
pub(crate) mod layout;

pub use filter_presets::{FilterPreset, FilterPresets, Upsert};
pub use layout::{
    DEFAULT_PREVIEW_MIN_WIDTH, LayoutConfig, NavPosition, PaneSize, PreviewPlacement,
};

use crate::custom_commands::ConfigProblem;
use crate::utils::private_fs;
use ratatui::style::Color;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::LazyLock as Lazy;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Serializes tests that mutate process-global environment variables
/// (config paths, cache dirs). Env vars are visible to every test thread,
/// so mutating ones must never overlap with a load in another.
#[cfg(test)]
pub(crate) static TEST_ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// RAII guard that points every location variable glab-tui reads (`HOME`,
/// `USERPROFILE`, `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `GLAB_TUI_CONFIG`) at a
/// test-owned tempdir for the duration of a scope. `XDG_CONFIG_HOME` wins over
/// `HOME` for the config file, so redirecting `HOME` alone lets a test that
/// saves the config overwrite the user's real `config.toml`. On drop
/// (including panic) the previous values are restored. Always pair with
/// `TEST_ENV_MUTEX` so tests do not race each other's env swaps.
#[cfg(test)]
pub(crate) struct EnvGuard {
    previous: Vec<(&'static str, Option<String>)>,
}

#[cfg(test)]
impl EnvGuard {
    pub(crate) fn isolate_home(new_home: &std::path::Path) -> Self {
        let home = new_home.to_string_lossy().into_owned();
        let values: [(&'static str, Option<String>); 5] = [
            ("HOME", Some(home.clone())),
            ("USERPROFILE", Some(home)),
            (
                "XDG_CONFIG_HOME",
                Some(new_home.join(".config").to_string_lossy().into_owned()),
            ),
            (
                "XDG_CACHE_HOME",
                Some(new_home.join(".cache").to_string_lossy().into_owned()),
            ),
            ("GLAB_TUI_CONFIG", None),
        ];
        let previous = values
            .iter()
            .map(|(name, _)| (*name, std::env::var(name).ok()))
            .collect();
        for (name, value) in values {
            set_or_remove_env(name, value.as_deref());
        }
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in &self.previous {
            set_or_remove_env(name, value.as_deref());
        }
    }
}

/// RAII guard that moves the process into a directory for the duration of a
/// scope and moves it back on drop, including on panic. The working
/// directory is process-global like the environment, so hold
/// `TEST_ENV_MUTEX` (e.g. through `isolate_home()`) while it is changed.
#[cfg(test)]
struct CurrentDirGuard {
    previous: PathBuf,
}

#[cfg(test)]
impl CurrentDirGuard {
    fn enter(dir: &std::path::Path) -> Self {
        let previous = std::env::current_dir().unwrap();
        std::env::set_current_dir(dir).unwrap();
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for CurrentDirGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.previous);
    }
}

#[cfg(test)]
fn set_or_remove_env(name: &str, value: Option<&str>) {
    // SAFETY: callers hold TEST_ENV_MUTEX, so no other test thread reads or
    // writes the environment meanwhile.
    unsafe {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}

/// Holds `TEST_ENV_MUTEX` and points every location variable at a tempdir,
/// for tests that write the cache or config files.
#[cfg(test)]
pub(crate) struct IsolatedHome {
    _env: EnvGuard,
    _home: tempfile::TempDir,
    _lock: std::sync::MutexGuard<'static, ()>,
}

/// Takes `TEST_ENV_MUTEX`, also after a test panicked while holding it, so one
/// failing test does not fail every later test that takes the lock.
#[cfg(test)]
pub(crate) fn lock_test_env() -> std::sync::MutexGuard<'static, ()> {
    TEST_ENV_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
pub(crate) fn isolate_home() -> IsolatedHome {
    let lock = lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let env = EnvGuard::isolate_home(home.path());
    IsolatedHome {
        _env: env,
        _home: home,
        _lock: lock,
    }
}

#[cfg(test)]
impl IsolatedHome {
    pub(crate) fn path(&self) -> &std::path::Path {
        self._home.path()
    }
}

/// An isolated home that is also the working directory.
#[cfg(test)]
pub(crate) struct IsolatedConfig {
    _cwd: CurrentDirGuard,
    _home: IsolatedHome,
}

#[cfg(test)]
impl IsolatedConfig {
    pub(crate) fn path(&self) -> &std::path::Path {
        self._home.path()
    }
}

/// `isolate_home()`, run from inside the temporary home, so `Config::load()`
/// finds neither the developer's global nor their repo-local config.
#[cfg(test)]
pub(crate) fn isolate_config() -> IsolatedConfig {
    let home = isolate_home();
    let cwd = CurrentDirGuard::enter(home.path());
    IsolatedConfig {
        _cwd: cwd,
        _home: home,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub bg: Color,
    pub border: Color,
    pub border_focused: Color,
    pub header_fg: Color,
    pub highlight_bg: Color,
    pub inactive_bg: Color,
    pub text_normal: Color,
    pub text_muted: Color,
    pub checked_bg: Color,
    pub green: Color,
    pub green_bg: Color,
    pub red: Color,
    pub red_bg: Color,
    pub blue: Color,
    pub blue_bg: Color,
    pub yellow: Color,
    pub yellow_bg: Color,
    pub purple: Color,
    pub purple_bg: Color,
    // ── Diff ──
    pub diff_addition_fg: Color,
    pub diff_addition_bg: Color,
    /// Background of the words an added line changed, over `diff_addition_bg`.
    pub diff_addition_emph_bg: Color,
    pub diff_deletion_fg: Color,
    pub diff_deletion_bg: Color,
    /// Background of the words a removed line changed, over `diff_deletion_bg`.
    pub diff_deletion_emph_bg: Color,
    pub diff_gutter_bg: Color,
    pub diff_sep: Color,
    pub diff_search_bg: Color,
    pub diff_search_fg: Color,
    // ── Comments ──
    pub comment_bg: Color,
    pub comment_draft_bg: Color,
    // ── Modals ──
    pub modal_border: Color,
    // ── Forms ──
    pub accent: Color,
    pub key_hint: Color,
    pub danger_border: Color,
    pub backdrop_dim: Color,
    // ── Pipelines ──
    pub pipeline_success: Color,
    pub pipeline_failed: Color,
    pub pipeline_running: Color,
    pub pipeline_pending: Color,
    pub pipeline_canceled: Color,
    pub pipeline_skipped: Color,
    // ── Badges ──
    pub badge_group_bg: Color,
    // ── Label palette ──
    pub label_palette: [Color; 10],
}

/// Glyph family the UI draws its icons from. Nerd Font glyphs live in the
/// Unicode Private Use Area: a terminal without a Nerd Font substitutes
/// whatever fallback font has those code points (often a double-width CJK
/// font), so every icon shifts the rest of its row by one cell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IconSet {
    #[default]
    Nerd,
    Ascii,
}

impl IconSet {
    pub fn icons(self) -> Icons {
        match self {
            IconSet::Nerd => Icons::nerd(),
            IconSet::Ascii => Icons::ascii(),
        }
    }
}

/// The `theme_preset` value that follows the terminal's appearance.
pub const AUTO_THEME_PRESET: &str = "auto";
const DEFAULT_DARK_THEME: &str = "default";
const DEFAULT_LIGHT_THEME: &str = "catppuccin-latte";

/// Whether the terminal draws light text on a dark background or the reverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    Dark,
    Light,
}

/// How a watched pipeline announces that it stopped running.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WatchNotification {
    Bell,
    Desktop,
    #[default]
    Both,
}

impl WatchNotification {
    pub fn rings_bell(self) -> bool {
        matches!(self, Self::Bell | Self::Both)
    }

    pub fn shows_desktop_notification(self) -> bool {
        matches!(self, Self::Desktop | Self::Both)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Icons {
    pub tab_dashboard: String,
    pub commit: String,
    pub tab_issue: String,
    pub tab_pr: String,
    pub tab_pipeline: String,
    pub tab_job: String,
    pub tab_runner: String,
    pub tab_release: String,
    pub tab_todo: String,
    pub tab_milestone: String,
    pub tab_branch: String,
    pub tab_environment: String,
    pub tab_terminal: String,
    pub status_success: String,
    pub status_failed: String,
    pub status_running: String,
    pub status_pending: String,
    pub status_canceled: String,
    pub status_skipped: String,
    pub status_manual: String,
    pub status_unknown: String,
    pub header_github: String,
    pub header_gitlab: String,
    pub label_navigation: String,
    pub label_terminal: String,
    pub label_fetching: String,
    pub label_searching: String,
    pub label_filtered: String,
    pub state_open: String,
    pub state_closed: String,
    pub state_merged: String,
    pub status_draft: String,
    pub status_ready: String,
    pub approval_approved: String,
    pub approval_changes: String,
    pub approval_pending: String,
    pub merge_conflict: String,
    pub merge_rebase: String,
    pub merge_clean: String,
    pub merge_checking: String,
    pub flag_unresolved: String,
    pub workflow_returned: String,
    pub workflow_review: String,
    pub workflow_yours: String,
    pub workflow_approved: String,
    pub workflow_inactive: String,
    pub workflow_approved_others: String,
    pub runner_online: String,
    pub runner_paused: String,
    pub runner_offline: String,
    pub highlight_arrow: String,
    pub sort_asc: String,
    pub sort_desc: String,
    pub separator: String,
    pub check_on: String,
    pub check_off: String,
    pub check_mixed: String,
    pub check_excluded: String,
    pub radio_on: String,
    pub radio_off: String,
    pub label_details: String,
    pub label_columns: String,
    pub label_group: String,
    pub label_order: String,
    pub label_theme: String,
    pub label_save: String,
    pub label_branch: String,
    pub label_environment: String,
    pub label_deployment: String,
    pub label_milestone: String,
    pub label_loading: String,
    pub comment: String,
    pub comment_draft: String,
    pub thread_unresolved: String,
    pub matrix_variant: String,
    pub dot_success: String,
    pub dot_failed: String,
    pub dot_running: String,
    pub dot_canceled: String,
    pub dot_pending: String,
    pub dot_skipped: String,
    pub suggestion_start: String,
    pub suggestion_end: String,
    pub label_files: String,
    pub label_configure: String,
    pub label_diff: String,
    pub label_page_size: String,
    pub label_metrics: String,
    pub label_stages: String,
    pub label_calendar: String,
    pub label_keyboard: String,
    pub label_search_global: String,
    pub label_select: String,
    pub action_delete: String,
    pub action_close: String,
    pub action_reopen: String,
    pub action_merge: String,
    pub action_edit: String,
    pub action_create: String,
    pub action_reply: String,
    pub action_review: String,
    pub readonly: String,
    pub folder_expanded: String,
    pub folder_collapsed: String,
    pub file_reviewed: String,
    pub file_changed_since_review: String,
    pub file_folded: String,
    pub user: String,
    pub tag: String,
    pub date: String,
    pub clock: String,
    pub lock: String,
    pub link: String,
    pub identifier: String,
    pub chart: String,
    pub nav_prev: String,
    pub nav_next: String,
    pub comment_bubble: String,
    pub pointer: String,
    pub todo_unread: String,
    pub todo_read: String,
    pub progress_filled: String,
    pub progress_empty: String,
    pub input_cursor: String,
    pub watching: String,
}

impl Icons {
    pub fn nerd() -> Self {
        Self {
            tab_dashboard: "\u{f463}".to_string(),
            commit: "\u{f417}".to_string(),
            tab_issue: "\u{f41b}".to_string(),
            tab_pr: "\u{f407}".to_string(),
            tab_pipeline: "\u{f500}".to_string(),
            tab_job: "\u{f491}".to_string(),
            tab_runner: "\u{f427}".to_string(),
            tab_release: "\u{f412}".to_string(),
            tab_todo: "\u{f45e}".to_string(),
            tab_milestone: "\u{f45d}".to_string(),
            tab_branch: "\u{f418}".to_string(),
            tab_environment: "\u{f450}".to_string(),
            tab_terminal: "\u{f489}".to_string(),
            status_success: "\u{f49e}".to_string(),
            status_failed: "\u{f52f}".to_string(),
            status_running: "\u{f500}".to_string(),
            status_pending: "\u{f4c3}".to_string(),
            status_canceled: "\u{f468}".to_string(),
            status_skipped: "\u{f517}".to_string(),
            status_manual: "\u{f425}".to_string(),
            status_unknown: "\u{f420}".to_string(),
            header_github: "\u{e709}".to_string(),
            header_gitlab: "\u{f296}".to_string(),
            label_navigation: "\u{f44e}".to_string(),
            label_terminal: "\u{f489}".to_string(),
            label_fetching: "\u{f46a}".to_string(),
            label_searching: "\u{f422}".to_string(),
            label_filtered: "\u{f4d7}".to_string(),
            state_open: "\u{f41b}".to_string(),
            state_closed: "\u{f41d}".to_string(),
            state_merged: "\u{f419}".to_string(),
            status_draft: "\u{f4dd}".to_string(),
            status_ready: "\u{f42e}".to_string(),
            approval_approved: "\u{f4a7}".to_string(),
            approval_changes: "\u{f467}".to_string(),
            approval_pending: "\u{f444}".to_string(),
            merge_conflict: "\u{f467}".to_string(),
            merge_rebase: "\u{f419}".to_string(),
            merge_clean: "\u{f4a7}".to_string(),
            merge_checking: "\u{f4a3}".to_string(),
            flag_unresolved: "\u{f475}".to_string(),
            workflow_returned: "\u{f460}".to_string(),
            workflow_review: "\u{f4a3}".to_string(),
            workflow_yours: "\u{f44a}".to_string(),
            workflow_approved: "\u{f4a7}".to_string(),
            workflow_inactive: "\u{f444}".to_string(),
            workflow_approved_others: "\u{f0c0}".to_string(),
            runner_online: "\u{f444}".to_string(),
            runner_paused: "\u{f46e}".to_string(),
            runner_offline: "\u{f4c3}".to_string(),
            highlight_arrow: "\u{f44a}".to_string(),
            sort_asc: "\u{2191}".to_string(),
            sort_desc: "\u{2193}".to_string(),
            separator: "\u{f460}".to_string(),
            check_on: "\u{f4a7}".to_string(),
            check_off: "\u{f51d}".to_string(),
            check_mixed: "\u{f48b}".to_string(),
            check_excluded: "\u{f52f}".to_string(),
            radio_on: "\u{f444}".to_string(),
            radio_off: "\u{f4aa}".to_string(),
            label_details: "\u{f4a5}".to_string(),
            label_columns: "\u{f4b4}".to_string(),
            label_group: "\u{f413}".to_string(),
            label_order: "\u{f519}".to_string(),
            label_theme: "\u{f48f}".to_string(),
            label_save: "\u{f403}".to_string(),
            label_branch: "\u{f418}".to_string(),
            label_environment: "\u{f450}".to_string(),
            label_deployment: "\u{f4fa}".to_string(),
            label_milestone: "\u{f45d}".to_string(),
            label_loading: "\u{f4e3}".to_string(),
            comment: "\u{f41f}".to_string(),
            comment_draft: "\u{f442}".to_string(),
            thread_unresolved: "\u{f4aa}".to_string(),
            matrix_variant: "\u{f4bf}".to_string(),
            dot_success: "🟢".to_string(),
            dot_failed: "🔴".to_string(),
            dot_running: "🔵".to_string(),
            dot_canceled: "⚫".to_string(),
            dot_pending: "🟡".to_string(),
            dot_skipped: "⚪".to_string(),
            suggestion_start: "┌─── Code Suggestion ───".to_string(),
            suggestion_end: "└─── End of Suggestion ───".to_string(),
            label_files: "\u{f40d}".to_string(),
            label_configure: "\u{f423}".to_string(),
            label_diff: "\u{f440}".to_string(),
            label_page_size: "\u{f452}".to_string(),
            label_metrics: "\u{f463}".to_string(),
            label_stages: "\u{f437}".to_string(),
            label_calendar: "\u{f455}".to_string(),
            label_keyboard: "\u{f4b5}".to_string(),
            label_search_global: "\u{f422}".to_string(),
            label_select: "\u{f44b}".to_string(),
            action_delete: "\u{f48e}".to_string(),
            action_close: "\u{f468}".to_string(),
            action_reopen: "\u{f449}".to_string(), // some open/refresh icon
            action_merge: "\u{f419}".to_string(),
            action_edit: "\u{f448}".to_string(),
            action_create: "\u{f501}".to_string(),
            action_reply: "\u{f4a8}".to_string(),
            action_review: "\u{f4a1}".to_string(),
            readonly: "\u{f023}".to_string(),
            folder_expanded: "\u{f07c}".to_string(),
            folder_collapsed: "\u{f07b}".to_string(),
            file_reviewed: "\u{f4a7}".to_string(),
            file_changed_since_review: "\u{f021}".to_string(),
            file_folded: "\u{f066}".to_string(),
            user: "\u{f007}".to_string(),
            tag: "\u{f02b}".to_string(),
            date: "\u{f073}".to_string(),
            clock: "\u{f017}".to_string(),
            lock: "\u{f023}".to_string(),
            link: "\u{f0c1}".to_string(),
            identifier: "\u{f029}".to_string(),
            chart: "\u{f080}".to_string(),
            nav_prev: "◀".to_string(),
            nav_next: "▶".to_string(),
            comment_bubble: "💬".to_string(),
            pointer: "❯".to_string(),
            todo_unread: "\u{f0e0}".to_string(),
            todo_read: "\u{f2b6}".to_string(),
            progress_filled: "█".to_string(),
            progress_empty: "░".to_string(),
            input_cursor: "▋".to_string(),
            watching: "\u{f441}".to_string(),
        }
    }

    /// Printable ASCII only, so every glyph is exactly one cell wide in any
    /// font.
    pub fn ascii() -> Self {
        Self {
            tab_dashboard: "&".to_string(),
            commit: "*".to_string(),
            tab_issue: "#".to_string(),
            tab_pr: "!".to_string(),
            tab_pipeline: ">".to_string(),
            tab_job: "*".to_string(),
            tab_runner: "@".to_string(),
            tab_release: "^".to_string(),
            tab_todo: "+".to_string(),
            tab_milestone: "%".to_string(),
            tab_branch: "/".to_string(),
            tab_environment: "=".to_string(),
            tab_terminal: "$".to_string(),
            status_success: "+".to_string(),
            status_failed: "x".to_string(),
            status_running: ">".to_string(),
            status_pending: "~".to_string(),
            status_canceled: "/".to_string(),
            status_skipped: "-".to_string(),
            status_manual: "=".to_string(),
            status_unknown: "?".to_string(),
            header_github: "*".to_string(),
            header_gitlab: "*".to_string(),
            label_navigation: "=".to_string(),
            label_terminal: "$".to_string(),
            label_fetching: "~".to_string(),
            label_searching: "/".to_string(),
            label_filtered: "=".to_string(),
            state_open: "o".to_string(),
            state_closed: "x".to_string(),
            state_merged: "+".to_string(),
            status_draft: "~".to_string(),
            status_ready: "o".to_string(),
            approval_approved: "+".to_string(),
            approval_changes: "x".to_string(),
            approval_pending: ".".to_string(),
            merge_conflict: "x".to_string(),
            merge_rebase: "~".to_string(),
            merge_clean: "+".to_string(),
            merge_checking: "?".to_string(),
            flag_unresolved: "!".to_string(),
            workflow_returned: "<".to_string(),
            workflow_review: "?".to_string(),
            workflow_yours: ">".to_string(),
            workflow_approved: "+".to_string(),
            workflow_inactive: ".".to_string(),
            workflow_approved_others: "+".to_string(),
            runner_online: "*".to_string(),
            runner_paused: "=".to_string(),
            runner_offline: ".".to_string(),
            highlight_arrow: ">".to_string(),
            sort_asc: "^".to_string(),
            sort_desc: "v".to_string(),
            separator: ">".to_string(),
            check_on: "+".to_string(),
            check_off: "-".to_string(),
            check_mixed: "~".to_string(),
            check_excluded: "x".to_string(),
            radio_on: "*".to_string(),
            radio_off: "o".to_string(),
            label_details: "i".to_string(),
            label_columns: "|".to_string(),
            label_group: "=".to_string(),
            label_order: "^".to_string(),
            label_theme: "*".to_string(),
            label_save: "s".to_string(),
            label_branch: "/".to_string(),
            label_environment: "=".to_string(),
            label_deployment: "^".to_string(),
            label_milestone: "%".to_string(),
            label_loading: "~".to_string(),
            comment: "\"".to_string(),
            comment_draft: "'".to_string(),
            thread_unresolved: "o".to_string(),
            matrix_variant: "*".to_string(),
            dot_success: "+".to_string(),
            dot_failed: "x".to_string(),
            dot_running: ">".to_string(),
            dot_canceled: "/".to_string(),
            dot_pending: "~".to_string(),
            dot_skipped: "-".to_string(),
            suggestion_start: "+--- Code Suggestion ---".to_string(),
            suggestion_end: "+--- End of Suggestion ---".to_string(),
            label_files: "/".to_string(),
            label_configure: "*".to_string(),
            label_diff: "+".to_string(),
            label_page_size: "#".to_string(),
            label_metrics: "%".to_string(),
            label_stages: ">".to_string(),
            label_calendar: "@".to_string(),
            label_keyboard: "?".to_string(),
            label_search_global: "/".to_string(),
            label_select: "v".to_string(),
            action_delete: "x".to_string(),
            action_close: "x".to_string(),
            action_reopen: "o".to_string(),
            action_merge: "+".to_string(),
            action_edit: "e".to_string(),
            action_create: "+".to_string(),
            action_reply: "<".to_string(),
            action_review: "?".to_string(),
            readonly: "-".to_string(),
            folder_expanded: "v".to_string(),
            folder_collapsed: ">".to_string(),
            file_reviewed: "+".to_string(),
            file_changed_since_review: "~".to_string(),
            file_folded: "=".to_string(),
            user: "@".to_string(),
            tag: "#".to_string(),
            date: "@".to_string(),
            clock: "~".to_string(),
            lock: "!".to_string(),
            link: "&".to_string(),
            identifier: "#".to_string(),
            chart: "%".to_string(),
            nav_prev: "<".to_string(),
            nav_next: ">".to_string(),
            comment_bubble: "\"".to_string(),
            pointer: ">".to_string(),
            todo_unread: "*".to_string(),
            todo_read: ".".to_string(),
            progress_filled: "#".to_string(),
            progress_empty: "-".to_string(),
            input_cursor: "_".to_string(),
            watching: "@".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SaveMenu {
    Local,
    Global,
    Cancel,
}

/// Reads a theme color: `#rrggbb` (the `#` is optional), an ANSI color name
/// (`red`, `light-blue`, `dark-gray`, `reset`, ...) or a palette index
/// (`0`-`255`). Names and indexes 0-15 draw with the terminal's own palette.
pub fn parse_color(s: &str) -> Option<Color> {
    let s = s.trim();
    // An empty color string maps to Color::Reset, which lets the terminal's
    // own (possibly transparent) background show through instead of painting
    // an opaque color.
    if s.is_empty() {
        return Some(Color::Reset);
    }
    let hex = s.trim_start_matches('#');
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some(Color::Rgb(r, g, b));
    }
    s.parse().ok()
}

fn color_to_hex(c: Color) -> String {
    match c {
        Color::Reset => String::new(),
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => String::new(),
    }
}

const DIFF_EMPHASIS_FG_SHARE: f32 = 0.3;

/// Background of the words a diff row changed, derived from the row's colours.
fn diff_emphasis_bg(row_fg: Color, row_bg: Color) -> Color {
    blend(row_bg, row_fg, DIFF_EMPHASIS_FG_SHARE)
}

/// Mixes `share` of `toward` into `base`. Anything but two RGB colours (a
/// `Reset` background, say) leaves `base` unchanged.
fn blend(base: Color, toward: Color, share: f32) -> Color {
    let (Color::Rgb(r, g, b), Color::Rgb(to_r, to_g, to_b)) = (base, toward) else {
        return base;
    };
    let mix = |from: u8, to: u8| {
        (f32::from(from) + (f32::from(to) - f32::from(from)) * share).round() as u8
    };
    Color::Rgb(mix(r, to_r), mix(g, to_g), mix(b, to_b))
}

#[derive(Debug, Clone, Deserialize)]
struct ThemeToml {
    bg: String,
    border: String,
    border_focused: String,
    header_fg: String,
    highlight_bg: String,
    inactive_bg: String,
    text_normal: String,
    text_muted: String,
    checked_bg: String,
    green: String,
    green_bg: String,
    red: String,
    red_bg: String,
    blue: String,
    blue_bg: String,
    yellow: String,
    yellow_bg: String,
    purple: String,
    purple_bg: String,
    // ── Diff (optional — fall back to derived values) ──
    #[serde(default)]
    diff_addition_fg: Option<String>,
    #[serde(default)]
    diff_addition_bg: Option<String>,
    #[serde(default)]
    diff_addition_emph_bg: Option<String>,
    #[serde(default)]
    diff_deletion_fg: Option<String>,
    #[serde(default)]
    diff_deletion_bg: Option<String>,
    #[serde(default)]
    diff_deletion_emph_bg: Option<String>,
    #[serde(default)]
    diff_gutter_bg: Option<String>,
    #[serde(default)]
    diff_sep: Option<String>,
    #[serde(default)]
    diff_search_bg: Option<String>,
    #[serde(default)]
    diff_search_fg: Option<String>,
    // ── Comments ──
    #[serde(default)]
    comment_bg: Option<String>,
    #[serde(default)]
    comment_draft_bg: Option<String>,
    // ── Modals ──
    #[serde(default)]
    modal_border: Option<String>,
    // ── Forms ──
    #[serde(default)]
    accent: Option<String>,
    #[serde(default)]
    key_hint: Option<String>,
    #[serde(default)]
    danger_border: Option<String>,
    #[serde(default)]
    backdrop_dim: Option<String>,
    // ── Pipelines ──
    #[serde(default)]
    pipeline_success: Option<String>,
    #[serde(default)]
    pipeline_failed: Option<String>,
    #[serde(default)]
    pipeline_running: Option<String>,
    #[serde(default)]
    pipeline_pending: Option<String>,
    #[serde(default)]
    pipeline_canceled: Option<String>,
    #[serde(default)]
    pipeline_skipped: Option<String>,
    // ── Badges ──
    #[serde(default)]
    badge_group_bg: Option<String>,
    // ── Label palette ──
    #[serde(default)]
    label_palette_0: Option<String>,
    #[serde(default)]
    label_palette_1: Option<String>,
    #[serde(default)]
    label_palette_2: Option<String>,
    #[serde(default)]
    label_palette_3: Option<String>,
    #[serde(default)]
    label_palette_4: Option<String>,
    #[serde(default)]
    label_palette_5: Option<String>,
    #[serde(default)]
    label_palette_6: Option<String>,
    #[serde(default)]
    label_palette_7: Option<String>,
    #[serde(default)]
    label_palette_8: Option<String>,
    #[serde(default)]
    label_palette_9: Option<String>,
}

impl ThemeToml {
    fn to_theme(&self) -> Option<Theme> {
        let bg = parse_color(&self.bg)?;
        let border = parse_color(&self.border)?;
        let border_focused = parse_color(&self.border_focused)?;
        let header_fg = parse_color(&self.header_fg)?;
        let highlight_bg = parse_color(&self.highlight_bg)?;
        let inactive_bg = parse_color(&self.inactive_bg)?;
        let text_normal = parse_color(&self.text_normal)?;
        let text_muted = parse_color(&self.text_muted)?;
        let checked_bg = parse_color(&self.checked_bg)?;
        let green = parse_color(&self.green)?;
        let green_bg = parse_color(&self.green_bg)?;
        let red = parse_color(&self.red)?;
        let red_bg = parse_color(&self.red_bg)?;
        let blue = parse_color(&self.blue)?;
        let blue_bg = parse_color(&self.blue_bg)?;
        let yellow = parse_color(&self.yellow)?;
        let yellow_bg = parse_color(&self.yellow_bg)?;
        let purple = parse_color(&self.purple)?;
        let purple_bg = parse_color(&self.purple_bg)?;

        let hex_or = |opt: &Option<String>, fallback: Color| -> Color {
            opt.as_ref()
                .and_then(|s| parse_color(s))
                .unwrap_or(fallback)
        };
        let diff_addition_fg = hex_or(&self.diff_addition_fg, green);
        let diff_addition_bg = hex_or(&self.diff_addition_bg, green_bg);
        let diff_deletion_fg = hex_or(&self.diff_deletion_fg, red);
        let diff_deletion_bg = hex_or(&self.diff_deletion_bg, red_bg);

        Some(Theme {
            bg,
            border,
            border_focused,
            header_fg,
            highlight_bg,
            inactive_bg,
            text_normal,
            text_muted,
            checked_bg,
            green,
            green_bg,
            red,
            red_bg,
            blue,
            blue_bg,
            yellow,
            yellow_bg,
            purple,
            purple_bg,
            diff_addition_fg,
            diff_addition_bg,
            diff_addition_emph_bg: hex_or(
                &self.diff_addition_emph_bg,
                diff_emphasis_bg(diff_addition_fg, diff_addition_bg),
            ),
            diff_deletion_fg,
            diff_deletion_bg,
            diff_deletion_emph_bg: hex_or(
                &self.diff_deletion_emph_bg,
                diff_emphasis_bg(diff_deletion_fg, diff_deletion_bg),
            ),
            diff_gutter_bg: hex_or(&self.diff_gutter_bg, border),
            diff_sep: hex_or(&self.diff_sep, text_muted),
            diff_search_bg: hex_or(&self.diff_search_bg, yellow_bg),
            diff_search_fg: hex_or(&self.diff_search_fg, yellow),
            comment_bg: hex_or(&self.comment_bg, highlight_bg),
            comment_draft_bg: hex_or(&self.comment_draft_bg, yellow_bg),
            modal_border: hex_or(&self.modal_border, border_focused),
            accent: hex_or(&self.accent, purple),
            key_hint: hex_or(&self.key_hint, yellow),
            danger_border: hex_or(&self.danger_border, red),
            backdrop_dim: hex_or(&self.backdrop_dim, text_muted),
            pipeline_success: hex_or(&self.pipeline_success, green),
            pipeline_failed: hex_or(&self.pipeline_failed, red),
            pipeline_running: hex_or(&self.pipeline_running, blue),
            pipeline_pending: hex_or(&self.pipeline_pending, yellow),
            pipeline_canceled: hex_or(&self.pipeline_canceled, text_muted),
            pipeline_skipped: hex_or(&self.pipeline_skipped, text_muted),
            badge_group_bg: hex_or(&self.badge_group_bg, blue),
            label_palette: [
                hex_or(&self.label_palette_0, purple),
                hex_or(&self.label_palette_1, blue),
                hex_or(&self.label_palette_2, green),
                hex_or(&self.label_palette_3, yellow),
                hex_or(&self.label_palette_4, red),
                hex_or(&self.label_palette_5, purple),
                hex_or(&self.label_palette_6, blue),
                hex_or(&self.label_palette_7, green),
                hex_or(&self.label_palette_8, yellow),
                hex_or(&self.label_palette_9, red),
            ],
        })
    }
}

const BUNDLED_THEMES: &[(&str, &str)] = &[
    ("default", include_str!("themes/default.toml")),
    ("clean", include_str!("themes/clean.toml")),
    ("tokyo-night", include_str!("themes/tokyo-night.toml")),
    ("oled", include_str!("themes/oled.toml")),
    ("github-dark-hc", include_str!("themes/github-dark-hc.toml")),
    ("gruvbox", include_str!("themes/gruvbox.toml")),
    ("nord", include_str!("themes/nord.toml")),
    (
        "catppuccin-mocha",
        include_str!("themes/catppuccin-mocha.toml"),
    ),
    ("dracula", include_str!("themes/dracula.toml")),
    ("deep-space", include_str!("themes/deep-space.toml")),
    ("solarized-dark", include_str!("themes/solarized-dark.toml")),
    ("monokai", include_str!("themes/monokai.toml")),
    ("one-dark", include_str!("themes/one-dark.toml")),
    ("synthwave-84", include_str!("themes/synthwave-84.toml")),
    (
        "everforest-dark",
        include_str!("themes/everforest-dark.toml"),
    ),
    ("rose-pine", include_str!("themes/rose-pine.toml")),
    ("rose-pine-moon", include_str!("themes/rose-pine-moon.toml")),
    ("rose-pine-dawn", include_str!("themes/rose-pine-dawn.toml")),
    (
        "catppuccin-macchiato",
        include_str!("themes/catppuccin-macchiato.toml"),
    ),
    (
        "catppuccin-frappe",
        include_str!("themes/catppuccin-frappe.toml"),
    ),
    (
        "catppuccin-latte",
        include_str!("themes/catppuccin-latte.toml"),
    ),
    (
        "tokyo-night-storm",
        include_str!("themes/tokyo-night-storm.toml"),
    ),
    (
        "gruvbox-material",
        include_str!("themes/gruvbox-material.toml"),
    ),
    (
        "solarized-light",
        include_str!("themes/solarized-light.toml"),
    ),
    ("kanagawa", include_str!("themes/kanagawa.toml")),
    ("nord-light", include_str!("themes/nord-light.toml")),
    ("cyberpunk", include_str!("themes/cyberpunk.toml")),
    ("dracula-light", include_str!("themes/dracula-light.toml")),
    ("ayu-dark", include_str!("themes/ayu-dark.toml")),
    ("ayu-mirage", include_str!("themes/ayu-mirage.toml")),
    ("ayu-light", include_str!("themes/ayu-light.toml")),
    ("night-owl", include_str!("themes/night-owl.toml")),
    ("poimandres", include_str!("themes/poimandres.toml")),
    ("vesper", include_str!("themes/vesper.toml")),
    ("sonokai", include_str!("themes/sonokai.toml")),
    ("pop-dark", include_str!("themes/pop-dark.toml")),
    ("adwaita-dark", include_str!("themes/adwaita-dark.toml")),
    ("adwaita-light", include_str!("themes/adwaita-light.toml")),
    ("terminal", include_str!("themes/terminal.toml")),
];

pub(crate) fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

/// Deep-merges `overrides` into `base`: tables merge key by key, any other
/// value (including an array of tables) replaces the base value.
fn merge_toml_values(base: &mut toml::Value, overrides: toml::Value) {
    match (base, overrides) {
        (toml::Value::Table(base_table), toml::Value::Table(overrides_table)) => {
            for (key, val) in overrides_table {
                match base_table.entry(key) {
                    toml::map::Entry::Occupied(mut entry) => {
                        merge_toml_values(entry.get_mut(), val);
                    }
                    toml::map::Entry::Vacant(entry) => {
                        entry.insert(val);
                    }
                }
            }
        }
        (base, overrides) => {
            *base = overrides;
        }
    }
}

/// The checkout holding the working directory: the nearest ancestor with a
/// `.git` entry.
fn find_git_root() -> Option<PathBuf> {
    let mut current = std::env::current_dir().ok()?;
    loop {
        if current.join(".git").exists() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

/// The repo-local config files of the checkout holding the working
/// directory, in the order `Config::load` merges them.
fn repo_local_config_paths() -> Vec<PathBuf> {
    let global = Config::config_path();
    let global_canonical = std::fs::canonicalize(&global).ok();
    find_git_root()
        .map(|root| {
            [
                root.join(".glab-tui").join("config.toml"),
                root.join(".config").join("glab-tui").join("config.toml"),
            ]
            .into_iter()
            .filter(|path| {
                if *path == global {
                    return false;
                }
                if let (Some(c1), Some(c2)) = (std::fs::canonicalize(path).ok(), &global_canonical)
                    && c1 == *c2
                {
                    return false;
                }
                true
            })
            .collect()
        })
        .unwrap_or_default()
}

/// The pane names serialized in `save_layout`.
pub const PANE_KEYS: [&str; 10] = [
    "issues",
    "mrs",
    "pipelines",
    "jobs",
    "runners",
    "releases",
    "todos",
    "milestones",
    "branches",
    "environments",
];

/// The top-level keys `save_layout` writes.
const SAVED_KEYS: [&str; 15] = [
    "theme_preset",
    "page_size",
    "prefetch_tabs",
    "layout",
    "dashboard",
    PANE_KEYS[0],
    PANE_KEYS[1],
    PANE_KEYS[2],
    PANE_KEYS[3],
    PANE_KEYS[4],
    PANE_KEYS[5],
    PANE_KEYS[6],
    PANE_KEYS[7],
    PANE_KEYS[8],
    PANE_KEYS[9],
];

/// For each value `repo_local` sets, puts back in `written` what `global`
/// (the global file before the save) held there, or removes it. The loaded
/// config merges the repo-local files over the global one, so without this
/// a Global save would copy their values into every repository's config.
fn mask_repo_local_values(
    written: &mut toml::Table,
    global: Option<&toml::Table>,
    repo_local: &toml::Table,
) {
    for (key, set) in repo_local {
        let kept = global.and_then(|global| global.get(key));
        if let toml::Value::Table(nested) = set
            && written.get(key).is_none_or(toml::Value::is_table)
        {
            let mut inner = match written.remove(key) {
                Some(toml::Value::Table(inner)) => inner,
                _ => toml::Table::new(),
            };
            mask_repo_local_values(&mut inner, kept.and_then(toml::Value::as_table), nested);
            if !inner.is_empty() {
                written.insert(key.clone(), toml::Value::Table(inner));
            }
            continue;
        }
        match kept {
            Some(value) => written.insert(key.clone(), value.clone()),
            None => written.remove(key),
        };
    }
}

/// Lists each column exclusion of `repo_local` under the names `other` has
/// for its column too, since editing an exclusion can store it under the
/// other host's name (`MRs` / `PRs`).
fn add_exclusion_names(repo_local: &mut toml::Table, other: &toml::Table) {
    for (pane_key, pane) in repo_local.iter_mut() {
        let Some(exclusions) = pane
            .get_mut("column_exclusions")
            .and_then(toml::Value::as_table_mut)
        else {
            continue;
        };
        let other_names = other
            .get(pane_key)
            .and_then(|pane| pane.get("column_exclusions"))
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(toml::Table::keys);
        for name in other_names {
            let same = exclusions
                .iter()
                .find(|(column, _)| crate::column_order::same_column(column, name));
            if let Some((_, values)) = same {
                let values = values.clone();
                exclusions.insert(name.clone(), values);
            }
        }
    }
}

/// Rewrites one parsed config file into the shape `Config` reads, before it
/// is merged with the others.
fn normalize_config_file(file: &mut toml::Value) {
    normalize_custom_keybindings(file);
    layout::migrate_legacy_keys(file);
}

/// Renames gh-dash's `custom_keybindings.prs` table to `mrs` in one parsed
/// file, appending to `mrs` when the file has both. Done per file before
/// merging, because a merged value holding both keys is a duplicate field for
/// the serde alias and would fail the whole config.
fn normalize_custom_keybindings(file: &mut toml::Value) {
    let Some(tables) = file
        .get_mut("custom_keybindings")
        .and_then(toml::Value::as_table_mut)
    else {
        return;
    };
    let Some(prs) = tables.remove("prs") else {
        return;
    };
    match (tables.get_mut("mrs"), prs) {
        (Some(toml::Value::Array(mrs)), toml::Value::Array(prs)) => mrs.extend(prs),
        (Some(_), _) => {}
        (None, prs) => {
            tables.insert("mrs".to_string(), prs);
        }
    }
}

/// Config file chosen with `--config`, set once at startup before any config
/// is loaded.
static CONFIG_FILE_OVERRIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Makes every config load and global save use `file` for this process.
/// Themes still live in the default config directory.
pub fn use_config_file(file: PathBuf) {
    let _ = CONFIG_FILE_OVERRIDE.set(file);
}

fn config_dir() -> PathBuf {
    user_chosen_config_dir().unwrap_or_else(default_config_dir)
}

/// The parent of a `GLAB_TUI_CONFIG` file: a directory the user picked, whose
/// mode glab-tui must not change.
fn user_chosen_config_dir() -> Option<PathBuf> {
    let mut dir = PathBuf::from(std::env::var("GLAB_TUI_CONFIG").ok()?);
    dir.pop();
    Some(dir)
}

fn default_config_dir() -> PathBuf {
    let xdg_config = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home_dir().join(".config"));
    xdg_config.join("glab-tui")
}

fn themes_dir() -> PathBuf {
    let mut path = config_dir();
    path.push("themes");
    path
}

/// Where user themes are looked up. Unit tests use the bundled themes only, so
/// a theme the developer installed cannot change their results.
#[cfg(not(test))]
fn user_themes_dir() -> Option<PathBuf> {
    Some(themes_dir())
}

#[cfg(test)]
fn user_themes_dir() -> Option<PathBuf> {
    None
}

fn ensure_themes() {
    let dir = themes_dir();
    let _ = private_fs::create_dir_all(&dir);
    // Always overwrite bundled themes so users receive fixes and new tokens
    // (e.g. diff_gutter_bg) on upgrade without deleting the themes dir.
    // User-created themes use filenames not present in BUNDLED_THEMES and are
    // never touched here.
    for (name, toml_str) in BUNDLED_THEMES {
        let theme_path = dir.join(format!("{name}.toml"));
        let _ = private_fs::write(&theme_path, toml_str);
    }
}

impl Default for Theme {
    fn default() -> Self {
        toml::from_str::<ThemeToml>(include_str!("themes/default.toml"))
            .expect("Bundled default.toml must be valid")
            .to_theme()
            .expect("Bundled default.toml must map to valid Theme")
    }
}

impl Theme {
    pub fn default() -> Self {
        Default::default()
    }

    pub fn preset(name: &str) -> Option<Self> {
        Self::preset_from(user_themes_dir().as_deref(), name)
    }

    /// The preset `name` from `user_themes`, else the bundled one.
    fn preset_from(user_themes: Option<&std::path::Path>, name: &str) -> Option<Self> {
        if let Some(dir) = user_themes {
            let theme_path = dir.join(format!("{name}.toml"));
            if let Ok(contents) = std::fs::read_to_string(&theme_path)
                && let Ok(tf) = toml::from_str::<ThemeToml>(&contents)
                && let Some(theme) = tf.to_theme()
            {
                return Some(theme);
            }
        }
        // Fall back to bundled theme
        BUNDLED_THEMES
            .iter()
            .find(|(n, _)| *n == name)
            .and_then(|(_, toml_str)| toml::from_str::<ThemeToml>(toml_str).ok())
            .and_then(|tf| tf.to_theme())
    }
}

fn apply_color(field: &mut Color, override_val: &Option<String>) {
    if let Some(s) = override_val
        && let Some(c) = parse_color(s)
    {
        *field = c;
    }
}

fn apply_overrides(base: &mut Theme, overrides: &ThemeOverrides) {
    apply_color(&mut base.bg, &overrides.bg);
    apply_color(&mut base.border, &overrides.border);
    apply_color(&mut base.border_focused, &overrides.border_focused);
    apply_color(&mut base.header_fg, &overrides.header_fg);
    apply_color(&mut base.highlight_bg, &overrides.highlight_bg);
    apply_color(&mut base.inactive_bg, &overrides.inactive_bg);
    apply_color(&mut base.text_normal, &overrides.text_normal);
    apply_color(&mut base.text_muted, &overrides.text_muted);
    apply_color(&mut base.checked_bg, &overrides.checked_bg);
    apply_color(&mut base.green, &overrides.green);
    apply_color(&mut base.green_bg, &overrides.green_bg);
    apply_color(&mut base.red, &overrides.red);
    apply_color(&mut base.red_bg, &overrides.red_bg);
    apply_color(&mut base.blue, &overrides.blue);
    apply_color(&mut base.blue_bg, &overrides.blue_bg);
    apply_color(&mut base.yellow, &overrides.yellow);
    apply_color(&mut base.yellow_bg, &overrides.yellow_bg);
    apply_color(&mut base.purple, &overrides.purple);
    apply_color(&mut base.purple_bg, &overrides.purple_bg);
    // ── Diff ──
    let addition_row = (base.diff_addition_fg, base.diff_addition_bg);
    apply_color(&mut base.diff_addition_fg, &overrides.diff_addition_fg);
    apply_color(&mut base.diff_addition_bg, &overrides.diff_addition_bg);
    if (base.diff_addition_fg, base.diff_addition_bg) != addition_row {
        base.diff_addition_emph_bg = diff_emphasis_bg(base.diff_addition_fg, base.diff_addition_bg);
    }
    apply_color(
        &mut base.diff_addition_emph_bg,
        &overrides.diff_addition_emph_bg,
    );
    let deletion_row = (base.diff_deletion_fg, base.diff_deletion_bg);
    apply_color(&mut base.diff_deletion_fg, &overrides.diff_deletion_fg);
    apply_color(&mut base.diff_deletion_bg, &overrides.diff_deletion_bg);
    if (base.diff_deletion_fg, base.diff_deletion_bg) != deletion_row {
        base.diff_deletion_emph_bg = diff_emphasis_bg(base.diff_deletion_fg, base.diff_deletion_bg);
    }
    apply_color(
        &mut base.diff_deletion_emph_bg,
        &overrides.diff_deletion_emph_bg,
    );
    apply_color(&mut base.diff_gutter_bg, &overrides.diff_gutter_bg);
    apply_color(&mut base.diff_sep, &overrides.diff_sep);
    apply_color(&mut base.diff_search_bg, &overrides.diff_search_bg);
    apply_color(&mut base.diff_search_fg, &overrides.diff_search_fg);
    // ── Comments ──
    apply_color(&mut base.comment_bg, &overrides.comment_bg);
    apply_color(&mut base.comment_draft_bg, &overrides.comment_draft_bg);
    // ── Modals ──
    apply_color(&mut base.modal_border, &overrides.modal_border);
    // ── Forms ──
    apply_color(&mut base.accent, &overrides.accent);
    apply_color(&mut base.key_hint, &overrides.key_hint);
    apply_color(&mut base.danger_border, &overrides.danger_border);
    apply_color(&mut base.backdrop_dim, &overrides.backdrop_dim);
    // ── Pipelines ──
    apply_color(&mut base.pipeline_success, &overrides.pipeline_success);
    apply_color(&mut base.pipeline_failed, &overrides.pipeline_failed);
    apply_color(&mut base.pipeline_running, &overrides.pipeline_running);
    apply_color(&mut base.pipeline_pending, &overrides.pipeline_pending);
    apply_color(&mut base.pipeline_canceled, &overrides.pipeline_canceled);
    apply_color(&mut base.pipeline_skipped, &overrides.pipeline_skipped);
    // ── Badges ──
    apply_color(&mut base.badge_group_bg, &overrides.badge_group_bg);
    // ── Label palette ──
    apply_color(&mut base.label_palette[0], &overrides.label_palette_0);
    apply_color(&mut base.label_palette[1], &overrides.label_palette_1);
    apply_color(&mut base.label_palette[2], &overrides.label_palette_2);
    apply_color(&mut base.label_palette[3], &overrides.label_palette_3);
    apply_color(&mut base.label_palette[4], &overrides.label_palette_4);
    apply_color(&mut base.label_palette[5], &overrides.label_palette_5);
    apply_color(&mut base.label_palette[6], &overrides.label_palette_6);
    apply_color(&mut base.label_palette[7], &overrides.label_palette_7);
    apply_color(&mut base.label_palette[8], &overrides.label_palette_8);
    apply_color(&mut base.label_palette[9], &overrides.label_palette_9);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeOverrides {
    bg: Option<String>,
    border: Option<String>,
    border_focused: Option<String>,
    header_fg: Option<String>,
    highlight_bg: Option<String>,
    inactive_bg: Option<String>,
    text_normal: Option<String>,
    text_muted: Option<String>,
    checked_bg: Option<String>,
    green: Option<String>,
    green_bg: Option<String>,
    red: Option<String>,
    red_bg: Option<String>,
    blue: Option<String>,
    blue_bg: Option<String>,
    yellow: Option<String>,
    yellow_bg: Option<String>,
    purple: Option<String>,
    purple_bg: Option<String>,
    // ── Diff ──
    diff_addition_fg: Option<String>,
    diff_addition_bg: Option<String>,
    diff_addition_emph_bg: Option<String>,
    diff_deletion_fg: Option<String>,
    diff_deletion_bg: Option<String>,
    diff_deletion_emph_bg: Option<String>,
    diff_gutter_bg: Option<String>,
    diff_sep: Option<String>,
    diff_search_bg: Option<String>,
    diff_search_fg: Option<String>,
    // ── Comments ──
    comment_bg: Option<String>,
    comment_draft_bg: Option<String>,
    // ── Modals ──
    modal_border: Option<String>,
    // ── Forms ──
    accent: Option<String>,
    key_hint: Option<String>,
    danger_border: Option<String>,
    backdrop_dim: Option<String>,
    // ── Pipelines ──
    pipeline_success: Option<String>,
    pipeline_failed: Option<String>,
    pipeline_running: Option<String>,
    pipeline_pending: Option<String>,
    pipeline_canceled: Option<String>,
    pipeline_skipped: Option<String>,
    // ── Badges ──
    badge_group_bg: Option<String>,
    // ── Label palette ──
    label_palette_0: Option<String>,
    label_palette_1: Option<String>,
    label_palette_2: Option<String>,
    label_palette_3: Option<String>,
    label_palette_4: Option<String>,
    label_palette_5: Option<String>,
    label_palette_6: Option<String>,
    label_palette_7: Option<String>,
    label_palette_8: Option<String>,
    label_palette_9: Option<String>,
}

/// A user-defined shell command bound to a key, in the gh-dash shape.
/// Missing fields deserialize empty so the entry is reported and skipped
/// instead of failing the whole config; a wrongly typed field still does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomKeybinding {
    pub key: String,
    pub name: Option<String>,
    pub command: String,
    /// Run without handing over the terminal: the TUI stays on screen, the
    /// command gets no input and its output is only kept for the log. For
    /// commands that open their own window or pane (tmux, herdr).
    pub background: bool,
}

/// `[[custom_keybindings.<pane>]]` tables. A separate root from
/// `[keybindings.<pane>]` because TOML cannot make one key both a table of
/// action bindings and an array of tables.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomKeybindingConfig {
    pub universal: Vec<CustomKeybinding>,
    pub issues: Vec<CustomKeybinding>,
    /// `prs` is gh-dash's name for the same pane, so its configs port as-is.
    #[serde(alias = "prs")]
    pub mrs: Vec<CustomKeybinding>,
    /// Run from the MR/PR diff view, with the file and line under the cursor.
    pub diff: Vec<CustomKeybinding>,
    pub pipelines: Vec<CustomKeybinding>,
    /// Run from the Jobs tab, with the highlighted job or every selected one.
    pub jobs: Vec<CustomKeybinding>,
    pub branches: Vec<CustomKeybinding>,
    /// Panes that take no custom keybindings, kept only to report them.
    #[serde(flatten, skip_serializing)]
    pub unsupported_panes: std::collections::BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PaneConfig {
    pub columns: Option<Vec<String>>,
    pub column_filters: HashMap<String, Vec<String>>,
    pub column_exclusions: HashMap<String, Vec<String>>,
    pub group_by_column: Option<String>,
    pub group_ascending: bool,
    pub page_size: Option<usize>,
}

impl Default for PaneConfig {
    fn default() -> Self {
        Self {
            columns: None,
            column_filters: HashMap::new(),
            column_exclusions: HashMap::new(),
            group_by_column: None,
            group_ascending: true,
            page_size: None,
        }
    }
}

fn def_page_size() -> usize {
    100
}

fn def_api_per_page() -> usize {
    100
}

fn def_fetch_label_colors() -> bool {
    true
}

fn def_keybinding_timeout_ms() -> u64 {
    1000
}

fn def_prefetch_tabs() -> bool {
    false
}

fn def_sync_viewed_files() -> bool {
    true
}

fn def_command_timeout_seconds() -> u64 {
    120
}

/// The `[review]` table: how the diff view prepares a review.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewConfig {
    /// Tags offered before writing a diff comment. The chosen one prefixes the
    /// comment body as `[tag]`. Empty skips the question.
    pub comment_types: Vec<String>,
    /// Globs (see `path_glob`) of files whose diff opens folded, such as
    /// lockfiles and generated code.
    pub collapsed_files: Vec<String>,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            comment_types: Vec::new(),
            collapsed_files: DEFAULT_COLLAPSED_FILES
                .iter()
                .map(|pattern| (*pattern).to_string())
                .collect(),
        }
    }
}

const DEFAULT_COLLAPSED_FILES: &[&str] = &[
    "*.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "go.sum",
    "*.min.js",
    "*.min.css",
];

fn def_refresh_interval_seconds() -> u64 {
    60
}

fn def_watch_interval_seconds() -> u64 {
    15
}

/// The `[dashboard]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DashboardConfig {
    /// The Dashboard tab is opt-in, so it does not take the first tab from
    /// people used to starting on Issues.
    pub enabled: bool,
    /// Whose work the Dashboard opens on: `me`, `everyone` or a login.
    pub person: String,
    pub mr_idle_days: u32,
    pub issue_idle_days: u32,
    /// Tiles shown on the Dashboard, in order. A tile left out is hidden.
    /// `None` shows every tile in the built-in order.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "dashboard_cards"
    )]
    pub cards: Option<Vec<crate::dashboard::DashboardCard>>,
    /// What `Config::load` left out of `[dashboard]`: values their key cannot
    /// hold (the key keeps its default) and `cards` names that name no tile
    /// or repeat one. The app reports them at startup instead of failing the
    /// whole config.
    #[serde(skip)]
    pub problems: Vec<ConfigProblem>,
}

impl Default for DashboardConfig {
    fn default() -> Self {
        let idle = crate::domain::dashboard::IdleDays::default();
        Self {
            enabled: false,
            person: "me".to_string(),
            mr_idle_days: idle.mrs,
            issue_idle_days: idle.issues,
            cards: None,
            problems: Vec::new(),
        }
    }
}

impl DashboardConfig {
    pub fn idle_days(&self) -> crate::domain::dashboard::IdleDays {
        crate::domain::dashboard::IdleDays {
            mrs: self.mr_idle_days,
            issues: self.issue_idle_days,
        }
    }

    /// Every dashboard tile in display order with whether it is enabled: the
    /// listed tiles first, in list order, then the hidden ones in the built-in
    /// order. `None` enables every tile in the built-in order.
    pub fn card_order(&self) -> Vec<(crate::dashboard::DashboardCard, bool)> {
        use crate::dashboard::DashboardCard;
        let Some(listed) = self.cards.as_ref() else {
            return DashboardCard::ALL
                .iter()
                .map(|&card| (card, true))
                .collect();
        };
        let mut order: Vec<(DashboardCard, bool)> = Vec::with_capacity(DashboardCard::ALL.len());
        for &card in listed {
            if !order.iter().any(|(seen, _)| *seen == card) {
                order.push((card, true));
            }
        }
        for card in DashboardCard::ALL {
            if !listed.contains(&card) {
                order.push((card, false));
            }
        }
        order
    }

    /// Stores `order` as the card list, keeping only the enabled tiles. Every
    /// tile enabled in the built-in order stores `None`, so a tile added in a
    /// later release shows up instead of starting hidden.
    pub fn set_card_order(&mut self, order: &[(crate::dashboard::DashboardCard, bool)]) {
        use crate::dashboard::DashboardCard;
        let shown: Vec<DashboardCard> = order
            .iter()
            .filter(|(_, shown)| *shown)
            .map(|(card, _)| *card)
            .collect();
        self.cards = (shown != DashboardCard::ALL).then_some(shown);
    }
}

mod dashboard_cards {
    use crate::dashboard::DashboardCard;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        cards: &Option<Vec<DashboardCard>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match cards {
            Some(cards) => serializer.collect_seq(cards.iter().map(|card| card.config_name())),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Vec<DashboardCard>>, D::Error> {
        let names = Vec::<String>::deserialize(deserializer)?;
        let mut cards = Vec::with_capacity(names.len());
        for name in &names {
            if let Some(card) = DashboardCard::from_config_name(name)
                && !cards.contains(&card)
            {
                cards.push(card);
            }
        }
        Ok(Some(cards))
    }
}

/// Removes from one parsed config file's `[dashboard]` every value its key
/// cannot hold, so that key keeps its default instead of the whole config
/// falling back to the defaults, and describes what it removed and every
/// `cards` entry that names no tile or repeats one.
fn drop_invalid_dashboard_values(file: &mut toml::Value) -> Vec<ConfigProblem> {
    use crate::dashboard::DashboardCard;
    let Some(root) = file.as_table_mut() else {
        return Vec::new();
    };
    let Some(dash_value) = root.get_mut("dashboard") else {
        return Vec::new();
    };
    let Some(dash) = dash_value.as_table_mut() else {
        root.remove("dashboard");
        return vec![ConfigProblem {
            binding: "dashboard".to_string(),
            problem: "not a table, kept the defaults".to_string(),
        }];
    };
    const DASHBOARD_KEYS: &[&str] = &[
        "enabled",
        "person",
        "mr_idle_days",
        "issue_idle_days",
        "cards",
    ];
    let invalid: Vec<(String, String)> = dash
        .iter()
        .filter_map(|(key, value)| {
            if !DASHBOARD_KEYS.contains(&key.as_str()) {
                return Some((key.clone(), "unknown key".to_string()));
            }
            let alone = toml::Table::from_iter([(key.clone(), value.clone())]);
            toml::Value::Table(alone)
                .try_into::<DashboardConfig>()
                .err()
                .map(|error| (key.clone(), error.message().to_string()))
        })
        .collect();
    let mut problems: Vec<ConfigProblem> = invalid
        .into_iter()
        .map(|(key, error)| {
            dash.remove(&key);
            ConfigProblem {
                binding: key,
                problem: format!("{error}, kept the default"),
            }
        })
        .collect();
    if let Some(cards) = dash.get("cards").and_then(toml::Value::as_array) {
        let mut seen: Vec<DashboardCard> = Vec::new();
        for name in cards.iter().filter_map(toml::Value::as_str) {
            match DashboardCard::from_config_name(name) {
                None => problems.push(ConfigProblem {
                    binding: format!("cards: {name:?}"),
                    problem: "no dashboard tile has this name, so it was left out".to_string(),
                }),
                Some(card) if seen.contains(&card) => problems.push(ConfigProblem {
                    binding: format!("cards: {name:?}"),
                    problem: "duplicate dashboard tile, so the repeat was left out".to_string(),
                }),
                Some(card) => seen.push(card),
            }
        }
        if seen.is_empty() && !cards.is_empty() {
            dash.remove("cards");
        }
    }
    problems
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub backend: Option<crate::backend::BackendKind>,
    /// A preset name, or `auto` to pick `theme_dark` or `theme_light` from
    /// the terminal's appearance.
    pub theme_preset: Option<String>,
    /// Forces the appearance `auto` resolves to. Unset, the terminal is asked
    /// for its background color at startup.
    pub appearance: Option<Appearance>,
    pub theme_dark: String,
    pub theme_light: String,
    pub active_tab: Option<String>,
    pub theme: ThemeOverrides,
    pub keybindings: crate::keymap::Keymap,
    pub custom_keybindings: CustomKeybindingConfig,
    #[serde(default = "def_page_size")]
    pub page_size: usize,
    #[serde(default = "def_api_per_page")]
    pub api_per_page: usize,
    /// How long keys typed towards a longer key sequence wait for the next
    /// key. Each key restarts it. When it runs out, a single waiting key is
    /// handled as typed, a binding the typed keys complete fires, and
    /// anything else is dropped.
    #[serde(default = "def_keybinding_timeout_ms")]
    pub keybinding_timeout_ms: u64,
    /// Use real label colors from `label list` when available; otherwise use
    /// the theme palette as fallback.
    #[serde(default = "def_fetch_label_colors")]
    pub fetch_label_colors: bool,
    /// Eagerly prefetch data for all enabled tabs in the background on
    /// startup and repository switches. Off by default to conserve API quota.
    #[serde(default = "def_prefetch_tabs")]
    pub prefetch_tabs: bool,
    /// Sync files marked as reviewed in the diff view with GitHub's per-user
    /// "Viewed" checkboxes. No effect on GitLab, which has no such API.
    #[serde(default = "def_sync_viewed_files")]
    pub sync_viewed_files: bool,
    /// How long one `gh`/`glab` call may run before it is killed and reported
    /// as an error. Zero is read as one second.
    #[serde(default = "def_command_timeout_seconds")]
    pub command_timeout_seconds: u64,
    /// Seconds between refreshes of the shown tab's list, on the tabs whose
    /// data changes often. Zero turns the periodic refresh off.
    #[serde(default = "def_refresh_interval_seconds")]
    pub refresh_interval_seconds: u64,
    /// Seconds between the polls of a pipeline watched with `w`. Zero is
    /// read as one second.
    #[serde(default = "def_watch_interval_seconds")]
    pub watch_interval_seconds: u64,
    pub watch_notification: WatchNotification,
    /// `ascii` for terminals without a Nerd Font installed.
    pub icons: IconSet,
    pub layout: LayoutConfig,
    pub dashboard: DashboardConfig,
    pub review: ReviewConfig,
    pub issues: PaneConfig,
    pub mrs: PaneConfig,
    pub pipelines: PaneConfig,
    pub jobs: PaneConfig,
    pub runners: PaneConfig,
    pub releases: PaneConfig,
    pub todos: PaneConfig,
    pub milestones: PaneConfig,
    pub branches: PaneConfig,
    pub environments: PaneConfig,
    pub terminal: PaneConfig,
    pub filter_presets: FilterPresets,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            backend: None,
            theme_preset: Some("default".to_string()),
            appearance: None,
            theme_dark: DEFAULT_DARK_THEME.to_string(),
            theme_light: DEFAULT_LIGHT_THEME.to_string(),
            active_tab: None,
            theme: ThemeOverrides::default(),
            keybindings: crate::keymap::Keymap::default(),
            custom_keybindings: CustomKeybindingConfig::default(),
            page_size: def_page_size(),
            api_per_page: def_api_per_page(),
            keybinding_timeout_ms: def_keybinding_timeout_ms(),
            fetch_label_colors: def_fetch_label_colors(),
            prefetch_tabs: def_prefetch_tabs(),
            sync_viewed_files: def_sync_viewed_files(),
            command_timeout_seconds: def_command_timeout_seconds(),
            refresh_interval_seconds: def_refresh_interval_seconds(),
            watch_interval_seconds: def_watch_interval_seconds(),
            watch_notification: WatchNotification::default(),
            icons: IconSet::default(),
            layout: LayoutConfig::default(),
            dashboard: DashboardConfig::default(),
            review: ReviewConfig::default(),
            issues: PaneConfig::default(),
            mrs: PaneConfig::default(),
            pipelines: PaneConfig::default(),
            jobs: PaneConfig::default(),
            runners: PaneConfig::default(),
            releases: PaneConfig::default(),
            todos: PaneConfig::default(),
            milestones: PaneConfig::default(),
            branches: PaneConfig::default(),
            environments: PaneConfig::default(),
            terminal: PaneConfig::default(),
            filter_presets: FilterPresets::default(),
        }
    }
}

impl Config {
    pub fn config_path() -> PathBuf {
        if let Some(file) = CONFIG_FILE_OVERRIDE.get() {
            return file.clone();
        }
        let mut path = match user_chosen_config_dir() {
            Some(dir) => {
                let _ = private_fs::create_dir_all(&dir);
                dir
            }
            None => {
                let dir = default_config_dir();
                let _ = private_fs::create_owned_dir(&dir);
                dir
            }
        };
        path.push("config.toml");
        path
    }

    /// The `[<pane>]` view settings of `tab`. The Dashboard has none.
    pub fn pane(&self, tab: crate::tab::Tab) -> Option<&PaneConfig> {
        use crate::tab::Tab;
        match tab {
            Tab::Issues => Some(&self.issues),
            Tab::MergeRequests => Some(&self.mrs),
            Tab::Pipelines => Some(&self.pipelines),
            Tab::Jobs => Some(&self.jobs),
            Tab::Runners => Some(&self.runners),
            Tab::Releases => Some(&self.releases),
            Tab::Todos => Some(&self.todos),
            Tab::Milestones => Some(&self.milestones),
            Tab::Branches => Some(&self.branches),
            Tab::Environments => Some(&self.environments),
            Tab::Terminal => Some(&self.terminal),
            Tab::Dashboard => None,
        }
    }

    pub fn pane_mut(&mut self, tab: crate::tab::Tab) -> Option<&mut PaneConfig> {
        use crate::tab::Tab;
        match tab {
            Tab::Issues => Some(&mut self.issues),
            Tab::MergeRequests => Some(&mut self.mrs),
            Tab::Pipelines => Some(&mut self.pipelines),
            Tab::Jobs => Some(&mut self.jobs),
            Tab::Runners => Some(&mut self.runners),
            Tab::Releases => Some(&mut self.releases),
            Tab::Todos => Some(&mut self.todos),
            Tab::Milestones => Some(&mut self.milestones),
            Tab::Branches => Some(&mut self.branches),
            Tab::Environments => Some(&mut self.environments),
            Tab::Terminal => Some(&mut self.terminal),
            Tab::Dashboard => None,
        }
    }

    /// Per-request page size, clamped to GitLab's accepted `per_page` range.
    pub fn api_per_page_clamped(&self) -> usize {
        self.api_per_page.clamp(1, 100)
    }

    pub fn command_timeout(&self) -> Duration {
        Duration::from_secs(self.command_timeout_seconds.max(1))
    }

    /// `None` when `refresh_interval_seconds` turns the periodic refresh off.
    pub fn list_refresh_interval(&self) -> Option<Duration> {
        (self.refresh_interval_seconds > 0)
            .then(|| Duration::from_secs(self.refresh_interval_seconds))
    }

    pub fn watch_interval(&self) -> Duration {
        Duration::from_secs(self.watch_interval_seconds.max(1))
    }

    fn generate_default_toml() -> String {
        let theme = Theme::default();
        format!(
            r##"# glab-tui configuration
# See https://github.com/rcieri/glab-tui for documentation

# Theme preset: "default", "tokyo-night", "gruvbox", "nord", "catppuccin-mocha", "dracula",
# "oled", "github-dark-hc",
# "deep-space", "solarized-dark", "monokai", "one-dark", "synthwave-84", "everforest-dark",
# "rose-pine", "rose-pine-moon", "rose-pine-dawn",
# "terminal" (follows the terminal's own ANSI palette),
# "auto" (theme_dark or theme_light, by the terminal's background)
theme_preset = "default"

# Presets "auto" picks. The terminal is asked for its background color at
# startup. Set appearance to "dark" or "light" to skip asking.
# theme_dark = "default"
# theme_light = "catppuccin-latte"
# appearance = "dark"

# Tab to open on launch. Valid values: dashboard, issues, mrs, pr, pipelines, runners,
# releases, todos, milestones, branches, environments, terminal. Case-insensitive.
# Overridden by the --tab CLI flag.
# active_tab = "mrs"

# Default request page size
page_size = 100

# Backend override for repositories where automatic detection is ambiguous.
# backend = "github" or "gitlab"

# Maximum items per API request (1-100). Lower this if your GitLab instance
# truncates large JSON response bodies. Only affects GitLab backends.
# api_per_page = 100

# Eagerly prefetch data for all enabled tabs in the background on startup / repo switch.
# prefetch_tabs = false

# Sync files marked as reviewed (`m` in the diff view) with GitHub's "Viewed"
# checkboxes. Visible on your GitHub account; no effect on GitLab.
# sync_viewed_files = true

# Seconds one gh/glab call may run before it is killed and shown as an error.
# command_timeout_seconds = 120

# Seconds between refreshes of the shown tab's list (Dashboard, Issues, MRs,
# Pipelines, Jobs, Todos). Each refresh runs gh/glab; 0 turns it off. The
# Dashboard reads its lists at most every five minutes.
# refresh_interval_seconds = 60

# A pipeline watched with `w` on the Pipelines tab is polled every
# watch_interval_seconds until it stops running, then announced with a
# terminal bell, a desktop notification (notify-send on Linux, osascript on
# macOS, skipped when neither exists) or both.
# watch_interval_seconds = 15
# watch_notification = "both"   # bell | desktop | both

# Icon glyphs: "nerd" needs a Nerd Font (https://www.nerdfonts.com) in the terminal.
# Use "ascii" when boxes and columns are misaligned because no Nerd Font is installed.
# icons = "nerd"

# How long keys typed towards a longer key sequence (e.g. the `g` of `gg`)
# wait for the next key. When it runs out, the binding they complete fires.
# keybinding_timeout_ms = 1000

# Per-color overrides (takes precedence over theme_preset).
# Uncomment the [theme] line and any colors you want to override.
# [theme]
# bg = "{bg}"
# border = "{border}"
# border_focused = "{border_focused}"
# header_fg = "{header_fg}"
# highlight_bg = "{highlight_bg}"
# inactive_bg = "{inactive_bg}"
# text_normal = "{text_normal}"
# text_muted = "{text_muted}"
# checked_bg = "{checked_bg}"
# green = "{green}"
# green_bg = "{green_bg}"
# red = "{red}"
# red_bg = "{red_bg}"
# blue = "{blue}"
# blue_bg = "{blue_bg}"
# yellow = "{yellow}"
# yellow_bg = "{yellow_bg}"
# purple = "{purple}"
# purple_bg = "{purple_bg}"


# Tabs, panes and their sizes. The Configure View (`Tab`) edits all of these
# except the *_min_* thresholds, and its Save View button writes them here.
# [layout]
# Tabs to show, in order. A tab left out is hidden; unset or empty shows every
# tab, and a name that is no tab is skipped (reported in the Terminal tab). A
# [layout] value its key cannot hold keeps the default and is reported too.
# Names: issues, mrs, pipelines, jobs, runners, releases, todos, milestones,
# branches, environments, terminal.
# tabs = ["mrs", "issues", "pipelines", "todos", "terminal"]
# nav_visible = true            # navigation sidebar (toggle_nav, Alt+n)
# nav_width = 22
# nav_min_width = 80            # the sidebar hides on narrower terminals
# preview = "auto"              # auto (below the list when narrow) | right | bottom | off
# preview_width = "auto"        # "auto", cells (40) or a percentage ("35%")
# preview_height = "auto"       # height of a bottom preview; auto is half
# preview_min_width = 68        # columns beside the sidebar; narrower: an auto preview goes below, a right one hides
# terminal_pane_visible = true  # compact terminal pane (toggle_terminal_pane, Alt+t)
# terminal_pane_height = 6
# terminal_pane_min_height = 18 # the terminal pane hides on shorter terminals
#
# `disabled_tabs = [...]` and the `[ui]` keys sidebar_visible, sidebar_width and
# terminal_pane_visible are deprecated and will be removed in the next minor
# release. Until then they are read from a file whose [layout] does not set the
# same thing: disabled_tabs becomes `tabs` without those tabs. Saving from the
# Configure View writes [layout] and removes them from the file it saves to.

[dashboard]
# The Dashboard tab is off until enabled here.
enabled = false
# Whose work it opens on: "me", "everyone" or a login.
person = "me"
mr_idle_days = 7
issue_idle_days = 14
# Tiles to show, in order (unset = all tiles in default order, [] = no tiles).
# Valid values: merge_requests, issues, contributors, pipelines, milestones, releases
# cards = ["merge_requests", "issues", "contributors", "pipelines", "milestones", "releases"]

# [review]
# Tags offered before each diff comment. The one picked prefixes the comment as
# "[nit] ...". Empty (the default) asks nothing.
# comment_types = ["nit", "question", "suggestion", "issue"]
# Files whose diff opens folded in the diff view (`F` unfolds one for the session).
# A pattern without "/" matches the file name at any depth, "*" stays in one
# directory, "**" spans directories. Set [] to fold nothing.
# collapsed_files = ["*.lock", "package-lock.json", "pnpm-lock.yaml", "go.sum", "*.min.js", "*.min.css"]

# Per-pane column config (unset = show all columns)
# [issues]
# columns = ["ID", "State", "Title", "Labels"]
# [issues.column_filters]
# State = ["opened"]
# [issues.column_exclusions]
# Labels = ["wontfix"]
# group_by_column = "State"
# group_ascending = true

# [mrs]
# columns = ["ID", "State", "Status", "Title", "Labels"]

# Named views of a tab: search text, column filters and exclusions, and
# grouping. `F` (filter_presets) switches to one, or saves the current view
# under a name.
# A preset's search applies to every tab, since the search bar is shared.
# [[filter_presets.mrs]]
# name = "open, mine"
# search = "fix"
# group_by_column = "Status"
# group_ascending = true
# [filter_presets.mrs.column_filters]
# State = ["opened"]
# [filter_presets.mrs.column_exclusions]
# Author = ["renovate-bot"]

# Bind keys to your own shell commands, run through $SHELL -c (gh-dash compatible;
# `prs` is accepted for `mrs`). Template arguments per table:
#   mrs:       RepoName RepoPath PrNumber HeadRefName BaseRefName Author
#   issues:    RepoName RepoPath IssueNumber IssueTitle Author
#   pipelines: RepoName RepoPath PipelineId Ref Sha
#   jobs:      RepoName RepoPath JobId JobName Stage Status
#   branches:  RepoName RepoPath BranchName CommitSha
#   universal: RepoName RepoPath
#   diff:      mrs arguments + FilePath LineNumber (the line under the diff cursor)
# Each is also exported as GLAB_TUI_<NAME>, e.g. GLAB_TUI_PR_NUMBER.
# [[custom_keybindings.mrs]]
# key = "w"
# name = "worktree in a tmux window"
# command = "tmux new-window -c {{{{.RepoPath}}}} 'git worktree add ../pr-{{{{.PrNumber}}}} {{{{.HeadRefName}}}}'"
"##,
            bg = color_to_hex(theme.bg),
            border = color_to_hex(theme.border),
            border_focused = color_to_hex(theme.border_focused),
            header_fg = color_to_hex(theme.header_fg),
            highlight_bg = color_to_hex(theme.highlight_bg),
            inactive_bg = color_to_hex(theme.inactive_bg),
            text_normal = color_to_hex(theme.text_normal),
            text_muted = color_to_hex(theme.text_muted),
            checked_bg = color_to_hex(theme.checked_bg),
            green = color_to_hex(theme.green),
            green_bg = color_to_hex(theme.green_bg),
            red = color_to_hex(theme.red),
            red_bg = color_to_hex(theme.red_bg),
            blue = color_to_hex(theme.blue),
            blue_bg = color_to_hex(theme.blue_bg),
            yellow = color_to_hex(theme.yellow),
            yellow_bg = color_to_hex(theme.yellow_bg),
            purple = color_to_hex(theme.purple),
            purple_bg = color_to_hex(theme.purple_bg),
        )
    }

    pub fn load() -> Self {
        ensure_themes();
        let default_toml = Self::generate_default_toml();
        let mut merged_value: toml::Value = toml::from_str(&default_toml)
            .unwrap_or_else(|_| toml::Value::Table(toml::Table::new()));
        let mut layout_problems = Vec::new();
        let mut dashboard_problems = Vec::new();

        let path = Self::config_path();
        if let Ok(global_contents) = std::fs::read_to_string(&path)
            && let Ok(mut global_val) = toml::from_str::<toml::Value>(&global_contents)
        {
            normalize_config_file(&mut global_val);
            layout_problems.extend(layout::drop_invalid_values(&mut global_val));
            dashboard_problems.extend(drop_invalid_dashboard_values(&mut global_val));
            merge_toml_values(&mut merged_value, global_val);
        }

        for p in repo_local_config_paths() {
            if let Ok(workspace_contents) = std::fs::read_to_string(&p)
                && let Ok(mut workspace_val) = toml::from_str::<toml::Value>(&workspace_contents)
            {
                normalize_config_file(&mut workspace_val);
                layout_problems.extend(layout::drop_invalid_values(&mut workspace_val));
                dashboard_problems.extend(drop_invalid_dashboard_values(&mut workspace_val));
                merge_toml_values(&mut merged_value, workspace_val);
            }
        }

        let mut config = Config::deserialize(merged_value).unwrap_or_else(|e| {
            eprintln!("Error deserializing merged config: {e}. Using defaults.");
            Config::default()
        });
        config.layout.problems = layout_problems;
        config.dashboard.problems = dashboard_problems;
        config
    }

    pub fn save(&self) {
        let path = Self::config_path();
        match toml::to_string(self) {
            Ok(toml_str) => {
                let _ = private_fs::write(&path, &toml_str);
            }
            Err(e) => {
                eprintln!("Error serializing config: {e}");
            }
        }
    }

    /// The theme `theme_preset` and the `[theme]` overrides resolve to.
    pub fn resolve_theme(&self, terminal_appearance: Option<Appearance>) -> Theme {
        self.resolve_theme_with_preset(self.theme_preset.as_deref(), terminal_appearance)
    }

    /// `resolve_theme` as if `theme_preset` were `preset`.
    pub fn resolve_theme_with_preset(
        &self,
        preset: Option<&str>,
        terminal_appearance: Option<Appearance>,
    ) -> Theme {
        let mut theme = preset
            .and_then(|preset| Theme::preset(self.concrete_preset(preset, terminal_appearance)))
            .unwrap_or_default();
        apply_overrides(&mut theme, &self.theme);
        theme
    }

    fn concrete_preset<'a>(
        &'a self,
        preset: &'a str,
        terminal_appearance: Option<Appearance>,
    ) -> &'a str {
        if preset != AUTO_THEME_PRESET {
            return preset;
        }
        match self.appearance.or(terminal_appearance) {
            Some(Appearance::Light) => &self.theme_light,
            Some(Appearance::Dark) | None => &self.theme_dark,
        }
    }

    /// Whether the theme depends on the appearance the terminal reports.
    pub fn follows_terminal_appearance(&self) -> bool {
        self.appearance.is_none() && self.theme_preset.as_deref() == Some(AUTO_THEME_PRESET)
    }
}

static COMMAND_TIMEOUT_SECONDS: Lazy<AtomicU64> =
    Lazy::new(|| AtomicU64::new(initial_command_timeout().as_secs()));

#[cfg(not(test))]
fn initial_command_timeout() -> Duration {
    Config::load().command_timeout()
}

/// Unit tests start from the default timeout, so the first test that runs a
/// subprocess does not read the developer's config files.
#[cfg(test)]
fn initial_command_timeout() -> Duration {
    Config::default().command_timeout()
}

/// The `command_timeout_seconds` every `gh`/`glab` subprocess runs under.
pub fn command_timeout() -> Duration {
    Duration::from_secs(COMMAND_TIMEOUT_SECONDS.load(Ordering::Relaxed))
}

pub fn all_theme_presets() -> Vec<String> {
    let mut presets: Vec<String> = std::iter::once(AUTO_THEME_PRESET)
        .chain(BUNDLED_THEMES.iter().map(|(name, _)| *name))
        .map(str::to_string)
        .collect();

    // Scan user themes directory for additional .toml files
    if let Some(entries) = user_themes_dir().and_then(|dir| std::fs::read_dir(dir).ok()) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "toml")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                let name = stem.to_string();
                if !presets.contains(&name) {
                    presets.push(name);
                }
            }
        }
    }

    presets.sort();
    presets
}

impl Config {
    pub fn load_global_only() -> Self {
        let default_toml = Self::generate_default_toml();
        let mut merged_value: toml::Value = toml::from_str(&default_toml)
            .unwrap_or_else(|_| toml::Value::Table(toml::Table::new()));

        let path = Self::config_path();
        if let Ok(global_contents) = std::fs::read_to_string(&path)
            && let Ok(mut global_val) = toml::from_str::<toml::Value>(&global_contents)
        {
            normalize_config_file(&mut global_val);
            layout::drop_invalid_values(&mut global_val);
            drop_invalid_dashboard_values(&mut global_val);
            merge_toml_values(&mut merged_value, global_val);
        }

        Config::deserialize(merged_value).unwrap_or_default()
    }

    /// Writes the view settings (theme, page size, prefetch, `[layout]`,
    /// each pane's columns, filters and grouping) that differ from what the
    /// `target` file sits on top of. A Global save leaves out the values a
    /// repo-local file sets, keeping the global file's own value there.
    pub fn save_layout(&self, target: SaveMenu) -> anyhow::Result<()> {
        if target == SaveMenu::Cancel {
            return Ok(());
        }

        // Determine target path
        let mut actual_target = target;
        let target_path = match target {
            SaveMenu::Local => {
                if let Some(root) = find_git_root() {
                    let repo_config_dir = root.join(".glab-tui");
                    let _ = private_fs::create_dir_all(&repo_config_dir);
                    repo_config_dir.join("config.toml")
                } else {
                    actual_target = SaveMenu::Global;
                    Self::config_path()
                }
            }
            SaveMenu::Global => Self::config_path(),
            SaveMenu::Cancel => unreachable!(),
        };

        let base_config = match actual_target {
            SaveMenu::Local => Self::load_global_only(),
            SaveMenu::Global => Self::default(),
            SaveMenu::Cancel => unreachable!(),
        };

        let mut merged_value = if target_path.exists() {
            if let Ok(contents) = std::fs::read_to_string(&target_path) {
                toml::from_str(&contents).unwrap_or_else(|_| toml::Value::Table(toml::Table::new()))
            } else {
                toml::Value::Table(toml::Table::new())
            }
        } else {
            toml::Value::Table(toml::Table::new())
        };

        if !merged_value.is_table() {
            merged_value = toml::Value::Table(toml::Table::new());
        }
        let global_before = (actual_target == SaveMenu::Global).then(|| {
            let mut file = merged_value.clone();
            layout::migrate_legacy_keys(&mut file);
            file
        });

        let table = merged_value.as_table_mut().unwrap();

        if self.theme_preset != base_config.theme_preset {
            if let Some(preset) = &self.theme_preset {
                table.insert(
                    "theme_preset".to_string(),
                    toml::Value::String(preset.clone()),
                );
            } else {
                table.remove("theme_preset");
            }
        } else {
            table.remove("theme_preset");
        }

        if self.page_size != base_config.page_size {
            table.insert(
                "page_size".to_string(),
                toml::Value::Integer(self.page_size as i64),
            );
        } else {
            table.remove("page_size");
        }

        if self.prefetch_tabs != base_config.prefetch_tabs {
            table.insert(
                "prefetch_tabs".to_string(),
                toml::Value::Boolean(self.prefetch_tabs),
            );
        } else {
            table.remove("prefetch_tabs");
        }

        let mut dash_table = table
            .get("dashboard")
            .and_then(|v| v.as_table())
            .cloned()
            .unwrap_or_default();
        if self.dashboard.enabled != base_config.dashboard.enabled {
            dash_table.insert(
                "enabled".to_string(),
                toml::Value::Boolean(self.dashboard.enabled),
            );
        } else {
            dash_table.remove("enabled");
        }
        if self.dashboard.card_order() != base_config.dashboard.card_order() {
            let cards: Vec<toml::Value> = match &self.dashboard.cards {
                Some(cards) => cards
                    .iter()
                    .map(|c| toml::Value::String(c.config_name().to_string()))
                    .collect(),
                None => crate::dashboard::DashboardCard::ALL
                    .iter()
                    .map(|c| toml::Value::String(c.config_name().to_string()))
                    .collect(),
            };
            dash_table.insert("cards".to_string(), toml::Value::Array(cards));
        } else {
            dash_table.remove("cards");
        }
        if dash_table.is_empty() {
            table.remove("dashboard");
        } else {
            table.insert("dashboard".to_string(), toml::Value::Table(dash_table));
        }

        let layout_diff = self.layout.diff_from(&base_config.layout);
        if layout_diff.is_empty() {
            table.remove("layout");
        } else {
            table.insert("layout".to_string(), toml::Value::Table(layout_diff));
        }
        layout::remove_legacy_keys(table);

        fn pane_to_value(pane: &PaneConfig) -> toml::Value {
            let mut table = toml::Table::new();
            if let Some(cols) = &pane.columns {
                table.insert(
                    "columns".to_string(),
                    toml::Value::Array(
                        cols.iter()
                            .map(|c| toml::Value::String(c.clone()))
                            .collect(),
                    ),
                );
            }
            for (key, columns) in [
                ("column_filters", &pane.column_filters),
                ("column_exclusions", &pane.column_exclusions),
            ] {
                if columns.is_empty() {
                    continue;
                }
                let mut filters = toml::Table::new();
                for (col, vals) in columns {
                    filters.insert(
                        col.clone(),
                        toml::Value::Array(
                            vals.iter()
                                .map(|v| toml::Value::String(v.clone()))
                                .collect(),
                        ),
                    );
                }
                table.insert(key.to_string(), toml::Value::Table(filters));
            }
            if let Some(col) = &pane.group_by_column {
                table.insert(
                    "group_by_column".to_string(),
                    toml::Value::String(col.clone()),
                );
            }
            if !pane.group_ascending {
                table.insert("group_ascending".to_string(), toml::Value::Boolean(false));
            }
            toml::Value::Table(table)
        }

        // Serialize panes
        for (tab_name, pane, base_pane) in [
            (PANE_KEYS[0], &self.issues, &base_config.issues),
            (PANE_KEYS[1], &self.mrs, &base_config.mrs),
            (PANE_KEYS[2], &self.pipelines, &base_config.pipelines),
            (PANE_KEYS[3], &self.jobs, &base_config.jobs),
            (PANE_KEYS[4], &self.runners, &base_config.runners),
            (PANE_KEYS[5], &self.releases, &base_config.releases),
            (PANE_KEYS[6], &self.todos, &base_config.todos),
            (PANE_KEYS[7], &self.milestones, &base_config.milestones),
            (PANE_KEYS[8], &self.branches, &base_config.branches),
            (PANE_KEYS[9], &self.environments, &base_config.environments),
        ] {
            if pane != base_pane {
                let mut pane = pane.clone();
                // The loader merges tables key by key, so an exclusion or
                // filter cleared here needs an empty list to override the
                // base one; without it a cleared global filter would
                // return on the next load.
                for column in base_pane.column_exclusions.keys() {
                    pane.column_exclusions.entry(column.clone()).or_default();
                }
                for column in base_pane.column_filters.keys() {
                    pane.column_filters.entry(column.clone()).or_default();
                }
                let val = pane_to_value(&pane);
                if val.as_table().is_some_and(|t| !t.is_empty()) {
                    table.insert(tab_name.to_string(), val);
                } else {
                    table.remove(tab_name);
                }
            } else {
                table.remove(tab_name);
            }
        }

        if let Some(global_before) = &global_before {
            for path in repo_local_config_paths() {
                let Ok(contents) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(mut repo_local) = toml::from_str::<toml::Value>(&contents) else {
                    continue;
                };
                layout::migrate_legacy_keys(&mut repo_local);
                drop_invalid_dashboard_values(&mut repo_local);
                let mut saved: toml::Table = repo_local
                    .as_table()
                    .into_iter()
                    .flatten()
                    .filter(|(key, _)| SAVED_KEYS.contains(&key.as_str()))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                add_exclusion_names(&mut saved, table);
                if let Some(global) = global_before.as_table() {
                    add_exclusion_names(&mut saved, global);
                }
                mask_repo_local_values(table, global_before.as_table(), &saved);
            }
        }

        let toml_str = toml::to_string_pretty(&merged_value)?;
        private_fs::write(&target_path, &toml_str)?;

        Ok(())
    }
}

pub fn reload_command_timeout() {
    COMMAND_TIMEOUT_SECONDS.store(
        Config::load().command_timeout().as_secs(),
        Ordering::Relaxed,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled_theme(name: &str) -> &'static str {
        BUNDLED_THEMES
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, toml)| *toml)
            .unwrap()
    }

    /// The bundled `default` theme with its `bg` replaced.
    fn user_default_with_bg(bg: &str) -> String {
        let mut theme = String::new();
        for line in bundled_theme("default").lines() {
            if line.starts_with("bg = ") {
                theme.push_str(&format!("bg = \"{bg}\"\n"));
            } else {
                theme.push_str(line);
                theme.push('\n');
            }
        }
        theme
    }

    #[test]
    fn presets_ignore_the_user_themes_dir() {
        let _home = isolate_home();
        let themes = themes_dir();
        std::fs::create_dir_all(&themes).unwrap();
        std::fs::write(themes.join("default.toml"), user_default_with_bg("#010203")).unwrap();
        std::fs::write(themes.join("mine.toml"), bundled_theme("default")).unwrap();

        assert_eq!(Theme::preset("default"), Some(Theme::default()));
        assert!(!all_theme_presets().contains(&"mine".to_string()));
    }

    #[test]
    fn current_dir_guard_restores_the_directory_after_a_panic() {
        let _home = isolate_home();
        let original = std::env::current_dir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();

        let result = std::panic::catch_unwind(|| {
            let _dir = CurrentDirGuard::enter(elsewhere.path());
            panic!("test body failed");
        });

        assert!(result.is_err());
        assert_eq!(std::env::current_dir().unwrap(), original);
    }

    #[test]
    fn ascii_icon_set_uses_only_single_width_ascii() {
        // Debug escapes non-printable code points (Private Use Area included)
        // as `\u{…}`, so both checks are needed to catch a stray glyph.
        let rendered = format!("{:?}", IconSet::Ascii.icons());
        assert!(rendered.is_ascii(), "{rendered}");
        assert!(!rendered.contains("\\u{"), "{rendered}");
    }

    #[test]
    fn empty_color_string_maps_to_reset() {
        assert_eq!(parse_color(""), Some(Color::Reset));
        assert_eq!(parse_color("   "), Some(Color::Reset));
        assert_eq!(parse_color("\t\n"), Some(Color::Reset));
    }

    #[test]
    fn reset_color_serializes_to_empty_string() {
        assert_eq!(color_to_hex(Color::Reset), "");
    }

    #[test]
    fn empty_color_round_trips_through_hex() {
        let parsed = parse_color("").expect("empty string must parse");
        assert_eq!(parsed, Color::Reset);
        assert_eq!(color_to_hex(parsed), "");
        assert_eq!(parse_color(&color_to_hex(parsed)), Some(Color::Reset));
    }

    #[test]
    fn default_theme_uses_solid_background() {
        let theme = Theme::default();
        assert_eq!(theme.bg, Color::Rgb(0, 0, 0));
        assert_eq!(theme.inactive_bg, Color::Rgb(0, 0, 0));
        assert_eq!(theme.diff_gutter_bg, Color::Rgb(0, 0, 0));
    }

    #[test]
    fn api_per_page_clamped_bounds_to_gitlab_range() {
        let mut cfg = Config {
            api_per_page: 0,
            ..Config::default()
        };
        assert_eq!(cfg.api_per_page_clamped(), 1);

        cfg.api_per_page = 250;
        assert_eq!(cfg.api_per_page_clamped(), 100);

        cfg.api_per_page = 20;
        assert_eq!(cfg.api_per_page_clamped(), 20);

        cfg.api_per_page = 100;
        assert_eq!(cfg.api_per_page_clamped(), 100);
    }

    #[test]
    fn api_per_page_defaults_to_100() {
        assert_eq!(Config::default().api_per_page, 100);
    }

    #[test]
    fn config_toml_missing_api_per_page_deserializes_to_default() {
        // Mirrors an old config.toml written before `api_per_page` existed --
        // omitting the field must not fail to parse, and must fall back to 100.
        let toml_str = r#"
page_size = 250
"#;
        let cfg: Config =
            toml::from_str(toml_str).expect("config.toml without api_per_page must still parse");
        assert_eq!(cfg.api_per_page, 100);
        assert_eq!(cfg.page_size, 250);
    }

    #[test]
    fn test_config_load_override() {
        let _config = isolate_config();
        std::fs::write(
            Config::config_path(),
            "page_size = 250\napi_per_page = 20\n",
        )
        .unwrap();

        let cfg = Config::load();
        assert_eq!(cfg.page_size, 250);
        assert_eq!(cfg.api_per_page, 20);
    }

    #[test]
    fn fetch_label_colors_defaults_true_and_is_configurable() {
        assert!(Config::default().fetch_label_colors);

        let disabled: Config = toml::from_str("fetch_label_colors = false").expect("parse config");
        assert!(!disabled.fetch_label_colors);

        let empty: Config = toml::from_str("").expect("parse empty config");
        assert!(empty.fetch_label_colors);
    }

    #[test]
    fn backend_override_is_optional_and_lowercase() {
        assert_eq!(Config::default().backend, None);
        let github: Config = toml::from_str("backend = \"github\"").expect("parse config");
        assert_eq!(github.backend, Some(crate::backend::BackendKind::GitHub));
        let gitlab: Config = toml::from_str("backend = \"gitlab\"").expect("parse config");
        assert_eq!(gitlab.backend, Some(crate::backend::BackendKind::GitLab));
    }

    #[test]
    fn default_config_is_what_loading_without_config_files_yields() {
        let from_default_toml: Config = toml::from_str(&Config::generate_default_toml()).unwrap();
        assert_eq!(
            toml::Value::try_from(Config::default()).unwrap(),
            toml::Value::try_from(from_default_toml).unwrap(),
        );
    }

    #[test]
    fn test_all_bundled_themes_parse_successfully() {
        for (name, _) in BUNDLED_THEMES {
            assert!(
                Theme::preset(name).is_some(),
                "Bundled theme '{name}' failed to parse into valid Theme"
            );
        }
    }

    #[test]
    fn test_preset_falls_back_to_bundled_when_user_theme_is_invalid() {
        let themes_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            themes_dir.path().join("default.toml"),
            "bg = \"\"\ninactive_bg = \"\"\n",
        )
        .unwrap();

        let preset = Theme::preset_from(Some(themes_dir.path()), "default");

        let theme = preset.expect("invalid user override must fall back to bundled theme");
        assert_eq!(theme, Theme::default());
    }

    #[test]
    fn preset_prefers_a_valid_user_theme_over_the_bundled_one() {
        let themes_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            themes_dir.path().join("default.toml"),
            user_default_with_bg("#010203"),
        )
        .unwrap();

        let theme = Theme::preset_from(Some(themes_dir.path()), "default").unwrap();

        assert_eq!(theme.bg, Color::Rgb(1, 2, 3));
    }

    #[test]
    fn test_all_theme_presets_includes_all_bundled() {
        let presets = all_theme_presets();
        let mut sorted_presets = presets.clone();
        sorted_presets.sort();
        assert_eq!(
            presets, sorted_presets,
            "all_theme_presets() must be sorted alphabetically"
        );
        for (name, _) in BUNDLED_THEMES {
            assert!(
                presets.contains(&name.to_string()),
                "all_theme_presets() missing bundled theme '{name}'"
            );
        }
    }

    #[test]
    fn test_home_dir_resolution() {
        let _lock = lock_test_env();
        let temp_dir = tempfile::tempdir().unwrap();
        let guard = EnvGuard::isolate_home(temp_dir.path());

        // When HOME is set
        assert_eq!(home_dir(), temp_dir.path());

        // When HOME is unset but USERPROFILE is set (Windows scenario)
        unsafe {
            std::env::remove_var("HOME");
            std::env::set_var("USERPROFILE", temp_dir.path());
        }
        assert_eq!(home_dir(), temp_dir.path());
        drop(guard);
    }

    /// A global file written for gh-dash (`prs`) and a repo-local file using
    /// `mrs` name the same pane, so the repo-local table replaces the global
    /// one like any other table instead of failing the config.
    #[test]
    fn local_mrs_table_replaces_global_prs_table() {
        let mut global: toml::Value = toml::from_str(
            "theme_preset = \"nord\"\n[[custom_keybindings.prs]]\nkey = \"w\"\ncommand = \"global\"\n",
        )
        .unwrap();
        let mut local: toml::Value =
            toml::from_str("[[custom_keybindings.mrs]]\nkey = \"w\"\ncommand = \"local\"\n")
                .unwrap();
        normalize_custom_keybindings(&mut global);
        normalize_custom_keybindings(&mut local);
        merge_toml_values(&mut global, local);

        let config = Config::deserialize(global).expect("merged config deserializes");
        assert_eq!(config.theme_preset.as_deref(), Some("nord"));
        let commands: Vec<&str> = config
            .custom_keybindings
            .mrs
            .iter()
            .map(|binding| binding.command.as_str())
            .collect();
        assert_eq!(
            commands,
            vec!["local"],
            "the repo-local table replaces the global one"
        );
    }

    #[test]
    fn prefetch_tabs_defaults_to_false() {
        let config = Config::default();
        assert!(!config.prefetch_tabs);
    }

    #[test]
    fn prefetch_tabs_parses_from_toml() {
        let toml_str = r#"
            prefetch_tabs = true
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert!(config.prefetch_tabs);

        let toml_false = r#"
            prefetch_tabs = false
        "#;
        let config_false: Config = toml::from_str(toml_false).unwrap();
        assert!(!config_false.prefetch_tabs);
    }

    #[test]
    fn an_empty_config_keeps_the_minute_refresh_and_announces_watches_both_ways() {
        let config: Config = toml::from_str("").unwrap();
        assert_eq!(
            config.list_refresh_interval(),
            Some(Duration::from_secs(60))
        );
        assert_eq!(config.watch_interval(), Duration::from_secs(15));
        assert_eq!(config.watch_notification, WatchNotification::Both);
    }

    #[test]
    fn refresh_and_watch_settings_parse_from_toml() {
        let config: Config = toml::from_str(
            r#"
            refresh_interval_seconds = 0
            watch_interval_seconds = 0
            watch_notification = "bell"
        "#,
        )
        .unwrap();
        assert_eq!(config.list_refresh_interval(), None);
        assert_eq!(config.watch_interval(), Duration::from_secs(1));
        assert!(config.watch_notification.rings_bell());
        assert!(!config.watch_notification.shows_desktop_notification());
    }

    #[test]
    fn save_layout_writes_layout_and_drops_deprecated_keys() {
        let _config = isolate_config();
        let path = Config::config_path();
        private_fs::write(
            &path,
            "disabled_tabs = [\"Runners\"]\n[ui]\nsidebar_visible = false\n",
        )
        .unwrap();

        let mut config = Config::load();
        assert!(!config.layout.nav_visible);
        assert!(
            !config
                .layout
                .tabs
                .as_ref()
                .unwrap()
                .contains(&crate::tab::Tab::Runners)
        );

        config.layout.tabs = Some(vec![
            crate::tab::Tab::MergeRequests,
            crate::tab::Tab::Issues,
        ]);
        config.layout.preview = PreviewPlacement::Bottom;
        config.save_layout(SaveMenu::Global).unwrap();

        let written: toml::Table =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(!written.contains_key("disabled_tabs"));
        assert!(!written.contains_key("ui"));
        let reloaded = Config::load();
        assert_eq!(reloaded.layout, config.layout);
    }

    #[test]
    fn a_bad_layout_value_or_tab_name_is_left_out_without_resetting_the_config() {
        let _config = isolate_config();
        private_fs::write(
            &Config::config_path(),
            "theme_preset = \"nord\"\n[layout]\ntabs = [\"mrs\", \"pipeline\"]\npreview = \"left\"\nnav_width = 30\n",
        )
        .unwrap();

        let config = Config::load();
        assert_eq!(config.theme_preset.as_deref(), Some("nord"));
        assert_eq!(
            config.layout.tabs,
            Some(vec![crate::tab::Tab::MergeRequests])
        );
        assert_eq!(config.layout.preview, PreviewPlacement::Auto);
        assert_eq!(config.layout.nav_width, 30);
        let reported: Vec<&str> = config
            .layout
            .problems
            .iter()
            .map(|problem| problem.binding.as_str())
            .collect();
        assert_eq!(reported, ["preview", "tabs: \"pipeline\""]);
    }

    #[test]
    fn saving_globally_leaves_out_repo_local_values() {
        let _config = isolate_config();
        let repo = std::env::current_dir().unwrap().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir(repo.join(".glab-tui")).unwrap();
        let _cwd = CurrentDirGuard::enter(&repo);
        private_fs::write(
            &repo.join(".glab-tui").join("config.toml"),
            "page_size = 77\ndisabled_tabs = [\"Runners\", \"Releases\"]\n[issues]\ngroup_by_column = \"State\"\n",
        )
        .unwrap();
        private_fs::write(
            &Config::config_path(),
            "page_size = 50\n[layout]\npreview = \"bottom\"\n",
        )
        .unwrap();

        let mut config = Config::load();
        assert_eq!(config.page_size, 77);
        config.prefetch_tabs = true;
        config.save_layout(SaveMenu::Global).unwrap();

        let written: toml::Table =
            toml::from_str(&std::fs::read_to_string(Config::config_path()).unwrap()).unwrap();
        let expected: toml::Table = toml::from_str(
            "page_size = 50\nprefetch_tabs = true\n[layout]\npreview = \"bottom\"\n",
        )
        .unwrap();
        assert_eq!(written, expected);
    }

    #[test]
    fn a_local_save_keeps_a_global_exclusion_cleared() {
        let _config = isolate_config();
        let repo = std::env::current_dir().unwrap().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let _cwd = CurrentDirGuard::enter(&repo);
        private_fs::write(
            &Config::config_path(),
            "[issues.column_exclusions]\nLabels = [\"wontfix\"]\nAuthor = [\"renovate-bot\"]\n",
        )
        .unwrap();

        let mut config = Config::load();
        config.issues.column_exclusions.remove("Labels");
        config.save_layout(SaveMenu::Local).unwrap();

        let expected = [
            ("Labels".to_string(), vec![]),
            ("Author".to_string(), vec!["renovate-bot".to_string()]),
        ];
        assert_eq!(Config::load().issues.column_exclusions, expected.into());
    }

    #[test]
    fn a_local_save_keeps_a_global_filter_cleared() {
        let _config = isolate_config();
        let repo = std::env::current_dir().unwrap().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let _cwd = CurrentDirGuard::enter(&repo);
        private_fs::write(
            &Config::config_path(),
            "[issues.column_filters]\nState = [\"OPEN\"]\nLabels = [\"bug\"]\n",
        )
        .unwrap();

        let mut config = Config::load();
        config.issues.column_filters.remove("State");
        config.save_layout(SaveMenu::Local).unwrap();

        let local = std::fs::read_to_string(repo.join(".glab-tui").join("config.toml")).unwrap();
        assert!(
            local.contains("State = []"),
            "the cleared filter needs an empty list in the local config:\n{local}"
        );
        let expected = [
            ("State".to_string(), vec![]),
            ("Labels".to_string(), vec!["bug".to_string()]),
        ];
        assert_eq!(Config::load().issues.column_filters, expected.into());
    }

    #[test]
    fn a_cleared_global_filter_stays_cleared_after_restart_and_scope_change() {
        use crate::{app::App, tab::Tab};
        let _config = isolate_config();
        let _cwd = enter_repo_with_configs(
            "[issues.column_filters]\nState = [\"OPEN\"]\nLabels = [\"bug\"]\n",
            "",
        );

        let mut app = App::new();
        assert!(app.has_column_filter(Tab::Issues, "State"));
        app.remove_column_filter(Tab::Issues, "State");
        app.save_layout(SaveMenu::Local);

        let mut restarted = App::new();
        assert!(
            !restarted.has_column_filter(Tab::Issues, "State"),
            "the cleared global filter must not return after a restart"
        );
        assert!(
            restarted.has_column_filter(Tab::Issues, "Labels"),
            "a filter the local view kept must survive the local save"
        );
        restarted.reset_on_scope_change();
        assert!(
            !restarted.has_column_filter(Tab::Issues, "State"),
            "the cleared global filter must not return on a scope change"
        );
    }

    /// A repository inside the isolated home, entered, whose repo-local
    /// config is `repo_local` over the global config `global`.
    fn enter_repo_with_configs(global: &str, repo_local: &str) -> CurrentDirGuard {
        let repo = std::env::current_dir().unwrap().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir(repo.join(".glab-tui")).unwrap();
        private_fs::write(&Config::config_path(), global).unwrap();
        private_fs::write(&repo.join(".glab-tui").join("config.toml"), repo_local).unwrap();
        CurrentDirGuard::enter(&repo)
    }

    #[test]
    fn a_global_exclusion_lifted_under_the_other_hosts_name_stays_lifted_locally() {
        use crate::{app::App, tab::Tab};
        let _config = isolate_config();
        let _cwd = enter_repo_with_configs("[issues.column_exclusions]\nMRs = [\"#1\"]\n", "");

        let mut app = App::new();
        app.set_column_exclusion(Tab::Issues, "PRs", Default::default());
        app.save_layout(SaveMenu::Local);

        let expected = [("MRs".to_string(), vec![])];
        assert_eq!(Config::load().issues.column_exclusions, expected.into());
        assert!(App::new().column_exclusions.is_empty());
    }

    #[test]
    fn a_global_exclusion_survives_a_scope_change_and_a_local_save() {
        use crate::{app::App, tab::Tab};
        let _config = isolate_config();
        let _cwd =
            enter_repo_with_configs("[issues.column_exclusions]\nLabels = [\"wontfix\"]\n", "");

        let mut app = App::new();
        app.drill_into("group/project".to_string());
        app.save_layout(SaveMenu::Local);

        assert_eq!(
            App::new().get_column_exclusion(Tab::Issues, "Labels"),
            ["wontfix".to_string()].into()
        );
    }

    #[test]
    fn a_global_save_does_not_replace_a_repo_local_exclusion_on_the_next_scope_change() {
        use crate::{app::App, tab::Tab};
        let _config = isolate_config();
        let _cwd =
            enter_repo_with_configs("", "[issues.column_exclusions]\nLabels = [\"wontfix\"]\n");

        let mut app = App::new();
        app.set_column_exclusion(Tab::Issues, "Labels", ["bug".to_string()].into());
        app.save_layout(SaveMenu::Global);
        app.reset_on_scope_change();

        assert_eq!(
            app.get_column_exclusion(Tab::Issues, "Labels"),
            ["wontfix".to_string()].into()
        );
    }

    #[test]
    fn saving_globally_leaves_out_a_repo_local_exclusion_edited_under_the_other_name() {
        use crate::{app::App, tab::Tab};
        let _config = isolate_config();
        let _cwd = enter_repo_with_configs(
            "[issues.column_exclusions]\n\"Related MRs\" = [\"#1\"]\n",
            "[issues.column_exclusions]\nMRs = [\"#2\"]\n",
        );

        let mut app = App::new();
        let edited = ["#1", "#2", "#3"].map(String::from);
        app.set_column_exclusion(Tab::Issues, "PRs", edited.into());
        app.save_layout(SaveMenu::Global);

        let expected = [("Related MRs".to_string(), vec!["#1".to_string()])];
        assert_eq!(
            Config::load_global_only().issues.column_exclusions,
            expected.into()
        );
    }

    #[test]
    fn test_save_layout_persists_prefetch_tabs() {
        let _config = isolate_config();

        let mut config = Config {
            prefetch_tabs: true,
            ..Config::default()
        };
        config.save_layout(SaveMenu::Global).unwrap();

        let loaded = Config::load();
        assert!(loaded.prefetch_tabs);

        config.prefetch_tabs = false;
        config.save_layout(SaveMenu::Global).unwrap();

        let reloaded = Config::load();
        assert!(!reloaded.prefetch_tabs);
    }

    #[cfg(unix)]
    #[test]
    fn config_dir_and_files_are_owner_only() {
        use crate::utils::private_fs::mode_of;
        let config = isolate_config();

        Config::load();
        Config::default().save_layout(SaveMenu::Global).unwrap();

        let config_dir = config.path().join(".config").join("glab-tui");
        assert_eq!(mode_of(&config_dir), 0o700);
        assert_eq!(mode_of(&config_dir.join("config.toml")), 0o600);
        assert_eq!(mode_of(&config_dir.join("themes")), 0o700);
        assert_eq!(
            mode_of(&config_dir.join("themes").join("default.toml")),
            0o600
        );
    }

    #[cfg(unix)]
    #[test]
    fn config_dir_left_world_readable_is_tightened_on_load() {
        use crate::utils::private_fs::mode_of;
        use std::os::unix::fs::PermissionsExt;
        let config = isolate_config();
        let config_dir = config.path().join(".config").join("glab-tui");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        Config::load();

        assert_eq!(mode_of(&config_dir), 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn glab_tui_config_parent_keeps_its_mode() {
        use crate::utils::private_fs::mode_of;
        use std::os::unix::fs::PermissionsExt;
        let config = isolate_config();
        let chosen = config.path().join("dotfiles");
        std::fs::create_dir_all(&chosen).unwrap();
        std::fs::set_permissions(&chosen, std::fs::Permissions::from_mode(0o755)).unwrap();
        unsafe { std::env::set_var("GLAB_TUI_CONFIG", chosen.join("glab-tui.toml")) };

        Config::load();

        assert_eq!(mode_of(&chosen), 0o755);
    }

    #[test]
    fn test_all_theme_fields_configurable() {
        let toml_str = r##"
[theme]
bg = "#010101"
border = "#020202"
border_focused = "#030303"
header_fg = "#040404"
highlight_bg = "#050505"
inactive_bg = "#060606"
text_normal = "#070707"
text_muted = "#080808"
checked_bg = "#090909"
green = "#0a0a0a"
green_bg = "#0b0b0b"
red = "#0c0c0c"
red_bg = "#0d0d0d"
blue = "#0e0e0e"
blue_bg = "#0f0f0f"
yellow = "#101010"
yellow_bg = "#111111"
purple = "#121212"
purple_bg = "#131313"
diff_addition_fg = "#141414"
diff_addition_bg = "#151515"
diff_deletion_fg = "#161616"
diff_deletion_bg = "#171717"
diff_addition_emph_bg = "#2e2e2e"
diff_deletion_emph_bg = "#2f2f2f"
diff_gutter_bg = "#181818"
diff_sep = "#191919"
comment_bg = "#1a1a1a"
comment_draft_bg = "#1b1b1b"
modal_border = "#1c1c1c"
pipeline_success = "#1d1d1d"
pipeline_failed = "#1e1e1e"
pipeline_running = "#1f1f1f"
pipeline_pending = "#202020"
pipeline_canceled = "#212121"
pipeline_skipped = "#222222"
badge_group_bg = "#232323"
label_palette_0 = "#242424"
label_palette_1 = "#252525"
label_palette_2 = "#262626"
label_palette_3 = "#272727"
label_palette_4 = "#282828"
label_palette_5 = "#292929"
label_palette_6 = "#2a2a2a"
label_palette_7 = "#2b2b2b"
label_palette_8 = "#2c2c2c"
label_palette_9 = "#2d2d2d"
accent = "#2e2e2e"
key_hint = "#2f2f2f"
danger_border = "#303030"
backdrop_dim = "#313131"
diff_search_bg = "#323232"
diff_search_fg = "#333333"
"##;
        let config: Config =
            toml::from_str(toml_str).expect("deserialize config with full theme overrides");
        let theme = config.resolve_theme(None);

        assert_eq!(theme.bg, Color::Rgb(1, 1, 1));
        assert_eq!(theme.border, Color::Rgb(2, 2, 2));
        assert_eq!(theme.border_focused, Color::Rgb(3, 3, 3));
        assert_eq!(theme.header_fg, Color::Rgb(4, 4, 4));
        assert_eq!(theme.highlight_bg, Color::Rgb(5, 5, 5));
        assert_eq!(theme.inactive_bg, Color::Rgb(6, 6, 6));
        assert_eq!(theme.text_normal, Color::Rgb(7, 7, 7));
        assert_eq!(theme.text_muted, Color::Rgb(8, 8, 8));
        assert_eq!(theme.checked_bg, Color::Rgb(9, 9, 9));
        assert_eq!(theme.green, Color::Rgb(10, 10, 10));
        assert_eq!(theme.green_bg, Color::Rgb(11, 11, 11));
        assert_eq!(theme.red, Color::Rgb(12, 12, 12));
        assert_eq!(theme.red_bg, Color::Rgb(13, 13, 13));
        assert_eq!(theme.blue, Color::Rgb(14, 14, 14));
        assert_eq!(theme.blue_bg, Color::Rgb(15, 15, 15));
        assert_eq!(theme.yellow, Color::Rgb(16, 16, 16));
        assert_eq!(theme.yellow_bg, Color::Rgb(17, 17, 17));
        assert_eq!(theme.purple, Color::Rgb(18, 18, 18));
        assert_eq!(theme.purple_bg, Color::Rgb(19, 19, 19));
        assert_eq!(theme.diff_addition_fg, Color::Rgb(20, 20, 20));
        assert_eq!(theme.diff_addition_bg, Color::Rgb(21, 21, 21));
        assert_eq!(theme.diff_deletion_fg, Color::Rgb(22, 22, 22));
        assert_eq!(theme.diff_deletion_bg, Color::Rgb(23, 23, 23));
        assert_eq!(theme.diff_gutter_bg, Color::Rgb(24, 24, 24));
        assert_eq!(theme.diff_sep, Color::Rgb(25, 25, 25));
        assert_eq!(theme.comment_bg, Color::Rgb(26, 26, 26));
        assert_eq!(theme.comment_draft_bg, Color::Rgb(27, 27, 27));
        assert_eq!(theme.modal_border, Color::Rgb(28, 28, 28));
        assert_eq!(theme.pipeline_success, Color::Rgb(29, 29, 29));
        assert_eq!(theme.pipeline_failed, Color::Rgb(30, 30, 30));
        assert_eq!(theme.pipeline_running, Color::Rgb(31, 31, 31));
        assert_eq!(theme.pipeline_pending, Color::Rgb(32, 32, 32));
        assert_eq!(theme.pipeline_canceled, Color::Rgb(33, 33, 33));
        assert_eq!(theme.pipeline_skipped, Color::Rgb(34, 34, 34));
        assert_eq!(theme.badge_group_bg, Color::Rgb(35, 35, 35));
        assert_eq!(theme.label_palette[0], Color::Rgb(36, 36, 36));
        assert_eq!(theme.label_palette[1], Color::Rgb(37, 37, 37));
        assert_eq!(theme.label_palette[2], Color::Rgb(38, 38, 38));
        assert_eq!(theme.label_palette[3], Color::Rgb(39, 39, 39));
        assert_eq!(theme.label_palette[4], Color::Rgb(40, 40, 40));
        assert_eq!(theme.label_palette[5], Color::Rgb(41, 41, 41));
        assert_eq!(theme.label_palette[6], Color::Rgb(42, 42, 42));
        assert_eq!(theme.label_palette[7], Color::Rgb(43, 43, 43));
        assert_eq!(theme.label_palette[8], Color::Rgb(44, 44, 44));
        assert_eq!(theme.label_palette[9], Color::Rgb(45, 45, 45));
        assert_eq!(theme.diff_addition_emph_bg, Color::Rgb(46, 46, 46));
        assert_eq!(theme.diff_deletion_emph_bg, Color::Rgb(47, 47, 47));
        assert_eq!(theme.accent, Color::Rgb(46, 46, 46));
        assert_eq!(theme.key_hint, Color::Rgb(47, 47, 47));
        assert_eq!(theme.danger_border, Color::Rgb(48, 48, 48));
        assert_eq!(theme.backdrop_dim, Color::Rgb(49, 49, 49));
        assert_eq!(theme.diff_search_bg, Color::Rgb(50, 50, 50));
        assert_eq!(theme.diff_search_fg, Color::Rgb(51, 51, 51));
    }

    #[test]
    fn every_bundled_theme_sets_the_form_tokens_itself() {
        let missing: Vec<String> = BUNDLED_THEMES
            .iter()
            .flat_map(|(name, toml_str)| {
                let table: toml::Table = toml::from_str(toml_str).expect("bundled theme parses");
                ["accent", "key_hint", "danger_border", "backdrop_dim"]
                    .into_iter()
                    .filter(move |key| !table.contains_key(*key))
                    .map(move |key| format!("{name}: {key}"))
            })
            .collect();
        assert_eq!(missing, Vec::<String>::new());
    }

    #[test]
    fn a_theme_without_form_tokens_takes_purple_yellow_red_and_text_muted() {
        let mut table: toml::Table =
            toml::from_str(include_str!("themes/default.toml")).expect("default theme parses");
        for key in ["accent", "key_hint", "danger_border", "backdrop_dim"] {
            table.remove(key);
        }
        let theme = toml::Value::Table(table)
            .try_into::<ThemeToml>()
            .expect("theme without form tokens parses")
            .to_theme()
            .expect("theme without form tokens maps");
        assert_eq!(
            [
                theme.accent,
                theme.key_hint,
                theme.danger_border,
                theme.backdrop_dim
            ],
            [theme.purple, theme.yellow, theme.red, theme.text_muted]
        );
    }

    #[test]
    fn a_theme_without_emphasis_tokens_mixes_them_from_the_diff_row_colors() {
        let theme_toml = r##"
bg = "#000000"
border = "#000000"
border_focused = "#000000"
header_fg = "#000000"
highlight_bg = "#000000"
inactive_bg = "#000000"
text_normal = "#000000"
text_muted = "#000000"
checked_bg = "#000000"
green = "#00c800"
green_bg = "#003200"
red = "#c80000"
red_bg = "#320000"
blue = "#000000"
blue_bg = "#000000"
yellow = "#000000"
yellow_bg = "#000000"
purple = "#000000"
purple_bg = "#000000"
diff_deletion_fg = "#ffffff"
diff_deletion_bg = ""
"##;
        let theme = toml::from_str::<ThemeToml>(theme_toml)
            .expect("theme parses")
            .to_theme()
            .expect("theme resolves");

        assert_eq!(theme.diff_addition_emph_bg, Color::Rgb(0, 95, 0));
        assert_eq!(theme.diff_deletion_emph_bg, Color::Reset);
    }

    #[test]
    fn a_row_color_override_rederives_the_emphasis_unless_it_sets_one() {
        let config: Config = toml::from_str(
            r##"
[theme]
diff_addition_bg = ""
diff_deletion_fg = "#ffffff"
diff_deletion_bg = "#000000"
"##,
        )
        .expect("config parses");
        let theme = config.resolve_theme(None);
        assert_eq!(theme.diff_addition_emph_bg, Color::Reset);
        assert_eq!(theme.diff_deletion_emph_bg, Color::Rgb(77, 77, 77));

        let config: Config = toml::from_str(
            r##"
[theme]
diff_addition_bg = "#000000"
diff_addition_emph_bg = "#123456"
"##,
        )
        .expect("config parses");
        assert_eq!(
            config.resolve_theme(None).diff_addition_emph_bg,
            Color::Rgb(0x12, 0x34, 0x56)
        );
    }

    #[test]
    fn color_names_and_palette_indexes_parse_to_terminal_colors() {
        assert_eq!(parse_color("red"), Some(Color::Red));
        assert_eq!(parse_color("light-blue"), Some(Color::LightBlue));
        assert_eq!(parse_color("dark-gray"), Some(Color::DarkGray));
        assert_eq!(parse_color("8"), Some(Color::Indexed(8)));
        assert_eq!(parse_color("31bf67"), Some(Color::Rgb(0x31, 0xbf, 0x67)));
        assert_eq!(parse_color("#31bf67"), Some(Color::Rgb(0x31, 0xbf, 0x67)));
        assert_eq!(parse_color("not-a-color"), None);
    }

    #[test]
    fn terminal_preset_draws_only_with_the_terminal_palette() {
        let theme = Theme::preset("terminal").expect("terminal preset parses");

        assert!(!format!("{theme:?}").contains("Rgb"), "{theme:?}");
        assert_eq!(theme.bg, Color::Reset);
        assert_eq!(theme.text_normal, Color::Reset);
        assert_eq!(theme.text_muted, Color::DarkGray);
        assert_eq!(theme.highlight_bg, Color::Blue);
    }

    #[test]
    fn every_bundled_preset_keeps_diff_search_matches_readable() {
        for (name, _) in BUNDLED_THEMES {
            let theme = Theme::preset(name).expect("bundled preset parses");
            for (token, color) in [
                ("bg", theme.bg),
                ("highlight_bg", theme.highlight_bg),
                ("diff_addition_bg", theme.diff_addition_bg),
                ("diff_deletion_bg", theme.diff_deletion_bg),
            ] {
                assert_ne!(
                    theme.diff_search_bg, color,
                    "preset {name}: diff_search_bg matches {token}"
                );
            }
            assert_ne!(
                theme.diff_search_fg, theme.diff_search_bg,
                "preset {name}: diff_search_fg matches diff_search_bg"
            );
        }
    }

    #[test]
    fn auto_preset_follows_the_terminal_appearance() {
        let config: Config = toml::from_str(
            "theme_preset = \"auto\"\ntheme_dark = \"nord\"\ntheme_light = \"nord-light\"\n",
        )
        .unwrap();

        assert!(config.follows_terminal_appearance());
        assert_eq!(
            config.resolve_theme(Some(Appearance::Light)),
            Theme::preset("nord-light").unwrap()
        );
        assert_eq!(
            config.resolve_theme(Some(Appearance::Dark)),
            Theme::preset("nord").unwrap()
        );
        assert_eq!(config.resolve_theme(None), Theme::preset("nord").unwrap());
    }

    #[test]
    fn configured_appearance_wins_over_the_terminal() {
        let config: Config =
            toml::from_str("theme_preset = \"auto\"\nappearance = \"light\"\n").unwrap();

        assert!(!config.follows_terminal_appearance());
        assert_eq!(
            config.resolve_theme(Some(Appearance::Dark)),
            Theme::preset(DEFAULT_LIGHT_THEME).unwrap()
        );
    }

    #[test]
    fn a_named_preset_ignores_the_terminal_appearance() {
        let config: Config = toml::from_str("theme_preset = \"nord\"\n").unwrap();

        assert!(!config.follows_terminal_appearance());
        assert_eq!(
            config.resolve_theme(Some(Appearance::Light)),
            Theme::preset("nord").unwrap()
        );
    }

    #[test]
    fn dashboard_cards_parse_order_dedup_and_report_problems() {
        use crate::dashboard::DashboardCard;

        let mut val: toml::Value = toml::from_str(
            r#"
            [dashboard]
            enabled = true
            cards = ["pipelines", "issues", "bogus", "issues", "merge_requests"]
            "#,
        )
        .unwrap();
        let problems = drop_invalid_dashboard_values(&mut val);
        assert_eq!(problems.len(), 2);
        assert!(problems.iter().any(|p| p.binding == "cards: \"bogus\""));
        assert!(problems.iter().any(|p| p.binding == "cards: \"issues\""));

        let cfg: Config = val.try_into().unwrap();
        assert_eq!(
            cfg.dashboard.cards,
            Some(vec![
                DashboardCard::Pipelines,
                DashboardCard::Issues,
                DashboardCard::MergeRequests,
            ])
        );

        let mut bad_type: toml::Value = toml::from_str("[dashboard]\ncards = 42\n").unwrap();
        let bad_problems = drop_invalid_dashboard_values(&mut bad_type);
        assert_eq!(bad_problems.len(), 1);
        assert_eq!(bad_problems[0].binding, "cards");
        let cfg_bad: Config = bad_type.try_into().unwrap();
        assert_eq!(cfg_bad.dashboard.cards, None);

        let mut not_table: toml::Value = toml::from_str("dashboard = \"yes\"\n").unwrap();
        let table_problems = drop_invalid_dashboard_values(&mut not_table);
        assert_eq!(table_problems.len(), 1);
        assert_eq!(table_problems[0].binding, "dashboard");

        let mut unknown_key: toml::Value =
            toml::from_str("[dashboard]\ncrads = [\"issues\"]\n").unwrap();
        let unknown_problems = drop_invalid_dashboard_values(&mut unknown_key);
        assert_eq!(unknown_problems.len(), 1);
        assert_eq!(unknown_problems[0].binding, "crads");
        let cfg_unknown: Config = unknown_key.try_into().unwrap();
        assert_eq!(cfg_unknown.dashboard.cards, None);
    }

    #[test]
    fn save_layout_persists_and_clears_dashboard_cards() {
        let _config = isolate_config();

        let mut config = Config::default();
        config.dashboard.enabled = true;
        config.dashboard.cards = Some(vec![
            crate::dashboard::DashboardCard::Releases,
            crate::dashboard::DashboardCard::Issues,
        ]);
        config.save_layout(SaveMenu::Global).unwrap();

        let saved = std::fs::read_to_string(Config::config_path()).unwrap();
        let loaded = Config::load();
        assert_eq!(
            loaded.dashboard.cards,
            Some(vec![
                crate::dashboard::DashboardCard::Releases,
                crate::dashboard::DashboardCard::Issues,
            ]),
            "{saved}"
        );

        config.dashboard.cards = Some(vec![]);
        config.save_layout(SaveMenu::Global).unwrap();
        let saved_empty = std::fs::read_to_string(Config::config_path()).unwrap();
        assert!(saved_empty.contains("cards = []"), "{saved_empty}");

        config.dashboard.cards = None;
        config.save_layout(SaveMenu::Global).unwrap();
        let saved_default = std::fs::read_to_string(Config::config_path()).unwrap();
        assert!(!saved_default.contains("cards"), "{saved_default}");
    }

    #[test]
    fn global_save_does_not_copy_repo_local_dashboard_cards() {
        let _config = isolate_config();
        let repo = std::env::current_dir().unwrap().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join(".glab-tui")).unwrap();
        let _cwd = CurrentDirGuard::enter(&repo);
        private_fs::write(
            &repo.join(".glab-tui").join("config.toml"),
            "[dashboard]\ncards = [\"issues\"]\n",
        )
        .unwrap();

        let config = Config::load();
        assert_eq!(
            config.dashboard.cards,
            Some(vec![crate::dashboard::DashboardCard::Issues])
        );

        config.save_layout(SaveMenu::Global).unwrap();
        let global_saved = std::fs::read_to_string(Config::config_path()).unwrap_or_default();
        assert!(
            !global_saved.contains("cards"),
            "repo-local cards leaked into global config:\n{global_saved}"
        );
    }

    #[test]
    fn dashboard_cards_with_only_unknown_names_keep_default() {
        let mut unknown_only: toml::Value =
            toml::from_str("[dashboard]\ncards = [\"merge_request\"]\n").unwrap();
        let problems = drop_invalid_dashboard_values(&mut unknown_only);
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].binding, "cards: \"merge_request\"");
        let cfg: Config = unknown_only.try_into().unwrap();
        assert_eq!(cfg.dashboard.cards, None);
    }

    #[test]
    fn local_save_restores_all_dashboard_cards_over_global_subset() {
        let _config = isolate_config();
        let repo = std::env::current_dir().unwrap().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let _cwd = CurrentDirGuard::enter(&repo);
        private_fs::write(
            &Config::config_path(),
            "[dashboard]\ncards = [\"issues\"]\n",
        )
        .unwrap();

        let mut config = Config::load();
        assert_eq!(
            config.dashboard.cards,
            Some(vec![crate::dashboard::DashboardCard::Issues])
        );
        config.dashboard.cards = None;
        config.save_layout(SaveMenu::Local).unwrap();

        let reloaded = Config::load();
        assert_eq!(
            reloaded.dashboard.cards.as_deref(),
            Some(crate::dashboard::DashboardCard::ALL.as_slice())
        );
    }

    #[test]
    fn invalid_repo_local_dashboard_cards_does_not_mask_global_save() {
        let _config = isolate_config();
        let repo = std::env::current_dir().unwrap().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join(".glab-tui")).unwrap();
        let _cwd = CurrentDirGuard::enter(&repo);
        private_fs::write(
            &repo.join(".glab-tui").join("config.toml"),
            "[dashboard]\ncards = 42\n",
        )
        .unwrap();

        let mut config = Config::load();
        config.dashboard.cards = Some(vec![crate::dashboard::DashboardCard::Releases]);
        config.save_layout(SaveMenu::Global).unwrap();

        let reloaded = Config::load();
        assert_eq!(
            reloaded.dashboard.cards,
            Some(vec![crate::dashboard::DashboardCard::Releases])
        );
    }
}
