//! Snippets (GitLab) and gists (GitHub), the rows of the Snippets tab.
//!
//! * GitHub lists the user's gists through `GET /gists` ([`parse_github_gists`]),
//!   whose `files` map names every file, and reads one with
//!   `GET /gists/{gist_id}` ([`read_github_gist_file`]), which carries every
//!   file's content. Project snippets do not exist there.
//! * GitLab lists through the snippets REST API, personal snippets
//!   (`/snippets`) or the repository's own (`/projects/{id}/snippets`), the
//!   one [`SnippetSource`] the tab shows at a time. Its listing names every
//!   file ([`parse_gitlab_snippets`]).
//! * [`Snippet::id`] is what the host's CLI takes: the numeric snippet id on
//!   GitLab, the gist id on GitHub. A project snippet keeps the project it was
//!   listed from in [`Snippet::project_path`], since its REST endpoints are
//!   project scoped.
//! * File contents are read one file at a time, capped at
//!   [`MAX_SNIPPET_FILE_BYTES`] ([`SnippetFileContent::is_truncated`]); a
//!   truncated file is shown but never edited, since pushing the cut text
//!   back would destroy the rest. GitHub cuts each file at 1 MB itself and
//!   says so with the file's `truncated` flag. A file that is not UTF-8
//!   ([`SnippetFileContent::is_lossy`]) is shown with replacement characters
//!   and never edited either, since pushing them back would replace bytes
//!   the edit never touched.

use crate::domain::client::GitlabClient;
use crate::scope::Scope;
use anyhow::{Context, Result};
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::collections::{BTreeMap, HashMap};

/// The most bytes of one snippet file the preview and the editor read.
pub const MAX_SNIPPET_FILE_BYTES: usize = 1 << 20;

/// The most bytes of a `GET /gists/{gist_id}` reply read, which holds the
/// content of every file of the gist.
pub const MAX_GIST_REPLY_BYTES: usize = 32 << 20;

/// Which snippets the tab lists on GitLab: the user's own, or the current
/// repository's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SnippetSource {
    #[default]
    Personal,
    Project,
}

impl SnippetSource {
    pub fn toggled(self) -> Self {
        match self {
            Self::Personal => Self::Project,
            Self::Project => Self::Personal,
        }
    }

    /// The word the tab title shows for it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Personal => "mine",
            Self::Project => "project",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnippetVisibility {
    Public,
    Internal,
    Private,
    /// A GitHub gist that is not listed publicly.
    Secret,
}

impl SnippetVisibility {
    /// What a GitLab snippet can be changed to, most closed first.
    pub const GITLAB_CHOICES: [Self; 3] = [Self::Private, Self::Internal, Self::Public];

    /// The cell text, which the column filter also offers and matches.
    pub fn label(self) -> &'static str {
        match self {
            Self::Public => "Public",
            Self::Internal => "Internal",
            Self::Private => "Private",
            Self::Secret => "Secret",
        }
    }

