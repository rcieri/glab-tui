//! Snippets (GitLab) and gists (GitHub), the rows of the Snippets tab.
//!
//! * GitHub lists the user's gists with `gh gist list`, which has no JSON
//!   output: [`parse_gist_list`] reads its tab separated rows. A listing
//!   carries the file count but not the file names, so
//!   [`Snippet::files`] stays empty until a read reports them
//!   ([`SnippetFileContent::files`]). Project snippets do not exist there.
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
//!   back would destroy the rest.

use crate::domain::client::GitlabClient;
use crate::scope::Scope;
use anyhow::{Context, Result};
use serde::Deserialize;

/// The most bytes of one snippet file the preview and the editor read.
pub const MAX_SNIPPET_FILE_BYTES: usize = 1 << 20;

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
    /// File names in the host's order; empty on GitHub until a read lists them.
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
}

impl SnippetFileContent {
    /// The file `files[index]` read as `bytes` (invalid UTF-8 shows as
    /// replacement characters). Errors when the snippet has no such file.
    pub fn read(
        files: Vec<String>,
        index: usize,
        bytes: &[u8],
        is_truncated: bool,
    ) -> Result<Self> {
        if index >= files.len() {
            anyhow::bail!("the snippet has no file number {}", index + 1);
        }
        Ok(Self {
            files,
            index,
            text: String::from_utf8_lossy(bytes).into_owned(),
            is_truncated,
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

/// Reads `gh gist list` output: one gist per line, tab separated into id,
/// description (the first file's name when it has none), file count,
/// `public` or `secret`, and the update time. A line that is not a gist is
/// skipped.
pub fn parse_gist_list(output: &str) -> Vec<Snippet> {
    output.lines().filter_map(parse_gist_row).collect()
}

fn parse_gist_row(line: &str) -> Option<Snippet> {
    const FIELDS: usize = 5;
    let fields: Vec<&str> = line.split('\t').collect();
    if fields.len() < FIELDS {
        return None;
    }
    let id = fields[0].trim();
    if id.is_empty() {
        return None;
    }
    let tail = &fields[fields.len() - 3..];
    let file_count = tail[0].split_whitespace().next()?.parse().ok()?;
    let visibility = match tail[1].trim() {
        "public" => SnippetVisibility::Public,
        "secret" => SnippetVisibility::Secret,
        _ => return None,
    };
    let title = fields[1..fields.len() - 3].join(" ");
    Some(Snippet {
        id: id.to_string(),
        title: title.trim().to_string(),
        visibility,
        files: Vec::new(),
        file_count,
        updated_at: tail[2].trim().to_string(),
        web_url: gist_url(id),
        project_path: None,
    })
}

/// The gist's page on github.com.
pub fn gist_url(id: &str) -> String {
    format!("https://gist.github.com/{id}")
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
            }
        );
    }

    #[test]
    fn reading_a_file_past_the_last_one_names_the_missing_number() {
        let error = SnippetFileContent::read(vec!["a.rs".to_string()], 1, b"", false)
            .expect_err("the snippet has one file");

        assert_eq!(error.to_string(), "the snippet has no file number 2");
    }

    fn at(timestamp: &str) -> chrono::DateTime<chrono::Utc> {
        crate::utils::format::parse_rfc3339(timestamp).expect("test timestamp")
    }

    #[test]
    fn gist_rows_read_id_title_files_visibility_and_time() {
        let output = "1f8a2b3c4d5e6f708192a3b4c5d6e7f8\tglab merge args scratch\t2 files\tsecret\t2026-10-05T10:00:00Z\n\
                      9a8b7c6d5e4f30211203a4b5c6d7e8f9\tnotes.md\t1 file\tpublic\t2026-10-01T08:30:00Z\n";

        let snippets = parse_gist_list(output);

        assert_eq!(
            snippets,
            vec![
                Snippet {
                    id: "1f8a2b3c4d5e6f708192a3b4c5d6e7f8".to_string(),
                    title: "glab merge args scratch".to_string(),
                    visibility: SnippetVisibility::Secret,
                    files: Vec::new(),
                    file_count: 2,
                    updated_at: "2026-10-05T10:00:00Z".to_string(),
                    web_url: "https://gist.github.com/1f8a2b3c4d5e6f708192a3b4c5d6e7f8".to_string(),
                    project_path: None,
                },
                Snippet {
                    id: "9a8b7c6d5e4f30211203a4b5c6d7e8f9".to_string(),
                    title: "notes.md".to_string(),
                    visibility: SnippetVisibility::Public,
                    files: Vec::new(),
                    file_count: 1,
                    updated_at: "2026-10-01T08:30:00Z".to_string(),
                    web_url: "https://gist.github.com/9a8b7c6d5e4f30211203a4b5c6d7e8f9".to_string(),
                    project_path: None,
                },
            ]
        );
    }

    #[test]
    fn a_gist_description_holding_a_tab_stays_one_title() {
        let output = "abc123def456\tleft\tright\t3 files\tpublic\t2026-10-05T10:00:00Z\n";

        let snippets = parse_gist_list(output);

        assert_eq!(snippets.len(), 1);
        assert_eq!(snippets[0].title, "left right");
        assert_eq!(snippets[0].file_count, 3);
    }

    #[test]
    fn lines_that_are_not_gist_rows_are_skipped() {
        let output = "\nnot a gist row\nabc\tdesc\tmany files\tpublic\t2026-10-05T10:00:00Z\n\
                      abc\tdesc\t1 file\tunlisted\t2026-10-05T10:00:00Z\n";

        assert_eq!(parse_gist_list(output), Vec::new());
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
