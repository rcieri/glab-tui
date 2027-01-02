//! Packages of one repository, as the Packages tab lists them.
//!
//! One [`Package`] is one name of one [`PackageKind`], whatever the host calls
//! it: GitLab lists every version as a package of its own, which
//! [`group_gitlab_packages`] folds into one row per name, and GitHub lists
//! packages with their versions behind a second call. Container images are
//! registry repositories on GitLab and `container` packages on GitHub, their
//! tags the versions.
//!
//! `PackageSource` says which host call each follow-up needs: deleting a
//! version, listing the files of a generic version. [`install_command`] is the
//! pure mapping from a package type to the command that installs it.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::command_log::shell_quote;
use crate::domain::client::GitlabClient;
use crate::scope::Scope;
use crate::utils::format::sanitize_untrusted;

/// The registry host GitHub serves container images from.
const GITHUB_CONTAINER_REGISTRY: &str = "ghcr.io";
const GITHUB_DOCKER_REGISTRY: &str = "docker.pkg.github.com";
const LATEST_TAG: &str = "latest";
const DIGEST_PREFIX: &str = "sha256:";

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PackageKind {
    Npm,
    Maven,
    Pypi,
    Nuget,
    Rubygems,
    Composer,
    Conan,
    Debian,
    Golang,
    Helm,
    TerraformModule,
    Generic,
    Container,
    Docker,
    Other(String),
}

impl PackageKind {
    /// The kind the host's `package_type` names.
    pub fn from_api(name: &str) -> Self {
        match name {
            "npm" => Self::Npm,
            "maven" => Self::Maven,
            "pypi" => Self::Pypi,
            "nuget" => Self::Nuget,
            "rubygems" => Self::Rubygems,
            "composer" => Self::Composer,
            "conan" => Self::Conan,
            "debian" => Self::Debian,
            "golang" => Self::Golang,
            "helm" => Self::Helm,
            "terraform_module" => Self::TerraformModule,
            "generic" => Self::Generic,
            "container" => Self::Container,
            "docker" => Self::Docker,
            other => Self::Other(other.to_string()),
        }
    }

    /// The name in the host's `package_type`, which GitHub's endpoints also
    /// take as a path segment.
    pub fn api_name(&self) -> &str {
        match self {
            Self::Npm => "npm",
            Self::Maven => "maven",
            Self::Pypi => "pypi",
            Self::Nuget => "nuget",
            Self::Rubygems => "rubygems",
            Self::Composer => "composer",
            Self::Conan => "conan",
            Self::Debian => "debian",
            Self::Golang => "golang",
            Self::Helm => "helm",
            Self::TerraformModule => "terraform_module",
            Self::Generic => "generic",
            Self::Container => "container",
            Self::Docker => "docker",
            Self::Other(name) => name,
        }
    }

    /// The Type column's text.
    pub fn label(&self) -> &str {
        match self {
            Self::TerraformModule => "terraform",
            other => other.api_name(),
        }
    }

    fn is_container(&self) -> bool {
        matches!(self, Self::Container | Self::Docker)
    }
}

/// Which host call serves a package's follow-ups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PackageSource {
    /// A package of GitLab's package registry: a version is a package id.
    GitLabRegistry,
    /// A GitLab container repository: a version is a tag.
    GitLabContainer { repository_id: u64 },
    /// A GitHub package, owned by `owner_path` (`orgs/acme` or `users/jane`).
    GitHub { owner_path: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageFile {
    pub id: u64,
    pub name: String,
    pub size_bytes: u64,
}

/// Whether a version's files were listed since the package list was last
/// fetched. Never saved: a restored list lists its files again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FilesStatus {
    #[default]
    Unlisted,
    Listed,
    /// The last listing failed. Only opening the package again or a refresh
    /// asks again, so a listing that keeps failing is not retried in a loop.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageVersion {
    /// What deleting the version addresses: GitLab's package id, GitHub's
    /// version id. A container tag has none, it is deleted by name.
    pub id: Option<u64>,
    pub name: String,
    pub created_at: String,
    /// The files of a generic version, as last listed.
    pub files: Vec<PackageFile>,
    #[serde(skip)]
    pub files_status: FilesStatus,
}

impl PackageVersion {
    fn new(id: Option<u64>, name: String, created_at: String) -> Self {
        Self {
            id,
            name,
            created_at,
            files: Vec::new(),
            files_status: FilesStatus::Unlisted,
        }
    }

    pub fn size_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size_bytes).sum()
    }

    pub fn is_untagged_digest(&self) -> bool {
        self.name.starts_with(DIGEST_PREFIX)
    }
}