    /// The value GitLab's `visibility` field takes; `None` for the secret
    /// gist, which GitLab has no word for.
    pub fn gitlab_name(self) -> Option<&'static str> {
        match self {
            Self::Public => Some("public"),
            Self::Internal => Some("internal"),
            Self::Private => Some("private"),
            Self::Secret => None,
        }
    }

    /// GitLab's `visibility` field. A value it does not know counts as
    /// private, so a snippet is never shown as more open than it may be.
    fn from_gitlab(visibility: &str) -> Self {
        match visibility {
            "public" => Self::Public,
            "internal" => Self::Internal,
            _ => Self::Private,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub id: String,
    pub title: String,
    pub visibility: SnippetVisibility,
    /// File names in the host's order.
    pub files: Vec<String>,
    pub file_count: usize,
    /// RFC 3339.
    pub updated_at: String,
    pub web_url: String,
    /// The repository of a GitLab project snippet.
    pub project_path: Option<String>,
}

impl Snippet {
    /// The id as the row shows it: `$2231` for a GitLab snippet, the first
    /// seven characters of a gist's id.
    pub fn display_id(&self) -> String {
        const GITLAB_ID_MAX_DIGITS: usize = 12;
        const GIST_ID_SHORT_LENGTH: usize = 7;
        if self.id.len() <= GITLAB_ID_MAX_DIGITS && self.id.bytes().all(|b| b.is_ascii_digit()) {
            format!("${}", self.id)
        } else {
            self.id.chars().take(GIST_ID_SHORT_LENGTH).collect()
        }
    }

    /// The muted second line of the row: `2 files · rs · 2h`. The extensions
    /// are left out while the file names are unknown.
    pub fn detail_line(&self, now: chrono::DateTime<chrono::Utc>) -> String {
        let mut parts = vec![pluralize_files(self.file_count)];
        let extensions = self.extensions();
        if !extensions.is_empty() {
            parts.push(extensions.join(","));
        }
        let age = crate::utils::format::compact_age(&self.updated_at, now);
        if !age.is_empty() {
            parts.push(age);
        }
        parts.join(" · ")
    }

    /// The distinct file extensions, in file order.
    pub fn extensions(&self) -> Vec<&str> {
        let mut extensions: Vec<&str> = Vec::new();
        for file in &self.files {
            let Some((stem, extension)) = file.rsplit_once('.') else {
                continue;
            };
            if !stem.is_empty() && !extension.is_empty() && !extensions.contains(&extension) {
                extensions.push(extension);
            }
        }
        extensions
    }
}

fn pluralize_files(count: usize) -> String {
    if count == 1 {
        "1 file".to_string()
    } else {
        format!("{count} files")
    }
}

/// One file of a snippet as read from the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetFileContent {
    /// Every file name of the snippet, in order.
    pub files: Vec<String>,
    /// Index of the file read in `files`.
    pub index: usize,
    pub text: String,
    /// The file is longer than [`MAX_SNIPPET_FILE_BYTES`] and `text` is its start.
    pub is_truncated: bool,
    /// Bytes that are not UTF-8 were replaced while decoding, so `text` is
    /// not the file.
    pub is_lossy: bool,
}

impl SnippetFileContent {
    /// The file `files[index]` read as `bytes` (invalid UTF-8 shows as
    /// replacement characters and sets `is_lossy`). Errors when the snippet
    /// has no such file.
    pub fn read(
        files: Vec<String>,
        index: usize,
        bytes: &[u8],
        is_truncated: bool,
    ) -> Result<Self> {
        if index >= files.len() {
            anyhow::bail!("the snippet has no file number {}", index + 1);
        }
        let text = String::from_utf8_lossy(bytes);
        let is_lossy = matches!(text, std::borrow::Cow::Owned(_));
        Ok(Self {
            files,
            index,
            text: text.into_owned(),
            is_truncated,
            is_lossy,
        })
    }
}

/// What `n` creates: the clipboard as one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSnippet {
    pub title: String,
    pub file_name: String,
    pub content: String,
}

#[derive(Deserialize)]
struct GithubGist {
    id: String,
    #[serde(default)]
    description: Option<String>,
    public: bool,
    updated_at: String,
    html_url: String,
    files: BTreeMap<String, IgnoredAny>,
}

/// Reads one page of `GET /gists`. A gist without a description is titled
/// with its first file's name, as gist.github.com does.
pub fn parse_github_gists(json: &str) -> Result<Vec<Snippet>> {
    let gists: Vec<GithubGist> = serde_json::from_str(json).context("parsing the gist list")?;
    Ok(gists
        .into_iter()
        .map(|gist| {
            let files: Vec<String> = gist.files.into_keys().collect();
            let title = gist
                .description
                .filter(|description| !description.trim().is_empty())
                .or_else(|| files.first().cloned())
                .unwrap_or_default();
            Snippet {
                id: gist.id,
                title,
                visibility: if gist.public {
                    SnippetVisibility::Public
                } else {
                    SnippetVisibility::Secret
                },
                file_count: files.len(),
                files,
                updated_at: gist.updated_at,
                web_url: gist.html_url,
                project_path: None,
            }
        })
        .collect())
}

#[derive(Deserialize)]
struct GithubGistDetail {
    files: HashMap<String, Option<GithubGistFile>>,
}

#[derive(Deserialize)]
struct GithubGistFile {
    #[serde(default)]
    content: String,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    encoding: Option<String>,
}

