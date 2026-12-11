//! Keys and background results of the Files tab. The state they act on is
//! `files_tab::FilesTab`, whose module doc says how its pieces fit.
//!
//! * `download` queues the highlighted row (`DownloadQueue::enqueue`) and
//!   `start_next_download` runs the oldest queued one, one at a time. Each
//!   download is a task reporting `Event::FileDownloadFinished` through the
//!   scoped sender, which `apply_download_finished` settles before it starts
//!   the next queued download. The directory a download writes into is read
//!   when it starts and handed to the backend as an absolute path, so a
//!   repository switch while the CLI waits for a rate-limit slot does not
//!   move the file into the new checkout.
//! * `keep_artifact` (GitLab) clears the expiry of one artifact through
//!   `Event::ArtifactKept`.
//! * `pick_pipeline` refetches only the artifacts, for the chosen pipeline.
//!   The pick lives in `FilesTab::picked_pipeline`, so a refresh keeps it.

use chrono::Utc;
use ratatui::widgets::ListState;
use tokio::sync::mpsc::UnboundedSender;

use crate::app::{App, Selector, SelectorPurpose};
use crate::domain::files::{
    DownloadRequest, DownloadTarget, Expiry, PipelineArtifacts, SecureFile,
};
use crate::domain::pipelines::Pipeline;
use crate::effect::Effects;
use crate::event::Event;
use crate::keybinding::KeyPress;
use crate::keymap::Action;
use crate::tab::Tab;

/// Takes the Files tab's keys. False for a key the tab does not act on.
pub fn handle_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    if app.offers(Action::FilesSwitchSection)
        && app
            .config
            .keybindings
            .matches(Action::FilesSwitchSection, key_event)
    {
        let has_secure_files = app
            .capabilities()
            .contains(crate::backend::Capabilities::SECURE_FILES);
        app.files.switch_section(has_secure_files);
    } else if app
        .config
        .keybindings
        .matches(Action::FilesDownload, key_event)
    {
        queue_download(app, tx, fx);
    } else if app.offers(Action::FilesKeepArtifact)
        && app
            .config
            .keybindings
            .matches(Action::FilesKeepArtifact, key_event)
    {
        keep_artifact(app, tx, fx);
    } else if app
        .config
        .keybindings
        .matches(Action::FilesPickPipeline, key_event)
    {
        open_pipeline_picker(app, tx, fx);
    } else {
        return false;
    }
    true
}

/// A click on a table row of the Files tab focuses that table and moves its
/// cursor there. False when the click hit no drawn row, which leaves the
/// focus alone so the keys keep acting on the row the user sees highlighted.
pub fn handle_click(app: &mut App, column: u16, row: u16) -> bool {
    let Some((section, row_index)) = app.files.layout.row_at(column, row) else {
        return false;
    };
    app.sync_list_views();
    if !app.files.list_mut(section).select_visible_row(row_index) {
        return false;
    }
    app.files.focus = section;
    true
}

fn queue_download(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(request) = app.files.highlighted_request() else {
        app.show_notice("Nothing to download here");
        return;
    };
    let name = request.name().to_string();
    if let DownloadRequest::Artifact { artifact, .. } = &request
        && artifact.expiry(Utc::now()) == Expiry::Expired
    {
        app.show_error(format!(
            "{name} has expired and can no longer be downloaded"
        ));
        return;
    }
    if !app.files.downloads.enqueue(request) {
        app.show_notice(format!("{name} is already queued"));
        return;
    }
    app.files.mark_rows();
    start_next_download(app, tx, fx);
}

/// Starts the oldest queued download unless one is running.
fn start_next_download(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let Some(request) = app.files.downloads.start_next() else {
        return;
    };
    app.files.mark_rows();
    let dir = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(error) => {
            let name = request.name().to_string();
            let reason = format!("cannot read the current directory: {error}");
            apply_download_finished(app, request.target(), &name, Err(reason), tx, fx);
            return;
        }
    };
    let project = app.scope.as_str().to_string();
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result = crate::domain::files::download(&client, &project, &request, &dir).await;
        let _ = tx.send(Event::FileDownloadFinished {
            target: request.target(),
            name: request.name().to_string(),
            result: result.map_err(|e| e.to_string()),
        });
    });
}