/// How a package is told apart from every other: its kind and name, and for a
/// container image its registry path instead, since GitLab names a project's
/// root image after the project's last path segment, which a child image can
/// also be called.
pub type PackageKey = (PackageKind, String);

/// How many versions of a package the host has but did not list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnloadedVersions {
    Counted(usize),
    /// The list was cut, so there may be some, and nothing says how many.
    Uncounted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    pub kind: PackageKind,
    pub name: String,
    pub source: PackageSource,
    /// Newest first, container tags in the order the registry lists them.
    pub versions: Vec<PackageVersion>,
    /// The versions the host has, which may be more than `versions` holds. A
    /// minimum when `may_have_older_versions` is set.
    pub version_count: usize,
    /// The host's list was cut at its page limit, so this package can have
    /// versions older than the listed ones that nothing counted.
    #[serde(default)]
    pub may_have_older_versions: bool,
    pub updated_at: String,
    /// A container image's registry path, without a tag.
    pub location: Option<String>,
    pub web_url: Option<String>,
}

impl Package {
    pub fn key(&self) -> PackageKey {
        (self.kind.clone(), self.identity().to_string())
    }

    pub fn has_key(&self, key: &PackageKey) -> bool {
        self.kind == key.0 && self.identity() == key.1
    }

    fn identity(&self) -> &str {
        match &self.location {
            Some(location) if self.kind.is_container() => location,
            _ => &self.name,
        }
    }

    /// The version the Latest column shows: a container's `latest` tag when
    /// it has one, else the newest.
    pub fn latest_version(&self) -> Option<&PackageVersion> {
        if self.kind.is_container() {
            let tagged = self.versions.iter().find(|v| v.name == LATEST_TAG);
            if tagged.is_some() {
                return tagged;
            }
        }
        self.versions.first()
    }

    /// `version_count` as shown, with a `+` when it is a minimum.
    pub fn version_count_label(&self) -> String {
        let suffix = if self.may_have_older_versions {
            "+"
        } else {
            ""
        };
        format!("{}{suffix}", self.version_count)
    }

    /// The versions the host has beyond the listed ones.
    pub fn unloaded_versions(&self) -> UnloadedVersions {
        if self.may_have_older_versions {
            UnloadedVersions::Uncounted
        } else {
            UnloadedVersions::Counted(self.version_count.saturating_sub(self.versions.len()))
        }
    }

    pub fn total_size_bytes(&self) -> u64 {
        self.versions.iter().map(PackageVersion::size_bytes).sum()
    }

    pub fn version(&self, name: &str) -> Option<&PackageVersion> {
        self.versions.iter().find(|v| v.name == name)
    }

    pub fn is_generic(&self) -> bool {
        self.kind == PackageKind::Generic
    }

    /// Takes over the files `previous` showed for versions this package still
    /// has, shown until they are listed again. They count as unlisted, a
    /// failed listing included: GitLab adds an uploaded file to the generic
    /// version of the same name and version, so a version's id stays while
    /// its files change.
    pub fn inherit_files(&mut self, previous: &Package) {
        for version in &mut self.versions {
            let shown = previous
                .versions
                .iter()
                .find(|old| old.id == version.id && old.name == version.name);
            if let Some(old) = shown {
                version.files = old.files.clone();
            }
        }
    }
}

/// What [`install_command`] needs to know of the selected package line.
#[derive(Debug, Clone, Copy)]
pub struct InstallTarget<'a> {
    pub package: &'a Package,
    pub version: &'a PackageVersion,
    pub file: Option<&'a PackageFile>,
    /// `group/project`, which a generic download names with `-R`.
    pub project: &'a str,
}

