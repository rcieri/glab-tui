//! What the Files tab lists: project secure files (GitLab only) and the
//! artifacts of one pipeline, plus what a download of either needs.
//!
//! An artifact row is one downloadable archive. On GitLab it is the archive
//! of a job (`Artifact::id` is the job id, the key `keep_artifact` and the
//! download address it by, and `Artifact::job_name` the job), on GitHub one
//! artifact of a workflow run (`Artifact::id` is the artifact id and
//! `Artifact::job_name` is empty: GitHub ties artifacts to runs, not jobs).
//! GitLab report artifacts (JUnit, coverage and the like) are not rows: only
//! the job archive is downloaded.
//!
//! Expiry is read against a caller supplied clock (`Expiry::at`), so what
//! counts as expiring soon is a pure decision: `Expiry::is_soon` holds for
//! anything that runs out within `EXPIRY_WARNING_DAYS` days.

use crate::domain::client::GitlabClient;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;

/// How close to expiring a file or artifact is highlighted.
pub const EXPIRY_WARNING_DAYS: i64 = 7;

/// The largest GitLab job archive glab-tui saves. The archive is streamed to
/// a temporary file beside its target, so this bounds the disk a download
/// takes, not memory.
pub const ARTIFACT_MAX_BYTES: u64 = 1024 * 1024 * 1024;

const BYTES_PER_STEP: u64 = 1024;
const SIZE_UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
const CHECKSUM_HEAD_CHARS: usize = 4;
const CHECKSUM_TAIL_CHARS: usize = 4;
const NO_EXPIRY_LABEL: &str = "--";

/// A project secure file, as `GET /projects/:id/secure_files` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SecureFile {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub checksum: String,
    #[serde(default)]
    pub created_at: Option<String>,
    /// The expiry GitLab read from the certificate or profile, when it knows one.
    #[serde(default)]
    pub expires_at: Option<String>,
}

impl SecureFile {
    /// The checksum cut to its first and last characters, like `3f9a…c21e`.
    pub fn short_checksum(&self) -> String {
        let chars: Vec<char> = self.checksum.chars().collect();
        if chars.len() <= CHECKSUM_HEAD_CHARS + CHECKSUM_TAIL_CHARS {
            return self.checksum.clone();
        }
        let head: String = chars[..CHECKSUM_HEAD_CHARS].iter().collect();
        let tail: String = chars[chars.len() - CHECKSUM_TAIL_CHARS..].iter().collect();
        format!("{head}\u{2026}{tail}")
    }

    pub fn expiry(&self, now: DateTime<Utc>) -> Expiry {
        Expiry::at(self.expires_at.as_deref(), now)
    }
}

/// One downloadable archive of a pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub id: u64,
    pub job_name: String,
    pub name: String,
    pub size_bytes: u64,
    pub expires_at: Option<String>,
    /// GitHub marks artifacts past their retention `expired`: they stay
    /// listed but cannot be downloaded.
    pub is_expired: bool,
}

impl Artifact {
    pub fn expiry(&self, now: DateTime<Utc>) -> Expiry {
        if self.is_expired {
            Expiry::Expired
        } else {
            Expiry::at(self.expires_at.as_deref(), now)
        }
    }
}

/// The pipeline whose artifacts the tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactPipeline {
    pub id: u64,
    pub ref_name: String,
    pub created_at: Option<String>,
}

/// A pipeline's artifacts, with what the host reported about the pipeline
/// itself along the way.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtifactListing {
    pub ref_name: Option<String>,
    pub created_at: Option<String>,
    pub artifacts: Vec<Artifact>,
}

/// The pipeline a refresh resolved, and its artifacts. `pipeline` is `None`
/// when the checked-out branch has no pipeline.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PipelineArtifacts {
    pub pipeline: Option<ArtifactPipeline>,
    pub artifacts: Vec<Artifact>,
}

/// Where a row's download stands. `frame` counts the animation steps of a
/// running download, which reports no progress of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadState {
    Queued,
    Downloading { frame: usize },
    Done,
    Failed,
}

/// What a queued download fetches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadRequest {
    SecureFile(SecureFile),
    Artifact {
        pipeline: ArtifactPipeline,
        artifact: Artifact,
    },
}

/// Which row a download belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DownloadTarget {
    SecureFile(u64),
    Artifact(u64),
}

impl DownloadRequest {
    pub fn target(&self) -> DownloadTarget {
        match self {
            Self::SecureFile(file) => DownloadTarget::SecureFile(file.id),
            Self::Artifact { artifact, .. } => DownloadTarget::Artifact(artifact.id),
        }
    }

    /// What names the download in messages.
    pub fn name(&self) -> &str {
        match self {
            Self::SecureFile(file) => &file.name,
            Self::Artifact { artifact, .. } => &artifact.name,
        }
    }
}

/// When something runs out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expiry {
    Never,
    Expired,
    Remaining(Duration),
}