/// Settles a finished download on its row and starts the next queued one.
pub fn apply_download_finished(
    app: &mut App,
    target: DownloadTarget,
    name: &str,
    result: Result<(), String>,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    app.files.downloads.finish(target, result.is_ok());
    app.files.mark_rows();
    match result {
        Ok(()) => app.show_notice(format!("Downloaded {name}")),
        Err(error) => app.show_cli_error(format!("Download of {name} failed: {error}")),
    }
    start_next_download(app, tx, fx);
}

fn keep_artifact(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(artifact) = app.files.highlighted_artifact().cloned() else {
        app.show_notice("Select an artifact to keep");
        return;
    };
    if artifact.expiry(Utc::now()) == Expiry::Never {
        app.show_notice(format!("{} does not expire", artifact.name));
        return;
    }
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let project = app.scope.as_str().to_string();
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let result = crate::domain::files::keep_artifact(&client, &project, &artifact).await;
        let _ = tx.send(Event::ArtifactKept {
            id: artifact.id,
            name: artifact.name,
            result: result.map_err(|e| e.to_string()),
        });
    });
}

pub fn apply_artifact_kept(app: &mut App, id: u64, name: &str, result: Result<(), String>) {
    match result {
        Ok(()) => {
            app.files
                .artifacts
                .update(&id, |row| row.artifact.expires_at = None);
            app.show_notice(format!("Keeping {name} past its expiry"));
        }
        Err(error) => app.show_cli_error(format!("Could not keep {name}: {error}")),
    }
}

/// The selector entry of a pipeline: `#8812 — main (success)`.
fn pipeline_choice(pipeline: &Pipeline) -> String {
    format!(
        "#{} — {} ({})",
        pipeline.id(),
        pipeline.ref_branch(),
        pipeline.status()
    )
}

/// The pipeline id a `pipeline_choice` names.
pub fn pipeline_choice_id(choice: &str) -> Option<u64> {
    choice
        .strip_prefix('#')?
        .split(" — ")
        .next()?
        .parse::<u64>()
        .ok()
}

/// Opens the pipeline selector: the project's root pipelines (the saved
/// root list while the Pipelines tab is descended into a pipeline), or
/// when it holds none, the project's pipelines fetched for it.
fn open_pipeline_picker(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let items: Vec<String> = app.root_pipelines().iter().map(pipeline_choice).collect();
    let shown_id = app.files.pipeline.as_ref().map(|pipeline| pipeline.id);
    let cursor_idx = shown_id
        .and_then(|id| {
            items
                .iter()
                .position(|item| pipeline_choice_id(item) == Some(id))
        })
        .unwrap_or(0);
    let client = app.gitlab_client.clone();
    let is_loading = items.is_empty() && client.is_some();
    let request = is_loading.then(|| app.next_request_tag());
    let mut state = ListState::default();
    state.select(Some(cursor_idx));
    app.open_selector(Selector {
        title: " Pick Pipeline ".to_string(),
        all_items: items,
        selected_items: Default::default(),
        cursor_idx,
        search_query: String::new(),
        is_filtering: false,
        is_loading,
        entity_iid: 0,
        entity_type: String::new(),
        purpose: SelectorPurpose::ArtifactPipeline,
        multi_select: false,
        state,
        request,
    });
    let (Some(client), Some(request)) = (client, request) else {
        return;
    };
    let scope = app.scope.clone();
    let tx = app.scoped_sender(tx.clone());
    fx.spawn(async move {
        let items = crate::domain::pipelines::list_pipelines(&client.muted(), &scope)
            .await
            .map(|pipelines| pipelines.iter().map(pipeline_choice).collect())
            .map_err(|e| e.to_string());
        let _ = tx.send(Event::SelectorItemsFetched { request, items });
    });
}