/// Reads file `files[index]` out of a `GET /gists/{gist_id}` reply. The
/// text is cut at [`MAX_SNIPPET_FILE_BYTES`] like a GitLab file's. A binary
/// file comes base64 encoded and is refused, since its text would be
/// meaningless to show or edit.
pub fn read_github_gist_file(
    json: &str,
    files: Vec<String>,
    index: usize,
) -> Result<SnippetFileContent> {
    let name = files
        .get(index)
        .with_context(|| format!("the gist has no file number {}", index + 1))?;
    let detail: GithubGistDetail = serde_json::from_str(json).context("parsing the gist")?;
    let file = detail
        .files
        .get(name)
        .and_then(Option::as_ref)
        .with_context(|| format!("the gist has no file {name}"))?;
    if file.encoding.as_deref() == Some("base64") {
        anyhow::bail!("{name} is a binary file");
    }
    let bytes = file.content.as_bytes();
    let kept = &bytes[..bytes.len().min(MAX_SNIPPET_FILE_BYTES)];
    let is_truncated = file.truncated || kept.len() < bytes.len();
    SnippetFileContent::read(files, index, kept, is_truncated)
}

#[derive(Deserialize)]
struct GitlabSnippet {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    visibility: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    file_name: Option<String>,
    #[serde(default)]
    files: Vec<GitlabSnippetFile>,
}

#[derive(Deserialize)]
struct GitlabSnippetFile {
    path: String,
}

/// Reads one page of GitLab's snippet listing. `project_path` is the
/// repository a project listing came from.
pub fn parse_gitlab_snippets(json: &str, project_path: Option<&str>) -> Result<Vec<Snippet>> {
    let snippets: Vec<GitlabSnippet> =
        serde_json::from_str(json).context("parsing the snippet list")?;
    Ok(snippets
        .into_iter()
        .map(|snippet| {
            let mut files: Vec<String> = snippet.files.into_iter().map(|f| f.path).collect();
            if files.is_empty() {
                files.extend(snippet.file_name.filter(|name| !name.is_empty()));
            }
            Snippet {
                id: snippet.id.to_string(),
                title: snippet.title,
                visibility: SnippetVisibility::from_gitlab(&snippet.visibility),
                file_count: files.len(),
                files,
                updated_at: snippet.updated_at,
                web_url: snippet.web_url,
                project_path: project_path.map(str::to_string),
            }
        })
        .collect())
}

pub async fn list_snippets(
    client: &GitlabClient,
    scope: &Scope,
    source: SnippetSource,
) -> Result<Vec<Snippet>> {
    client
        .backend
        .list_snippets(scope, source, client.page_size, client.api_per_page)
        .await
}

pub async fn read_snippet_file(
    client: &GitlabClient,
    snippet: &Snippet,
    file_index: usize,
) -> Result<SnippetFileContent> {
    client.backend.read_snippet_file(snippet, file_index).await
}

pub async fn update_snippet_file(
    client: &GitlabClient,
    snippet: &Snippet,
    file: &str,
    content: &str,
) -> Result<()> {
    client
        .backend
        .update_snippet_file(snippet, file, content)
        .await
}

pub async fn create_snippet(
    client: &GitlabClient,
    scope: &Scope,
    source: SnippetSource,
    new: &NewSnippet,
) -> Result<()> {
    client.backend.create_snippet(scope, source, new).await
}

pub async fn delete_snippet(client: &GitlabClient, snippet: &Snippet) -> Result<()> {
    client.backend.delete_snippet(snippet).await
}

