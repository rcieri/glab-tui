//! The package download the header bar reports.
//!
//! `App::package_download` holds one `PackageDownloadStatus` while a download
//! runs, and only one runs at a time. `glab packages download` saves a file
//! with no progress of its own, so the bar counts files: `Event::PackageDownload`
//! steps the status as the task lists the files (`Listed`) and starts each one
//! (`Saving`), and `Finished` drops it and reports the outcome as a notice.

use std::path::{Path, PathBuf};

use crate::config::Icons;
use crate::event::PackageDownloadEvent;
use crate::utils::format::sanitize_untrusted;

/// A download of more files than this shows a count without a bar.
const MAX_BAR_CELLS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageDownloadStatus {
    /// What is being downloaded, until a file is named.
    label: String,
    /// The directory the files are saved in.
    destination: PathBuf,
    total: Option<usize>,
    saving: Option<(usize, String)>,
}

impl PackageDownloadStatus {
    pub fn new(label: String, destination: PathBuf) -> Self {
        Self {
            label,
            destination,
            total: None,
            saving: None,
        }
    }

    pub fn destination(&self) -> &Path {
        &self.destination
    }

    /// Steps the status for `event`, which is not `Finished`.
    pub fn apply(&mut self, event: &PackageDownloadEvent) {
        match event {
            PackageDownloadEvent::Listed { total } => self.total = Some(*total),
            PackageDownloadEvent::Saving { index, name } => {
                self.saving = Some((*index, name.clone()));
            }
            PackageDownloadEvent::Finished(_) => {}
        }
    }

    /// The header bar's text: `Downloading a.tgz ██░░ 2/4`.
    pub fn status_line(&self, icons: &Icons) -> String {
        let Some((index, name)) = &self.saving else {
            return format!("Downloading {}...", sanitize_untrusted(&self.label));
        };
        let name = sanitize_untrusted(name);
        let Some(total) = self.total else {
            return format!("Downloading {name}");
        };
        let saved = index.saturating_sub(1);
        if total > MAX_BAR_CELLS {
            return format!("Downloading {name} {index}/{total}");
        }
        let bar = format!(
            "{}{}",
            icons.progress_filled.repeat(saved),
            icons.progress_empty.repeat(total.saturating_sub(saved))
        );
        format!("Downloading {name} {bar} {index}/{total}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::IconSet;

    #[test]
    fn status_names_the_package_until_a_file_is_being_saved() {
        let status = PackageDownloadStatus::new("glab-tui 0.9.3".to_string(), PathBuf::new());

        assert_eq!(
            status.status_line(&IconSet::Ascii.icons()),
            "Downloading glab-tui 0.9.3..."
        );
    }

    #[test]
    fn status_counts_the_files_saved_in_a_bar() {
        let mut status = PackageDownloadStatus::new("glab-tui 0.9.3".to_string(), PathBuf::new());
        status.apply(&PackageDownloadEvent::Listed { total: 4 });
        status.apply(&PackageDownloadEvent::Saving {
            index: 3,
            name: "b.tgz".to_string(),
        });

        assert_eq!(
            status.status_line(&IconSet::Ascii.icons()),
            "Downloading b.tgz ##-- 3/4"
        );
    }

    #[test]
    fn status_drops_the_bar_for_a_long_file_list() {
        let mut status = PackageDownloadStatus::new("x".to_string(), PathBuf::new());
        status.apply(&PackageDownloadEvent::Listed { total: 25 });
        status.apply(&PackageDownloadEvent::Saving {
            index: 7,
            name: "f".to_string(),
        });

        assert_eq!(
            status.status_line(&IconSet::Ascii.icons()),
            "Downloading f 7/25"
        );
    }

    #[test]
    fn status_strips_escape_sequences_from_the_file_name() {
        let mut status = PackageDownloadStatus::new("x".to_string(), PathBuf::new());
        status.apply(&PackageDownloadEvent::Saving {
            index: 1,
            name: "a\u{1b}[31m.tgz".to_string(),
        });

        assert_eq!(
            status.status_line(&IconSet::Ascii.icons()),
            "Downloading a.tgz"
        );
    }
}