/// The command that installs the version of a package, or `None` for a type
/// without a one-line install and for a generic version without a selected
/// file. Every value is cleaned of escape sequences,
/// then quoted as one shell word, since names and versions come from whoever
/// published the package and the command is copied to be pasted into a
/// shell. Cleaning comes first: stripping an escape sequence from quoted
/// text can remove the closing quote with it.
pub fn install_command(target: &InstallTarget) -> Option<String> {
    let name = sanitize_untrusted(&target.package.name);
    let version = sanitize_untrusted(&target.version.name);
    let word = |text: String| shell_quote(&text).into_owned();
    Some(match &target.package.kind {
        PackageKind::Npm => format!("npm install {}", word(format!("{name}@{version}"))),
        PackageKind::Maven => {
            let (group, artifact) = maven_coordinates(&name);
            format!(
                "mvn dependency:get {}",
                word(format!("-Dartifact={group}:{artifact}:{version}"))
            )
        }
        PackageKind::Pypi => format!("pip install {}", word(format!("{name}=={version}"))),
        PackageKind::Nuget => format!(
            "dotnet add package {} --version {}",
            shell_quote(&name),
            shell_quote(&version)
        ),
        PackageKind::Rubygems => {
            format!(
                "gem install {} -v {}",
                shell_quote(&name),
                shell_quote(&version)
            )
        }
        PackageKind::Composer => format!("composer require {}", word(format!("{name}:{version}"))),
        PackageKind::Conan => format!(
            "conan install {}",
            word(format!("--requires={name}/{version}"))
        ),
        PackageKind::Debian => format!("apt-get install {}", word(format!("{name}={version}"))),
        PackageKind::Golang => format!("go get {}", word(format!("{name}@{version}"))),
        PackageKind::Generic => generic_download_command(target, &name, &version)?,
        PackageKind::Container | PackageKind::Docker => container_pull_command(target, &version)?,
        PackageKind::Helm | PackageKind::TerraformModule | PackageKind::Other(_) => return None,
    })
}

/// Whether `name`, a file name the package's publisher chose, names a file
/// in the working directory: no path separator and not `.` or `..`.
pub fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\'])
}

/// A Maven package is `group.id.artifact` on GitHub and `group/id/artifact`
/// on GitLab: the last segment is the artifact.
fn maven_coordinates(name: &str) -> (String, String) {
    let dotted = name.replace('/', ".");
    match dotted.rsplit_once('.') {
        Some((group, artifact)) => (group.to_string(), artifact.to_string()),
        None => (dotted.clone(), dotted),
    }
}

fn generic_download_command(target: &InstallTarget, name: &str, version: &str) -> Option<String> {
    let file = target.file?;
    let mut command = format!(
        "glab packages download --name {} --version {} --filename {}",
        shell_quote(name),
        shell_quote(version),
        shell_quote(&sanitize_untrusted(&file.name)),
    );
    if !target.project.is_empty() {
        command.push_str(&format!(
            " -R {}",
            shell_quote(&sanitize_untrusted(target.project))
        ));
    }
    Some(command)
}

fn container_pull_command(target: &InstallTarget, version: &str) -> Option<String> {
    let location = sanitize_untrusted(target.package.location.as_deref()?);
    let separator = if target.version.is_untagged_digest() {
        '@'
    } else {
        ':'
    };
    Some(format!(
        "docker pull {}",
        shell_quote(&format!("{location}{separator}{version}"))
    ))
}

#[derive(Deserialize)]
struct GitLabPackageEntry {
    id: u64,
    name: String,
    version: String,
    package_type: String,
    #[serde(default)]
    created_at: String,
    #[serde(default, rename = "_links")]
    links: Option<GitLabPackageLinks>,
}

#[derive(Deserialize)]
struct GitLabPackageLinks {
    #[serde(default)]
    web_path: Option<String>,
}

/// One page of GitLab's package list, which holds a package per version.
pub fn parse_gitlab_package_entries(raw: &str) -> Result<Vec<GitLabPackageVersionEntry>> {
    let entries: Vec<GitLabPackageEntry> =
        serde_json::from_str(raw).context("parsing the package list")?;
    Ok(entries
        .into_iter()
        .map(|entry| GitLabPackageVersionEntry {
            kind: PackageKind::from_api(&entry.package_type),
            name: entry.name,
            version: PackageVersion::new(Some(entry.id), entry.version, entry.created_at),
            web_path: entry.links.and_then(|links| links.web_path),
        })
        .collect())
}

#[derive(Debug, Clone)]
pub struct GitLabPackageVersionEntry {
    kind: PackageKind,
    name: String,
    version: PackageVersion,
    web_path: Option<String>,
}

/// Folds the version entries of GitLab's package list into one package per
/// kind and name, newest version first, packages by their newest version.
pub fn group_gitlab_packages(
    mut entries: Vec<GitLabPackageVersionEntry>,
    web_base: Option<&str>,
) -> Vec<Package> {
    entries.sort_by(|a, b| b.version.created_at.cmp(&a.version.created_at));
    let mut packages: Vec<Package> = Vec::new();
    for entry in entries {
        let key = (entry.kind.clone(), entry.name.clone());
        let index = match packages.iter().position(|package| package.has_key(&key)) {
            Some(index) => index,
            None => {
                packages.push(Package {
                    kind: entry.kind,
                    name: entry.name,
                    source: PackageSource::GitLabRegistry,
                    versions: Vec::new(),
                    version_count: 0,
                    may_have_older_versions: false,
                    updated_at: String::new(),
                    location: None,
                    web_url: None,
                });
                packages.len() - 1
            }
        };
        let package = &mut packages[index];
        if package.web_url.is_none() {
            package.web_url = entry
                .web_path
                .as_deref()
                .zip(web_base)
                .map(|(path, base)| format!("{base}{path}"));
        }
        package.versions.push(entry.version);
    }
    for package in &mut packages {
        package.version_count = package.versions.len();
        package.updated_at = package
            .versions
            .first()
            .map(|v| v.created_at.clone())
            .unwrap_or_default();
    }
    packages.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    packages
}

