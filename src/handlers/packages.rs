//! Packages tab actions: opening a package's versions, copying an install
//! command, deleting a version and downloading a generic version's files.
//!
//! Opening a generic package lists the files of the versions drawn under it
//! (`request_missing_files`, one `PackageFilesFetched` per version), and
//! every refresh and every open asks again for what is still missing. A
//! download runs as one task that reports through `Event::PackageDownload`,
//! and only one runs at a time. Delete goes through the confirmation dialog
//! (`confirm_delete_version`) like every destructive action.

use std::path::Path;

use tokio::sync::mpsc::UnboundedSender;

use crate::app::{App, ConfirmAction, SubmitDialog};
use crate::backend::Capabilities;
use crate::domain::client::GitlabClient;
use crate::domain::packages::{self, FilesStatus, Package, PackageFile, PackageVersion};
use crate::effect::Effects;
use crate::event::{CommandOutcome, Event, PackageDownloadEvent};
use crate::keybinding::KeyPress;
use crate::keymap::Action;
use crate::package_download::PackageDownloadStatus;
use crate::tab::Tab;
use crate::ui::list_tab::packages::SelectedLine;

pub fn handle_tab_key(
    app: &mut App,
    key_event: &KeyPress,
    tx: &UnboundedSender<Event>,
    fx: &mut Effects,
) -> bool {
    let keys = &app.config.keybindings;
    if keys.matches(Action::PackagesCycleType, key_event) {
        app.cycle_package_type_filter();
    } else if keys.matches(Action::PackagesToggleVersions, key_event) {
        toggle_versions(app, tx, fx);
    } else if keys.matches(Action::PackagesCopyInstallCommand, key_event) {
        copy_install_command(app);
    } else if keys.matches(Action::PackagesDownload, key_event) {
        download(app, tx, fx);
    } else {
        return false;
    }
    true
}

fn copy_install_command(app: &mut App) {
    let command = match app.selected_install_command() {
        Ok(command) => command,
        Err(error) => {
            app.show_error(format!("Failed to copy the install command: {error}"));
            return;
        }
    };
    match app.copy_to_clipboard(command.clone()) {
        Ok(()) => app.show_notice(format!("Copied: {command}")),
        Err(error) => app.show_error(format!("Failed to copy `{command}`: {error}")),
    }
}

fn toggle_versions(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    match app.packages.selected_line() {
        None => return,
        Some(SelectedLine::MoreVersions(_)) => app.packages.show_every_version(),
        Some(SelectedLine::Package(_) | SelectedLine::Version { .. }) => {
            app.packages.toggle_expanded();
        }
    }
    request_missing_files(app, tx, fx);
}

/// Lists the files of the generic versions drawn under open packages that
/// have none listed yet.
pub fn request_missing_files(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let project = app.scope.as_str().to_string();
    for request in app.packages.take_files_requests() {
        let client = client.clone().muted();
        let project = project.clone();
        let tx = app.scoped_sender(tx.clone());
        let listing = fx.spawn_cancellable(async move {
            let mut failure = None;
            for (position, package_id) in request.package_ids.into_iter().enumerate() {
                if position > 0 {
                    crate::backend::rate_limit::pace_bulk_operation().await;
                }
                let files = packages::list_package_files(&client, &project, package_id)
                    .await
                    .map_err(|error| error.to_string());
                if let Err(error) = &files {
                    failure.get_or_insert(error.clone());
                }
                let _ = tx.send(Event::PackageFilesFetched {
                    package: request.package.clone(),
                    generation: request.generation,
                    files: vec![(package_id, files)],
                });
            }
            if let Some(error) = failure {
                let _ = tx.send(Event::CommandCompleted(
                    Tab::Packages,
                    Err(format!("Failed to list package files: {error}")),
                ));
            }
        });
        app.packages.track_files_listing(listing);
    }
}

/// What a download saves.
#[derive(Debug, PartialEq, Eq)]
pub struct DownloadPlan {
    package: Package,
    version: PackageVersion,
    /// The one file the cursor is on, `None` for every file of the version.
    only_file: Option<PackageFile>,
}