pub async fn set_snippet_visibility(
    client: &GitlabClient,
    snippet: &Snippet,
    visibility: SnippetVisibility,
) -> Result<()> {
    client
        .backend
        .set_snippet_visibility(snippet, visibility)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_read_keeps_its_text_and_its_place_among_the_files() {
        let files = vec!["a.rs".to_string(), "b.rs".to_string()];

        let content = SnippetFileContent::read(files.clone(), 1, b"fn b() {}\n", false)
            .expect("file 2 exists");

        assert_eq!(
            content,
            SnippetFileContent {
                files,
                index: 1,
                text: "fn b() {}\n".to_string(),
                is_truncated: false,
                is_lossy: false,
            }
        );
    }

    #[test]
    fn reading_a_file_past_the_last_one_names_the_missing_number() {
        let error = SnippetFileContent::read(vec!["a.rs".to_string()], 1, b"", false)
            .expect_err("the snippet has one file");

        assert_eq!(error.to_string(), "the snippet has no file number 2");
    }

    #[test]
    fn a_file_that_is_not_utf8_is_read_as_lossy() {
        let content =
            SnippetFileContent::read(vec!["latin1.txt".to_string()], 0, b"caf\xe9", false)
                .expect("file 1 exists");

        assert!(content.is_lossy);
        assert_eq!(content.text, "caf\u{fffd}");
    }

    fn at(timestamp: &str) -> chrono::DateTime<chrono::Utc> {
        crate::utils::format::parse_rfc3339(timestamp).expect("test timestamp")
    }

    #[test]
    fn gists_read_id_title_files_visibility_time_and_url() {
        let json = r#"[
            {"id": "1f8a2b3c", "description": "glab merge args scratch", "public": false,
             "updated_at": "2026-10-05T10:00:00Z", "html_url": "https://gist.github.com/1f8a2b3c",
             "files": {"test.rs": {"filename": "test.rs"}, "merge_args.rs": {"filename": "merge_args.rs"}}},
            {"id": "9a8b7c6d", "description": null, "public": true,
             "updated_at": "2026-10-01T08:30:00Z", "html_url": "https://gist.github.com/9a8b7c6d",
             "files": {"notes.md": {"filename": "notes.md"}}}
        ]"#;

        let snippets = parse_github_gists(json).expect("fixture parses");

        assert_eq!(
            snippets,
            vec![
                Snippet {
                    id: "1f8a2b3c".to_string(),
                    title: "glab merge args scratch".to_string(),
                    visibility: SnippetVisibility::Secret,
                    files: vec!["merge_args.rs".to_string(), "test.rs".to_string()],
                    file_count: 2,
                    updated_at: "2026-10-05T10:00:00Z".to_string(),
                    web_url: "https://gist.github.com/1f8a2b3c".to_string(),
                    project_path: None,
                },
                Snippet {
                    id: "9a8b7c6d".to_string(),
                    title: "notes.md".to_string(),
                    visibility: SnippetVisibility::Public,
                    files: vec!["notes.md".to_string()],
                    file_count: 1,
                    updated_at: "2026-10-01T08:30:00Z".to_string(),
                    web_url: "https://gist.github.com/9a8b7c6d".to_string(),
                    project_path: None,
                },
            ]
        );
    }

    #[test]
    fn an_unreadable_gist_list_names_what_failed() {
        let error = parse_github_gists("{}").expect_err("an object is not a list");

        assert_eq!(error.to_string(), "parsing the gist list");
    }

    fn gist_files() -> Vec<String> {
        vec!["merge_args.rs".to_string(), "test.rs".to_string()]
    }

    #[test]
    fn a_gist_file_is_read_by_its_name_out_of_the_whole_gist() {
        let json = r#"{"files": {
            "merge_args.rs": {"content": "fn a() {}\n", "truncated": false},
            "test.rs": {"content": "fn b() {}\n", "truncated": false}
        }}"#;

        let content = read_github_gist_file(json, gist_files(), 1).expect("file 2 exists");

        assert_eq!(
            content,
            SnippetFileContent {
                files: gist_files(),
                index: 1,
                text: "fn b() {}\n".to_string(),
                is_truncated: false,
                is_lossy: false,
            }
        );
    }

    #[test]
    fn a_gist_file_github_cut_is_read_as_truncated() {
        let json = r#"{"files": {"merge_args.rs": {"content": "fn a(", "truncated": true}}}"#;

        let content = read_github_gist_file(json, gist_files(), 0).expect("file 1 exists");

        assert!(content.is_truncated);
        assert_eq!(content.text, "fn a(");
    }

    #[test]
    fn a_gist_file_past_the_preview_cap_is_cut_and_truncated() {
        let long = "x".repeat(MAX_SNIPPET_FILE_BYTES + 1);
        let json = serde_json::json!({"files": {"merge_args.rs": {"content": long}}}).to_string();

        let content = read_github_gist_file(&json, gist_files(), 0).expect("file 1 exists");

        assert!(content.is_truncated);
        assert_eq!(content.text.len(), MAX_SNIPPET_FILE_BYTES);
    }

    #[test]
    fn a_binary_gist_file_is_refused_with_its_name() {
        let json = r#"{"files": {"merge_args.rs": {"content": "AAEC", "encoding": "base64"}}}"#;

        let error = read_github_gist_file(json, gist_files(), 0).expect_err("binary");

        assert_eq!(error.to_string(), "merge_args.rs is a binary file");
    }

    #[test]
    fn a_gist_file_the_reply_lacks_is_named() {
        let json = r#"{"files": {"test.rs": {"content": ""}}}"#;

        let error = read_github_gist_file(json, gist_files(), 0).expect_err("missing");

        assert_eq!(error.to_string(), "the gist has no file merge_args.rs");
    }

    #[test]
    fn gitlab_snippets_read_files_and_map_visibility() {
        let json = r#"[
            {"id": 2231, "title": "glab merge args scratch", "visibility": "private",
             "updated_at": "2026-10-05T10:00:00.000Z", "web_url": "https://gitlab.example.com/-/snippets/2231",
             "files": [{"path": "merge_args.rs", "raw_url": "u"}, {"path": "test.rs", "raw_url": "u"}]},
            {"id": 2198, "title": "notes", "visibility": "internal",
             "updated_at": "2026-10-02T10:00:00.000Z", "web_url": "https://gitlab.example.com/-/snippets/2198",
             "file_name": "notes.md"},
            {"id": 7, "title": "odd", "visibility": "somethingnew", "files": []}
        ]"#;

        let snippets = parse_gitlab_snippets(json, None).expect("fixture parses");

        assert_eq!(
            snippets
                .iter()
                .map(|s| (s.id.as_str(), s.visibility, s.files.clone(), s.file_count))
                .collect::<Vec<_>>(),
            vec![
                (
                    "2231",
                    SnippetVisibility::Private,
                    vec!["merge_args.rs".to_string(), "test.rs".to_string()],
                    2
                ),
                (
                    "2198",
                    SnippetVisibility::Internal,
                    vec!["notes.md".to_string()],
                    1
                ),
                ("7", SnippetVisibility::Private, Vec::new(), 0),
            ]
        );
    }

    #[test]
    fn a_project_listing_records_its_repository_on_every_snippet() {
        let json =
            r#"[{"id": 5, "title": "t", "visibility": "public", "files": [{"path": "a.sh"}]}]"#;

        let snippets = parse_gitlab_snippets(json, Some("group/app")).expect("fixture parses");

        assert_eq!(snippets[0].project_path.as_deref(), Some("group/app"));
    }

    #[test]
    fn an_unreadable_snippet_list_names_what_failed() {
        let error = parse_gitlab_snippets("{}", None).expect_err("an object is not a list");

        assert_eq!(error.to_string(), "parsing the snippet list");
    }

    #[test]
    fn ids_show_as_gitlab_dollar_ids_or_short_gist_ids() {
        let snippet = |id: &str| Snippet {
            id: id.to_string(),
            title: String::new(),
            visibility: SnippetVisibility::Public,
            files: Vec::new(),
            file_count: 1,
            updated_at: String::new(),
            web_url: String::new(),
            project_path: None,
        };

        assert_eq!(snippet("2231").display_id(), "$2231");
        assert_eq!(
            snippet("1f8a2b3c4d5e6f708192a3b4c5d6e7f8").display_id(),
            "1f8a2b3"
        );
    }

    #[test]
    fn the_detail_line_counts_files_and_lists_extensions_and_age() {
        let snippet = Snippet {
            id: "2231".to_string(),
            title: "t".to_string(),
            visibility: SnippetVisibility::Private,
            files: vec![
                "merge_args.rs".to_string(),
                "test.rs".to_string(),
                "README".to_string(),
                ".env".to_string(),
                "run.sh".to_string(),
            ],
            file_count: 5,
            updated_at: "2026-10-05T10:00:00Z".to_string(),
            web_url: String::new(),
            project_path: None,
        };

        assert_eq!(
            snippet.detail_line(at("2026-10-05T12:00:00Z")),
            "5 files · rs,sh · 2h"
        );
    }

    #[test]
    fn the_detail_line_omits_extensions_before_the_file_names_are_known() {
        let snippet = Snippet {
            id: "abc123def456".to_string(),
            title: "t".to_string(),
            visibility: SnippetVisibility::Secret,
            files: Vec::new(),
            file_count: 1,
            updated_at: "2026-10-01T10:00:00Z".to_string(),
            web_url: String::new(),
            project_path: None,
        };

        assert_eq!(
            snippet.detail_line(at("2026-10-04T10:00:00Z")),
            "1 file · 3d"
        );
    }
}