#[derive(Deserialize)]
struct GitLabContainerRepository {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    location: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    tags_count: Option<usize>,
    #[serde(default)]
    tags: Vec<GitLabContainerTag>,
}

#[derive(Deserialize)]
struct GitLabContainerTag {
    name: String,
}

/// GitLab's container registry repositories, listed with their tags, as
/// packages.
pub fn parse_gitlab_container_repositories(raw: &str) -> Result<Vec<Package>> {
    let repositories: Vec<GitLabContainerRepository> =
        serde_json::from_str(raw).context("parsing the container repository list")?;
    Ok(repositories
        .into_iter()
        .map(|repository| {
            let name = if repository.name.is_empty() {
                repository
                    .path
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_string()
            } else {
                repository.name
            };
            let versions: Vec<PackageVersion> = repository
                .tags
                .into_iter()
                .map(|tag| PackageVersion::new(None, tag.name, String::new()))
                .collect();
            Package {
                kind: PackageKind::Container,
                name,
                source: PackageSource::GitLabContainer {
                    repository_id: repository.id,
                },
                version_count: repository.tags_count.unwrap_or(versions.len()),
                may_have_older_versions: false,
                versions,
                updated_at: repository.created_at,
                location: Some(repository.location).filter(|location| !location.is_empty()),
                web_url: None,
            }
        })
        .collect())
}

#[derive(Deserialize)]
struct GitHubPackage {
    name: String,
    package_type: String,
    #[serde(default)]
    version_count: usize,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    repository: Option<GitHubPackageRepository>,
}

#[derive(Deserialize)]
struct GitHubPackageRepository {
    full_name: String,
}

/// One page of GitHub's package list: the packages linked to the repository,
/// and how many packages the page held, which says whether another page may
/// follow.
pub struct GitHubPackagePage {
    pub listed: usize,
    pub packages: Vec<Package>,
}

/// One `package_type` page of GitHub's package list, keeping the packages
/// linked to `repository` (`owner/repo`). `owner_path` (`orgs/acme` or
/// `users/jane`) is the endpoint the page came from.
pub fn parse_github_packages(
    raw: &str,
    repository: &str,
    owner_path: &str,
) -> Result<GitHubPackagePage> {
    let packages: Vec<GitHubPackage> =
        serde_json::from_str(raw).context("parsing the package list")?;
    let listed = packages.len();
    let owner = repository
        .split('/')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    let packages = packages
        .into_iter()
        .filter(|package| {
            package
                .repository
                .as_ref()
                .is_some_and(|linked| linked.full_name.eq_ignore_ascii_case(repository))
        })
        .map(|package| {
            let kind = PackageKind::from_api(&package.package_type);
            let location = match kind {
                PackageKind::Container => Some(format!(
                    "{GITHUB_CONTAINER_REGISTRY}/{owner}/{}",
                    package.name.to_lowercase()
                )),
                PackageKind::Docker => Some(format!(
                    "{GITHUB_DOCKER_REGISTRY}/{repository}/{}",
                    package.name
                )),
                _ => None,
            };
            Package {
                kind,
                name: package.name,
                source: PackageSource::GitHub {
                    owner_path: owner_path.to_string(),
                },
                versions: Vec::new(),
                version_count: package.version_count,
                may_have_older_versions: false,
                updated_at: package.updated_at,
                location,
                web_url: package.html_url,
            }
        })
        .collect();
    Ok(GitHubPackagePage { listed, packages })
}

#[derive(Deserialize)]
struct GitHubPackageVersion {
    id: u64,
    name: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    metadata: Option<GitHubVersionMetadata>,
}

#[derive(Deserialize)]
struct GitHubVersionMetadata {
    #[serde(default)]
    container: Option<GitHubContainerMetadata>,
    #[serde(default)]
    docker: Option<GitHubDockerMetadata>,
}

