//! State of the Files tab: the secure files table on top, the artifacts of
//! one pipeline below, and the download queue both feed.
//!
//! * `App::files` holds it. `FilesTab::focus` is the section the keys act on,
//!   and `focused_list_mut` is what `App::list_navigation_mut` hands the
//!   navigation keys, so `j`/`k`, the mouse and `Home`/`End` move that
//!   section's cursor. The section only GitLab has (`FilesSection::SecureFiles`)
//!   is not focusable without `Capabilities::SECURE_FILES`: `switch_section`
//!   is told whether the host has it, so the focus never leaves the artifacts
//!   on GitHub.
//! * A refresh brings both tables in one `Event::FilesFetched`
//!   (`fetch::refresh_files`). The pipeline it resolves is the user's pick
//!   (`FilesTab::picked_pipeline`, which survives refreshes) or the newest
//!   pipeline of the checked-out branch.
//! * `DownloadQueue` is the one source of download state. Downloads run one at
//!   a time, in the order they were queued. After every change to it call
//!   `FilesTab::mark_rows`, which copies each row's state into the row, since
//!   the table cells read their row only. `App::tick` advances the animation of
//!   the running download (`FilesTab::advance_download_animation`).
//! * Downloads land in the current directory. GitLab artifacts are fetched by
//!   job id and saved as `<job id>-<job>.zip` (`job_archive_file_name`), so a
//!   row's download is always that row's archive.

use std::collections::{HashMap, VecDeque};

use crate::domain::files::{
    Artifact, ArtifactPipeline, DownloadRequest, DownloadState, DownloadTarget, PipelineArtifacts,
    SecureFile,
};
use crate::ui::list_tab::files::{ArtifactColumn, ArtifactRow, SecureFileColumn, SecureFileRow};
use ratatui::layout::{Position, Rect};

use crate::backend::BackendKind;
use crate::ui::list_tab::{self, ListNavigation, ListTab};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilesSection {
    SecureFiles,
    Artifacts,
}

/// Downloads waiting, running and finished, by the row they belong to.
#[derive(Debug, Default)]
pub struct DownloadQueue {
    states: HashMap<DownloadTarget, DownloadState>,
    pending: VecDeque<DownloadRequest>,
    running: Option<DownloadRequest>,
    frame: usize,
}

impl DownloadQueue {
    /// Queues `request`. False when that row is already queued or running.
    /// A row that finished or failed is queued again.
    pub fn enqueue(&mut self, request: DownloadRequest) -> bool {
        let target = request.target();
        if matches!(
            self.states.get(&target),
            Some(DownloadState::Queued | DownloadState::Downloading { .. })
        ) {
            return false;
        }
        self.states.insert(target, DownloadState::Queued);
        self.pending.push_back(request);
        true
    }

    /// The download to start now: the oldest queued one, unless another is
    /// running.
    pub fn start_next(&mut self) -> Option<DownloadRequest> {
        if self.running.is_some() {
            return None;
        }
        let request = self.pending.pop_front()?;
        self.states.insert(
            request.target(),
            DownloadState::Downloading { frame: self.frame },
        );
        self.running = Some(request.clone());
        Some(request)
    }

    /// Records how the running download for `target` ended.
    pub fn finish(&mut self, target: DownloadTarget, succeeded: bool) {
        if self.running.as_ref().map(DownloadRequest::target) == Some(target) {
            self.running = None;
        }
        self.states.insert(
            target,
            if succeeded {
                DownloadState::Done
            } else {
                DownloadState::Failed
            },
        );
    }

    pub fn state(&self, target: DownloadTarget) -> Option<DownloadState> {
        self.states.get(&target).copied()
    }

    /// The name of the file being downloaded.
    pub fn running_name(&self) -> Option<&str> {
        self.running.as_ref().map(DownloadRequest::name)
    }

    pub fn queued_count(&self) -> usize {
        self.pending.len()
    }

    /// Steps the running download's animation. False when nothing runs, so
    /// nothing needs redrawing.
    pub fn advance_animation(&mut self) -> bool {
        let Some(target) = self.running.as_ref().map(DownloadRequest::target) else {
            return false;
        };
        self.frame = self.frame.wrapping_add(1);
        self.states
            .insert(target, DownloadState::Downloading { frame: self.frame });
        true
    }
}

/// Labels of the columns `kind` has in either table, for the column picker:
/// the artifacts' first, then the ones only secure files have.
pub fn column_labels(kind: BackendKind, is_group: bool) -> Vec<&'static str> {
    let mut labels = list_tab::column_labels::<ArtifactColumn>(kind, is_group);
    for label in list_tab::column_labels::<SecureFileColumn>(kind, is_group) {
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    labels
}