/// Lists the artifacts of the chosen pipeline, which later refreshes keep.
/// While the tab's own initial fetch is still in flight, that fetch is
/// superseded and its secure files would be dropped with it, so this also
/// refetches them instead of leaving the section empty for the session.
/// It refetches them too while their last fetch failed: an artifacts-only
/// reply succeeds the tab's fetch, which ends the retry of that failure.
pub fn pick_pipeline(
    app: &mut App,
    pipeline_id: u64,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) {
    app.files.picked_pipeline = Some(pipeline_id);
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let refetch_secure_files =
        app.tab_fetches.is_loading(Tab::Files) || app.files.secure_files_error.is_some();
    let scope = app.scope.clone();
    let project = scope.as_str().to_string();
    let tx = app.start_tab_fetch(Tab::Files, tx.clone());
    if refetch_secure_files {
        fx.spawn(crate::fetch::refresh_files(
            client,
            scope,
            Some(pipeline_id),
            tx,
        ));
    } else {
        fx.spawn(async move {
            let artifacts =
                crate::fetch::fetch_pipeline_artifacts(&client, &project, Some(pipeline_id)).await;
            let _ = tx.send(Event::FilesFetched {
                secure_files: None,
                artifacts,
            });
        });
    }
}

/// Applies a refresh of the Files tab. A section that failed keeps its old
/// rows and shows the failure only while it has none.
pub fn apply_fetched(
    app: &mut App,
    secure_files: Option<Result<Vec<SecureFile>, String>>,
    artifacts: Result<PipelineArtifacts, String>,
) {
    let mut failed = None;
    match secure_files {
        Some(Ok(files)) => app.files.set_secure_files(files),
        Some(Err(error)) => {
            failed = Some(error.clone());
            app.files.secure_files_error = Some(error);
        }
        None => {}
    }
    match artifacts {
        Ok(listed) => app.files.set_artifacts(listed),
        Err(error) => {
            failed = Some(error.clone());
            app.files.artifacts_error = Some(error);
        }
    }
    match failed {
        None => app.tab_fetches.succeed(Tab::Files),
        Some(_) if app.files.has_rows() => {
            app.tab_fetches
                .fail(Tab::Files, crate::tab_fetches::Kept::Rows, app.last_tick)
        }
        Some(reason) => app.tab_fetches.fail(
            Tab::Files,
            crate::tab_fetches::Kept::Nothing { reason },
            app.last_tick,
        ),
    }
    app.update_filter_selection();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::files::{Artifact, ArtifactPipeline, DownloadState};
    use crate::files_tab::{FilesLayout, FilesSection};
    use crate::keybinding::binding_key_event;

    fn press(binding: &str) -> KeyPress {
        KeyPress::Key(binding_key_event(binding).expect("bindable key"))
    }

    fn app_on_files_tab() -> App {
        let mut app = App::default();
        app.gitlab_client = Some(crate::domain::client::GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        });
        app.active_tab = Tab::Files;
        app.scope = crate::scope::Scope::Repository("group/project".to_string());
        app
    }

    fn secure_file(id: u64, name: &str) -> SecureFile {
        serde_json::from_value(serde_json::json!({"id": id, "name": name}))
            .expect("secure file fixture")
    }

    fn pipeline() -> ArtifactPipeline {
        ArtifactPipeline {
            id: 8812,
            ref_name: "main".to_string(),
            created_at: None,
        }
    }

    fn artifact(id: u64, expires_at: Option<&str>) -> Artifact {
        Artifact {
            id,
            job_name: format!("job-{id}"),
            name: format!("artifact-{id}.zip"),
            size_bytes: 10,
            expires_at: expires_at.map(str::to_string),
            is_expired: false,
        }
    }

    fn app_with_two_secure_files() -> App {
        let mut app = app_on_files_tab();
        app.files
            .set_secure_files(vec![secure_file(1, "a.pem"), secure_file(2, "b.pem")]);
        app.files.switch_section(true);
        app.sync_list_views();
        app
    }

    #[test]
    fn downloading_a_row_runs_it_and_marks_the_row() {
        let mut app = app_with_two_secure_files();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        assert!(handle_key(&mut app, &press("d"), &tx, &mut fx));

        assert_eq!(fx.into_vec().len(), 1);
        let marks: Vec<Option<DownloadState>> = app
            .files
            .secure_files
            .items()
            .iter()
            .map(|row| row.download)
            .collect();
        assert_eq!(marks, [Some(DownloadState::Downloading { frame: 0 }), None]);
    }

    #[test]
    fn a_second_download_waits_until_the_first_finishes() {
        let mut app = app_with_two_secure_files();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();
        handle_key(&mut app, &press("d"), &tx, &mut fx);
        app.files.focused_list_mut().next();
        handle_key(&mut app, &press("d"), &tx, &mut fx);
        assert_eq!(fx.into_vec().len(), 1, "only the first download runs");
        assert_eq!(
            app.files.secure_files.items()[1].download,
            Some(DownloadState::Queued)
        );

        let mut fx = Effects::default();
        apply_download_finished(
            &mut app,
            DownloadTarget::SecureFile(1),
            "a.pem",
            Ok(()),
            &tx,
            &mut fx,
        );

        assert_eq!(fx.into_vec().len(), 1, "the queued download starts");
        let marks: Vec<Option<DownloadState>> = app
            .files
            .secure_files
            .items()
            .iter()
            .map(|row| row.download)
            .collect();
        assert_eq!(
            marks,
            [
                Some(DownloadState::Done),
                Some(DownloadState::Downloading { frame: 0 })
            ]
        );
    }

    #[test]
    fn a_failed_download_marks_its_row_failed_and_starts_the_next() {
        let mut app = app_with_two_secure_files();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();
        handle_key(&mut app, &press("d"), &tx, &mut fx);
        app.files.focused_list_mut().next();
        handle_key(&mut app, &press("d"), &tx, &mut fx);

        let mut fx = Effects::default();
        apply_download_finished(
            &mut app,
            DownloadTarget::SecureFile(1),
            "a.pem",
            Err("glab command failed".to_string()),
            &tx,
            &mut fx,
        );

        assert_eq!(
            app.files.secure_files.items()[0].download,
            Some(DownloadState::Failed)
        );
        assert_eq!(fx.into_vec().len(), 1);
    }

    #[test]
    fn an_expired_artifact_is_not_queued() {
        let mut app = app_on_files_tab();
        app.files.set_artifacts(PipelineArtifacts {
            pipeline: Some(pipeline()),
            artifacts: vec![artifact(1, Some("2020-01-01T00:00:00Z"))],
        });
        app.sync_list_views();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        handle_key(&mut app, &press("d"), &tx, &mut fx);

        assert!(fx.into_vec().is_empty());
        assert_eq!(app.files.artifacts.items()[0].download, None);
    }

    #[test]
    fn a_click_moves_the_focus_only_onto_a_drawn_row() {
        let mut app = app_with_two_secure_files();
        app.files.set_artifacts(PipelineArtifacts {
            pipeline: Some(pipeline()),
            artifacts: vec![artifact(1, None)],
        });
        app.sync_list_views();
        app.files.layout = FilesLayout {
            secure_files: ratatui::layout::Rect::new(0, 2, 40, 4),
            artifacts: ratatui::layout::Rect::new(0, 8, 40, 10),
        };

        assert!(
            !handle_click(&mut app, 5, 14),
            "blank space below the artifact"
        );
        assert_eq!(app.files.focus, FilesSection::SecureFiles);
        assert_eq!(
            app.files
                .highlighted_request()
                .map(|request| request.name().to_string()),
            Some("a.pem".to_string())
        );

        assert!(handle_click(&mut app, 5, 9), "the artifact's row");
        assert_eq!(app.files.focus, FilesSection::Artifacts);
    }

    #[test]
    fn keeping_an_artifact_that_never_expires_asks_the_host_nothing() {
        let mut app = app_on_files_tab();
        app.files.set_artifacts(PipelineArtifacts {
            pipeline: Some(pipeline()),
            artifacts: vec![artifact(1, None)],
        });
        app.sync_list_views();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        handle_key(&mut app, &press("K"), &tx, &mut fx);

        assert!(fx.into_vec().is_empty());
    }

    #[test]
    fn keeping_an_expiring_artifact_asks_the_host() {
        let mut app = app_on_files_tab();
        app.files.set_artifacts(PipelineArtifacts {
            pipeline: Some(pipeline()),
            artifacts: vec![artifact(1, Some("2099-01-01T00:00:00Z"))],
        });
        app.sync_list_views();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();

        handle_key(&mut app, &press("K"), &tx, &mut fx);

        assert_eq!(fx.into_vec().len(), 1);
    }

    #[test]
    fn a_kept_artifact_loses_its_expiry() {
        let mut app = app_on_files_tab();
        app.files.set_artifacts(PipelineArtifacts {
            pipeline: Some(pipeline()),
            artifacts: vec![artifact(1, Some("2099-01-01T00:00:00Z"))],
        });

        apply_artifact_kept(&mut app, 1, "artifact-1.zip", Ok(()));

        assert_eq!(app.files.artifacts.items()[0].artifact.expires_at, None);
    }

    #[test]
    fn an_artifact_whose_keep_failed_keeps_its_expiry() {
        let mut app = app_on_files_tab();
        app.files.set_artifacts(PipelineArtifacts {
            pipeline: Some(pipeline()),
            artifacts: vec![artifact(1, Some("2099-01-01T00:00:00Z"))],
        });

        apply_artifact_kept(&mut app, 1, "artifact-1.zip", Err("403".to_string()));

        assert_eq!(
            app.files.artifacts.items()[0]
                .artifact
                .expires_at
                .as_deref(),
            Some("2099-01-01T00:00:00Z")
        );
    }

    #[test]
    fn the_section_key_moves_the_focus_between_the_tables() {
        let mut app = app_with_two_secure_files();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut fx = Effects::default();
        assert_eq!(app.files.focus, FilesSection::SecureFiles);

        handle_key(&mut app, &press("J"), &tx, &mut fx);

        assert_eq!(app.files.focus, FilesSection::Artifacts);
    }

    #[test]
    fn pipeline_choices_round_trip_to_their_id() {
        assert_eq!(pipeline_choice_id("#8812 — main (success)"), Some(8812));
        assert_eq!(pipeline_choice_id("8812 — main"), None);
        assert_eq!(pipeline_choice_id("#abc — main"), None);
    }

    #[test]
    fn a_refresh_lists_both_tables_and_ends_the_loading_mark() {
        let mut app = app_on_files_tab();
        app.start_loading_tab(Tab::Files);

        apply_fetched(
            &mut app,
            Some(Ok(vec![secure_file(1, "a.pem")])),
            Ok(PipelineArtifacts {
                pipeline: Some(pipeline()),
                artifacts: vec![artifact(1, None), artifact(2, None)],
            }),
        );

        assert_eq!(app.files.secure_files.items().len(), 1);
        assert_eq!(app.files.artifacts.items().len(), 2);
        assert_eq!(app.files.pipeline, Some(pipeline()));
        assert!(!app.tab_fetches.is_loading(Tab::Files));
        assert!(app.tab_fetches.is_refreshed(Tab::Files));
    }

    #[test]
    fn a_pipeline_pick_keeps_the_secure_files_it_did_not_refetch() {
        let mut app = app_on_files_tab();
        app.files.set_secure_files(vec![secure_file(1, "a.pem")]);

        apply_fetched(
            &mut app,
            None,
            Ok(PipelineArtifacts {
                pipeline: Some(pipeline()),
                artifacts: vec![artifact(1, None)],
            }),
        );

        assert_eq!(app.files.secure_files.items().len(), 1);
        assert_eq!(app.files.artifacts.items().len(), 1);
    }

    #[test]
    fn a_refresh_that_failed_over_listed_rows_keeps_them_and_flags_the_tab() {
        let mut app = app_on_files_tab();
        app.files.set_artifacts(PipelineArtifacts {
            pipeline: Some(pipeline()),
            artifacts: vec![artifact(1, None)],
        });

        apply_fetched(&mut app, None, Err("boom".to_string()));

        assert_eq!(app.files.artifacts.items().len(), 1);
        assert_eq!(app.files.artifacts_error.as_deref(), Some("boom"));
        assert_eq!(
            app.tab_fetches.stale(Tab::Files),
            Some(crate::app::StaleData::RefreshFailed)
        );
    }
}