#[derive(Deserialize)]
struct GitHubContainerMetadata {
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct GitHubDockerMetadata {
    #[serde(default)]
    tag: Vec<String>,
}

/// A GitHub package's versions, newest first. A container version is named by
/// its `latest` tag when it carries one, so `Package::latest_version` finds
/// it, else by its first tag, and by its digest when it has none.
pub fn parse_github_package_versions(raw: &str) -> Result<Vec<PackageVersion>> {
    let versions: Vec<GitHubPackageVersion> =
        serde_json::from_str(raw).context("parsing the package versions")?;
    let mut versions: Vec<PackageVersion> = versions
        .into_iter()
        .map(|version| {
            let tag = version.metadata.and_then(|metadata| {
                let container = metadata.container.and_then(|c| preferred_tag(c.tags));
                container.or_else(|| metadata.docker.and_then(|d| preferred_tag(d.tag)))
            });
            PackageVersion::new(
                Some(version.id),
                tag.unwrap_or(version.name),
                version.created_at,
            )
        })
        .collect();
    versions.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(versions)
}

fn preferred_tag(tags: Vec<String>) -> Option<String> {
    if tags.iter().any(|tag| tag == LATEST_TAG) {
        return Some(LATEST_TAG.to_string());
    }
    tags.into_iter().next()
}

#[derive(Deserialize)]
struct GitLabPackageFile {
    id: u64,
    file_name: String,
    #[serde(default)]
    size: u64,
}

pub fn parse_gitlab_package_files(raw: &str) -> Result<Vec<PackageFile>> {
    let files: Vec<GitLabPackageFile> =
        serde_json::from_str(raw).context("parsing the package files")?;
    Ok(files
        .into_iter()
        .map(|file| PackageFile {
            id: file.id,
            name: file.file_name,
            size_bytes: file.size,
        })
        .collect())
}

pub async fn list_packages(client: &GitlabClient, scope: &Scope) -> Result<Vec<Package>> {
    client.backend.list_packages(scope, client.page_size).await
}

pub async fn list_package_files(
    client: &GitlabClient,
    project: &str,
    package_id: u64,
) -> Result<Vec<PackageFile>> {
    client.backend.list_package_files(project, package_id).await
}

pub async fn delete_package_version(
    client: &GitlabClient,
    project: &str,
    package: &Package,
    version: &PackageVersion,
) -> Result<()> {
    client
        .backend
        .delete_package_version(project, package, version)
        .await
}

pub async fn download_package_file(
    client: &GitlabClient,
    project: &str,
    package: &Package,
    version: &PackageVersion,
    file: &PackageFile,
    destination: &std::path::Path,
) -> Result<()> {
    client
        .backend
        .download_package_file(project, package, version, file, destination)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gitlab_entries() -> Vec<GitLabPackageVersionEntry> {
        parse_gitlab_package_entries(
            r#"[
              {"id": 1, "name": "glab-tui", "version": "0.9.2", "package_type": "generic",
               "created_at": "2026-11-01T10:00:00Z", "_links": {"web_path": "/g/p/-/packages/1"}},
              {"id": 2, "name": "glab-tui", "version": "0.9.3", "package_type": "generic",
               "created_at": "2026-11-20T10:00:00Z", "_links": {"web_path": "/g/p/-/packages/2"}},
              {"id": 3, "name": "app-frontend", "version": "2.14.0", "package_type": "npm",
               "created_at": "2026-11-25T10:00:00Z"},
              {"id": 4, "name": "glab-tui", "version": "1.0.0", "package_type": "npm",
               "created_at": "2026-10-01T10:00:00Z"}
            ]"#,
        )
        .expect("package list fixture")
    }