/// Labels of the columns `kind` shows before the user configures any.
pub fn default_column_labels(kind: BackendKind, is_group: bool) -> Vec<&'static str> {
    let mut labels = list_tab::default_column_labels::<ArtifactColumn>(kind, is_group);
    for label in list_tab::default_column_labels::<SecureFileColumn>(kind, is_group) {
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    labels
}

/// Where the last frame drew each table, header row included, for mouse
/// clicks. An empty rect is a table that was not drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FilesLayout {
    pub secure_files: Rect,
    pub artifacts: Rect,
}

impl FilesLayout {
    /// The section drawn under a click, and the row it hit counted from the
    /// first row below the header.
    pub fn row_at(&self, column: u16, row: u16) -> Option<(FilesSection, usize)> {
        let position = Position::new(column, row);
        [
            (FilesSection::SecureFiles, self.secure_files),
            (FilesSection::Artifacts, self.artifacts),
        ]
        .into_iter()
        .find(|(_, area)| area.contains(position) && row > area.y)
        .map(|(section, area)| (section, usize::from(row - area.y - 1)))
    }
}

pub struct FilesTab {
    pub secure_files: ListTab<SecureFileColumn>,
    pub artifacts: ListTab<ArtifactColumn>,
    pub focus: FilesSection,
    /// The pipeline the artifacts belong to, `None` before the first
    /// refresh and when the branch has none.
    pub pipeline: Option<ArtifactPipeline>,
    /// The pipeline the user picked with `p`, which refreshes keep.
    pub picked_pipeline: Option<u64>,
    pub downloads: DownloadQueue,
    /// Why the last refresh of a section failed, shown while it has no rows.
    pub secure_files_error: Option<String>,
    pub artifacts_error: Option<String>,
    pub layout: FilesLayout,
}

impl Default for FilesTab {
    fn default() -> Self {
        Self {
            secure_files: ListTab::default(),
            artifacts: ListTab::default(),
            focus: FilesSection::Artifacts,
            pipeline: None,
            picked_pipeline: None,
            downloads: DownloadQueue::default(),
            secure_files_error: None,
            artifacts_error: None,
            layout: FilesLayout::default(),
        }
    }
}

impl FilesTab {
    /// Forgets everything, for a repository switch.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Moves the focus to the other section, when the host has two.
    pub fn switch_section(&mut self, has_secure_files_section: bool) {
        if !has_secure_files_section {
            return;
        }
        self.focus = match self.focus {
            FilesSection::SecureFiles => FilesSection::Artifacts,
            FilesSection::Artifacts => FilesSection::SecureFiles,
        };
    }

    pub fn focused_list_mut(&mut self) -> &mut dyn ListNavigation {
        self.list_mut(self.focus)
    }

    pub fn list_mut(&mut self, section: FilesSection) -> &mut dyn ListNavigation {
        match section {
            FilesSection::SecureFiles => &mut self.secure_files,
            FilesSection::Artifacts => &mut self.artifacts,
        }
    }

    pub fn set_secure_files(&mut self, files: Vec<SecureFile>) {
        self.secure_files_error = None;
        self.secure_files.set_items(
            files
                .into_iter()
                .map(|file| SecureFileRow {
                    file,
                    download: None,
                })
                .collect(),
        );
        self.mark_rows();
    }

    pub fn set_artifacts(&mut self, listed: PipelineArtifacts) {
        self.artifacts_error = None;
        self.pipeline = listed.pipeline;
        self.artifacts.set_items(
            listed
                .artifacts
                .into_iter()
                .map(|artifact| ArtifactRow {
                    artifact,
                    download: None,
                })
                .collect(),
        );
        self.mark_rows();
    }

    /// The values the column filter offers for `column`, from both tables.
    pub fn distinct_filter_values(&self, column: &str, kind: BackendKind) -> Vec<String> {
        let mut values = self.artifacts.distinct_filter_values(column, kind);
        values.extend(self.secure_files.distinct_filter_values(column, kind));
        values.sort();
        values.dedup();
        values
    }

    /// Whether any row of either table is listed.
    pub fn has_rows(&self) -> bool {
        !self.secure_files.items().is_empty() || !self.artifacts.items().is_empty()
    }

    /// The download the `download` key queues: the focused section's
    /// highlighted row. `None` when there is no such row.
    pub fn highlighted_request(&self) -> Option<DownloadRequest> {
        match self.focus {
            FilesSection::SecureFiles => self
                .secure_files
                .cursor_row()
                .map(|row| DownloadRequest::SecureFile(row.file.clone())),
            FilesSection::Artifacts => {
                let pipeline = self.pipeline.clone()?;
                let artifact = self.artifacts.cursor_row()?.artifact.clone();
                Some(DownloadRequest::Artifact { pipeline, artifact })
            }
        }
    }

