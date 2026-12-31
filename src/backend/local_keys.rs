//! Reads of the keys on this machine, shared by both backends: the public
//! keys in `~/.ssh` and the local GPG keyring (`gpg` runs through the
//! backend's `CliRunner`, so its calls land in the Terminal tab, except the
//! key export, which `GitlabClient::add_key` runs muted: it prints the key).
//!
//! A key held in memory (a pasted one, a key exported from the keyring, one
//! read from a file whose path is not UTF-8, or a GitLab GPG key `gpg` has to
//! describe) is written to an owner-only temporary file that lives as long as
//! the `tempfile::NamedTempFile` returned by `write_temp_key`: the CLIs take
//! key material by path, and the path is all the command log records.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::Utc;

use super::cli_runner::CliRunner;
use crate::domain::keys::{GpgKeyInfo, LocalGpgKey, LocalSshKey, parse_gpg_colons};

/// Larger files are not public keys, so they are not read.
const MAX_PUBLIC_KEY_FILE_BYTES: u64 = 16 * 1024;

pub(crate) fn ssh_dir() -> std::path::PathBuf {
    crate::config::home_dir().join(".ssh")
}

/// The readable public keys directly in `ssh_dir`, by file name.
pub(crate) async fn list_ssh_keys(ssh_dir: std::path::PathBuf) -> Vec<LocalSshKey> {
    tokio::task::spawn_blocking(move || read_ssh_keys(&ssh_dir))
        .await
        .unwrap_or_default()
}

fn read_ssh_keys(ssh_dir: &Path) -> Vec<LocalSshKey> {
    let Ok(entries) = std::fs::read_dir(ssh_dir) else {
        return Vec::new();
    };
    let mut keys: Vec<LocalSshKey> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "pub"))
        .filter(|path| {
            std::fs::metadata(path)
                .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_PUBLIC_KEY_FILE_BYTES)
        })
        .filter_map(|path| {
            let content = std::fs::read_to_string(&path).ok()?;
            LocalSshKey::from_file(&path, &content)
        })
        .collect();
    keys.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    keys
}

pub(crate) async fn list_gpg_keys(cli: &CliRunner) -> Result<Vec<LocalGpgKey>> {
    let raw = cli
        .gpg()
        .run(&["--list-keys", "--with-colons"], "Listing Local GPG Keys")
        .await?;
    Ok(parse_gpg_colons(&raw, Utc::now())
        .into_iter()
        .map(LocalGpgKey::from_info)
        .collect())
}

pub(crate) async fn export_gpg_key(cli: &CliRunner, fingerprint: &str) -> Result<String> {
    let armored = cli
        .gpg()
        .run(
            &["--armor", "--export", fingerprint],
            "Exporting Local GPG Key",
        )
        .await?;
    if armored.trim().is_empty() {
        anyhow::bail!("gpg exported nothing for key {fingerprint}");
    }
    Ok(armored)
}

/// What `gpg` reads out of an armored public key, `None` when it is not
/// installed or cannot read the key.
pub(crate) async fn describe_armored_key(cli: &CliRunner, armored: &str) -> Option<GpgKeyInfo> {
    let file = write_temp_key(armored).await.ok()?;
    let path = file.path().to_str()?.to_string();
    let raw = cli
        .gpg()
        .run(&["--show-keys", "--with-colons", &path], "Reading GPG Key")
        .await
        .ok()?;
    parse_gpg_colons(&raw, Utc::now()).into_iter().next()
}

/// Writes `text` to a new owner-only file that is deleted when the returned
/// handle drops.
pub(crate) async fn write_temp_key(text: &str) -> Result<tempfile::NamedTempFile> {
    let text = text.to_string();
    tokio::task::spawn_blocking(move || {
        let mut file = tempfile::Builder::new()
            .prefix("glab-tui-key-")
            .suffix(".pub")
            .tempfile()
            .context("creating a temporary key file")?;
        file.write_all(text.as_bytes())
            .context("writing the temporary key file")?;
        Ok(file)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED25519_LINE: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl rc@laptop";

    #[test]
    fn ssh_dir_scan_keeps_public_key_files_by_name_and_skips_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("id_work.pub"), format!("{ED25519_LINE}\n")).unwrap();
        std::fs::write(dir.path().join("id_a.pub"), format!("{ED25519_LINE}\n")).unwrap();
        std::fs::write(
            dir.path().join("id_work"),
            "-----BEGIN OPENSSH PRIVATE KEY-----",
        )
        .unwrap();
        std::fs::write(dir.path().join("broken.pub"), "not a key").unwrap();
        std::fs::write(dir.path().join("known_hosts"), format!("{ED25519_LINE}\n")).unwrap();
        std::fs::create_dir(dir.path().join("nested.pub")).unwrap();

        let names: Vec<String> = read_ssh_keys(dir.path())
            .into_iter()
            .map(|key| key.file_name)
            .collect();

        assert_eq!(names, ["id_a.pub", "id_work.pub"]);
    }

    #[test]
    fn missing_ssh_dir_has_no_keys() {
        let dir = tempfile::tempdir().unwrap();

        assert!(read_ssh_keys(&dir.path().join("absent")).is_empty());
    }
}