    #[test]
    fn gitlab_versions_fold_into_one_package_per_kind_and_name_newest_first() {
        let packages = group_gitlab_packages(gitlab_entries(), Some("https://gitlab.com"));

        let summary: Vec<(&str, &str, Vec<&str>, usize)> = packages
            .iter()
            .map(|package| {
                (
                    package.kind.label(),
                    package.name.as_str(),
                    package.versions.iter().map(|v| v.name.as_str()).collect(),
                    package.version_count,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("npm", "app-frontend", vec!["2.14.0"], 1),
                ("generic", "glab-tui", vec!["0.9.3", "0.9.2"], 2),
                ("npm", "glab-tui", vec!["1.0.0"], 1),
            ]
        );
        assert_eq!(packages[1].updated_at, "2026-11-20T10:00:00Z");
        assert_eq!(
            packages[1].web_url.as_deref(),
            Some("https://gitlab.com/g/p/-/packages/2")
        );
    }

    #[test]
    fn gitlab_version_keeps_the_package_id_a_delete_addresses() {
        let packages = group_gitlab_packages(gitlab_entries(), None);

        let generic = &packages[1];
        assert_eq!(generic.versions[0].id, Some(2));
        assert_eq!(generic.versions[1].id, Some(1));
    }

    #[test]
    fn a_refreshed_package_shows_the_files_of_the_versions_it_still_has_until_listed_again() {
        let mut previous = group_gitlab_packages(gitlab_entries(), None).remove(1);
        previous.versions[0].files = vec![PackageFile {
            id: 9,
            name: "a.tgz".to_string(),
            size_bytes: 5,
        }];
        previous.versions[0].files_status = FilesStatus::Listed;
        let mut refreshed = group_gitlab_packages(gitlab_entries(), None).remove(1);
        refreshed.versions.remove(1);

        refreshed.inherit_files(&previous);

        assert_eq!(refreshed.versions.len(), 1);
        assert_eq!(refreshed.versions[0].files, previous.versions[0].files);
        assert_eq!(refreshed.versions[0].files_status, FilesStatus::Unlisted);
    }

    #[test]
    fn container_repository_lists_its_tags_as_versions_and_prefers_latest() {
        let packages = parse_gitlab_container_repositories(
            r#"[{"id": 7, "name": "app/runner", "path": "g/p/app/runner",
                 "location": "registry.example.com/g/p/app/runner",
                 "created_at": "2026-11-02T09:00:00Z", "tags_count": 3,
                 "tags": [{"name": "v2"}, {"name": "latest"}]},
                {"id": 8, "name": "", "path": "g/p", "location": "registry.example.com/g/p",
                 "created_at": "2026-11-03T09:00:00Z", "tags": []}]"#,
        )
        .expect("repository fixture");