/// What `D` downloads for the Packages cursor, or why it cannot.
fn plan_download(app: &App) -> Result<DownloadPlan, String> {
    let keys = &app.config.keybindings;
    let copy_hint = format!(
        "copy the install command with `{}` instead",
        keys.display(Action::PackagesCopyInstallCommand)
    );
    if !app.capabilities().contains(Capabilities::DOWNLOAD_PACKAGES) {
        return Err(format!(
            "GitHub's package API has no file download, {copy_hint}"
        ));
    }
    let line = app
        .packages
        .selected_line()
        .ok_or_else(|| "no package selected".to_string())?;
    let package = line.package();
    if !package.is_generic() {
        return Err(format!("glab downloads generic packages only, {copy_hint}"));
    }
    let (version, only_file) = match line {
        SelectedLine::Version { version, file, .. } => (version, file),
        SelectedLine::Package(_) => (
            package
                .latest_version()
                .ok_or_else(|| format!("{} has no versions", package.name))?,
            None,
        ),
        SelectedLine::MoreVersions(_) => {
            return Err("select the version to download".to_string());
        }
    };
    Ok(DownloadPlan {
        package: package.clone(),
        version: version.clone(),
        only_file: only_file.cloned(),
    })
}

fn download(app: &mut App, tx: &UnboundedSender<Event>, fx: &mut Effects) {
    if app.package_download.is_some() {
        app.show_error("A package download is still running".to_string());
        return;
    }
    let plan = match plan_download(app) {
        Ok(plan) => plan,
        Err(reason) => {
            app.show_error(reason);
            return;
        }
    };
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    // Taken now: switching repositories moves the working directory, and
    // every file of the download belongs where it started.
    let destination = match std::env::current_dir() {
        Ok(directory) => directory,
        Err(error) => {
            app.show_error(format!("Failed to read the working directory: {error}"));
            return;
        }
    };
    app.package_download = Some(PackageDownloadStatus::new(
        format!("{} {}", plan.package.name, plan.version.name),
        destination.clone(),
    ));
    let project = app.scope.as_str().to_string();
    let tx = tx.clone();
    fx.spawn(async move {
        let finished = run_download(&client, &project, plan, &destination, &tx).await;
        let _ = tx.send(Event::PackageDownload(PackageDownloadEvent::Finished(
            finished,
        )));
    });
}

/// Saves the planned files one after the other in `destination` and names
/// the ones it saved. Files shown but not listed since the last refresh are
/// listed again first, since a version can have gained files meanwhile.
async fn run_download(
    client: &GitlabClient,
    project: &str,
    plan: DownloadPlan,
    destination: &Path,
    tx: &UnboundedSender<Event>,
) -> Result<Vec<String>, String> {
    let files = match (&plan.only_file, plan.version.files_status) {
        (Some(file), _) => vec![file.clone()],
        (None, FilesStatus::Listed) => plan.version.files.clone(),
        (None, FilesStatus::Unlisted | FilesStatus::Failed) => {
            let package_id = plan
                .version
                .id
                .ok_or_else(|| format!("{} has no package id", plan.version.name))?;
            packages::list_package_files(client, project, package_id)
                .await
                .map_err(|error| format!("Failed to list package files: {error}"))?
        }
    };
    if files.is_empty() {
        return Err(format!(
            "{} {} has no files to download",
            plan.package.name, plan.version.name
        ));
    }
    let _ = tx.send(Event::PackageDownload(PackageDownloadEvent::Listed {
        total: files.len(),
    }));
    let mut saved = Vec::new();
    for (position, file) in files.iter().enumerate() {
        let _ = tx.send(Event::PackageDownload(PackageDownloadEvent::Saving {
            index: position + 1,
            name: file.name.clone(),
        }));
        packages::download_package_file(
            client,
            project,
            &plan.package,
            &plan.version,
            file,
            destination,
        )
        .await
        .map_err(|error| {
            let failure = format!("Failed to download {}: {error}", file.name);
            if saved.is_empty() {
                failure
            } else {
                format!("{failure} (already saved: {})", saved.join(", "))
            }
        })?;
        saved.push(file.name.clone());
    }
    Ok(saved)
}

/// Opens the confirmation for deleting the version the cursor is on.
pub fn confirm_delete_version(app: &mut App) {
    let selected = match app.packages.selected_line() {
        None => return,
        Some(SelectedLine::Version {
            package, version, ..
        }) => (package.clone(), version.clone()),
        Some(SelectedLine::Package(_) | SelectedLine::MoreVersions(_)) => {
            app.show_error(format!(
                "Open the package with `{}` and select the version to delete",
                app.config
                    .keybindings
                    .display(Action::PackagesToggleVersions)
            ));
            return;
        }
    };
    let (package, version) = selected;
    app.open_submit_dialog(SubmitDialog::build(
        ConfirmAction::DeletePackageVersion {
            package: Box::new(package),
            version: Box::new(version),
        },
        app,
    ));
}