    /// The highlighted artifact, when the artifacts section has the focus.
    pub fn highlighted_artifact(&self) -> Option<&Artifact> {
        match self.focus {
            FilesSection::Artifacts => self.artifacts.cursor_row().map(|row| &row.artifact),
            FilesSection::SecureFiles => None,
        }
    }

    /// Copies each row's download state from the queue into the row.
    pub fn mark_rows(&mut self) {
        let downloads = &self.downloads;
        let stale_files: Vec<(u64, Option<DownloadState>)> = self
            .secure_files
            .items()
            .iter()
            .filter_map(|row| {
                let state = downloads.state(DownloadTarget::SecureFile(row.file.id));
                (row.download != state).then_some((row.file.id, state))
            })
            .collect();
        for (id, state) in stale_files {
            self.secure_files.update(&id, |row| row.download = state);
        }
        let stale_artifacts: Vec<(u64, Option<DownloadState>)> = self
            .artifacts
            .items()
            .iter()
            .filter_map(|row| {
                let state = downloads.state(DownloadTarget::Artifact(row.artifact.id));
                (row.download != state).then_some((row.artifact.id, state))
            })
            .collect();
        for (id, state) in stale_artifacts {
            self.artifacts.update(&id, |row| row.download = state);
        }
    }

    /// Steps the running download's animation and shows it on its row.
    pub fn advance_download_animation(&mut self) {
        if self.downloads.advance_animation() {
            self.mark_rows();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::BackendKind;
    use crate::ui::list_tab::ViewInputs;

    fn secure_file(id: u64, name: &str) -> SecureFile {
        serde_json::from_value(serde_json::json!({"id": id, "name": name}))
            .expect("secure file fixture")
    }

    fn artifact(id: u64, job: &str) -> Artifact {
        Artifact {
            id,
            job_name: job.to_string(),
            name: "artifacts.zip".to_string(),
            size_bytes: 1,
            expires_at: None,
            is_expired: false,
        }
    }

    fn pipeline() -> ArtifactPipeline {
        ArtifactPipeline {
            id: 8812,
            ref_name: "main".to_string(),
            created_at: None,
        }
    }

    fn secure_request(id: u64) -> DownloadRequest {
        DownloadRequest::SecureFile(secure_file(id, "key.pem"))
    }

    fn artifact_request(id: u64) -> DownloadRequest {
        DownloadRequest::Artifact {
            pipeline: pipeline(),
            artifact: artifact(id, "build"),
        }
    }

    #[test]
    fn a_queued_download_waits_for_the_running_one() {
        let mut queue = DownloadQueue::default();
        queue.enqueue(secure_request(1));
        queue.enqueue(artifact_request(2));

        assert_eq!(queue.start_next(), Some(secure_request(1)));
        assert_eq!(queue.start_next(), None);
        assert_eq!(
            queue.state(DownloadTarget::Artifact(2)),
            Some(DownloadState::Queued)
        );

        queue.finish(DownloadTarget::SecureFile(1), true);
        assert_eq!(queue.start_next(), Some(artifact_request(2)));
    }

    #[test]
    fn a_row_already_queued_or_running_is_not_queued_twice() {
        let mut queue = DownloadQueue::default();

        assert!(queue.enqueue(secure_request(1)));
        assert!(!queue.enqueue(secure_request(1)));
        queue.start_next();
        assert!(!queue.enqueue(secure_request(1)));
        assert_eq!(queue.queued_count(), 0);
    }

    #[test]
    fn a_finished_or_failed_row_can_be_downloaded_again() {
        let mut queue = DownloadQueue::default();
        queue.enqueue(secure_request(1));
        queue.start_next();
        queue.finish(DownloadTarget::SecureFile(1), false);
        assert_eq!(
            queue.state(DownloadTarget::SecureFile(1)),
            Some(DownloadState::Failed)
        );

        assert!(queue.enqueue(secure_request(1)));
        assert_eq!(
            queue.state(DownloadTarget::SecureFile(1)),
            Some(DownloadState::Queued)
        );
    }

    #[test]
    fn a_successful_download_ends_done() {
        let mut queue = DownloadQueue::default();
        queue.enqueue(artifact_request(2));
        queue.start_next();
        assert_eq!(queue.running_name(), Some("artifacts.zip"));

        queue.finish(DownloadTarget::Artifact(2), true);

        assert_eq!(
            queue.state(DownloadTarget::Artifact(2)),
            Some(DownloadState::Done)
        );
        assert_eq!(queue.running_name(), None);
    }

    #[test]
    fn the_animation_only_steps_while_a_download_runs() {
        let mut queue = DownloadQueue::default();
        assert!(!queue.advance_animation());

        queue.enqueue(secure_request(1));
        assert!(!queue.advance_animation());
        queue.start_next();
        assert!(queue.advance_animation());
        assert_eq!(
            queue.state(DownloadTarget::SecureFile(1)),
            Some(DownloadState::Downloading { frame: 1 })
        );
    }

    #[test]
    fn rows_show_the_state_of_their_download() {
        let mut files = FilesTab::default();
        files.set_artifacts(PipelineArtifacts {
            pipeline: Some(pipeline()),
            artifacts: vec![artifact(1, "build"), artifact(2, "test")],
        });
        files.downloads.enqueue(artifact_request(2));
        files.mark_rows();

        let states: Vec<Option<DownloadState>> = files
            .artifacts
            .items()
            .iter()
            .map(|row| row.download)
            .collect();
        assert_eq!(states, [None, Some(DownloadState::Queued)]);
    }

    #[test]
    fn a_refresh_keeps_the_download_state_of_the_rows_it_lists_again() {
        let mut files = FilesTab::default();
        files.downloads.enqueue(secure_request(1));
        files.downloads.start_next();
        files.downloads.finish(DownloadTarget::SecureFile(1), true);

        files.set_secure_files(vec![secure_file(1, "key.pem"), secure_file(2, "other.pem")]);

        let states: Vec<Option<DownloadState>> = files
            .secure_files
            .items()
            .iter()
            .map(|row| row.download)
            .collect();
        assert_eq!(states, [Some(DownloadState::Done), None]);
    }

    #[test]
    fn the_focus_stays_on_the_artifacts_without_a_secure_files_section() {
        let mut files = FilesTab::default();

        files.switch_section(false);

        assert_eq!(files.focus, FilesSection::Artifacts);
    }

    #[test]
    fn switching_sections_alternates_the_focus() {
        let mut files = FilesTab::default();

        files.switch_section(true);
        assert_eq!(files.focus, FilesSection::SecureFiles);
        files.switch_section(true);
        assert_eq!(files.focus, FilesSection::Artifacts);
    }

    #[test]
    fn a_click_below_a_tables_header_names_its_section_and_row() {
        let layout = FilesLayout {
            secure_files: Rect::new(0, 2, 40, 4),
            artifacts: Rect::new(0, 8, 40, 6),
        };

        assert_eq!(layout.row_at(5, 3), Some((FilesSection::SecureFiles, 0)));
        assert_eq!(layout.row_at(5, 5), Some((FilesSection::SecureFiles, 2)));
        assert_eq!(layout.row_at(5, 10), Some((FilesSection::Artifacts, 1)));
    }

    #[test]
    fn a_click_on_a_header_or_outside_the_tables_names_no_row() {
        let layout = FilesLayout {
            secure_files: Rect::new(0, 2, 40, 4),
            artifacts: Rect::new(0, 8, 40, 6),
        };

        assert_eq!(layout.row_at(5, 2), None);
        assert_eq!(layout.row_at(5, 7), None);
        assert_eq!(layout.row_at(50, 10), None);
    }

    #[test]
    fn column_filter_values_come_from_both_tables_without_repeats() {
        let mut files = FilesTab::default();
        files.set_secure_files(vec![secure_file(1, "key.pem"), secure_file(2, "shared")]);
        let mut shared = artifact(1, "build");
        shared.name = "shared".to_string();
        files.set_artifacts(PipelineArtifacts {
            pipeline: None,
            artifacts: vec![artifact(2, "test"), shared],
        });

        assert_eq!(
            files.distinct_filter_values("Name", BackendKind::GitLab),
            ["artifacts.zip", "key.pem", "shared"]
        );
    }

    fn show_every_row(files: &mut FilesTab) {
        let inputs = ViewInputs {
            kind: BackendKind::GitLab,
            is_group: false,
            query: "",
            enabled_columns: None,
            column_order: None,
            column_filters: None,
            column_exclusions: None,
            sort: None,
        };
        files.secure_files.refresh(inputs);
        files.artifacts.refresh(inputs);
    }

    #[test]
    fn an_artifact_cannot_be_queued_without_a_pipeline() {
        let mut files = FilesTab::default();
        files.set_artifacts(PipelineArtifacts {
            pipeline: None,
            artifacts: vec![artifact(1, "build")],
        });
        show_every_row(&mut files);

        assert_eq!(files.highlighted_request(), None);
    }

    #[test]
    fn the_highlighted_row_of_the_focused_section_is_what_gets_queued() {
        let mut files = FilesTab::default();
        files.set_secure_files(vec![secure_file(7, "key.pem")]);
        files.set_artifacts(PipelineArtifacts {
            pipeline: Some(pipeline()),
            artifacts: vec![artifact(1, "build")],
        });
        show_every_row(&mut files);

        assert_eq!(files.highlighted_request(), Some(artifact_request(1)));
        files.switch_section(true);
        assert_eq!(files.highlighted_request(), Some(secure_request(7)));
    }
}