impl Expiry {
    /// `expires_at` (RFC 3339) against `now`. A missing or unreadable
    /// timestamp never expires.
    pub fn at(expires_at: Option<&str>, now: DateTime<Utc>) -> Self {
        let Some(at) = expires_at.and_then(crate::utils::format::parse_rfc3339) else {
            return Self::Never;
        };
        let remaining = at.signed_duration_since(now);
        if remaining <= Duration::zero() {
            Self::Expired
        } else {
            Self::Remaining(remaining)
        }
    }

    /// Whether it runs out within `EXPIRY_WARNING_DAYS` days.
    pub fn is_soon(self) -> bool {
        matches!(self, Self::Remaining(left) if left <= Duration::days(EXPIRY_WARNING_DAYS))
    }

    /// `in 30d`, `in 5h`, `in 20m`, `expired` or `--`.
    pub fn label(self) -> String {
        match self {
            Self::Never => NO_EXPIRY_LABEL.to_string(),
            Self::Expired => "expired".to_string(),
            Self::Remaining(left) if left.num_days() >= 1 => format!("in {}d", left.num_days()),
            Self::Remaining(left) if left.num_hours() >= 1 => format!("in {}h", left.num_hours()),
            Self::Remaining(left) => format!("in {}m", left.num_minutes().max(1)),
        }
    }
}

/// The day an RFC 3339 timestamp falls on (`2026-11-02`), `--` when there
/// is none or it cannot be read.
pub fn expiry_date(expires_at: Option<&str>) -> String {
    expires_at
        .and_then(crate::utils::format::parse_rfc3339)
        .map_or_else(
            || NO_EXPIRY_LABEL.to_string(),
            |at| at.format("%Y-%m-%d").to_string(),
        )
}

/// A byte count as `812 B`, `4 KB` or `4.1 MB`.
pub fn format_size(bytes: u64) -> String {
    if bytes < BYTES_PER_STEP {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / BYTES_PER_STEP as f64;
    let mut unit = 0;
    while value >= BYTES_PER_STEP as f64 && unit + 1 < SIZE_UNITS.len() {
        value /= BYTES_PER_STEP as f64;
        unit += 1;
    }
    if value >= 10.0 || (value - value.round()).abs() < 0.05 {
        format!("{:.0} {}", value, SIZE_UNITS[unit])
    } else {
        format!("{:.1} {}", value, SIZE_UNITS[unit])
    }
}

/// Whether a name from the server is one file in the current directory: not
/// empty, not `.` or `..`, and free of both path separators, so saving it
/// can never write outside that directory.
pub fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\'])
}

/// The file a GitLab job archive is saved as. The job id leads because every
/// job names its archive `artifacts.zip`, and every character invalid in a
/// Windows file name (as well as the path separators) becomes `_`, so the
/// file is always a plain file name on every platform.
pub fn job_archive_file_name(job_id: u64, job_name: &str) -> String {
    let sanitized: String = job_name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    format!("{job_id}-{sanitized}.zip")
}

pub async fn list_secure_files(client: &GitlabClient, project: &str) -> Result<Vec<SecureFile>> {
    client
        .backend
        .list_secure_files(project, client.page_size)
        .await
}

pub async fn list_pipeline_artifacts(
    client: &GitlabClient,
    project: &str,
    pipeline_id: u64,
) -> Result<ArtifactListing> {
    client
        .backend
        .list_pipeline_artifacts(project, pipeline_id, client.page_size)
        .await
}

pub async fn keep_artifact(
    client: &GitlabClient,
    project: &str,
    artifact: &Artifact,
) -> Result<()> {
    client.backend.keep_artifact(project, artifact).await
}