/// Deletes `version` once the dialog is confirmed, then refetches the tab.
pub fn spawn_delete_version(
    app: &mut App,
    tx: UnboundedSender<Event>,
    fx: &mut Effects,
    project: String,
    package: Package,
    version: PackageVersion,
) {
    let Some(client) = app.gitlab_client.clone() else {
        return;
    };
    let tx = app.scoped_sender(tx);
    fx.spawn(async move {
        let result = packages::delete_package_version(&client, &project, &package, &version).await;
        let _ = tx.send(Event::CommandCompleted(
            Tab::Packages,
            result
                .map_err(|error| {
                    format!(
                        "Failed to delete {} {}: {error}",
                        package.name, version.name
                    )
                })
                .map(|()| CommandOutcome::Mutated),
        ));
    });
}

/// Applies a step of the running download, and its outcome once it ends.
pub fn apply_download_event(app: &mut App, event: PackageDownloadEvent) {
    match event {
        PackageDownloadEvent::Finished(Ok(saved)) => {
            let Some(status) = app.package_download.take() else {
                return;
            };
            app.show_notice(format!(
                "Downloaded {} to {}",
                saved.join(", "),
                status.destination().display()
            ));
        }
        PackageDownloadEvent::Finished(Err(error)) => {
            app.package_download = None;
            app.show_cli_error(error);
        }
        step => {
            if let Some(status) = app.package_download.as_mut() {
                status.apply(&step);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::packages::{PackageKind, PackageSource};
    use crate::handlers::tabs::tests::{dispatch, key};
    use crate::notice::Notice;
    use crossterm::event::KeyCode;

    fn generic_package(name: &str) -> Package {
        let versions = ["0.9.3", "0.9.2"]
            .iter()
            .enumerate()
            .map(|(id, version)| PackageVersion {
                id: Some(id as u64 + 1),
                name: (*version).to_string(),
                created_at: "2026-11-01T10:00:00Z".to_string(),
                files: vec![PackageFile {
                    id: id as u64 + 10,
                    name: format!("{name}-{version}.tgz"),
                    size_bytes: 100,
                }],
                files_status: FilesStatus::Listed,
            })
            .collect();
        Package {
            kind: PackageKind::Generic,
            name: name.to_string(),
            source: PackageSource::GitLabRegistry,
            versions,
            version_count: 2,
            may_have_older_versions: false,
            updated_at: "2026-11-20T10:00:00Z".to_string(),
            location: None,
            web_url: None,
        }
    }

    fn app_with(packages: Vec<Package>) -> App {
        let mut app = App::default();
        app.active_tab = Tab::Packages;
        app.packages.set_items(packages);
        app.sync_list_views();
        app
    }

    #[tokio::test]
    async fn enter_opens_the_versions_and_j_walks_into_them() {
        let mut app = app_with(vec![generic_package("glab-tui")]);

        dispatch(&mut app, &key(KeyCode::Enter));
        dispatch(&mut app, &key(KeyCode::Char('j')));

        let Some(SelectedLine::Version { version, file, .. }) = app.packages.selected_line() else {
            panic!("the cursor is not on a version line");
        };
        assert_eq!(version.name, "0.9.3");
        assert_eq!(file.map(|f| f.name.as_str()), Some("glab-tui-0.9.3.tgz"));
    }

    #[tokio::test]
    async fn enter_on_a_version_line_closes_the_package_again() {
        let mut app = app_with(vec![generic_package("glab-tui")]);
        dispatch(&mut app, &key(KeyCode::Enter));
        dispatch(&mut app, &key(KeyCode::Char('j')));

        dispatch(&mut app, &key(KeyCode::Enter));

        assert!(matches!(
            app.packages.selected_line(),
            Some(SelectedLine::Package(_))
        ));
        dispatch(&mut app, &key(KeyCode::Char('j')));
        assert!(matches!(
            app.packages.selected_line(),
            Some(SelectedLine::Package(_))
        ));
    }

    #[tokio::test]
    async fn delete_key_asks_for_a_version_when_the_cursor_is_on_the_package() {
        let mut app = app_with(vec![generic_package("glab-tui")]);

        dispatch(&mut app, &key(KeyCode::Char('d')));

        assert!(app.submit_dialog().is_none());
        assert_eq!(
            app.toast_notice().map(Notice::text),
            Some("Open the package with `Enter` and select the version to delete")
        );
    }

    #[tokio::test]
    async fn delete_key_confirms_deleting_the_selected_version() {
        let mut app = app_with(vec![generic_package("glab-tui")]);
        dispatch(&mut app, &key(KeyCode::Enter));
        dispatch(&mut app, &key(KeyCode::Char('j')));
        dispatch(&mut app, &key(KeyCode::Char('j')));

        dispatch(&mut app, &key(KeyCode::Char('d')));

        let dialog = app.submit_dialog().expect("a confirmation opens");
        let ConfirmAction::DeletePackageVersion { package, version } = &dialog.action else {
            panic!("expected a version delete, got {:?}", dialog.action);
        };
        assert_eq!(
            (package.name.as_str(), version.name.as_str()),
            ("glab-tui", "0.9.2")
        );
        assert!(dialog.is_on_cancel());
    }

    #[tokio::test]
    async fn install_command_of_a_file_line_downloads_that_file() {
        let mut app = app_with(vec![generic_package("glab-tui")]);
        dispatch(&mut app, &key(KeyCode::Enter));
        dispatch(&mut app, &key(KeyCode::Char('j')));
        dispatch(&mut app, &key(KeyCode::Char('j')));

        assert_eq!(
            app.selected_install_command().expect("generic installs"),
            "glab packages download --name glab-tui --version 0.9.2 \
             --filename glab-tui-0.9.2.tgz"
        );
    }

    #[tokio::test]
    async fn install_command_of_a_generic_package_without_listed_files_asks_for_a_file() {
        let mut package = generic_package("glab-tui");
        for version in &mut package.versions {
            version.files.clear();
            version.files_status = FilesStatus::Unlisted;
        }
        let app = app_with(vec![package]);

        assert_eq!(
            app.selected_install_command()
                .expect_err("no file to download")
                .to_string(),
            "no file of glab-tui 0.9.3 is listed: open the package and select a file"
        );
    }

    #[test]
    fn packages_list_in_a_repository_of_either_host_and_download_from_gitlab_only() {
        use crate::backend::BackendKind;
        use crate::scope::Scope;
        let repository = Scope::Repository("acme/widgets".to_string());
        let group = Scope::Group("acme".to_string());

        assert!(
            BackendKind::GitLab
                .capabilities(&repository)
                .contains(Capabilities::LIST_PACKAGES | Capabilities::DOWNLOAD_PACKAGES)
        );
        let github = BackendKind::GitHub.capabilities(&repository);
        assert!(github.contains(Capabilities::LIST_PACKAGES));
        assert!(!github.contains(Capabilities::DOWNLOAD_PACKAGES));
        for kind in [BackendKind::GitLab, BackendKind::GitHub] {
            assert!(
                !kind
                    .capabilities(&group)
                    .contains(Capabilities::LIST_PACKAGES)
            );
        }
    }

    #[tokio::test]
    async fn download_plan_of_a_package_row_is_every_file_of_its_latest_version() {
        let app = app_with(vec![generic_package("glab-tui")]);

        let plan = plan_download(&app).expect("a generic package downloads");

        assert_eq!(plan.version.name, "0.9.3");
        assert_eq!(plan.only_file, None);
    }

    #[tokio::test]
    async fn download_plan_of_a_file_line_is_that_file_only() {
        let mut app = app_with(vec![generic_package("glab-tui")]);
        dispatch(&mut app, &key(KeyCode::Enter));
        dispatch(&mut app, &key(KeyCode::Char('j')));
        dispatch(&mut app, &key(KeyCode::Char('j')));

        let plan = plan_download(&app).expect("a generic file downloads");

        assert_eq!(plan.version.name, "0.9.2");
        assert_eq!(
            plan.only_file.map(|file| file.name),
            Some("glab-tui-0.9.2.tgz".to_string())
        );
    }

    #[tokio::test]
    async fn download_refuses_a_package_glab_cannot_download() {
        let mut package = generic_package("tool");
        package.kind = PackageKind::Npm;
        let app = app_with(vec![package]);

        assert_eq!(
            plan_download(&app),
            Err(
                "glab downloads generic packages only, copy the install command with `y` \
                 instead"
                    .to_string()
            )
        );
    }

    #[tokio::test]
    async fn finished_download_reports_what_it_saved_where_and_clears_the_status() {
        let mut app = App::default();
        app.package_download = Some(PackageDownloadStatus::new(
            "glab-tui 0.9.3".to_string(),
            "/work/acme".into(),
        ));

        apply_download_event(
            &mut app,
            PackageDownloadEvent::Finished(Ok(vec!["a.tgz".to_string(), "b.tgz".to_string()])),
        );

        assert_eq!(app.package_download, None);
        assert_eq!(
            app.header_notice().map(Notice::text),
            Some("Downloaded a.tgz, b.tgz to /work/acme")
        );
    }

    #[tokio::test]
    async fn failed_download_clears_the_status_and_raises_the_error() {
        let mut app = App::default();
        app.package_download = Some(PackageDownloadStatus::new(
            "glab-tui 0.9.3".to_string(),
            "/work/acme".into(),
        ));

        apply_download_event(
            &mut app,
            PackageDownloadEvent::Finished(Err("Failed to download a.tgz: boom".to_string())),
        );

        assert_eq!(app.package_download, None);
        assert_eq!(
            app.toast_notice().map(Notice::text),
            Some("Failed to download a.tgz: boom")
        );
    }
}