        let runner = &packages[0];
        assert_eq!(runner.name, "app/runner");
        assert_eq!(runner.kind, PackageKind::Container);
        assert_eq!(
            runner.source,
            PackageSource::GitLabContainer { repository_id: 7 }
        );
        assert_eq!(runner.version_count, 3);
        assert_eq!(
            runner.latest_version().map(|v| v.name.as_str()),
            Some("latest")
        );
        assert_eq!(packages[1].name, "p");
        assert_eq!(packages[1].latest_version(), None);
    }

    #[test]
    fn a_root_image_and_a_child_image_of_the_same_name_are_two_packages() {
        let packages = parse_gitlab_container_repositories(
            r#"[{"id": 8, "name": "", "path": "g/p", "location": "registry.example.com/g/p",
                 "tags": []},
                {"id": 9, "name": "p", "path": "g/p/p", "location": "registry.example.com/g/p/p",
                 "tags": []}]"#,
        )
        .expect("repository fixture");

        assert_eq!(packages[0].name, packages[1].name);
        assert_ne!(packages[0].key(), packages[1].key());
        assert!(!packages[1].has_key(&packages[0].key()));
    }

    #[test]
    fn github_packages_keep_only_the_repository_and_carry_the_owner_endpoint() {
        let page = parse_github_packages(
            r#"[
              {"id": 1, "name": "tool", "package_type": "npm", "version_count": 4,
               "html_url": "https://github.com/orgs/acme/packages/npm/package/tool",
               "updated_at": "2026-11-20T10:00:00Z",
               "repository": {"full_name": "acme/widgets"}},
              {"id": 2, "name": "other", "package_type": "npm", "version_count": 1,
               "updated_at": "2026-11-21T10:00:00Z",
               "repository": {"full_name": "acme/gadgets"}},
              {"id": 3, "name": "unlinked", "package_type": "npm", "version_count": 1,
               "updated_at": "2026-11-21T10:00:00Z"},
              {"id": 4, "name": "Image", "package_type": "container", "version_count": 2,
               "updated_at": "2026-11-22T10:00:00Z",
               "repository": {"full_name": "Acme/Widgets"}}
            ]"#,
            "acme/widgets",
            "orgs/acme",
        )
        .expect("package fixture");

        assert_eq!(page.listed, 4);
        let packages = page.packages;
        let names: Vec<&str> = packages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["tool", "Image"]);
        for package in &packages {
            assert_eq!(
                package.source,
                PackageSource::GitHub {
                    owner_path: "orgs/acme".to_string()
                }
            );
        }
        assert_eq!(packages[0].version_count, 4);
        assert_eq!(packages[1].location.as_deref(), Some("ghcr.io/acme/image"));
    }

    #[test]
    fn github_container_version_is_named_by_its_latest_tag_else_its_first_else_its_digest() {
        let versions = parse_github_package_versions(
            r#"[
              {"id": 10, "name": "sha256:aaa", "created_at": "2026-11-01T00:00:00Z",
               "metadata": {"package_type": "container", "container": {"tags": []}}},
              {"id": 11, "name": "sha256:bbb", "created_at": "2026-11-02T00:00:00Z",
               "metadata": {"package_type": "container", "container": {"tags": ["v2", "latest"]}}},
              {"id": 13, "name": "sha256:ccc", "created_at": "2026-11-03T00:00:00Z",
               "metadata": {"package_type": "container", "container": {"tags": ["v3", "stable"]}}},
              {"id": 12, "name": "1.0.0", "created_at": "2026-10-01T00:00:00Z"}
            ]"#,
        )
        .expect("version fixture");

        let names: Vec<&str> = versions.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, vec!["v3", "latest", "sha256:aaa", "1.0.0"]);
        assert_eq!(versions[1].id, Some(11));
        assert!(versions[2].is_untagged_digest());

        let mut image = package(PackageKind::Container, "image");
        image.versions = versions;
        assert_eq!(
            image.latest_version().map(|v| (v.id, v.name.as_str())),
            Some((Some(11), "latest")),
            "the digest tagged latest is the latest version, though a newer one exists"
        );
    }

    #[test]
    fn package_files_carry_their_name_and_size() {
        let files = parse_gitlab_package_files(
            r#"[{"id": 5, "file_name": "a.tar.gz", "size": 4096},
                {"id": 6, "file_name": "b.tar.gz"}]"#,
        )
        .expect("file fixture");

        assert_eq!(
            files,
            vec![
                PackageFile {
                    id: 5,
                    name: "a.tar.gz".to_string(),
                    size_bytes: 4096
                },
                PackageFile {
                    id: 6,
                    name: "b.tar.gz".to_string(),
                    size_bytes: 0
                },
            ]
        );
    }

    fn package(kind: PackageKind, name: &str) -> Package {
        Package {
            kind,
            name: name.to_string(),
            source: PackageSource::GitLabRegistry,
            versions: Vec::new(),
            version_count: 0,
            may_have_older_versions: false,
            updated_at: String::new(),
            location: None,
            web_url: None,
        }
    }

    fn install(package: &Package, version: &str, file: Option<&PackageFile>) -> Option<String> {
        let version = PackageVersion::new(Some(1), version.to_string(), String::new());
        install_command(&InstallTarget {
            package,
            version: &version,
            file,
            project: "acme/widgets",
        })
    }

    #[test]
    fn install_commands_follow_the_package_type() {
        let cases = [
            (
                PackageKind::Npm,
                "@acme/tool",
                "2.14.0",
                "npm install @acme/tool@2.14.0",
            ),
            (
                PackageKind::Maven,
                "com/acme/app-core",
                "1.8.1",
                "mvn dependency:get -Dartifact=com.acme:app-core:1.8.1",
            ),
            (
                PackageKind::Maven,
                "com.acme.app-core",
                "1.8.1",
                "mvn dependency:get -Dartifact=com.acme:app-core:1.8.1",
            ),
            (
                PackageKind::Pypi,
                "auth-sdk",
                "0.4.0",
                "pip install auth-sdk==0.4.0",
            ),
            (
                PackageKind::Nuget,
                "Acme.Tool",
                "3.1.0",
                "dotnet add package Acme.Tool --version 3.1.0",
            ),
            (
                PackageKind::Rubygems,
                "tool",
                "1.2.3",
                "gem install tool -v 1.2.3",
            ),
            (
                PackageKind::Composer,
                "acme/tool",
                "1.0.0",
                "composer require acme/tool:1.0.0",
            ),
            (
                PackageKind::Conan,
                "Hello",
                "1.0",
                "conan install --requires=Hello/1.0",
            ),
            (
                PackageKind::Debian,
                "tool",
                "1.0-1",
                "apt-get install tool=1.0-1",
            ),
            (
                PackageKind::Golang,
                "example.com/acme/tool",
                "v1.0.0",
                "go get example.com/acme/tool@v1.0.0",
            ),
        ];
        for (kind, name, version, expected) in cases {
            let package = package(kind.clone(), name);
            assert_eq!(
                install(&package, version, None).as_deref(),
                Some(expected),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn generic_install_command_downloads_the_selected_file_from_the_project() {
        let package = package(PackageKind::Generic, "glab-tui");
        let file = PackageFile {
            id: 1,
            name: "glab-tui-x86_64-linux.tar.gz".to_string(),
            size_bytes: 1,
        };

        assert_eq!(
            install(&package, "0.9.3", Some(&file)).as_deref(),
            Some(
                "glab packages download --name glab-tui --version 0.9.3 \
                 --filename glab-tui-x86_64-linux.tar.gz -R acme/widgets"
            )
        );
        assert_eq!(install(&package, "0.9.3", None), None);
    }

    #[test]
    fn generic_install_command_quotes_names_a_shell_would_split() {
        let package = package(PackageKind::Generic, "my pkg; rm -rf ~");
        let file = PackageFile {
            id: 1,
            name: "a b;id".to_string(),
            size_bytes: 1,
        };

        assert_eq!(
            install(&package, "1.0", Some(&file)).as_deref(),
            Some(
                "glab packages download --name 'my pkg; rm -rf ~' --version 1.0 \
                 --filename 'a b;id' -R acme/widgets"
            )
        );
    }

    #[test]
    fn install_commands_quote_names_and_versions_a_shell_would_run() {
        let cases = [
            (PackageKind::Npm, "npm install 'x;id@1 $(id)'"),
            (
                PackageKind::Maven,
                "mvn dependency:get '-Dartifact=x;id:x;id:1 $(id)'",
            ),
            (PackageKind::Pypi, "pip install 'x;id==1 $(id)'"),
            (
                PackageKind::Nuget,
                "dotnet add package 'x;id' --version '1 $(id)'",
            ),
            (PackageKind::Rubygems, "gem install 'x;id' -v '1 $(id)'"),
            (PackageKind::Composer, "composer require 'x;id:1 $(id)'"),
            (
                PackageKind::Conan,
                "conan install '--requires=x;id/1 $(id)'",
            ),
            (PackageKind::Debian, "apt-get install 'x;id=1 $(id)'"),
            (PackageKind::Golang, "go get 'x;id@1 $(id)'"),
        ];
        for (kind, expected) in cases {
            let package = package(kind.clone(), "x;id");
            assert_eq!(
                install(&package, "1 $(id)", None).as_deref(),
                Some(expected),
                "{kind:?}"
            );
        }
        let mut image = package(PackageKind::Container, "runner");
        image.location = Some("registry.example.com/runner".to_string());
        assert_eq!(
            install(&image, "1`id`", None).as_deref(),
            Some("docker pull 'registry.example.com/runner:1`id`'")
        );
    }

    #[test]
    fn install_commands_drop_escape_sequences_before_quoting_so_none_eats_a_quote() {
        let nuget = package(PackageKind::Nuget, "Foo\u{1b}[");
        assert_eq!(
            install(&nuget, "1.0; touch /tmp/x #", None).as_deref(),
            Some("dotnet add package Foo --version '1.0; touch /tmp/x #'")
        );

        let generic = package(PackageKind::Generic, "tool");
        let file = PackageFile {
            id: 1,
            name: "a\u{1b}[ -v ;id".to_string(),
            size_bytes: 1,
        };
        assert_eq!(
            install(&generic, "1.0", Some(&file)).as_deref(),
            Some(
                "glab packages download --name tool --version 1.0 \
                 --filename 'a ;id' -R acme/widgets"
            )
        );

        let mut image = package(PackageKind::Container, "runner");
        image.location = Some("registry.example.com/runner\u{1b}[ ".to_string());
        assert_eq!(
            install(&image, "1;id", None).as_deref(),
            Some("docker pull 'registry.example.com/runner:1;id'")
        );
    }

    #[test]
    fn container_install_command_pulls_the_tag_or_the_digest_from_the_registry_path() {
        let mut image = package(PackageKind::Container, "runner");
        image.location = Some("registry.example.com/acme/widgets/runner".to_string());

        assert_eq!(
            install(&image, "latest", None).as_deref(),
            Some("docker pull registry.example.com/acme/widgets/runner:latest")
        );
        assert_eq!(
            install(&image, "sha256:abc", None).as_deref(),
            Some("docker pull registry.example.com/acme/widgets/runner@sha256:abc")
        );
        image.location = None;
        assert_eq!(install(&image, "latest", None), None);
    }

    #[test]
    fn types_without_a_one_line_install_have_no_command() {
        for kind in [
            PackageKind::Helm,
            PackageKind::TerraformModule,
            PackageKind::Other("rpm".to_string()),
        ] {
            assert_eq!(
                install(&package(kind.clone(), "x"), "1", None),
                None,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn only_a_plain_file_name_is_saved_in_the_working_directory() {
        for name in ["glab-tui.tar.gz", ".env", "..tar", "a..b"] {
            assert!(is_plain_file_name(name), "{name:?}");
        }
        for name in ["../x", "a/b", "a\\b", "..", ".", "", "/etc/passwd"] {
            assert!(!is_plain_file_name(name), "{name:?}");
        }
    }
}