/// Downloads into `dir`, an absolute path.
pub async fn download(
    client: &GitlabClient,
    project: &str,
    request: &DownloadRequest,
    dir: &std::path::Path,
) -> Result<()> {
    match request {
        DownloadRequest::SecureFile(file) => {
            client
                .backend
                .download_secure_file(project, file, dir)
                .await
        }
        DownloadRequest::Artifact { pipeline, artifact } => {
            client
                .backend
                .download_pipeline_artifact(project, pipeline, artifact, dir)
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(timestamp: &str) -> DateTime<Utc> {
        crate::utils::format::parse_rfc3339(timestamp).expect("timestamp in the test")
    }

    const NOW: &str = "2026-12-05T12:00:00Z";

    #[test]
    fn expiry_inside_the_warning_window_is_soon() {
        let expiry = Expiry::at(Some("2026-12-07T12:00:00Z"), at(NOW));

        assert!(expiry.is_soon());
        assert_eq!(expiry.label(), "in 2d");
    }

    #[test]
    fn expiry_exactly_at_the_warning_window_is_soon() {
        assert!(Expiry::at(Some("2026-12-12T12:00:00Z"), at(NOW)).is_soon());
    }

    #[test]
    fn expiry_past_the_warning_window_is_not_soon() {
        let expiry = Expiry::at(Some("2026-12-12T12:00:01Z"), at(NOW));

        assert!(!expiry.is_soon());
        assert_eq!(expiry.label(), "in 7d");
    }

    #[test]
    fn expiry_in_the_past_is_expired_and_not_soon() {
        let expiry = Expiry::at(Some("2026-12-05T11:59:59Z"), at(NOW));

        assert_eq!(expiry, Expiry::Expired);
        assert!(!expiry.is_soon());
        assert_eq!(expiry.label(), "expired");
    }

    #[test]
    fn missing_or_unreadable_expiry_never_expires() {
        assert_eq!(Expiry::at(None, at(NOW)), Expiry::Never);
        assert_eq!(Expiry::at(Some("someday"), at(NOW)), Expiry::Never);
        assert_eq!(Expiry::Never.label(), "--");
        assert!(!Expiry::Never.is_soon());
    }

    #[test]
    fn expiry_label_steps_down_to_hours_and_minutes() {
        assert_eq!(
            Expiry::at(Some("2026-12-05T17:30:00Z"), at(NOW)).label(),
            "in 5h"
        );
        assert_eq!(
            Expiry::at(Some("2026-12-05T12:20:00Z"), at(NOW)).label(),
            "in 20m"
        );
        assert_eq!(
            Expiry::at(Some("2026-12-05T12:00:10Z"), at(NOW)).label(),
            "in 1m"
        );
    }

    #[test]
    fn expiry_reads_the_fractional_seconds_gitlab_sends() {
        let expiry = Expiry::at(Some("2027-01-04T12:00:00.000Z"), at(NOW));

        assert_eq!(expiry.label(), "in 30d");
    }

    #[test]
    fn an_expired_github_artifact_is_expired_whatever_its_date() {
        let artifact = Artifact {
            id: 1,
            job_name: String::new(),
            name: "dist".to_string(),
            size_bytes: 10,
            expires_at: Some("2099-01-01T00:00:00Z".to_string()),
            is_expired: true,
        };

        assert_eq!(artifact.expiry(at(NOW)), Expiry::Expired);
    }

    #[test]
    fn expiry_date_is_the_day_of_the_timestamp() {
        assert_eq!(expiry_date(Some("2026-11-02T23:59:59Z")), "2026-11-02");
        assert_eq!(expiry_date(None), "--");
        assert_eq!(expiry_date(Some("soon")), "--");
    }

    #[test]
    fn sizes_use_the_unit_that_keeps_the_number_short() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(812), "812 B");
        assert_eq!(format_size(4096), "4 KB");
        assert_eq!(format_size(12 * 1024), "12 KB");
        assert_eq!(format_size(4_299_161), "4.1 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3 GB");
    }

    #[test]
    fn secure_file_json_from_gitlab_parses_with_its_optional_fields() {
        let files: Vec<SecureFile> = serde_json::from_str(
            r#"[
                {"id": 1, "name": "ios.p12", "checksum": "3f9a0000000000000000000000000000c21e",
                 "checksum_algorithm": "sha256", "created_at": "2026-09-01T10:00:00.000Z",
                 "expires_at": "2026-11-02T00:00:00.000Z", "metadata": {"issuer": "x"}},
                {"id": 2, "name": "gcp.json", "checksum": "17ee", "created_at": null}
            ]"#,
        )
        .expect("GET /projects/:id/secure_files output");

        assert_eq!(files[0].short_checksum(), "3f9a\u{2026}c21e");
        assert_eq!(
            files[0].expires_at.as_deref(),
            Some("2026-11-02T00:00:00.000Z")
        );
        assert_eq!(files[1].short_checksum(), "17ee");
        assert_eq!(files[1].expires_at, None);
    }

    #[test]
    fn a_download_request_names_its_row() {
        let request = DownloadRequest::SecureFile(SecureFile {
            id: 9,
            name: "key.pem".to_string(),
            checksum: String::new(),
            created_at: None,
            expires_at: None,
        });

        assert_eq!(request.target(), DownloadTarget::SecureFile(9));
        assert_eq!(request.name(), "key.pem");
    }

    #[test]
    fn only_a_single_path_component_is_a_plain_file_name() {
        for name in ["", ".", "..", "a/b", "a\\b", "../key.pem", "/etc/passwd"] {
            assert!(!is_plain_file_name(name), "{name:?} was accepted");
        }
        for name in ["key.pem", ".env", "a..b", "..p12"] {
            assert!(is_plain_file_name(name), "{name:?} was refused");
        }
    }

    #[test]
    fn a_job_archive_is_saved_under_its_job_id_and_name() {
        assert_eq!(job_archive_file_name(54321, "rspec"), "54321-rspec.zip");
        assert_eq!(
            job_archive_file_name(7, "deploy/prod: [eu\\west]"),
            "7-deploy_prod_ [eu_west].zip"
        );
        assert!(is_plain_file_name(&job_archive_file_name(7, "..")));
    }
}
